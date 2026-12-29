//! 仅用于测试与基准的渲染演示引擎。
//!
//! `DemoEngine` 生成 100 页、每页 3840 × 2160 的 4K 合成位图：每页有确定性渐变、
//! 网格和可机读的页号字形，不读取真实文件。每个像素执行固定的整数混合计算，用来模拟
//! 渲染负载，并可在多线程基准中测得真实的 CPU 并行加速。

use std::path::PathBuf;

use crate::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineFactory, EngineKind, OpenOpts,
    OwnedBitmap, PageId, PageSize, SharedBitmap, TileRequest, ZoomLevel,
};
use crate::pipeline::{TileWorker, TileWorkerFactory};

/// 演示文档的页数。
pub const DEMO_PAGE_COUNT: usize = 100;
/// 100% 缩放下的 4K 页面基础宽度（像素）。
pub const DEMO_PAGE_BASE_WIDTH: u32 = 3840;
/// 100% 缩放下的 4K 页面基础高度（像素）。
pub const DEMO_PAGE_BASE_HEIGHT: u32 = 2160;
/// 每个像素执行的整数混合轮数；用于模拟渲染负载。
pub const DEMO_WORK_ROUNDS: u32 = 16;

/// 5×7 数字字形；每项为 7 行，每行最低 5 位从高位到低位表示从左到右的像素。
const DIGIT_FONT: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ],
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110,
    ],
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ],
];

/// 不读取真实文件的合成位图演示引擎。
#[derive(Debug, Default)]
pub struct DemoEngine {
    opened: bool,
}

impl DemoEngine {
    /// 创建一个未打开的演示引擎实例。
    pub fn new() -> Self {
        Self::default()
    }
}

/// 演示引擎与渲染 worker 的工厂。
#[derive(Clone, Copy, Debug, Default)]
pub struct DemoEngineFactory;

impl DemoEngineFactory {
    /// 创建一个演示引擎工厂。
    pub const fn new() -> Self {
        Self
    }

    fn opened_engine() -> Result<DemoEngine, DocError> {
        let mut engine = DemoEngine::new();
        engine.open(
            &DocSource::File(PathBuf::from("demo:render-worker")),
            &OpenOpts::default(),
            &mut |_| {},
        )?;
        Ok(engine)
    }
}

impl EngineFactory for DemoEngineFactory {
    fn build(&self) -> Result<Box<dyn DocEngine>, DocError> {
        Ok(Box::new(DemoEngine::new()))
    }
}

impl TileWorkerFactory for DemoEngineFactory {
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError> {
        Ok(Box::new(DemoTileWorker {
            engine: Self::opened_engine()?,
        }))
    }
}

impl DocEngine for DemoEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Demo
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::RENDER_BITMAP
    }

    fn open(
        &mut self,
        source: &DocSource,
        opts: &OpenOpts,
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        self.opened = false;
        if !opts.read_only {
            return Err(DocError::Unsupported("演示引擎仅支持只读模式".to_owned()));
        }
        let title = match source {
            DocSource::File(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("渲染演示文档")
                .to_owned(),
        };
        self.opened = true;
        progress(1.0);
        Ok(DocInfo {
            title,
            page_count: DEMO_PAGE_COUNT,
            size_bytes: 0,
            encoding: None,
        })
    }

    fn page_count(&self) -> usize {
        if self.opened { DEMO_PAGE_COUNT } else { 0 }
    }

    fn page_size(&self, page: PageId, zoom: ZoomLevel) -> PageSize {
        if !self.opened || page.0 >= DEMO_PAGE_COUNT {
            return PageSize::ZERO;
        }
        let percent = u64::from(zoom.percent());
        PageSize {
            width: (u64::from(DEMO_PAGE_BASE_WIDTH) * percent / 100) as u32,
            height: (u64::from(DEMO_PAGE_BASE_HEIGHT) * percent / 100) as u32,
        }
    }

    fn render_tile(&self, req: &TileRequest) -> Option<OwnedBitmap> {
        if !self.opened {
            return None;
        }
        render_demo_tile(req, None)
    }

    fn text_chunk(
        &self,
        _page: PageId,
        _line_range: std::ops::Range<usize>,
    ) -> Result<Vec<crate::engine::Line>, DocError> {
        Err(DocError::Unsupported("渲染演示引擎不提供文本层".to_owned()))
    }

    fn search(
        &self,
        _query: &str,
        _opts: &crate::engine::SearchOpts,
        _sink: &mut dyn FnMut(crate::engine::SearchHit),
    ) -> Result<(), DocError> {
        Err(DocError::Unsupported("渲染演示引擎不提供搜索".to_owned()))
    }

    fn outline(&self) -> &[crate::engine::OutlineNode] {
        &[]
    }
}

