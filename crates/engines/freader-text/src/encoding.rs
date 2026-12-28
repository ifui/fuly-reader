//! 编码检测、流式解码与换行规范化。

use std::ops::ControlFlow;

use chardetng::EncodingDetector;
use encoding_rs::{CoderResult, Encoding};
use freader_core::engine::EncodingHint;

/// 检测阶段的最大采样长度。
const DETECTION_SAMPLE: usize = 1024 * 1024;
/// 解码输入块大小；与施工图规定的 64KB 一致。
const DECODE_CHUNK: usize = 64 * 1024;

/// 检测结果及其在原始文件中的正文起点。
#[derive(Clone, Copy)]
pub(crate) struct DetectedEncoding {
    /// 实际使用的编码。
    pub(crate) encoding: &'static Encoding,
    /// BOM 之后的正文起点；无 BOM 时为 0。
    pub(crate) body_start: usize,
}

impl DetectedEncoding {
    /// 返回与 `DocInfo::encoding` 一致的规范名称。
    pub(crate) fn name(self) -> &'static str {
        self.encoding.name()
    }

    /// 是否是有状态的 ISO-2022-JP 解码器。
    pub(crate) fn is_stateful(self) -> bool {
        self.encoding == encoding_rs::ISO_2022_JP
    }
}

/// 判断文件开头的 BOM，返回编码与正文起点。
fn detect_bom(bytes: &[u8]) -> Option<DetectedEncoding> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some(DetectedEncoding {
            encoding: encoding_rs::UTF_8,
            body_start: 3,
        });
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some(DetectedEncoding {
            encoding: encoding_rs::UTF_16LE,
            body_start: 2,
        });
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some(DetectedEncoding {
            encoding: encoding_rs::UTF_16BE,
            body_start: 2,
        });
    }
    None
}

/// 将公开的编码提示映射为 `encoding_rs` 编码。
fn hint_encoding(hint: EncodingHint) -> &'static Encoding {
    match hint {
        EncodingHint::Utf8 => encoding_rs::UTF_8,
        EncodingHint::Utf16Le => encoding_rs::UTF_16LE,
        EncodingHint::Utf16Be => encoding_rs::UTF_16BE,
        EncodingHint::Gbk => encoding_rs::GBK,
        EncodingHint::Big5 => encoding_rs::BIG5,
        _ => encoding_rs::UTF_8,
    }
}

/// 检测编码：BOM 优先，其次显式提示，最后使用 chardetng 的前 1MB 采样。
///
/// 低置信度检测回退 UTF-8 宽松解码；疑似二进制（非 UTF-16 却含 NUL）明确失败。
pub(crate) fn detect_encoding(
    bytes: &[u8],
    hint: Option<EncodingHint>,
) -> Result<DetectedEncoding, String> {
    if let Some(detected) = detect_bom(bytes) {
        return Ok(detected);
    }
    if let Some(hint) = hint {
        return Ok(DetectedEncoding {
            encoding: hint_encoding(hint),
            body_start: 0,
        });
    }
    if bytes.is_empty() {
        return Ok(DetectedEncoding {
            encoding: encoding_rs::UTF_8,
            body_start: 0,
        });
    }

    let sample = &bytes[..bytes.len().min(DETECTION_SAMPLE)];
    let mut detector = EncodingDetector::new();
    let _saw_non_ascii = detector.feed(sample, sample.len() == bytes.len());
    let (detected, confident) = detector.guess_assess(None, true);
    let encoding = if confident || detected == encoding_rs::UTF_8 {
        detected
    } else {
        encoding_rs::UTF_8
    };

    let is_utf16 = encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE;
    if !is_utf16 && sample.contains(&0) {
        return Err("检测到 NUL 字节，疑似二进制文件".into());
    }
    Ok(DetectedEncoding {
        encoding,
        body_start: 0,
    })
}

/// 流式解码并交付规范化后的文本片段。
///
/// `on_text` 收到的每个片段已经完成 `\r\n`/`\r` 到 `\n` 的归一化；返回
/// `ControlFlow::Break` 可提前终止解码。返回 `Ok(true)` 表示完整消费输入，
/// `Ok(false)` 表示被回调提前终止。
pub(crate) fn decode_normalized<F>(
    body: &[u8],
    encoding: &'static Encoding,
    mut on_text: F,
) -> Result<bool, String>
where
    F: FnMut(&str) -> ControlFlow<()>,
{
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut raw_text = String::new();
    let mut normalized = String::new();
    let mut normalizer = NewlineNormalizer::default();

    let mut offset = 0usize;
    while offset < body.len() {
        let end = offset.saturating_add(DECODE_CHUNK).min(body.len());
        let last_chunk = end == body.len();
        let mut remaining = &body[offset..end];
        loop {
            raw_text.clear();
            let Some(max_len) = decoder.max_utf8_buffer_length(remaining.len()) else {
                return Err("解码输出缓冲区长度溢出".into());
            };
            raw_text.reserve(max_len);
            let (result, read, _replaced) =
                decoder.decode_to_string(remaining, &mut raw_text, last_chunk);
            if !raw_text.is_empty() {
                normalizer.normalize_into(&raw_text, &mut normalized);
                if !normalized.is_empty() && on_text(&normalized).is_break() {
                    return Ok(false);
                }
            }
            remaining = &remaining[read..];
            match result {
                CoderResult::InputEmpty => break,
                CoderResult::OutputFull if read > 0 => {}
                CoderResult::OutputFull => return Err("解码器输出缓冲区不足且没有进展".into()),
            }
        }
        offset = end;
    }

    normalizer.finish(&mut normalized);
    if !normalized.is_empty() && on_text(&normalized).is_break() {
        return Ok(false);
    }
    Ok(true)
}

/// 跨解码块保留末尾 CR，避免把被块边界拆开的 CRLF 识别成两个换行。
#[derive(Default)]
struct NewlineNormalizer {
    pending_cr: bool,
}

impl NewlineNormalizer {
    /// 把 `input` 的换行符归一化并追加到 `out`（调用方负责清空 `out`）。
    fn normalize_into(&mut self, input: &str, out: &mut String) {
        out.clear();
        let mut chars = input.chars().peekable();
        if self.pending_cr {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            self.pending_cr = false;
        }
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        out.push('\n');
                    } else if chars.peek().is_some() {
                        out.push('\n');
                    } else {
                        self.pending_cr = true;
                    }
                }
                '\n' => out.push('\n'),
                other => out.push(other),
            }
        }
    }

    /// 在输入结束时补出尚未落盘的 CR 对应的换行。
    fn finish(&mut self, out: &mut String) {
        out.clear();
        if self.pending_cr {
            out.push('\n');
            self.pending_cr = false;
        }
    }
}
