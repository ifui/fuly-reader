//! 自持有位图缓冲。

/// 自持有的 RGBA8 位图（自顶向下），脱离引擎生命周期，可跨线程交付。
///
/// 推荐通过 [`OwnedBitmap::from_rgba`] 构造。字段保持公开，便于渲染管线复用已分配的
/// 缓冲；自行填写字段时应维持同一不变量，并可用 [`OwnedBitmap::is_valid`] 检查。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedBitmap {
    /// 像素宽度。
    pub width: u32,
    /// 像素高度。
    pub height: u32,
    /// 每行字节数，至少为 `width * 4`。
    pub stride: u32,
    /// 自顶向下的 RGBA8 像素数据。
    pub pixels: Box<[u8]>,
}

impl OwnedBitmap {
    /// 每个像素的字节数（R、G、B、A 四通道）。
    pub const BYTES_PER_PIXEL: u32 = 4;

    /// 从紧凑排列的 RGBA8 像素构造位图。
    ///
    /// 要求宽高均非零且 `pixels.len() == width * height * 4`；否则返回 `None`。
    /// 构造成功时 `stride == width * 4`，不会隐藏或截断输入数据。
    pub fn from_rgba(width: u32, height: u32, pixels: impl Into<Box<[u8]>>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let row_bytes = usize::try_from(width).ok()?.checked_mul(Self::BYTES_PER_PIXEL as usize)?;
        let stride = u32::try_from(row_bytes).ok()?;
        let expected = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
        let pixels = pixels.into();
        if pixels.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            stride,
            pixels,
        })
    }

    /// 检查当前字段是否满足位图不变量。
    ///
    /// 宽高必须非零，`stride` 不得小于 `width * 4`，且 `pixels` 至少覆盖
    /// `stride * height` 字节。
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let Some(min_stride) = self.width.checked_mul(Self::BYTES_PER_PIXEL) else {
            return false;
        };
        if self.stride < min_stride {
            return false;
        }
        let Some(required) = usize::try_from(self.stride)
            .ok()
            .and_then(|stride| stride.checked_mul(usize::try_from(self.height).ok()?))
        else {
            return false;
        };
        self.pixels.len() >= required
    }
}
