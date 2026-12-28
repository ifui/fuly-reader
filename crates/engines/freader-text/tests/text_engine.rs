//! TXT 引擎的编码、行索引、分块读取与软换行契约测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use freader_core::engine::{
    DocEngine, DocError, DocInfo, DocSource, EncodingHint, OpenOpts, PageId, SearchOpts,
};
use freader_text::{LineIndexStatus, TextEngine, WrapSegment};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// 每个测试独立的临时目录；离开作用域时清理，避免测试残留。
struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "freader-text-test-{}-{}-{}",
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

fn open_path(path: &Path, hint: Option<EncodingHint>) -> (TextEngine, DocInfo) {
    let mut engine = TextEngine::new();
    let mut progress = Vec::new();
    let opts = OpenOpts {
        read_only: true,
        encoding_hint: hint,
    };
    let info = engine
        .open(&DocSource::File(path.to_path_buf()), &opts, &mut |value| {
            progress.push(value)
        })
        .expect("打开测试文本");
    assert!(!progress.is_empty());
    assert_eq!(progress.last().copied(), Some(1.0));
    assert!(
        progress
            .windows(2)
            .all(|pair| pair[0] <= pair[1] && (0.0..=1.0).contains(&pair[0]))
    );
    (engine, info)
}

fn wait_ready(engine: &TextEngine) -> LineIndexStatus {
    let status = engine
        .wait_for_line_index(Duration::from_secs(30))
        .expect("已打开文档应返回索引状态");
    match &status {
        LineIndexStatus::Ready { .. } => status,
        other => panic!("行索引未就绪：{other:?}"),
    }
}

fn all_lines(engine: &TextEngine) -> Vec<freader_core::engine::Line> {
    engine.text_chunk(PageId(0), 0..usize::MAX).expect("读取全部行")
}

fn assert_lines(actual: &[freader_core::engine::Line], expected: &[&str]) {
    assert_lines_from(actual, expected, 0);
}

fn assert_lines_from(
    actual: &[freader_core::engine::Line],
    expected: &[&str],
    start_offset: usize,
) {
    let texts: Vec<&str> = actual.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(texts, expected);
    let mut offset = start_offset;
    for (index, line) in actual.iter().enumerate() {
        assert_eq!(line.start, offset, "第 {index} 行起始偏移");
        assert_eq!(line.end, offset + line.text.len(), "第 {index} 行结束偏移");
        offset = line.end + usize::from(index + 1 < actual.len());
    }
}

#[test]
fn unopened_engine_reports_no_index_and_rejects_queries() {
    let engine = TextEngine::new();
    assert_eq!(engine.page_count(), 0);
    assert_eq!(engine.line_index_status(), None);
    assert_eq!(engine.wait_for_line_index(Duration::ZERO), None);
    assert!(matches!(
        engine.text_chunk(PageId(0), 0..1),
        Err(DocError::Unsupported(_))
    ));
    assert!(matches!(
        engine.wrap_line(PageId(0), 0, 80),
        Err(DocError::Unsupported(_))
    ));
    assert!(matches!(
        engine.search("x", &SearchOpts::default(), &mut |_| {}),
        Err(DocError::Unsupported(_))
    ));
}

#[test]
fn utf8_mixed_newlines_and_line_ranges() {
    let dir = TestDir::new("utf8-lines");
    let content = "第一行\r\nsecond\r三\n\n末尾";
    let path = dir.write("mixed.txt", content.as_bytes());
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.size_bytes, content.len() as u64);
    assert_eq!(info.encoding, Some("UTF-8"));
    assert_eq!(info.page_count, 1);
    assert_eq!(engine.page_count(), 1);

    let expected = ["第一行", "second", "三", "", "末尾"];
    // 索引可能已就绪，也可能仍在构建；两条读取路径都必须给出同一结果。
    assert_lines(&all_lines(&engine), &expected);
    let status = wait_ready(&engine);
    let LineIndexStatus::Ready {
        line_count,
        total_text_bytes,
    } = status
    else {
        unreachable!();
    };
    assert_eq!(line_count, expected.len());
    let normalized = expected.join("\n");
    assert_eq!(total_text_bytes, normalized.len() as u64);
    assert_lines(&all_lines(&engine), &expected);

    let middle = engine.text_chunk(PageId(0), 1..3).expect("读取中间两行");
    assert_lines_from(&middle, &["second", "三"], 10);
    let tail = engine.text_chunk(PageId(0), 1..999).expect("末尾截断");
    assert_lines_from(&tail, &["second", "三", "", "末尾"], 10);
    assert!(engine.text_chunk(PageId(0), 99..100).expect("越界起点为空").is_empty());
    assert!(engine.text_chunk(PageId(0), 3..3).expect("空范围为空").is_empty());
    assert!(matches!(
        engine.text_chunk(PageId(1), 0..1),
        Err(DocError::NotFound(_))
    ));
}

