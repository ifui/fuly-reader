//! 基于 Aho-Corasick 的流式/并行搜索。

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};

use aho_corasick::AhoCorasick;
use freader_core::engine::{DocError, PageId, Rect, SearchHit, SearchOpts, SpanFlags, TextSpan};

use crate::encoding::{DetectedEncoding, decode_normalized};
use crate::engine::{Document, TextEngine};
use crate::line_index::LineIndex;

/// 任务划分的最小原始字节数，避免为很小的检查点片段频繁启动工作线程。
const MIN_TASK_BYTES: usize = 1024 * 1024;

/// 内部命中的规范化 UTF-8 页面字节区间。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Span {
    start: u64,
    end: u64,
}

struct SearchTask {
    raw_start: usize,
    raw_end: usize,
    text_start: u64,
    text_end: u64,
}

struct TaskOutcome {
    spans: Vec<Span>,
    prefix: Vec<u8>,
    suffix: Vec<u8>,
}

/// 在文档中搜索字面量查询。
pub(crate) fn search(
    engine: &TextEngine,
    query: &str,
    opts: &SearchOpts,
    sink: &mut dyn FnMut(SearchHit),
) -> Result<(), DocError> {
    let Some(doc) = engine.document() else {
        return Err(DocError::Unsupported("文档未打开".into()));
    };
    if query.is_empty() {
        return Ok(());
    }
    let aho = AhoCorasick::builder()
        .ascii_case_insensitive(opts.case_insensitive)
        .build([query.as_bytes()])
        .map_err(|error| DocError::Unsupported(format!("无法构建搜索自动机：{error}")))?;
    let pattern_len = query.len();

    // 有状态编码在任意检查点重新开始解码可能丢失先前选择的字符集，因此退化为顺序搜索。
    let spans = if doc.encoding.is_stateful() {
        search_stream(doc.body(), doc.encoding, 0, &aho, pattern_len, false)?.0
    } else if let Some(index) = doc.index.ready_index() {
        search_indexed(doc, &index, &aho, pattern_len)?
    } else {
        // 行索引尚未就绪：整篇顺序解码搜索，不阻塞在后台构建上。
        search_stream(doc.body(), doc.encoding, 0, &aho, pattern_len, false)?.0
    };

    for span in spans {
        let start = usize::try_from(span.start)
            .map_err(|_| DocError::Unsupported("搜索命中偏移超出平台寻址范围".into()))?;
        let end = usize::try_from(span.end)
            .map_err(|_| DocError::Unsupported("搜索命中偏移超出平台寻址范围".into()))?;
        sink(SearchHit {
            page: PageId(0),
            spans: vec![TextSpan {
                start,
                end,
                rect: Rect::ZERO,
                flags: SpanFlags::SEARCH_MATCH,
            }],
        });
    }
    Ok(())
}

type StreamOutput = (Vec<Span>, Vec<u8>, Vec<u8>);

/// 顺序流式搜索；`collect_edges` 为 `true` 时同时保留任务边界的文本窗口。
fn search_stream(
    region: &[u8],
    encoding: DetectedEncoding,
    base_offset: u64,
    aho: &AhoCorasick,
    pattern_len: usize,
    collect_edges: bool,
) -> Result<StreamOutput, DocError> {
    let overlap = pattern_len.saturating_sub(1);
    let mut tail: Vec<u8> = Vec::new();
    let mut processed = base_offset;
    let mut spans: Vec<Span> = Vec::new();
    let mut prefix: Vec<u8> = Vec::new();
    let mut suffix: Vec<u8> = Vec::new();

    let completed = decode_normalized(region, encoding.encoding, |text| {
        let current = text.as_bytes();
        let window_start = processed - tail.len() as u64;
        let old_tail_len = tail.len();
        let mut haystack = Vec::with_capacity(old_tail_len + current.len());
        haystack.extend_from_slice(&tail);
        haystack.extend_from_slice(current);
        for found in aho.find_iter(&haystack) {
            if found.end() <= old_tail_len {
                continue;
            }
            spans.push(Span {
                start: window_start + found.start() as u64,
                end: window_start + found.end() as u64,
            });
        }

        if overlap > 0 {
            let keep = overlap.min(haystack.len());
            tail.clear();
            tail.extend_from_slice(&haystack[haystack.len() - keep..]);
        }
        if collect_edges {
            capture_edges(text, overlap, &mut prefix, &mut suffix);
        }
        processed = processed.saturating_add(current.len() as u64);
        ControlFlow::Continue(())
    })
    .map_err(DocError::Encoding)?;

    if !completed {
        return Err(DocError::Encoding("搜索解码被意外提前终止".into()));
    }
    Ok((spans, prefix, suffix))
}

