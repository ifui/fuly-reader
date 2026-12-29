//! 阅读器的黑白主题与品牌图形。
//!
//! 颜色只在界面使用固定的中性墨色；PDF 页面的像素由文档渲染，不在这里调色。

use std::sync::OnceLock;

use fui::{Bitmap, Color, Options, Theme};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../../assets/brand/fuly-reader-icon.png");
const BRAND_MARK_PNG: &[u8] = include_bytes!("../../../../assets/brand/fuly-reader-mark-256.png");

/// 工作区与单文档窗口共用的最小逻辑宽度。
///
/// 再窄时展开的 224px 导航栏加上把手会挤压文档区与单文档工具栏。
pub(crate) const MIN_WINDOW_WIDTH: f32 = 960.0;
/// 窗口最小逻辑高度：展开态下保留足够的阅读区，并让侧栏底部导出与说明可见。
pub(crate) const MIN_WINDOW_HEIGHT: f32 = 640.0;

/// 阅读台面与导航轨道的白黑配色。
pub(crate) fn light_theme() -> Theme {
    Theme {
        background: Color::hex(0xf2f2f2),
        foreground: Color::hex(0x222222),
        surface: Color::hex(0xffffff),
        muted: Color::hex(0xf4f4f4),
        muted_foreground: Color::hex(0x666666),
        border: Color::hex(0xd8d8d8),
        border_strong: Color::hex(0xa8a8a8),
        accent: Color::hex(0x111111),
        accent_hover: Color::hex(0x2b2b2b),
        accent_active: Color::hex(0x000000),
        accent_foreground: Color::hex(0xffffff),
        secondary: Color::hex(0xededed),
        secondary_foreground: Color::hex(0x222222),
        danger: Color::hex(0x8a3535),
        danger_hover: Color::hex(0x6f2929),
        danger_active: Color::hex(0x5a2020),
        success: Color::hex(0x4c6250),
        warning: Color::hex(0x775d2b),
        ring: Color::hex(0x111111).alpha(0.3),
        selection: Color::hex(0x111111).alpha(0.16),
        radius_sm: 3.0,
        radius: 4.0,
        radius_lg: 6.0,
        ..Theme::light()
    }
}

/// 夜间使用同一套黑白层级，不引入品牌色。
pub(crate) fn dark_theme() -> Theme {
    Theme {
        background: Color::hex(0x181818),
        foreground: Color::hex(0xe8e8e8),
        surface: Color::hex(0x202020),
        muted: Color::hex(0x2a2a2a),
        muted_foreground: Color::hex(0xa3a3a3),
        border: Color::hex(0x343434),
        border_strong: Color::hex(0x555555),
        accent: Color::hex(0xf2f2f2),
        accent_hover: Color::hex(0xffffff),
        accent_active: Color::hex(0xe0e0e0),
        accent_foreground: Color::hex(0x111111),
        secondary: Color::hex(0x2e2e2e),
        secondary_foreground: Color::hex(0xeeeeee),
        danger: Color::hex(0xe08585),
        danger_hover: Color::hex(0xef9999),
        danger_active: Color::hex(0xcc6d6d),
        success: Color::hex(0x9abb9d),
        warning: Color::hex(0xd2b071),
        ring: Color::hex(0xffffff).alpha(0.35),
        selection: Color::hex(0xffffff).alpha(0.2),
        radius_sm: 3.0,
        radius: 4.0,
        radius_lg: 6.0,
        ..Theme::light()
    }
}

pub(crate) fn app_icon() -> Bitmap {
    static ICON: OnceLock<Bitmap> = OnceLock::new();
    ICON.get_or_init(|| Bitmap::from_png(APP_ICON_PNG).expect("随包应用图标必须是有效 PNG"))
        .clone()
}

pub(crate) fn brand_mark() -> Bitmap {
    static MARK: OnceLock<Bitmap> = OnceLock::new();
    MARK.get_or_init(|| Bitmap::from_png(BRAND_MARK_PNG).expect("随包标志必须是有效 PNG"))
        .clone()
}

/// 工作区与单文档窗口共用的标题、主题和图标。
pub(crate) fn window_options(title: &str, width: f32, height: f32) -> Options {
    Options::new(title)
        .size(width, height)
        .min_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        .themes(light_theme(), dark_theme())
        .icon(app_icon())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_keep_neutral_ink_and_legible_contrast() {
        let light = light_theme();
        let dark = dark_theme();
        assert_eq!(light.accent, Color::hex(0x111111));
        assert_eq!(dark.accent, Color::hex(0xf2f2f2));
        assert!(!light.is_dark() && dark.is_dark());
        assert_eq!(brand_mark().size(), (256, 256));
        assert_eq!(app_icon().size(), (256, 256));
        let options = window_options("fuly-reader", 1240.0, 820.0);
        assert_eq!(
            options.min_size,
            Some((MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT))
        );
    }
}