#[test]
fn utf8_bom_is_not_part_of_text() {
    let dir = TestDir::new("utf8-bom");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice("BOM 文本\r\n第二行".as_bytes());
    let path = dir.write("bom.txt", &bytes);
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.encoding, Some("UTF-8"));
    assert_eq!(info.size_bytes, bytes.len() as u64);
    wait_ready(&engine);
    assert_lines(&all_lines(&engine), &["BOM 文本", "第二行"]);
}

fn encode_utf16(text: &str, little_endian: bool, bom: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if bom {
        bytes.extend_from_slice(if little_endian {
            &[0xFF, 0xFE]
        } else {
            &[0xFE, 0xFF]
        });
    }
    for unit in text.encode_utf16() {
        let encoded = if little_endian {
            unit.to_le_bytes()
        } else {
            unit.to_be_bytes()
        };
        bytes.extend_from_slice(&encoded);
    }
    bytes
}

#[test]
fn utf16_both_endians_with_and_without_bom() {
    let dir = TestDir::new("utf16");
    let text = "UTF-16 文本\r\n第二行\nend";
    for (little_endian, name) in [(true, "UTF-16LE"), (false, "UTF-16BE")] {
        let with_bom = encode_utf16(text, little_endian, true);
        let path = dir.write(&format!("{name}-bom.txt"), &with_bom);
        let (engine, info) = open_path(&path, None);
        assert_eq!(info.encoding, Some(name));
        wait_ready(&engine);
        assert_lines(&all_lines(&engine), &["UTF-16 文本", "第二行", "end"]);

        let without_bom = encode_utf16(text, little_endian, false);
        let path = dir.write(&format!("{name}-plain.txt"), &without_bom);
        let hint = if little_endian {
            EncodingHint::Utf16Le
        } else {
            EncodingHint::Utf16Be
        };
        let (engine, info) = open_path(&path, Some(hint));
        assert_eq!(info.encoding, Some(name));
        wait_ready(&engine);
        assert_lines(&all_lines(&engine), &["UTF-16 文本", "第二行", "end"]);
    }
}

#[test]
fn detects_gbk_and_big5_and_accepts_hints() {
    let dir = TestDir::new("legacy-encodings");
    let gbk_text = "简体中文测试文本，用于识别编码。\r\n第二行：阅读器通用文本引擎。\n".repeat(32);
    let (gbk_bytes, _, gbk_had_errors) = encoding_rs::GBK.encode(gbk_text.as_str());
    assert!(!gbk_had_errors);
    let path = dir.write("gbk.txt", &gbk_bytes);
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.encoding, Some("GBK"));
    wait_ready(&engine);
    let gbk_normalized = gbk_text.replace("\r\n", "\n");
    let expected: Vec<&str> = gbk_normalized.split('\n').collect();
    assert_eq!(
        all_lines(&engine).iter().map(|line| line.text.as_str()).collect::<Vec<_>>(),
        expected[..expected.len() - 1]
    );

    let big5_text = "繁體中文測試，這是第二行。\r\n第三行：閱讀器通用文字引擎。\n".repeat(32);
    let (big5_bytes, _, big5_had_errors) = encoding_rs::BIG5.encode(big5_text.as_str());
    assert!(!big5_had_errors);
    let path = dir.write("big5.txt", &big5_bytes);
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.encoding, Some("Big5"));
    wait_ready(&engine);
    let big5_normalized = big5_text.replace("\r\n", "\n");
    assert_eq!(
        all_lines(&engine).iter().map(|line| line.text.as_str()).collect::<Vec<_>>(),
        big5_normalized
            .split('\n')
            .collect::<Vec<_>>()
            .into_iter()
            .take(big5_normalized.matches('\n').count())
            .collect::<Vec<_>>()
    );

    let (small_gbk, _, _) = encoding_rs::GBK.encode("简体中文");
    let path = dir.write("small-gbk.txt", &small_gbk);
    let (engine, info) = open_path(&path, Some(EncodingHint::Gbk));
    assert_eq!(info.encoding, Some("GBK"));
    wait_ready(&engine);
    assert_lines(&all_lines(&engine), &["简体中文"]);

    let (small_big5, _, _) = encoding_rs::BIG5.encode("繁體中文");
    let path = dir.write("small-big5.txt", &small_big5);
    let (engine, info) = open_path(&path, Some(EncodingHint::Big5));
    assert_eq!(info.encoding, Some("Big5"));
    wait_ready(&engine);
    assert_lines(&all_lines(&engine), &["繁體中文"]);
}

