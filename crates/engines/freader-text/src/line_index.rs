//! 后台行索引、检查点与构建状态。

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use encoding_rs::Encoding;

use crate::encoding::decode_normalized;
use crate::mapping::MappedBytes;

/// 每隔多少行记录一个原始字节与 UTF-8 字节偏移的检查点。
pub(crate) const CHECKPOINT_STRIDE: usize = 256;

/// 后台行索引的生命周期状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineIndexStatus {
    /// 后台线程正在构建。
    Building,
    /// 已构建完成，可随机跳转与并行搜索。
    Ready {
        /// 规范化文本中的逻辑行总数。
        line_count: usize,
        /// 规范化 UTF-8 文本的总字节数。
        total_text_bytes: u64,
    },
    /// 构建失败；错误信息仅为可读说明，不参与匹配。
    Failed(String),
}

/// 原始字节偏移与规范化 UTF-8 文本偏移的对应点。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Checkpoint {
    /// 对应的全局逻辑行号。
    pub(crate) line: usize,
    /// 该行在去除 BOM 后的正文中的原始字节起点。
    pub(crate) raw: u64,
    /// 该行在规范化 UTF-8 文本中的字节起点。
    pub(crate) text: u64,
}

/// 已构建完成的行索引。
pub(crate) struct LineIndex {
    starts: Vec<u64>,
    checkpoints: Vec<Checkpoint>,
    total_text_bytes: u64,
}

impl LineIndex {
    pub(crate) fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub(crate) fn total_text_bytes(&self) -> u64 {
        self.total_text_bytes
    }

    pub(crate) fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }
}

/// 供引擎与后台线程共享的索引状态。
pub(crate) struct IndexShared {
    state: Mutex<InternalIndexState>,
    ready: Condvar,
    cancelled: AtomicBool,
}

enum InternalIndexState {
    Building,
    Ready(Arc<LineIndex>),
    Failed(String),
}

impl IndexShared {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(InternalIndexState::Building),
            ready: Condvar::new(),
            cancelled: AtomicBool::new(false),
        }
    }

    pub(crate) fn status(&self) -> LineIndexStatus {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::public_status(&guard)
    }

    /// 已就绪时返回索引的共享句柄。
    pub(crate) fn ready_index(&self) -> Option<Arc<LineIndex>> {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*guard {
            InternalIndexState::Ready(index) => Some(Arc::clone(index)),
            _ => None,
        }
    }

    fn public_status(state: &InternalIndexState) -> LineIndexStatus {
        match state {
            InternalIndexState::Building => LineIndexStatus::Building,
            InternalIndexState::Ready(index) => LineIndexStatus::Ready {
                line_count: index.line_count(),
                total_text_bytes: index.total_text_bytes(),
            },
            InternalIndexState::Failed(message) => LineIndexStatus::Failed(message.clone()),
        }
    }

    pub(crate) fn wait_timeout(&self, timeout: Duration) -> LineIndexStatus {
        let start = Instant::now();
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if !matches!(*guard, InternalIndexState::Building) {
                return Self::public_status(&guard);
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Self::public_status(&guard);
            }
            let (next, wait_result) = self
                .ready
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
            if wait_result.timed_out() {
                return Self::public_status(&guard);
            }
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn publish(&self, result: Result<Arc<LineIndex>, String>) {
        if self.is_cancelled() {
            return;
        }
        let new_state = match result {
            Ok(index) => InternalIndexState::Ready(index),
            Err(message) => InternalIndexState::Failed(message),
        };
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = new_state;
        self.ready.notify_all();
    }
}

struct RawScan {
    line_count: usize,
    ends_with_newline: bool,
    checkpoints: Vec<u64>,
}

/// 从原始字节扫描换行，得到与编码无关的行数及 `CHECKPOINT_STRIDE` 行原始检查点。
///
/// 对所有 ASCII 兼容编码，0x0A/0x0D 不会出现在多字节字符的尾字节中；UTF-16 则按
/// 两字节码元判断 000D/000A。
fn scan_raw(body: &[u8], utf16_endian: Option<bool>) -> Result<RawScan, String> {
    if body.is_empty() {
        return Ok(RawScan {
            line_count: 0,
            ends_with_newline: false,
            checkpoints: Vec::new(),
        });
    }

    let mut line_count = 1usize;
    let mut ends_with_newline = false;
    let mut checkpoints = vec![0u64];
    let mut cursor = 0usize;

    match utf16_endian {
        Some(little_endian) => {
            while cursor + 1 < body.len() {
                let unit = if little_endian {
                    u16::from_le_bytes([body[cursor], body[cursor + 1]])
                } else {
                    u16::from_be_bytes([body[cursor], body[cursor + 1]])
                };
                match unit {
                    0x000D => {
                        cursor += 2;
                        if cursor + 1 < body.len() {
                            let next = if little_endian {
                                u16::from_le_bytes([body[cursor], body[cursor + 1]])
                            } else {
                                u16::from_be_bytes([body[cursor], body[cursor + 1]])
                            };
                            if next == 0x000A {
                                cursor += 2;
                            }
                        }
                        advance_line(
                            cursor,
                            body.len(),
                            &mut line_count,
                            &mut ends_with_newline,
                            &mut checkpoints,
                        )?;
                    }
                    0x000A => {
                        cursor += 2;
                        advance_line(
                            cursor,
                            body.len(),
                            &mut line_count,
                            &mut ends_with_newline,
                            &mut checkpoints,
                        )?;
                    }
                    _ => cursor += 2,
                }
            }
        }
        None => {
            while cursor < body.len() {
                match body[cursor] {
                    b'\r' => {
                        cursor += 1;
                        if cursor < body.len() && body[cursor] == b'\n' {
                            cursor += 1;
                        }
                        advance_line(
                            cursor,
                            body.len(),
                            &mut line_count,
                            &mut ends_with_newline,
                            &mut checkpoints,
                        )?;
                    }
                    b'\n' => {
                        cursor += 1;
                        advance_line(
                            cursor,
                            body.len(),
                            &mut line_count,
                            &mut ends_with_newline,
                            &mut checkpoints,
                        )?;
                    }
                    _ => cursor += 1,
                }
            }
        }
    }

    Ok(RawScan {
        line_count,
        ends_with_newline,
        checkpoints,
    })
}

