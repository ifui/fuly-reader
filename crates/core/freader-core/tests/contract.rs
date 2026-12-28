//! freader-core 的公开契约测试：不依赖演示 feature。

use std::path::Path;
use std::sync::Arc;

use freader_core::engine::{
    Capabilities, DocEngine, DocError, EncodingHint, EngineFactory, EngineKind, OpenOpts,
    OwnedBitmap, Rect, SearchOpts, ZoomLevel,
};
use freader_core::registry::EngineRegistry;

struct FailingFactory(&'static str);

impl EngineFactory for FailingFactory {
    fn build(&self) -> Result<Box<dyn DocEngine>, DocError> {
        Err(DocError::Unsupported(self.0.to_owned()))
    }
}

fn assert_send_sync<T: ?Sized + Send + Sync>() {}

#[test]
fn core_traits_are_send_sync_and_object_safe() {
    assert_send_sync::<Box<dyn DocEngine>>();
    assert_send_sync::<Arc<dyn EngineFactory>>();
}

#[test]
fn zoom_accepts_only_supported_range() {
    let cases = [
        (0, false),
        (24, false),
        (25, true),
        (100, true),
        (400, true),
        (401, false),
        (u16::MAX, false),
    ];
    for (percent, accepted) in cases {
        let zoom = ZoomLevel::from_percent(percent);
        assert_eq!(zoom.is_some(), accepted, "百分比 {percent}");
        if let Some(zoom) = zoom {
            assert_eq!(zoom.percent(), percent);
        }
    }
    assert_eq!(ZoomLevel::default().percent(), 100);
}

#[test]
fn bitmap_requires_compact_rgba8_input() {
    let pixels = (0u8..8).collect::<Vec<_>>();
    let bitmap = OwnedBitmap::from_rgba(2, 1, pixels).expect("2x1 RGBA8 应构造成功");
    assert_eq!(bitmap.width, 2);
    assert_eq!(bitmap.height, 1);
    assert_eq!(bitmap.stride, 8);
    assert_eq!(bitmap.pixels.as_ref(), &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert!(bitmap.is_valid());

    let invalid_lengths = [vec![0u8; 0], vec![0u8; 7], vec![0u8; 9]];
    for pixels in invalid_lengths {
        assert!(OwnedBitmap::from_rgba(2, 1, pixels).is_none());
    }
    assert!(OwnedBitmap::from_rgba(0, 1, Vec::new()).is_none());
    assert!(OwnedBitmap::from_rgba(1, 0, Vec::new()).is_none());

    let padded = OwnedBitmap {
        width: 1,
        height: 2,
        stride: 8,
        pixels: vec![0; 16].into_boxed_slice(),
    };
    assert!(padded.is_valid());
    let too_short = OwnedBitmap {
        pixels: vec![0; 4].into_boxed_slice(),
        ..padded.clone()
    };
    assert!(!too_short.is_valid());
    let narrow_stride = OwnedBitmap {
        stride: 2,
        ..padded
    };
    assert!(!narrow_stride.is_valid());
}

#[test]
fn engine_kind_detection_and_labels_are_stable() {
    let cases = [
        ("a.TXT", Some(EngineKind::Text)),
        ("b.md", Some(EngineKind::Markdown)),
        ("c.MARKDOWN", Some(EngineKind::Markdown)),
        ("d.pdf", Some(EngineKind::Pdf)),
        ("E.PDF", Some(EngineKind::Pdf)),
        ("no-extension", None),
    ];
    for (path, expected) in cases {
        assert_eq!(EngineKind::from_path(Path::new(path)), expected, "{path}");
    }
    for (kind, label) in [
        (EngineKind::Text, "text"),
        (EngineKind::Markdown, "markdown"),
        (EngineKind::Pdf, "pdf"),
        (EngineKind::Demo, "demo"),
    ] {
        assert_eq!(kind.as_str(), label);
        assert_eq!(kind.to_string(), label);
    }
    assert_eq!(
        EngineKind::ALL,
        [
            EngineKind::Text,
            EngineKind::Markdown,
            EngineKind::Pdf,
            EngineKind::Demo
        ]
    );
}

#[test]
fn capabilities_use_the_documented_bits() {
    assert_eq!(Capabilities::RENDER_BITMAP.bits(), 1 << 0);
    assert_eq!(Capabilities::TEXT_LAYER.bits(), 1 << 1);
    assert_eq!(Capabilities::SEARCH.bits(), 1 << 2);
    assert_eq!(Capabilities::OUTLINE.bits(), 1 << 3);
    assert_eq!(Capabilities::all().bits(), 0b1111);
    assert_eq!(Capabilities::default(), Capabilities::empty());
}

#[test]
fn option_and_encoding_defaults_are_explicit() {
    assert_eq!(
        OpenOpts::default(),
        OpenOpts {
            read_only: true,
            encoding_hint: None,
        }
    );
    assert_eq!(
        SearchOpts::default(),
        SearchOpts {
            case_insensitive: false,
        }
    );
    let encodings = [
        (EncodingHint::Utf8, "UTF-8"),
        (EncodingHint::Utf16Le, "UTF-16LE"),
        (EncodingHint::Utf16Be, "UTF-16BE"),
        (EncodingHint::Gbk, "GBK"),
        (EncodingHint::Big5, "Big5"),
    ];
    for (hint, label) in encodings {
        assert_eq!(hint.as_str(), label);
    }
}

#[test]
fn rect_zero_and_non_positive_extents_are_empty() {
    assert_eq!(Rect::default(), Rect::ZERO);
    let cases = [
        (Rect::ZERO, true),
        (Rect::new(0.0, 0.0, 1.0, 1.0), false),
        (Rect::new(10.0, 20.0, 0.0, 1.0), true),
        (Rect::new(10.0, 20.0, 1.0, 0.0), true),
        (Rect::new(10.0, 20.0, -1.0, 1.0), true),
    ];
    for (rect, expected) in cases {
        assert_eq!(rect.is_empty(), expected, "{rect:?}");
    }
}

#[test]
fn document_errors_keep_diagnostics_and_have_prefixes() {
    let cases = [
        (
            DocError::Io(std::io::Error::other("磁盘不可用")),
            "I/O 错误：磁盘不可用",
        ),
        (
            DocError::Format("页树损坏".to_owned()),
            "文档格式错误：页树损坏",
        ),
        (
            DocError::Unsupported("示例".to_owned()),
            "不支持的文档操作：示例",
        ),
        (
            DocError::Encoding("未知字节".to_owned()),
            "文本编码错误：未知字节",
        ),
        (
            DocError::NotFound("字体".to_owned()),
            "文档资源不存在：字体",
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn registry_replaces_factories_and_propagates_build_errors() {
    let mut registry = EngineRegistry::new();
    assert!(!registry.is_registered(EngineKind::Text));
    assert!(registry.registered_kinds().next().is_none());
    match registry.build(EngineKind::Text) {
        Err(DocError::Unsupported(message)) => assert!(message.contains("text")),
        Err(other) => panic!("未注册应返回 Unsupported，实际为 {other:?}"),
        Ok(_) => panic!("空注册表不应构建成功"),
    }

    let first: Arc<dyn EngineFactory> = Arc::new(FailingFactory("first"));
    let second: Arc<dyn EngineFactory> = Arc::new(FailingFactory("second"));
    let markdown: Arc<dyn EngineFactory> = Arc::new(FailingFactory("markdown"));
    assert!(registry.register(EngineKind::Text, first.clone()).is_none());
    assert!(registry.is_registered(EngineKind::Text));
    assert_eq!(
        registry.registered_kinds().collect::<Vec<_>>(),
        vec![EngineKind::Text]
    );

    let previous = registry
        .register(EngineKind::Text, second.clone())
        .expect("替换已注册类型应返回旧工厂");
    assert!(Arc::ptr_eq(&previous, &first));
    assert!(registry.register(EngineKind::Markdown, markdown).is_none());
    assert_eq!(
        registry.registered_kinds().collect::<Vec<_>>(),
        vec![EngineKind::Text, EngineKind::Markdown]
    );

    let error = match registry.build(EngineKind::Text) {
        Err(error) => error,
        Ok(_) => panic!("失败工厂不应构建成功"),
    };
    assert_eq!(error.to_string(), "不支持的文档操作：second");
    assert_eq!(registry.registered_kinds().count(), 2);
}