#[test]
fn malformed_or_truncated_input_decodes_lossily_or_fails_cleanly() {
    let dir = TestDir::new("malformed");

    let mut truncated_utf8 = vec![0xEF, 0xBB, 0xBF];
    truncated_utf8.extend_from_slice(&[0xF0, 0x9F, 0x92]);
    let path = dir.write("truncated-utf8.txt", &truncated_utf8);
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.encoding, Some("UTF-8"));
    wait_ready(&engine);
    let lines = all_lines(&engine);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].text.contains('\u{FFFD}'));
    assert_eq!(lines[0].end - lines[0].start, lines[0].text.len());

    let mut truncated_utf16 = vec![0xFF, 0xFE, 0x41, 0x00];
    truncated_utf16.push(0x42);
    let path = dir.write("truncated-utf16.txt", &truncated_utf16);
    let (engine, _) = open_path(&path, None);
    wait_ready(&engine);
    let lines = all_lines(&engine);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "A\u{FFFD}");

    let binary = [0x00, 0x01, 0x02, 0xFF, 0xFE, 0x7F, 0x00];
    let path = dir.write("binary.bin", &binary);
    let mut engine = TextEngine::new();
    let mut progress = Vec::new();
    let result = engine.open(&DocSource::File(path), &OpenOpts::default(), &mut |value| {
        progress.push(value)
    });
    assert!(matches!(result, Err(DocError::Encoding(_))));
    assert_eq!(engine.page_count(), 0);
    assert_eq!(engine.line_index_status(), None);
}

#[test]
fn empty_file_has_no_lines_and_is_searchable() {
    let dir = TestDir::new("empty");
    let path = dir.write("empty.txt", b"");
    let (engine, info) = open_path(&path, None);
    assert_eq!(info.encoding, Some("UTF-8"));
    assert_eq!(info.size_bytes, 0);
    let status = wait_ready(&engine);
    assert_eq!(
        status,
        LineIndexStatus::Ready {
            line_count: 0,
            total_text_bytes: 0
        }
    );
    assert!(all_lines(&engine).is_empty());
    assert!(matches!(
        engine.wrap_line(PageId(0), 0, 80),
        Err(DocError::NotFound(_))
    ));
    let mut hits = 0usize;
    engine
        .search("x", &SearchOpts::default(), &mut |_| hits += 1)
        .expect("空文件搜索成功");
    assert_eq!(hits, 0);
}

