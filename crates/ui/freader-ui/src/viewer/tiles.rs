//! PDF 页面的 tile 规划、worker 适配与 FUI 位图转换。

use std::sync::Arc;

use freader_core::engine::{
    DocEngine, DocError, OwnedBitmap, PageSize, SharedBitmap, TileRect, TileRequest,
};
use freader_core::pipeline::{TileWorker, TileWorkerFactory};
use fui::{Bitmap, Rect};

/// 单个 tile 的最大边长。M0 的 T4 管线按 256–512 像素 tile 验证。
pub(super) const TILE_EDGE: u32 = 512;
/// 视口外预留一个 tile 的预取边距，减少小幅滚动时的等待。
pub(super) const TILE_PREFETCH_MARGIN: f32 = TILE_EDGE as f32;

/// 把一页切成互不重叠、完整覆盖页面的行优先 tile。
pub(super) fn plan_tiles(page: PageSize) -> Vec<TileRect> {
    if page.width == 0 || page.height == 0 {
        return Vec::new();
    }
    let mut tiles = Vec::new();
    let mut y = 0;
    while y < page.height {
        let h = (page.height - y).min(TILE_EDGE);
        let mut x = 0;
        while x < page.width {
            let w = (page.width - x).min(TILE_EDGE);
            tiles.push(TileRect { x, y, w, h });
            x += w;
        }
        y += h;
    }
    tiles
}

/// 一页的 tile 列数；零尺寸页返回 0。
pub(super) fn tile_columns(page: PageSize) -> usize {
    page.width.div_ceil(TILE_EDGE) as usize
}