/// 记录一个任务前 `overlap` 个字节及后 `overlap` 个字节的规范化文本窗口。
fn capture_edges(text: &str, overlap: usize, prefix: &mut Vec<u8>, suffix: &mut Vec<u8>) {
    if overlap == 0 {
        return;
    }
    let bytes = text.as_bytes();
    if prefix.len() < overlap {
        let mut take = (overlap - prefix.len()).min(bytes.len());
        while take < bytes.len() && !text.is_char_boundary(take) {
            take += 1;
        }
        prefix.extend_from_slice(&bytes[..take]);
    }

    if bytes.len() >= overlap {
        let mut start = bytes.len() - overlap;
        while start > 0 && !text.is_char_boundary(start) {
            start -= 1;
        }
        suffix.clear();
        suffix.extend_from_slice(&bytes[start..]);
    } else {
        suffix.extend_from_slice(bytes);
        if suffix.len() > overlap + 3 {
            let mut drop = suffix.len() - overlap;
            while drop > 0 && (suffix[drop] & 0xC0) == 0x80 {
                drop -= 1;
            }
            suffix.drain(..drop);
        }
    }
}

/// 在多个任务间找跨越边界的命中。
fn cross_boundary_spans(
    previous_suffix: &[u8],
    current_prefix: &[u8],
    boundary: u64,
    aho: &AhoCorasick,
) -> Vec<Span> {
    if previous_suffix.is_empty() || current_prefix.is_empty() {
        return Vec::new();
    }
    let mut window = Vec::with_capacity(previous_suffix.len() + current_prefix.len());
    window.extend_from_slice(previous_suffix);
    window.extend_from_slice(current_prefix);
    let split = previous_suffix.len();
    let window_start = boundary.saturating_sub(split as u64);
    aho.find_iter(&window)
        .filter(|found| found.start() < split && found.end() > split)
        .map(|found| Span {
            start: window_start + found.start() as u64,
            end: window_start + found.end() as u64,
        })
        .collect()
}

/// 基于检查点任务并行搜索，并保持命中按起始字节递增交付。
fn search_indexed(
    doc: &Document,
    index: &LineIndex,
    aho: &AhoCorasick,
    pattern_len: usize,
) -> Result<Vec<Span>, DocError> {
    let tasks = build_tasks(doc, index, pattern_len)?;
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(tasks.len());
    let mut all_spans: Vec<Span> = Vec::new();
    let mut held: Vec<Span> = Vec::new();
    let mut previous_suffix: Option<Vec<u8>> = None;

    for wave in tasks.chunks(workers.saturating_mul(2)) {
        let outcomes = run_wave(doc, aho, pattern_len, wave, workers, tasks.len() > 1)?;
        for (task, outcome) in wave.iter().zip(outcomes) {
            if let Some(suffix) = previous_suffix.as_deref() {
                let mut boundary =
                    cross_boundary_spans(suffix, &outcome.prefix, task.text_start, aho);
                held.append(&mut boundary);
            }
            if !held.is_empty() {
                held.sort_unstable();
                all_spans.append(&mut held);
            }
            let threshold = task.text_end.saturating_sub(pattern_len as u64);
            let split_at = outcome.spans.partition_point(|span| span.start <= threshold);
            all_spans.extend_from_slice(&outcome.spans[..split_at]);
            held.extend_from_slice(&outcome.spans[split_at..]);
            previous_suffix = Some(outcome.suffix);
        }
    }
    if !held.is_empty() {
        held.sort_unstable();
        all_spans.extend(held);
    }
    Ok(all_spans)
}

