//! T1 的轻量契约 mock 引擎。
//!
//! 该引擎不读取磁盘文件：成功打开任意 [`DocSource::File`] 后提供固定的两页文档，
//! 用于验证 trait 契约、注册表与渲染管线的装配。它只在启用 `demo` feature 时构建，
//! 不参与生产文档解析。T4 的 100 页 × 4K 压测演示引擎是独立实现，不复用本轻量文档。

use crate::engine::{
    Capabilities, DocError, DocInfo, DocSource, EngineFactory, EngineKind, Line, OpenOpts,
    OutlineNode, OwnedBitmap, PageId, PageSize, Rect, SearchHit, SearchOpts, SpanFlags, TextSpan,
    TileRequest, ZoomLevel,
};

const BASE_WIDTH: u32 = 320;
const BASE_HEIGHT: u32 = 180;
const PAGES: [&[&str]; 2] = [
    &[
        "freader 演示文档",
        "alpha beta",
        "needle first",
        "needle second",
    ],
    &["第二页", "Needle on page two"],
];
const PAGE_BASE_COLORS: [[u8; 3]; 2] = [[32, 64, 96], [48, 104, 80]];

/// 内存中的轻量契约 mock 引擎。
///
/// 未打开时保持空状态；每次 `open` 都先清除旧文档。打开成功后有 2 页、
/// 固定文本与可渲染的 RGBA8 tile，并同时具备文本、搜索、大纲与位图能力。
#[derive(Debug, Default)]
pub struct MockEngine {
    opened: bool,
    outline: Vec<OutlineNode>,
}

impl MockEngine {
    /// 创建一个未打开的演示引擎。
    pub fn new() -> Self {
        Self::default()
    }

    fn lines(page: PageId) -> Option<&'static [&'static str]> {
        PAGES.get(page.0).copied()
    }

    fn line_start(lines: &[&str], index: usize) -> usize {
        lines.iter().take(index.min(lines.len())).map(|line| line.len() + 1).sum()
    }

    fn scaled(base: u32, zoom: ZoomLevel) -> u32 {
        (u64::from(base) * u64::from(zoom.percent()) / 100) as u32
    }
}

