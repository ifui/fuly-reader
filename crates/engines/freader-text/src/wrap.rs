//! 软换行分段与有界缓存。

use std::collections::HashMap;
use std::sync::Arc;

/// 软换行后的显示行在原始逻辑行文本中的字节范围。
///
/// `start` 与 `end` 相对 `Line::text` 的起始位置，左闭右开；相邻分段首尾相接。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapSegment {
    /// 起始字节偏移（包含）。
    pub start: usize,
    /// 结束字节偏移（不包含）。
    pub end: usize,
}

/// 宽度桶的列宽粒度；缓存按向下取整的 8 列桶命中。
const WIDTH_BUCKET: u32 = 8;
/// 缓存最多保留的逻辑行/宽度桶条目数。
const MAX_ENTRIES: usize = 64;
/// 缓存最多保留的分段总数（每个分段约 16 字节）。
const MAX_SEGMENTS: usize = 2_000_000;
/// 单个 Tab 对齐的列数。
const TAB_COLUMNS: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WrapKey {
    line: usize,
    bucket: u32,
}

struct WrapCacheEntry {
    segments: Arc<[WrapSegment]>,
    last_used: u64,
}

/// 按逻辑行号与显示宽度桶缓存软换行结果。
pub(crate) struct WrapCache {
    entries: HashMap<WrapKey, WrapCacheEntry>,
    segments: usize,
    clock: u64,
}

impl WrapCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            segments: 0,
            clock: 0,
        }
    }

    pub(crate) fn get(&mut self, line: usize, max_columns: u32) -> Option<Arc<[WrapSegment]>> {
        let key = WrapKey {
            line,
            bucket: bucket_width(max_columns),
        };
        self.clock = self.clock.wrapping_add(1);
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = self.clock;
        Some(Arc::clone(&entry.segments))
    }

    pub(crate) fn insert(&mut self, line: usize, max_columns: u32, segments: Arc<[WrapSegment]>) {
        // 超长单行/极窄宽度产生的超大结果只返回本次，不进入缓存，避免缓存本身耗尽内存。
        if segments.len() > MAX_SEGMENTS {
            return;
        }
        let key = WrapKey {
            line,
            bucket: bucket_width(max_columns),
        };
        self.clock = self.clock.wrapping_add(1);
        if let Some(previous) = self.entries.insert(
            key,
            WrapCacheEntry {
                segments,
                last_used: self.clock,
            },
        ) {
            self.segments = self.segments.saturating_sub(previous.segments.len());
        }
        self.segments = self
            .entries
            .get(&key)
            .map_or(self.segments, |entry| self.segments + entry.segments.len());
        self.evict();
    }

    fn evict(&mut self) {
        while self.entries.len() > MAX_ENTRIES || self.segments > MAX_SEGMENTS {
            let Some((&oldest_key, _)) =
                self.entries.iter().min_by_key(|(_, entry)| entry.last_used)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.segments = self.segments.saturating_sub(removed.segments.len());
            }
        }
    }
}

/// 将请求的列宽向下取整到固定桶，保证缓存结果不超过请求宽度。
pub(crate) fn bucket_width(max_columns: u32) -> u32 {
    if max_columns < WIDTH_BUCKET {
        max_columns
    } else {
        max_columns - (max_columns % WIDTH_BUCKET)
    }
}

/// 按近似显示列宽计算软换行分段。
///
/// 约定：常见宽字符占 2 列，组合字符与零宽字符占 0 列，Tab 按 4 列制表位对齐，
/// 其他控制字符占 0 列；不进行字体级整形。单个字符宽于整行时仍独占一段，保证前进。
pub(crate) fn wrap_text(text: &str, max_columns: u32) -> Arc<[WrapSegment]> {
    if text.is_empty() {
        return Arc::from([WrapSegment { start: 0, end: 0 }]);
    }
    let max_columns = max_columns.max(1);
    let mut segments = Vec::new();
    let mut segment_start = 0usize;
    let mut columns = 0u32;
    for (byte_index, ch) in text.char_indices() {
        let width = char_columns(ch, columns);
        if columns > 0 && columns.saturating_add(width) > max_columns {
            segments.push(WrapSegment {
                start: segment_start,
                end: byte_index,
            });
            segment_start = byte_index;
            columns = 0;
        }
        columns = columns.saturating_add(char_columns(ch, columns));
    }
    segments.push(WrapSegment {
        start: segment_start,
        end: text.len(),
    });
    Arc::from(segments)
}

fn char_columns(ch: char, current_columns: u32) -> u32 {
    match ch {
        '\t' => TAB_COLUMNS - (current_columns % TAB_COLUMNS),
        '\n' | '\r' => 0,
        ch if ch.is_control() || is_zero_width(ch) => 0,
        ch if is_wide(ch) => 2,
        _ => 1,
    }
}

fn is_zero_width(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    )
}

fn is_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}
