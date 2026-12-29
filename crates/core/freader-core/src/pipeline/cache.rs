//! 线程池私有状态：LRU 位图缓存、缓冲区复用池与在途任务去重。

use std::collections::{BTreeMap, HashSet};

use lru::LruCache;

use crate::engine::{SharedBitmap, TileRect, TileRequest};

/// 位图缓存键，不包含 epoch：像素内容只取决于页、缩放与裁切矩形。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TileKey {
    page: usize,
    zoom_percent: u16,
    rect: TileRect,
}

impl TileKey {
    pub(crate) fn from_request(request: &TileRequest) -> Self {
        Self {
            page: request.page.0,
            zoom_percent: request.zoom.percent(),
            rect: request.rect,
        }
    }
}

/// 在锁内汇总的管线运行统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheSnapshot {
    pub(crate) cache_capacity_bytes: usize,
    pub(crate) cache_bytes: usize,
    pub(crate) cache_entries: usize,
    pub(crate) pool_capacity_bytes: usize,
    pub(crate) pool_bytes: usize,
    pub(crate) pool_buffers: usize,
    pub(crate) cache_hits: u64,
    pub(crate) cache_misses: u64,
    pub(crate) reused_buffers: u64,
    pub(crate) stale_results_dropped: u64,
    pub(crate) failed_results: u64,
    pub(crate) completed_results: u64,
}

/// 在共享管线状态中保存的缓冲与计数。
pub(crate) struct CacheState {
    cache: LruCache<TileKey, SharedBitmap>,
    cache_bytes: usize,
    cache_capacity_bytes: usize,
    pool: BTreeMap<usize, Vec<SharedBitmap>>,
    pool_bytes: usize,
    pool_capacity_bytes: usize,
    inflight: HashSet<(TileKey, u64)>,
    counters: Counters,
}

#[derive(Default)]
struct Counters {
    cache_hits: u64,
    cache_misses: u64,
    reused_buffers: u64,
    stale_results_dropped: u64,
    failed_results: u64,
    completed_results: u64,
}

impl CacheState {
    /// 总预算中的 1/8 留给复用池，其余作为 LRU 缓存容量。
    pub(crate) fn new(memory_budget_bytes: usize) -> Self {
        let pool_capacity_bytes = memory_budget_bytes / 8;
        Self {
            cache: LruCache::unbounded(),
            cache_bytes: 0,
            cache_capacity_bytes: memory_budget_bytes.saturating_sub(pool_capacity_bytes),
            pool: BTreeMap::new(),
            pool_bytes: 0,
            pool_capacity_bytes,
            inflight: HashSet::new(),
            counters: Counters::default(),
        }
    }

    /// 命中会刷新 LRU 次序，但不克隆像素。
    pub(crate) fn touch_cache_hit(&mut self, key: &TileKey) -> bool {
        if self.cache.get(key).is_some() {
            self.counters.cache_hits += 1;
            true
        } else {
            false
        }
    }

    /// 读取缓存时只增加引用计数，不清洗或复制像素。
    pub(crate) fn cached(&mut self, key: &TileKey) -> Option<SharedBitmap> {
        self.cache.get(key).cloned()
    }

    pub(crate) fn note_cache_miss(&mut self) {
        self.counters.cache_misses += 1;
    }

    /// 同一位图、同一 epoch 只允许一个在途任务。
    pub(crate) fn mark_inflight(&mut self, key: TileKey, epoch: u64) -> bool {
        self.inflight.insert((key, epoch))
    }

    pub(crate) fn unmark_inflight(&mut self, key: &TileKey, epoch: u64) {
        self.inflight.remove(&(*key, epoch));
    }