impl crate::engine::DocEngine for MockEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Demo
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::all()
    }

    fn open(
        &mut self,
        source: &DocSource,
        opts: &OpenOpts,
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        self.opened = false;
        self.outline.clear();
        if !opts.read_only {
            return Err(DocError::Unsupported("演示引擎仅支持只读模式".to_owned()));
        }
        let DocSource::File(path) = source;
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("演示文档")
            .to_owned();
        let size_bytes = PAGES
            .iter()
            .map(|lines| {
                lines.iter().map(|line| line.len()).sum::<usize>() + lines.len().saturating_sub(1)
            })
            .sum::<usize>() as u64;
        self.opened = true;
        self.outline = vec![OutlineNode {
            title: "freader 演示".to_owned(),
            page: Some(PageId(0)),
            children: vec![OutlineNode {
                title: "第二页".to_owned(),
                page: Some(PageId(1)),
                children: Vec::new(),
            }],
        }];
        progress(0.0);
        progress(1.0);
        Ok(DocInfo {
            title,
            page_count: PAGES.len(),
            size_bytes,
            encoding: Some("UTF-8"),
        })
    }

    fn page_count(&self) -> usize {
        if self.opened { PAGES.len() } else { 0 }
    }

    fn page_size(&self, page: PageId, zoom: ZoomLevel) -> PageSize {
        if !self.opened || page.0 >= PAGES.len() {
            return PageSize::ZERO;
        }
        PageSize {
            width: Self::scaled(BASE_WIDTH, zoom),
            height: Self::scaled(BASE_HEIGHT, zoom),
        }
    }

    fn render_tile(&self, req: &TileRequest) -> Option<OwnedBitmap> {
        if !self.opened || req.page.0 >= PAGES.len() {
            return None;
        }
        if req.rect.w == 0 || req.rect.h == 0 {
            return None;
        }
        let size = self.page_size(req.page, req.zoom);
        let right = req.rect.x.checked_add(req.rect.w)?;
        let bottom = req.rect.y.checked_add(req.rect.h)?;
        if right > size.width || bottom > size.height {
            return None;
        }
        let capacity = usize::try_from(req.rect.w)
            .ok()?
            .checked_mul(usize::try_from(req.rect.h).ok()?)?
            .checked_mul(usize::try_from(OwnedBitmap::BYTES_PER_PIXEL).ok()?)?;
        let mut pixels = Vec::with_capacity(capacity);
        let base = match req.page.0 {
            0 => PAGE_BASE_COLORS[0],
            _ => PAGE_BASE_COLORS[1],
        };
        for y in req.rect.y..bottom {
            for x in req.rect.x..right {
                let pixel = [
                    base[0] + (x % 64) as u8,
                    base[1] + (y % 64) as u8,
                    base[2] + ((x + y) % 64) as u8,
                    u8::MAX,
                ];
                pixels.extend_from_slice(&pixel);
            }
        }
        OwnedBitmap::from_rgba(req.rect.w, req.rect.h, pixels)
    }

    fn text_chunk(
        &self,
        page: PageId,
        line_range: std::ops::Range<usize>,
    ) -> Result<Vec<Line>, DocError> {
        if !self.opened {
            return Err(DocError::Unsupported("文档尚未打开".to_owned()));
        }
        let Some(lines) = Self::lines(page) else {
            return Err(DocError::NotFound(format!("文本页 {} 不存在", page.0)));
        };
        if line_range.start >= line_range.end || line_range.start >= lines.len() {
            return Ok(Vec::new());
        }
        let end = line_range.end.min(lines.len());
        let mut offset = Self::line_start(lines, line_range.start);
        let mut chunk = Vec::with_capacity(end - line_range.start);
        for line in &lines[line_range.start..end] {
            let len = line.len();
            chunk.push(Line {
                text: (*line).to_owned(),
                start: offset,
                end: offset + len,
            });
            offset += len + 1;
        }
        Ok(chunk)
    }

    fn search(
        &self,
        query: &str,
        opts: &SearchOpts,
        sink: &mut dyn FnMut(SearchHit),
    ) -> Result<(), DocError> {
        if !self.opened {
            return Err(DocError::Unsupported("文档尚未打开".to_owned()));
        }
        if query.is_empty() {
            return Ok(());
        }
        let needle = query.as_bytes();
        for (page_index, lines) in PAGES.iter().enumerate() {
            let text = lines.join("\n");
            let haystack = text.as_bytes();
            for start in 0..=haystack.len().saturating_sub(needle.len()) {
                let Some(window) = haystack.get(start..start + needle.len()) else {
                    break;
                };
                let matched = window.iter().zip(needle).all(|(actual, expected)| {
                    if opts.case_insensitive {
                        actual.eq_ignore_ascii_case(expected)
                    } else {
                        actual == expected
                    }
                });
                if matched {
                    sink(SearchHit {
                        page: PageId(page_index),
                        spans: vec![TextSpan {
                            start,
                            end: start + needle.len(),
                            rect: Rect::ZERO,
                            flags: SpanFlags::SEARCH_MATCH,
                        }],
                    });
                }
            }
        }
        Ok(())
    }

    fn outline(&self) -> &[OutlineNode] {
        &self.outline
    }
}

/// 创建 [`MockEngine`] 的工厂。
#[derive(Clone, Copy, Debug, Default)]
pub struct MockEngineFactory;

impl EngineFactory for MockEngineFactory {
    fn build(&self) -> Result<Box<dyn crate::engine::DocEngine>, DocError> {
        Ok(Box::new(MockEngine::new()))
    }
}