fn run_wave(
    doc: &Document,
    aho: &AhoCorasick,
    pattern_len: usize,
    wave: &[SearchTask],
    workers: usize,
    collect_edges: bool,
) -> Result<Vec<TaskOutcome>, DocError> {
    let body = doc.body();
    let next = AtomicU64::new(0);
    let results: Vec<Result<Vec<(usize, TaskOutcome)>, DocError>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next = &next;
            handles.push(
                scope.spawn(move || -> Result<Vec<(usize, TaskOutcome)>, DocError> {
                    let mut produced = Vec::new();
                    loop {
                        let position = next.fetch_add(1, Ordering::Relaxed) as usize;
                        let Some(task) = wave.get(position) else {
                            break;
                        };
                        let Some(region) = body.get(task.raw_start..task.raw_end) else {
                            return Err(DocError::Encoding("搜索任务原始范围非法".into()));
                        };
                        let (spans, prefix, suffix) = search_stream(
                            region,
                            doc.encoding,
                            task.text_start,
                            aho,
                            pattern_len,
                            collect_edges,
                        )?;
                        produced.push((
                            position,
                            TaskOutcome {
                                spans,
                                prefix,
                                suffix,
                            },
                        ));
                    }
                    Ok(produced)
                }),
            );
        }
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(DocError::Encoding("搜索工作线程异常终止".into())))
            })
            .collect()
    });

    let mut ordered: Vec<Option<TaskOutcome>> = (0..wave.len()).map(|_| None).collect();
    for worker_result in results {
        for (position, outcome) in worker_result? {
            if let Some(slot) = ordered.get_mut(position) {
                *slot = Some(outcome);
            }
        }
    }
    ordered
        .into_iter()
        .map(|outcome| outcome.ok_or_else(|| DocError::Encoding("搜索任务结果不完整".into())))
        .collect()
}

/// 以检查点为边界合并出足够大的搜索任务，保证跨任务命中最多只跨一条边界。
fn build_tasks(
    doc: &Document,
    index: &LineIndex,
    pattern_len: usize,
) -> Result<Vec<SearchTask>, DocError> {
    let checkpoints = index.checkpoints();
    if checkpoints.is_empty() {
        return Ok(Vec::new());
    }
    let body_len = doc.body().len();
    // 最坏情况是 UTF-16 的 CRLF：4 个原始字节只产生 1 个规范化 UTF-8 字节。
    // 保证非末尾任务至少有 Q 个规范字节，跨任务的一次命中最多跨越一条边界。
    let min_task_raw = pattern_len.saturating_mul(4).max(MIN_TASK_BYTES).max(1);
    let mut tasks = Vec::new();
    let mut start_slot = 0usize;
    while start_slot < checkpoints.len() {
        let raw_start = usize::try_from(checkpoints[start_slot].raw)
            .map_err(|_| DocError::Encoding("搜索检查点偏移超出平台范围".into()))?;
        let text_start = checkpoints[start_slot].text;
        let mut end_slot = start_slot + 1;
        while end_slot < checkpoints.len() {
            let candidate = usize::try_from(checkpoints[end_slot].raw)
                .map_err(|_| DocError::Encoding("搜索检查点偏移超出平台范围".into()))?;
            if candidate.saturating_sub(raw_start) >= min_task_raw {
                break;
            }
            end_slot += 1;
        }
        let (raw_end, text_end) = if end_slot < checkpoints.len() {
            let raw = usize::try_from(checkpoints[end_slot].raw)
                .map_err(|_| DocError::Encoding("搜索检查点偏移超出平台范围".into()))?;
            (raw, checkpoints[end_slot].text)
        } else {
            (body_len, index.total_text_bytes())
        };
        if raw_start >= raw_end {
            return Err(DocError::Encoding("搜索任务为空或范围顺序非法".into()));
        }
        tasks.push(SearchTask {
            raw_start,
            raw_end,
            text_start,
            text_end,
        });
        start_slot = end_slot;
    }
    Ok(tasks)
}
