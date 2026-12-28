//! TXT 引擎搜索的用例、边界、并行与超大单行测试。

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use freader_core::engine::{
    DocEngine, DocSource, OpenOpts, PageId, Rect, SearchHit, SearchOpts, SpanFlags,
};
use freader_text::{LineIndexStatus, TextEngine};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "freader-text-search-{}-{}-{}",
            std::process::id(),
            id,
            name
        ));
        fs::create_dir_all(&path).expect("创建测试临时目录");
        Self { path }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, bytes).expect("写入测试文件");
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn open_path(path: &Path) -> TextEngine {
    let mut engine = TextEngine::new();
    let mut progress = Vec::new();
    engine
        .open(
            &DocSource::File(path.to_path_buf()),
            &OpenOpts::default(),
            &mut |value| progress.push(value),
        )
        .expect("打开搜索测试文件");
    assert_eq!(progress.last().copied(), Some(1.0));
    engine
}

fn wait_ready(engine: &TextEngine) {
    let status = engine.wait_for_line_index(Duration::from_secs(60)).expect("已打开");
    assert!(
        matches!(status, LineIndexStatus::Ready { .. }),
        "索引未就绪：{status:?}"
    );
}

fn collect_hits(engine: &TextEngine, query: &str, case_insensitive: bool) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    engine
        .search(query, &SearchOpts { case_insensitive }, &mut |hit| {
            hits.push(hit)
        })
        .expect("搜索应成功");
    for hit in &hits {
        assert_eq!(hit.page, PageId(0));
        assert_eq!(hit.spans.len(), 1);
        let span = &hit.spans[0];
        assert_eq!(span.rect, Rect::ZERO);
        assert_eq!(span.flags, SpanFlags::SEARCH_MATCH);
    }
    hits
}

fn assert_hits_match_text(hits: &[SearchHit], text: &str, query: &str, case_insensitive: bool) {
    for win in hits.windows(2) {
        assert!(
            win[0].spans[0].start <= win[1].spans[0].start,
            "命中应按起点递增"
        );
    }
    for hit in hits {
        let span = &hit.spans[0];
        let matched = &text[span.start..span.end];
        assert_eq!(span.end - span.start, query.len());
        if case_insensitive {
            assert_eq!(
                matched.as_bytes().to_ascii_lowercase(),
                query.as_bytes().to_ascii_lowercase()
            );
        } else {
            assert_eq!(matched, query);
        }
    }
}

#[test]
fn literal_search_handles_case_chinese_and_empty_query() {
    let dir = TestDir::new("basic");
    let path = dir.write(
        "basic.txt",
        "Alpha alpha ALPHA\r\n阿尔法\nAlpha最后".as_bytes(),
    );
    let engine = open_path(&path);
    let normalized = "Alpha alpha ALPHA\n阿尔法\nAlpha最后";

    let before_ready = collect_hits(&engine, "Alpha", false);
    let expected_positions: Vec<(usize, usize)> = normalized
        .match_indices("Alpha")
        .map(|(start, found)| (start, start + found.len()))
        .collect();
    assert_eq!(
        before_ready
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        expected_positions
    );
    assert_hits_match_text(&before_ready, normalized, "Alpha", false);

    let lower = collect_hits(&engine, "alpha", true);
    let lower_expected: Vec<(usize, usize)> = normalized
        .to_ascii_lowercase()
        .match_indices("alpha")
        .map(|(start, found)| (start, start + found.len()))
        .collect();
    assert_eq!(lower.len(), 4);
    assert_eq!(
        lower
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        lower_expected
    );
    assert_hits_match_text(&lower, normalized, "alpha", true);

    let exact_lower = collect_hits(&engine, "alpha", false);
    assert_eq!(exact_lower.len(), 1);
    assert_eq!(exact_lower[0].spans[0].start, 6);
    let chinese = collect_hits(&engine, "阿尔法", true);
    assert_eq!(chinese.len(), 1);
    assert_hits_match_text(&chinese, normalized, "阿尔法", true);
    assert!(collect_hits(&engine, "", false).is_empty());
    assert!(collect_hits(&engine, "不存在的内容", true).is_empty());

    wait_ready(&engine);
    for (query, insensitive) in [
        ("Alpha", false),
        ("alpha", true),
        ("alpha", false),
        ("阿尔法", true),
    ] {
        let expected = collect_hits(&engine, query, insensitive);
        // 索引就绪前后都走同一组查询；独立再检查一次索引路径的命中内容。
        assert_hits_match_text(&expected, normalized, query, insensitive);
    }
}