/// 判断 tile 是否与带预取边距的可见内容区域相交。
///
/// 坐标均为滚动内容坐标；与视口只接触边界不算可见。
pub(super) fn tile_in_view(
    tile: TileRect,
    scroll_x: f32,
    scroll_y: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> bool {
    if !(viewport_width > 0.0 && viewport_height > 0.0) {
        return false;
    }
    let view = Rect::new(
        scroll_x - TILE_PREFETCH_MARGIN,
        scroll_y - TILE_PREFETCH_MARGIN,
        viewport_width + 2.0 * TILE_PREFETCH_MARGIN,
        viewport_height + 2.0 * TILE_PREFETCH_MARGIN,
    );
    let bounds = Rect::new(tile.x as f32, tile.y as f32, tile.w as f32, tile.h as f32);
    let overlap = bounds.intersect(view);
    overlap.w > 0.0 && overlap.h > 0.0
}

/// 把共享的只读文档引擎适配为每个 T4 worker 的 [`TileWorker`]。
pub(super) struct SharedEngineWorkerFactory {
    engine: Arc<dyn DocEngine>,
}

impl SharedEngineWorkerFactory {
    pub(super) fn new(engine: Arc<dyn DocEngine>) -> Self {
        Self { engine }
    }
}

impl TileWorkerFactory for SharedEngineWorkerFactory {
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError> {
        Ok(Box::new(SharedEngineWorker {
            engine: Arc::clone(&self.engine),
        }))
    }
}

struct SharedEngineWorker {
    engine: Arc<dyn DocEngine>,
}

impl TileWorker for SharedEngineWorker {
    fn render_tile(
        &mut self,
        request: &TileRequest,
        _reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        Ok(self.engine.render_tile(request))
    }

    fn render_tile_shared(
        &mut self,
        request: &TileRequest,
        _reusable: Option<SharedBitmap>,
    ) -> Result<Option<SharedBitmap>, DocError> {
        // PDF 引擎输出自有位图；这里只转换成可共享的结果，后续缓存与显示不再复制。
        Ok(self.engine.render_tile(request).and_then(SharedBitmap::from_owned))
    }
}

/// 转成 FUI 位图。允许源位图带行尾填充，但会先按紧凑 RGBA8 行拷贝。
#[cfg(test)]
pub(super) fn to_fui_bitmap(bitmap: OwnedBitmap) -> Option<Bitmap> {
    to_fui_bitmap_shared(SharedBitmap::from_owned(bitmap)?)
}

/// 把共享位图交给 FUI；紧凑 RGBA8 直接转移同一份像素，不经过第二次复制。
pub(super) fn to_fui_bitmap_shared(bitmap: SharedBitmap) -> Option<Bitmap> {
    if !bitmap.is_valid() {
        return None;
    }
    let width = usize::try_from(bitmap.width()).ok()?;
    let height = usize::try_from(bitmap.height()).ok()?;
    let row_bytes = width.checked_mul(4)?;
    let required = row_bytes.checked_mul(height)?;
    let compact_stride = u32::try_from(row_bytes).ok()?;
    if bitmap.stride() == compact_stride && bitmap.pixels().len() == required {
        return Bitmap::from_rgba(bitmap.width(), bitmap.height(), bitmap.into_pixels());
    }

    let stride = usize::try_from(bitmap.stride()).ok()?;
    let mut packed = Vec::with_capacity(required);
    let pixels = bitmap.pixels();
    for row in 0..height {
        let start = row.checked_mul(stride)?;
        let end = start.checked_add(row_bytes)?;
        packed.extend_from_slice(pixels.get(start..end)?);
    }
    Bitmap::from_rgba(bitmap.width(), bitmap.height(), packed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_tiles_covers_edges_without_overlap() {
        let page = PageSize {
            width: 1025,
            height: 700,
        };
        let tiles = plan_tiles(page);
        assert_eq!(tiles.len(), 6);
        assert_eq!(
            tiles[0],
            TileRect {
                x: 0,
                y: 0,
                w: 512,
                h: 512
            }
        );
        assert_eq!(
            tiles[1],
            TileRect {
                x: 512,
                y: 0,
                w: 512,
                h: 512
            }
        );
        assert_eq!(
            tiles[2],
            TileRect {
                x: 1024,
                y: 0,
                w: 1,
                h: 512
            }
        );
        assert_eq!(
            tiles[3],
            TileRect {
                x: 0,
                y: 512,
                w: 512,
                h: 188
            }
        );
        assert_eq!(
            tiles[5],
            TileRect {
                x: 1024,
                y: 512,
                w: 1,
                h: 188
            }
        );
        let area: u64 = tiles.iter().map(|tile| u64::from(tile.w) * u64::from(tile.h)).sum();
        assert_eq!(area, u64::from(page.width) * u64::from(page.height));
    }

    #[test]
    fn bitmap_conversion_packs_padded_rows() {
        let mut pixels = Vec::new();
        for y in 0..2 {
            for x in 0..2 {
                pixels.extend_from_slice(&[x, y, 0, 255]);
            }
            pixels.extend_from_slice(&[9, 9, 9, 9]);
        }
        let padded = OwnedBitmap {
            width: 2,
            height: 2,
            stride: 12,
            pixels: pixels.into_boxed_slice(),
        };
        assert!(to_fui_bitmap(padded).is_some());

        let invalid = OwnedBitmap {
            width: 2,
            height: 2,
            stride: 4,
            pixels: vec![0; 16].into_boxed_slice(),
        };
        assert!(to_fui_bitmap(invalid).is_none());
    }

    #[test]
    fn tile_visibility_includes_overscan_and_excludes_touching_edges() {
        let tile = TileRect {
            x: 0,
            y: 0,
            w: 512,
            h: 512,
        };
        assert!(tile_in_view(tile, 0.0, 0.0, 100.0, 100.0));
        assert!(tile_in_view(tile, 1023.0, 0.0, 100.0, 100.0));
        assert!(!tile_in_view(tile, 1024.0, 0.0, 100.0, 100.0));
        assert!(!tile_in_view(tile, 0.0, 1024.0, 100.0, 100.0));
        assert!(!tile_in_view(tile, 0.0, 0.0, 0.0, 100.0));
        assert!(!tile_in_view(tile, 0.0, 0.0, 100.0, 0.0));
        let far = TileRect {
            x: 1024,
            y: 1024,
            w: 512,
            h: 512,
        };
        assert!(tile_in_view(far, 0.0, 0.0, 513.0, 513.0));
        assert!(!tile_in_view(far, 0.0, 0.0, 512.0, 513.0));
    }
}
