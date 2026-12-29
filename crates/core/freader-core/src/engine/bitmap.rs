//! 自持有位图缓冲，以及供缓存、结果与界面共享的只读位图。

use std::sync::Arc;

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

/// 可克隆共享的 RGBA8 位图。克隆只增加引用计数，不复制像素。
///
/// 像素存于 `Arc<[u8]>`，可直接交给 FUI，也可由渲染 worker 在引用唯一时原地重写，
/// 从而让缓存命中、结果交付和缓冲复用不必逐份复制整张 tile。
/// 当缓冲来自复用池且容量大于当前几何所需时，`stride * height` 仍须落在 `pixels` 内。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedBitmap {
    width: u32,
    height: u32,
    stride: u32,
    pixels: Arc<[u8]>,
}

impl SharedBitmap {
    /// 每个像素的字节数（R、G、B、A 四通道）。
    pub const BYTES_PER_PIXEL: u32 = OwnedBitmap::BYTES_PER_PIXEL;

    /// 从紧凑排列的 RGBA8 像素构造位图；尺寸或长度无效时返回 `None`。
    pub fn from_rgba(width: u32, height: u32, pixels: impl Into<Arc<[u8]>>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let row_bytes = usize::try_from(width).ok()?.checked_mul(Self::BYTES_PER_PIXEL as usize)?;
        let stride = u32::try_from(row_bytes).ok()?;
        let expected = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
        let pixels = pixels.into();
        (pixels.len() == expected).then_some(Self {
            width,
            height,
            stride,
            pixels,
        })
    }

    /// 分配一张用零填充的紧凑 RGBA8 位图。
    pub fn allocate(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let row_bytes = usize::try_from(width).ok()?.checked_mul(Self::BYTES_PER_PIXEL as usize)?;
        let stride = u32::try_from(row_bytes).ok()?;
        let expected = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
        let pixels: Arc<[u8]> = std::iter::repeat_n(0_u8, expected).collect();
        Some(Self {
            width,
            height,
            stride,
            pixels,
        })
    }

    /// 把自有位图转成共享位图；不变量无效时返回 `None`。
    pub fn from_owned(bitmap: OwnedBitmap) -> Option<Self> {
        if !bitmap.is_valid() {
            return None;
        }
        Some(Self {
            width: bitmap.width,
            height: bitmap.height,
            stride: bitmap.stride,
            pixels: bitmap.pixels.into(),
        })
    }

    /// 像素宽度。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 像素高度。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 每行字节数，至少为 `width * 4`，可能带复用缓冲留下的行尾空间。
    pub fn stride(&self) -> u32 {
        self.stride
    }

    /// 整个共享像素缓冲。
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// 取得整块共享像素缓冲，供已经接受 `Arc<[u8]>` 的调用方零拷贝消费。
    pub fn into_pixels(self) -> Arc<[u8]> {
        self.pixels
    }

    /// 检查位图不变量；复用后尺寸变化、但尚未确认缓冲容量时使用。
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let Some(min_stride) = self.width.checked_mul(Self::BYTES_PER_PIXEL) else {
            return false;
        };
        self.stride >= min_stride
            && usize::try_from(self.stride)
                .ok()
                .and_then(|stride| stride.checked_mul(usize::try_from(self.height).ok()?))
                .is_some_and(|required| required <= self.pixels.len())
    }

    /// 把当前缓冲重新解释为另一组几何；缓冲不够大或几何无效时保持原状并返回 `false`。
    pub fn reshape(&mut self, width: u32, height: u32, stride: u32) -> bool {
        if width == 0 || height == 0 || stride < width.saturating_mul(Self::BYTES_PER_PIXEL) {
            return false;
        }
        let Some(required) = usize::try_from(stride)
            .ok()
            .and_then(|stride| stride.checked_mul(usize::try_from(height).ok()?))
        else {
            return false;
        };
        if required > self.pixels.len() {
            return false;
        }
        self.width = width;
        self.height = height;
        self.stride = stride;
        true
    }

    /// 缓冲是否只由当前值独占。只有独占缓冲才能安全地原地重写。
    pub fn is_unique(&self) -> bool {
        Arc::strong_count(&self.pixels) == 1
    }

    /// 借用独占的可写像素；仍有其他共享方时返回 `None`。
    pub fn pixels_mut(&mut self) -> Option<&mut [u8]> {
        let pixels = Arc::get_mut(&mut self.pixels)?;
        Some(pixels)
    }

    /// 复制为独立的自有位图，供仍使用 [`OwnedBitmap`] 的接口消费。
    pub fn to_owned(&self) -> OwnedBitmap {
        OwnedBitmap {
            width: self.width,
            height: self.height,
            stride: self.stride,
            pixels: self.pixels.iter().copied().collect(),
        }
    }

    /// 消耗共享位图并复制为独立的自有位图。
    pub fn into_owned(self) -> OwnedBitmap {
        self.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_clone_only_shares_pixels_until_the_last_owner_drops() {
        let mut bitmap = SharedBitmap::allocate(2, 1).expect("分配共享位图");
        assert!(bitmap.is_unique());
        let clone = bitmap.clone();
        assert!(!bitmap.is_unique());
        assert_eq!(clone.pixels().as_ptr(), bitmap.pixels().as_ptr());
        assert!(bitmap.pixels_mut().is_none());
        drop(clone);
        assert!(bitmap.is_unique());
        bitmap.pixels_mut().expect("独占后可写")[0] = 17;
        assert_eq!(bitmap.pixels()[0], 17);
    }

    #[test]
    fn shared_bitmap_validates_input_and_keeps_capacity_when_reshaped() {
        assert!(SharedBitmap::from_rgba(2, 2, Arc::<[u8]>::from(vec![0_u8; 15])).is_none());
        assert!(SharedBitmap::from_rgba(0, 2, Arc::<[u8]>::from(vec![0_u8; 8])).is_none());
        let mut bitmap =
            SharedBitmap::from_rgba(4, 2, Arc::<[u8]>::from(vec![0_u8; 32])).expect("构造共享位图");
        assert!(bitmap.reshape(2, 2, 8));
        assert_eq!(
            (bitmap.width(), bitmap.height(), bitmap.stride()),
            (2, 2, 8)
        );
        assert_eq!(bitmap.pixels().len(), 32);
        assert!(!bitmap.reshape(4, 4, 16), "容量不足时不得改变几何");
        assert_eq!(
            (bitmap.width(), bitmap.height(), bitmap.stride()),
            (2, 2, 8)
        );
        assert!(!bitmap.reshape(0, 1, 4));
    }
}