#[test]
fn indexed_search_crosses_decode_and_task_boundaries() {
    let dir = TestDir::new("boundaries");
    const LINE_BYTES: usize = 4096;
    const BOUNDARIES: usize = 5;
    let mut lines = vec![vec![b'a'; LINE_BYTES]; 256 * 6];

    // 第 15 行的 NEEDLE 从规范化文本偏移 65534 开始，跨过第一个 64KB 解码块边界。
    let decode_boundary_start = 15 * (LINE_BYTES + 1) + 4079;
    assert!(decode_boundary_start < 65_536 && decode_boundary_start + 6 > 65_536);
    lines[15].fill(b'a');
    lines[15][4079..4085].copy_from_slice(b"NEEDLE");

    // 每 256 行恰好超过 1MB 的任务阈值；上一任务末尾 NEEDLE，下一任务开头 LE。
    for boundary in 1..=BOUNDARIES {
        let previous = boundary * 256 - 1;
        let next = boundary * 256;
        lines[previous].fill(b'a');
        lines[previous][LINE_BYTES - 6..].copy_from_slice(b"NEEDLE");
        lines[next].fill(b'a');
        lines[next][..2].copy_from_slice(b"LE");
    }

    let mut bytes = Vec::with_capacity(lines.len() * (LINE_BYTES + 1));
    for (index, line) in lines.iter().enumerate() {
        assert_eq!(line.len(), LINE_BYTES);
        bytes.extend_from_slice(line);
        if index + 1 < lines.len() {
            bytes.push(b'\n');
        }
    }
    let path = dir.write("boundaries.txt", &bytes);
    let engine = open_path(&path);

    let normalized = String::from_utf8(bytes).expect("测试内容为 UTF-8");
    let expected_line_hits: Vec<usize> =
        (1..=BOUNDARIES).map(|boundary| boundary * 256 * 4097 - 7).collect();
    let mut expected_needle = vec![decode_boundary_start];
    expected_needle.extend(expected_line_hits);
    expected_needle.sort_unstable();
    assert_eq!(expected_needle.len(), 6);

    let before = collect_hits(&engine, "NEEDLE", false);
    assert_eq!(
        before.iter().map(|hit| hit.spans[0].start).collect::<Vec<_>>(),
        expected_needle
    );
    assert_hits_match_text(&before, &normalized, "NEEDLE", false);

    wait_ready(&engine);
    let after = collect_hits(&engine, "NEEDLE", false);
    assert_eq!(
        after
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        expected_needle.iter().map(|&start| (start, start + 6)).collect::<Vec<_>>()
    );
    assert_hits_match_text(&after, &normalized, "NEEDLE", false);
    let insensitive = collect_hits(&engine, "needle", true);
    assert_eq!(
        insensitive.iter().map(|hit| hit.spans[0].start).collect::<Vec<_>>(),
        expected_needle
    );
    assert!(collect_hits(&engine, "needle", false).is_empty());

    let cross = collect_hits(&engine, "NEEDLE\nLE", false);
    let boundary_positions: Vec<usize> =
        (1..=BOUNDARIES).map(|boundary| boundary * 256 * 4097 - 7).collect();
    assert_eq!(
        cross
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        boundary_positions
            .iter()
            .map(|&start| (start, start + "NEEDLE\nLE".len()))
            .collect::<Vec<_>>()
    );
    assert_hits_match_text(&cross, &normalized, "NEEDLE\nLE", false);
    assert_eq!(boundary_positions.len(), BOUNDARIES);
    assert_eq!(collect_hits(&engine, "NEEDLE\nLE", false).len(), BOUNDARIES);
}

#[test]
fn hundred_mib_single_line_opens_indexes_searches_and_wraps() {
    const HUGE: usize = 100 * 1024 * 1024;
    const CHUNK: usize = 1024 * 1024;
    let dir = TestDir::new("huge-line");
    let path: PathBuf = dir.path.join("huge-single-line.txt");
    {
        let mut writer = BufWriter::new(File::create(&path).expect("创建超大单行文件"));
        let block = vec![b'x'; CHUNK];
        for _ in 0..HUGE / CHUNK {
            writer.write_all(&block).expect("写入超大单行块");
        }
        writer.write_all(b"\r\n").expect("写入换行");
        writer.write_all("结尾 NEEDLE".as_bytes()).expect("写入尾部标记");
        writer.flush().expect("刷新超大单行文件");
    }

    let engine = open_path(&path);
    let needle_start = HUGE + 1 + "结尾 ".len();
    let immediate = collect_hits(&engine, "NEEDLE", false);
    assert_eq!(
        immediate
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        vec![(needle_start, needle_start + 6)]
    );

    wait_ready(&engine);
    let indexed = collect_hits(&engine, "NEEDLE", false);
    assert_eq!(
        indexed
            .iter()
            .map(|hit| (hit.spans[0].start, hit.spans[0].end))
            .collect::<Vec<_>>(),
        vec![(needle_start, needle_start + 6)]
    );
    assert!(collect_hits(&engine, "needle", false).is_empty());

    let segments = engine.wrap_line(PageId(0), 0, 1_000_000).expect("超大单行软换行");
    assert_eq!(segments.len(), HUGE.div_ceil(1_000_000));
    assert_eq!(segments[0].start, 0);
    assert_eq!(segments[0].end, 1_000_000);
    assert_eq!(segments.last().expect("至少一段").end, HUGE);
    for pair in segments.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
    assert!(segments.iter().all(|segment| segment.end - segment.start <= 1_000_000));

    let lines = engine.text_chunk(PageId(0), 1..2).expect("读取尾部行");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "结尾 NEEDLE");
    assert_eq!(lines[0].start, HUGE + 1);
    assert_eq!(lines[0].end, needle_start + 6);
    assert_eq!(lines[0].end - lines[0].start, lines[0].text.len());
}