struct DemoTileWorker {
    engine: DemoEngine,
}

impl TileWorker for DemoTileWorker {
    fn render_tile(
        &mut self,
        request: &TileRequest,
        reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        if !self.engine.opened {
            return Err(DocError::Unsupported("渲染演示 worker 尚未打开".to_owned()));
        }
        if request.page.0 >= DEMO_PAGE_COUNT {
            return Err(DocError::NotFound(format!(
                "渲染演示页 {} 不存在",
                request.page.0
            )));
        }
        render_demo_tile(request, reusable)
            .map(Some)
            .ok_or_else(|| DocError::Unsupported("渲染演示 worker 收到非法 tile 矩形".to_owned()))
    }

    fn render_tile_shared(
        &mut self,
        request: &TileRequest,
        reusable: Option<SharedBitmap>,
    ) -> Result<Option<SharedBitmap>, DocError> {
        if !self.engine.opened {
            return Err(DocError::Unsupported("渲染演示 worker 尚未打开".to_owned()));
        }
        if request.page.0 >= DEMO_PAGE_COUNT {
            return Err(DocError::NotFound(format!(
                "渲染演示页 {} 不存在",
                request.page.0
            )));
        }
        render_demo_tile_shared(request, reusable)
            .map(Some)
            .ok_or_else(|| DocError::Unsupported("渲染演示 worker 收到非法 tile 矩形".to_owned()))
    }
}

fn demo_tile_geometry(req: &TileRequest) -> Option<(u32, u32, u32, usize)> {
    if req.page.0 >= DEMO_PAGE_COUNT {
        return None;
    }
    let percent = u64::from(req.zoom.percent());
    let width = (u64::from(DEMO_PAGE_BASE_WIDTH) * percent / 100) as u32;
    let height = (u64::from(DEMO_PAGE_BASE_HEIGHT) * percent / 100) as u32;
    let rect = req.rect;
    if rect.w == 0 || rect.h == 0 {
        return None;
    }
    let right = rect.x.checked_add(rect.w)?;
    let bottom = rect.y.checked_add(rect.h)?;
    if right > width || bottom > height {
        return None;
    }
    let row_bytes = usize::try_from(rect.w).ok()?.checked_mul(4)?;
    let required = row_bytes.checked_mul(usize::try_from(rect.h).ok()?)?;
    let stride = u32::try_from(row_bytes).ok()?;
    Some((width, height, stride, required))
}

fn render_demo_tile(req: &TileRequest, reusable: Option<OwnedBitmap>) -> Option<OwnedBitmap> {
    let (width, height, stride, required) = demo_tile_geometry(req)?;
    let row_bytes = usize::try_from(stride).ok()?;
    let rect = req.rect;
    let mut bitmap = match reusable {
        Some(mut bitmap) if bitmap.pixels.len() >= required => {
            bitmap.width = rect.w;
            bitmap.height = rect.h;
            bitmap.stride = stride;
            bitmap
        }
        _ => OwnedBitmap::from_rgba(rect.w, rect.h, vec![0_u8; required])?,
    };
    render_demo_pixels(
        req,
        width,
        height,
        &mut bitmap.pixels[..required],
        row_bytes,
    );
    Some(bitmap)
}