fn advance_line(
    after: usize,
    total_len: usize,
    line_count: &mut usize,
    ends_with_newline: &mut bool,
    checkpoints: &mut Vec<u64>,
) -> Result<(), String> {
    if after == total_len {
        *ends_with_newline = true;
        return Ok(());
    }
    *line_count = line_count
        .checked_add(1)
        .ok_or_else(|| "逻辑行数超出平台计数范围".to_string())?;
    let new_line = *line_count - 1;
    if new_line.is_multiple_of(CHECKPOINT_STRIDE) {
        checkpoints.push(after as u64);
    }
    Ok(())
}

/// 构建行索引并发布到共享状态。
pub(crate) fn build_and_publish(
    map: Arc<MappedBytes>,
    body_start: usize,
    encoding: &'static Encoding,
    shared: &Arc<IndexShared>,
) {
    let result = build_line_index(&map, body_start, encoding, shared);
    shared.publish(result);
}

fn build_line_index(
    map: &MappedBytes,
    body_start: usize,
    encoding: &'static Encoding,
    shared: &Arc<IndexShared>,
) -> Result<Arc<LineIndex>, String> {
    let body = map.as_slice().get(body_start..).unwrap_or(&[]);
    let utf16_endian = if encoding == encoding_rs::UTF_16LE {
        Some(true)
    } else if encoding == encoding_rs::UTF_16BE {
        Some(false)
    } else {
        None
    };
    let raw = scan_raw(body, utf16_endian)?;
    let mut starts: Vec<u64> = Vec::new();
    starts
        .try_reserve_exact(raw.line_count)
        .map_err(|_| "内存不足，无法分配行索引".to_string())?;

    let mut total_text_bytes = 0u64;
    let mut line_open = false;
    let mut mismatch = false;
    let completed = decode_normalized(body, encoding, |text| {
        if shared.is_cancelled() {
            return ControlFlow::Break(());
        }
        let base = total_text_bytes;
        let bytes = text.as_bytes();
        let mut position = 0usize;
        while position < bytes.len() {
            if !line_open {
                if starts.len() >= raw.line_count {
                    mismatch = true;
                    return ControlFlow::Break(());
                }
                starts.push(base + position as u64);
                line_open = true;
            }
            if let Some(offset) = bytes[position..].iter().position(|byte| *byte == b'\n') {
                position += offset + 1;
                line_open = false;
            } else {
                break;
            }
        }
        total_text_bytes = base + text.len() as u64;
        ControlFlow::Continue(())
    })?;

    if shared.is_cancelled() {
        return Err("索引构建已取消".into());
    }
    if mismatch || !completed {
        return Err("原始换行扫描与解码结果不一致".into());
    }
    if starts.len() != raw.line_count {
        return Err(format!(
            "行数校验失败：预扫描 {} 行，解码得到 {} 行",
            raw.line_count,
            starts.len()
        ));
    }
    if raw.line_count > 0 && line_open == raw.ends_with_newline {
        return Err("末行换行状态校验失败".into());
    }
    if raw.checkpoints.len() != raw.line_count.div_ceil(CHECKPOINT_STRIDE) {
        return Err("检查点数量校验失败".into());
    }
    let mut checkpoints = Vec::with_capacity(raw.checkpoints.len());
    for (slot, &raw_offset) in raw.checkpoints.iter().enumerate() {
        let line = slot * CHECKPOINT_STRIDE;
        let Some(&text_offset) = starts.get(line) else {
            return Err("检查点行号越界".into());
        };
        checkpoints.push(Checkpoint {
            line,
            raw: raw_offset,
            text: text_offset,
        });
    }
    Ok(Arc::new(LineIndex {
        starts,
        checkpoints,
        total_text_bytes,
    }))
}
