//! freader-text 的 `DocEngine` 实现。

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineFactory, EngineKind, Line,
    OpenOpts, OutlineNode, OwnedBitmap, PageId, PageSize, SearchHit, SearchOpts, TileRequest,
    ZoomLevel,
};

use crate::encoding::{DetectedEncoding, decode_normalized, detect_encoding};
use crate::line_index::{IndexShared, LineIndexStatus, build_and_publish};
use crate::mapping::MappedBytes;
use crate::wrap::{WrapCache, WrapSegment, bucket_width, wrap_text};

/// 已打开的文本文档及其后台索引。
pub(crate) struct Document {
    pub(crate) map: Arc<MappedBytes>,
    pub(crate) encoding: DetectedEncoding,
    pub(crate) index: Arc<IndexShared>,
    pub(crate) wrap: Mutex<WrapCache>,
}

impl Document {
    pub(crate) fn body(&self) -> &[u8] {
        let bytes = self.map.as_slice();
        bytes.get(self.encoding.body_start..).unwrap_or(&[])
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.index.cancel();
    }
}

/// TXT 文档引擎。
///
/// 打开时建立只读内存映射并启动后台行索引。索引构建期间 `text_chunk` 顺序扫描，
/// 不阻塞打开；构建完成后可随机按行读取并按检查点并行搜索。
#[derive(Default)]
pub struct TextEngine {
    doc: Option<Arc<Document>>,
}

/// TXT 引擎工厂。
#[derive(Clone, Copy, Debug, Default)]
pub struct TextEngineFactory;

impl TextEngine {
    /// 创建一个未打开的文本引擎。
    pub fn new() -> Self {
        Self::default()
    }

    /// 查询后台行索引的当前状态；未打开时返回 `None`。
    pub fn line_index_status(&self) -> Option<LineIndexStatus> {
        self.doc.as_ref().map(|doc| doc.index.status())
    }

    /// 等待后台行索引，最长等待 `timeout`；超时时返回当时的构建状态，未打开返回 `None`。
    pub fn wait_for_line_index(&self, timeout: Duration) -> Option<LineIndexStatus> {
        self.doc.as_ref().map(|doc| doc.index.wait_timeout(timeout))
    }

    /// 按显示列宽对指定逻辑行做软换行，返回相对行文本的字节分段。
    ///
    /// 结果按逻辑行号与向下取整的 8 列宽度桶缓存，缓存设有条目数和分段数上限。
    /// 未打开或页号非法时返回 [`DocError::Unsupported`]/[`DocError::NotFound`]；
    /// 行号越界时返回 [`DocError::NotFound`]。
    ///
    /// # Errors
    ///
    /// 未打开、页号或行号越界、读取行文本失败，或 `max_columns == 0` 时返回错误。
    pub fn wrap_line(
        &self,
        page: PageId,
        line: usize,
        max_columns: u32,
    ) -> Result<Arc<[WrapSegment]>, DocError> {
        let Some(doc) = &self.doc else {
            return Err(DocError::Unsupported("文档未打开".into()));
        };
        if page != PageId(0) {
            return Err(DocError::NotFound(format!("页号 {} 不存在", page.0)));
        }
        if max_columns == 0 {
            return Err(DocError::Unsupported("换行列数必须大于 0".into()));
        }
        {
            let mut cache = doc.wrap.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = cache.get(line, max_columns) {
                return Ok(cached);
            }
        }
        let lines = self.collect_lines(doc, line, line.saturating_add(1))?;
        let Some(found) = lines.first() else {
            return Err(DocError::NotFound(format!("行号 {line} 不存在")));
        };
        let segments = wrap_text(&found.text, bucket_width(max_columns));
        let mut cache = doc.wrap.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(line, max_columns, Arc::clone(&segments));
        Ok(segments)
    }

    /// 返回当前文档的 Arc，仅供 crate 内搜索/测试使用。
    pub(crate) fn document(&self) -> Option<&Arc<Document>> {
        self.doc.as_ref()
    }

    fn collect_lines(
        &self,
        doc: &Document,
        start: usize,
        end: usize,
    ) -> Result<Vec<Line>, DocError> {
        if start >= end {
            return Ok(Vec::new());
        }
        if let Some(index) = doc.index.ready_index() {
            let total = index.line_count();
            let first = start.min(total);
            let last = end.min(total);
            if first >= last {
                return Ok(Vec::new());
            }
            let checkpoints = index.checkpoints();
            let checkpoint_slot = if doc.encoding.is_stateful() {
                0
            } else {
                checkpoints
                    .partition_point(|checkpoint| checkpoint.line <= first)
                    .saturating_sub(1)
            };
            let Some(checkpoint) = checkpoints.get(checkpoint_slot) else {
                return Err(DocError::Encoding("行索引缺少起始检查点".into()));
            };
            let end_slot = checkpoints.partition_point(|candidate| candidate.line < last);
            let raw_end = checkpoints
                .get(end_slot)
                .map_or(doc.body().len() as u64, |candidate| candidate.raw);
            let body = doc.body();
            let raw_start = usize::try_from(checkpoint.raw)
                .map_err(|_| DocError::Encoding("行检查点偏移超出平台范围".into()))?;
            let raw_end = usize::try_from(raw_end)
                .map_err(|_| DocError::Encoding("行检查点偏移超出平台范围".into()))?;
            let Some(region) = body.get(raw_start..raw_end) else {
                return Err(DocError::Encoding("行检查点范围非法".into()));
            };
            return collect_range(
                region,
                doc.encoding.encoding,
                checkpoint.text,
                checkpoint.line,
                first,
                last,
            )
            .map_err(DocError::Encoding);
        }

        collect_range(doc.body(), doc.encoding.encoding, 0, 0, start, end)
            .map_err(DocError::Encoding)
    }
}