#[test]
fn soft_wrap_respects_width_buckets_and_bounds_cache() {
    let dir = TestDir::new("wrap");
    let content = "abcdefghij\n\n中文ab中文\nxyz";
    let path = dir.write("wrap.txt", content.as_bytes());
    let (engine, _) = open_path(&path, None);
    wait_ready(&engine);

    let width_ten = engine.wrap_line(PageId(0), 0, 10).expect("换行第 0 行");
    let width_eight = engine.wrap_line(PageId(0), 0, 8).expect("换行第 0 行");
    let width_fifteen = engine.wrap_line(PageId(0), 0, 15).expect("换行第 0 行");
    assert!(std::sync::Arc::ptr_eq(&width_ten, &width_eight));
    assert!(std::sync::Arc::ptr_eq(&width_ten, &width_fifteen));
    assert_eq!(
        width_eight.as_ref(),
        &[
            WrapSegment { start: 0, end: 8 },
            WrapSegment { start: 8, end: 10 }
        ]
    );
    let width_seven = engine.wrap_line(PageId(0), 0, 7).expect("换行第 0 行");
    assert_eq!(
        width_seven.as_ref(),
        &[
            WrapSegment { start: 0, end: 7 },
            WrapSegment { start: 7, end: 10 }
        ]
    );
    let width_sixteen = engine.wrap_line(PageId(0), 0, 16).expect("换行第 0 行");
    assert_eq!(width_sixteen.as_ref(), &[WrapSegment { start: 0, end: 10 }]);

    let empty = engine.wrap_line(PageId(0), 1, 8).expect("空行换行");
    assert_eq!(empty.as_ref(), &[WrapSegment { start: 0, end: 0 }]);
    let wide = engine.wrap_line(PageId(0), 2, 4).expect("宽字符换行");
    assert_eq!(
        wide.as_ref(),
        &[
            WrapSegment { start: 0, end: 6 },
            WrapSegment { start: 6, end: 11 },
            WrapSegment { start: 11, end: 14 }
        ]
    );

    assert!(matches!(
        engine.wrap_line(PageId(1), 0, 8),
        Err(DocError::NotFound(_))
    ));
    assert!(matches!(
        engine.wrap_line(PageId(0), 99, 8),
        Err(DocError::NotFound(_))
    ));
    assert!(matches!(
        engine.wrap_line(PageId(0), 0, 0),
        Err(DocError::Unsupported(_))
    ));

    // 极窄列宽可以产生大量分段，后续不同宽度桶的请求仍能独立计算。
    let long_path = dir.write("long-wrap.txt", &vec![b'a'; 4_100]);
    let (long_engine, _) = open_path(&long_path, None);
    wait_ready(&long_engine);
    let one_column = long_engine.wrap_line(PageId(0), 0, 1).expect("极窄列宽仍可换行");
    assert!(one_column.len() >= 4_100);
    let again = long_engine.wrap_line(PageId(0), 0, 2).expect("缓存不保存超大结果仍可重算");
    assert!(again.len() >= 2_050);
}

#[test]
fn line_index_handles_chunk_boundaries_and_large_line_counts() {
    let dir = TestDir::new("line-boundaries");
    let mut content = String::new();
    let mut expected = Vec::new();
    for index in 0..6_000 {
        if index % 37 == 0 {
            content.push_str(&format!("第{index}行：多字节边界与换行符混合\r"));
            expected.push(format!("第{index}行：多字节边界与换行符混合"));
        } else if index % 41 == 0 {
            content.push_str(&format!("{index}\tTAB 与 emoji 😀\r\n"));
            expected.push(format!("{index}\tTAB 与 emoji 😀"));
        } else {
            content.push_str(&format!("line-{index}-{}\n", "abc".repeat(index % 19 + 1)));
            expected.push(format!("line-{index}-{}", "abc".repeat(index % 19 + 1)));
        }
    }
    let path = dir.write("many-lines.txt", content.as_bytes());
    let (engine, _) = open_path(&path, None);
    let status = wait_ready(&engine);
    let LineIndexStatus::Ready {
        line_count,
        total_text_bytes,
    } = status
    else {
        unreachable!();
    };
    assert_eq!(line_count, expected.len());
    let expected_joined = expected.join("\n");
    assert!(content.ends_with('\n'));
    assert_eq!(total_text_bytes, expected_joined.len() as u64 + 1);
    let actual = all_lines(&engine);
    assert_eq!(actual.len(), expected.len());
    for (index, line) in actual.iter().enumerate() {
        assert_eq!(line.text, expected[index], "第 {index} 行");
    }
    for (start, end) in [
        (0, 1),
        (254, 259),
        (511, 520),
        (5_996, 6_000),
        (6_000, 6_999),
    ] {
        let slice = engine.text_chunk(PageId(0), start..end).expect("分块读取");
        assert_eq!(slice.len(), end.min(expected.len()).saturating_sub(start));
        for (offset, line) in slice.iter().enumerate() {
            assert_eq!(line.text, expected[start + offset]);
        }
    }
}