    /// 取走可复用的位图：优先恰好容量，其次是不小于所需容量的最小桶。
    pub(crate) fn acquire_buffer(&mut self, rect: &TileRect) -> Option<SharedBitmap> {
        let needed = bitmap_bytes(rect)?;
        let bucket_key = *self.pool.range(needed..).next().map(|(size, _)| size)?;
        let bucket = self.pool.get_mut(&bucket_key)?;
        let mut bitmap = bucket.pop()?;
        self.pool_bytes -= bitmap.pixels().len();
        if bucket.is_empty() {
            self.pool.remove(&bucket_key);
        }
        // 复用过大的缓冲时仍按请求形状渲染；SharedBitmap 允许像素容量高于几何所需。
        if !bitmap.reshape(rect.w, rect.h, rect.w.checked_mul(4)?) {
            return None;
        }
        self.counters.reused_buffers += 1;
        Some(bitmap)
    }

    /// 插入新结果，超出缓存容量的旧项进入复用池。
    pub(crate) fn insert_cache(&mut self, key: TileKey, bitmap: SharedBitmap) {
        let size = bitmap.pixels().len();
        if self.cache_capacity_bytes == 0 || size > self.cache_capacity_bytes {
            self.recycle(bitmap);
            return;
        }
        if let Some(old) = self.cache.put(key, bitmap) {
            self.cache_bytes = self.cache_bytes.saturating_sub(old.pixels().len());
            self.recycle(old);
        }
        self.cache_bytes = self.cache_bytes.saturating_add(size);
        while self.cache_bytes > self.cache_capacity_bytes {
            let Some((_, old)) = self.cache.pop_lru() else {
                self.cache_bytes = 0;
                break;
            };
            self.cache_bytes = self.cache_bytes.saturating_sub(old.pixels().len());
            self.recycle(old);
        }
    }

    fn recycle(&mut self, bitmap: SharedBitmap) {
        // 只有独占缓冲可以进入复用池：若调用方仍拿着同一 Arc 显示，
        // 回池后 worker 无法原地重写，也不应让这份内存暂时被两个预算所有者共同持有。
        if !bitmap.is_unique() {
            return;
        }
        let size = bitmap.pixels().len();
        if self.pool_capacity_bytes == 0 || size > self.pool_capacity_bytes {
            return;
        }
        while self.pool_bytes.saturating_add(size) > self.pool_capacity_bytes {
            let Some((&bucket_key, _)) = self.pool.iter().next() else {
                break;
            };
            let Some(bucket) = self.pool.get_mut(&bucket_key) else {
                break;
            };
            let Some(dropped) = bucket.pop() else {
                self.pool.remove(&bucket_key);
                continue;
            };
            self.pool_bytes = self.pool_bytes.saturating_sub(dropped.pixels().len());
            if bucket.is_empty() {
                self.pool.remove(&bucket_key);
            }
        }
        self.pool.entry(size).or_default().push(bitmap);
        self.pool_bytes = self.pool_bytes.saturating_add(size);
    }

    pub(crate) fn note_stale_result(&mut self) {
        self.counters.stale_results_dropped += 1;
    }

    pub(crate) fn note_completed(&mut self, failed: bool) {
        self.counters.completed_results += 1;
        if failed {
            self.counters.failed_results += 1;
        }
    }

    pub(crate) fn snapshot(&self) -> CacheSnapshot {
        CacheSnapshot {
            cache_capacity_bytes: self.cache_capacity_bytes,
            cache_bytes: self.cache_bytes,
            cache_entries: self.cache.len(),
            pool_capacity_bytes: self.pool_capacity_bytes,
            pool_bytes: self.pool_bytes,
            pool_buffers: self.pool.values().map(Vec::len).sum(),
            cache_hits: self.counters.cache_hits,
            cache_misses: self.counters.cache_misses,
            reused_buffers: self.counters.reused_buffers,
            stale_results_dropped: self.counters.stale_results_dropped,
            failed_results: self.counters.failed_results,
            completed_results: self.counters.completed_results,
        }
    }
}

fn bitmap_bytes(rect: &TileRect) -> Option<usize> {
    let pixels = u64::from(rect.w).checked_mul(u64::from(rect.h))?;
    usize::try_from(pixels.checked_mul(4)?).ok()
}

pub(crate) fn valid_tile_rect(rect: &TileRect) -> bool {
    rect.w > 0 && rect.h > 0 && bitmap_bytes(rect).is_some()
}