fn render_demo_tile_shared(
    req: &TileRequest,
    reusable: Option<SharedBitmap>,
) -> Option<SharedBitmap> {
    let (width, height, stride, required) = demo_tile_geometry(req)?;
    let row_bytes = usize::try_from(stride).ok()?;
    let rect = req.rect;
    let mut bitmap = match reusable {
        Some(mut bitmap) if bitmap.is_unique() && bitmap.pixels().len() >= required => {
            if bitmap.reshape(rect.w, rect.h, stride) {
                bitmap
            } else {
                SharedBitmap::allocate(rect.w, rect.h)?
            }
        }
        _ => SharedBitmap::allocate(rect.w, rect.h)?,
    };
    let pixels = bitmap.pixels_mut()?;
    render_demo_pixels(req, width, height, &mut pixels[..required], row_bytes);
    Some(bitmap)
}

fn render_demo_pixels(
    req: &TileRequest,
    width: u32,
    height: u32,
    pixels: &mut [u8],
    row_bytes: usize,
) {
    let rect = req.rect;
    let right = rect.x + rect.w;

    let page = req.page.0 as u32;
    let page_number = page + 1;
    let (digits, digit_count) = decimal_digits(page_number);
    let text_scale = (u32::from(req.zoom.percent()) * 3 / 100).max(1);
    let text_x = u32::from(req.zoom.percent()) * 48 / 100;
    let text_y = u32::from(req.zoom.percent()) * 48 / 100;
    let max_x = width.saturating_sub(1).max(1);
    let max_y = height.saturating_sub(1).max(1);
    // 横向渐变只取决于 x；预计算一行可避免在逐像素循环里反复做整数除法。
    let horizontal_gradient: Vec<u8> =
        (rect.x..right).map(|x| (x.saturating_mul(255) / max_x) as u8).collect();
    let text_x_end = text_x.saturating_add(digit_count as u32 * 6 * text_scale);
    let text_y_end = text_y.saturating_add(7 * text_scale);

    for local_y in 0..rect.h {
        let y = rect.y + local_y;
        let row = local_y as usize * row_bytes;
        let vertical = y.saturating_mul(255) / max_y;
        let digit_row = if y >= text_y && y < text_y_end {
            Some((y - text_y) / text_scale)
        } else {
            None
        };
        for local_x in 0..rect.w {
            let x = rect.x + local_x;
            let horizontal = horizontal_gradient[local_x as usize];
            let mut state = page.wrapping_mul(0x9E37_79B1)
                ^ x.wrapping_mul(0x85EB_CA6B)
                ^ y.wrapping_mul(0xC2B2_AE35)
                ^ (u32::from(req.zoom.percent()) << 16);
            for _ in 0..DEMO_WORK_ROUNDS {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
            }

            let mut red = horizontal;
            let mut green = vertical as u8;
            let mut blue = (page.wrapping_mul(29) as u8).wrapping_add(32);
            if (x / 64 + y / 64).is_multiple_of(2) {
                red = red.saturating_add(8);
            }
            let noise = (state >> 27) as u8;
            blue = blue.wrapping_add(noise);

            if let Some(digit_y) = digit_row
                && x >= text_x
                && x < text_x_end
            {
                let digit_x = (x - text_x) / text_scale;
                let index = (digit_x / 6) as usize;
                let column = digit_x % 6;
                if column < 5 {
                    let glyph = DIGIT_FONT[usize::from(digits[index])][digit_y as usize];
                    if glyph & (1 << (4 - column)) != 0 {
                        red = 24;
                        green = 28;
                        blue = 36;
                    }
                }
            }

            let offset = row + local_x as usize * 4;
            pixels[offset] = red;
            pixels[offset + 1] = green;
            pixels[offset + 2] = blue;
            pixels[offset + 3] = 255;
        }
    }
}

fn decimal_digits(value: u32) -> ([u8; 3], usize) {
    let mut digits = [0_u8; 3];
    let mut remaining = value;
    let mut count = 0;
    while remaining > 0 && count < digits.len() {
        digits[count] = (remaining % 10) as u8;
        remaining /= 10;
        count += 1;
    }
    digits[..count].reverse();
    (digits, count.max(1))
}