/// 从 `first_line` 开始的连续正文中收集全局 `[target_start, target_end)` 行。
///
/// 输入必须从一条逻辑行的起点开始。返回的 `Line` 使用规范化 UTF-8 全局字节偏移。
fn collect_range(
    region: &[u8],
    encoding: &'static encoding_rs::Encoding,
    base_text: u64,
    first_line: usize,
    target_start: usize,
    target_end: usize,
) -> Result<Vec<Line>, String> {
    let mut lines = Vec::new();
    let mut line_no = first_line;
    let mut line_open = false;
    let mut line_start = base_text;
    let mut current = String::new();
    let mut text_base = base_text;
    let mut stopped = false;

    let completed = decode_normalized(region, encoding, |text| {
        let bytes = text.as_bytes();
        let base = text_base;
        let mut position = 0usize;
        while position < bytes.len() {
            if !line_open {
                line_start = base + position as u64;
                line_open = true;
            }
            let in_target = line_no >= target_start && line_no < target_end;
            let newline_offset = bytes[position..].iter().position(|byte| *byte == b'\n');
            let segment_end = newline_offset.map_or(bytes.len(), |offset| position + offset);
            if in_target && segment_end > position {
                current.push_str(&text[position..segment_end]);
            }
            let Some(offset) = newline_offset else {
                break;
            };
            let line_end = base + (position + offset) as u64;
            if in_target {
                lines.push(Line {
                    text: std::mem::take(&mut current),
                    start: line_start as usize,
                    end: line_end as usize,
                });
            }
            line_no += 1;
            line_open = false;
            position += offset + 1;
            if line_no >= target_end {
                stopped = true;
                return ControlFlow::Break(());
            }
        }
        text_base = base + text.len() as u64;
        ControlFlow::Continue(())
    })?;

    if !stopped && completed && line_open && line_no >= target_start && line_no < target_end {
        lines.push(Line {
            text: current,
            start: line_start as usize,
            end: text_base as usize,
        });
    }
    Ok(lines)
}

impl DocEngine for TextEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Text
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::TEXT_LAYER | Capabilities::SEARCH
    }

    fn open(
        &mut self,
        source: &DocSource,
        opts: &OpenOpts,
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        // 任何打开失败后，后续查询都必须表现为未打开状态。
        self.doc = None;
        if !opts.read_only {
            return Err(DocError::Unsupported("M0 仅支持只读打开".into()));
        }
        let path = match source {
            DocSource::File(path) => path,
            _ => return Err(DocError::Unsupported("M0 仅支持文件来源".into())),
        };
        progress(0.0);
        let map = MappedBytes::open(source)?;
        let title = path.file_name().filter(|name| !name.is_empty()).map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let size_bytes = map.as_slice().len() as u64;
        let encoding =
            detect_encoding(map.as_slice(), opts.encoding_hint).map_err(DocError::Encoding)?;
        let map = Arc::new(map);
        let index = Arc::new(IndexShared::new());
        let document = Arc::new(Document {
            map: Arc::clone(&map),
            encoding,
            index: Arc::clone(&index),
            wrap: Mutex::new(WrapCache::new()),
        });

        let thread_index = Arc::clone(&index);
        let body_start = encoding.body_start;
        let text_encoding = encoding.encoding;
        let spawn_result =
            thread::Builder::new().name("freader-text-index".into()).spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    build_and_publish(map, body_start, text_encoding, &thread_index);
                }));
                if outcome.is_err() {
                    thread_index.publish(Err("行索引线程异常终止".into()));
                }
            });
        if let Err(error) = spawn_result {
            return Err(DocError::Io(error));
        }

        self.doc = Some(document);
        progress(1.0);
        Ok(DocInfo {
            title,
            page_count: 1,
            size_bytes,
            encoding: Some(encoding.name()),
        })
    }

    fn page_count(&self) -> usize {
        usize::from(self.doc.is_some())
    }

    fn page_size(&self, _page: PageId, _zoom: ZoomLevel) -> PageSize {
        PageSize::ZERO
    }

    fn render_tile(&self, _req: &TileRequest) -> Option<OwnedBitmap> {
        None
    }

    fn text_chunk(
        &self,
        page: PageId,
        line_range: std::ops::Range<usize>,
    ) -> Result<Vec<Line>, DocError> {
        let Some(doc) = &self.doc else {
            return Err(DocError::Unsupported("文档未打开".into()));
        };
        if page != PageId(0) {
            return Err(DocError::NotFound(format!("页号 {} 不存在", page.0)));
        }
        self.collect_lines(doc, line_range.start, line_range.end)
    }

    fn search(
        &self,
        query: &str,
        opts: &SearchOpts,
        sink: &mut dyn FnMut(SearchHit),
    ) -> Result<(), DocError> {
        crate::search::search(self, query, opts, sink)
    }

    fn outline(&self) -> &[OutlineNode] {
        &[]
    }
}

impl EngineFactory for TextEngineFactory {
    fn build(&self) -> Result<Box<dyn DocEngine>, DocError> {
        Ok(Box::new(TextEngine::new()))
    }
}
