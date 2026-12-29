//! PDF 引擎的最小真实链路测试。
//!
//! 需要 `PDFium` 动态库的测试在找不到 `target/pdfium-runtime` 下的运行时文件时
//! 明确跳过；设置 `FREADER_PDFIUM_PATH` 可指定动态库文件。CI 配置运行时后应
//! 以 `--nocapture` 确认没有跳过。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocSource, EngineFactory, EngineKind, OpenOpts, OwnedBitmap,
    PageId, PageSize, SearchOpts, TileRect, TileRequest, ZoomLevel,
};
use freader_pdf::{PdfiumEngine, PdfiumFactory};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fixture_path() -> PathBuf {
    if let Some(value) = std::env::var_os("FREADER_TEST_PDF") {
        return PathBuf::from(value);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("two_pages.pdf")
}

fn runtime_library() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("FREADER_PDFIUM_PATH") {
        let path = PathBuf::from(value);
        assert!(
            path.is_file(),
            "FREADER_PDFIUM_PATH 指向的文件不存在：{}",
            path.display()
        );
        return Some(path);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for relative in [
        "target/pdfium-runtime/win-x64/bin/pdfium.dll",
        "target/pdfium-runtime/linux-x64/lib/libpdfium.so",
        "target/pdfium-runtime/linux-arm64/lib/libpdfium.so",
    ] {
        let candidate = root.join(relative);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn runtime_factory() -> Option<PdfiumFactory> {
    let path = runtime_library();
    if path.is_none() {
        eprintln!("跳过 PDFium 运行时测试：未找到动态库，可设置 FREADER_PDFIUM_PATH");
    }
    path.map(PdfiumFactory::with_library_path)
}

fn open(factory: &PdfiumFactory, path: &Path) -> Box<dyn DocEngine> {
    let mut engine = factory.build().expect("应能构建 PDF 引擎");
    let info = engine
        .open(
            &DocSource::File(path.to_path_buf()),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect("应能打开测试 PDF");
    assert_eq!(engine.page_count(), info.page_count);
    engine
}

fn request(rect: TileRect) -> TileRequest {
    TileRequest {
        page: PageId(0),
        zoom: ZoomLevel::default(),
        rect,
        epoch: 0,
    }
}

fn pixel(bitmap: &OwnedBitmap, x: u32, y: u32) -> [u8; 4] {
    assert!(x < bitmap.width && y < bitmap.height);
    let index = usize::try_from(y * bitmap.stride + x * 4).expect("测试位图偏移应可表示");
    let rgba = &bitmap.pixels[index..index + 4];
    [rgba[0], rgba[1], rgba[2], rgba[3]]
}

fn assert_color(bitmap: &OwnedBitmap, x: u32, y: u32, expected: [u8; 4]) {
    let actual = pixel(bitmap, x, y);
    for (channel, (got, want)) in actual.iter().zip(expected.iter()).enumerate() {
        assert!(
            u8::abs_diff(*got, *want) <= 1,
            "像素 ({x},{y}) 通道 {channel} 期望 {want}，实际 {got}（完整值 {actual:?}）"
        );
    }
}

fn temp_file(suffix: &str, contents: &[u8]) -> TempFile {
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "freader-pdf-test-{}-{sequence}-{suffix}",
        std::process::id()
    ));
    fs::write(&path, contents).expect("应能写入临时测试文件");
    TempFile(path)
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn missing_library_path_is_reported_without_panicking() {
    let missing = std::env::temp_dir().join("freader-pdf-definitely-missing-library.dll");
    let factory = PdfiumFactory::with_library_path(missing);
    let error = factory.build().err().expect("不存在的动态库应被拒绝");
    match error {
        DocError::Unsupported(message) => assert!(message.contains("不存在"), "{message}"),
        other => panic!("期望 Unsupported，实际 {other:?}"),
    }
}

#[test]
fn unopened_engine_is_empty_and_rejects_unsupported_capabilities() {
    let engine = PdfiumEngine::default();
    assert_eq!(engine.kind(), EngineKind::Pdf);
    assert_eq!(engine.capabilities(), Capabilities::RENDER_BITMAP);
    assert_eq!(engine.page_count(), 0);
    assert_eq!(
        engine.page_size(PageId(0), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert!(
        engine
            .render_tile(&request(TileRect {
                x: 0,
                y: 0,
                w: 1,
                h: 1
            }))
            .is_none()
    );
    assert!(engine.outline().is_empty());
    assert!(matches!(
        engine.text_chunk(PageId(0), 0..1),
        Err(DocError::Unsupported(_))
    ));
    let mut hits = Vec::new();
    assert!(matches!(
        engine.search("x", &SearchOpts::default(), &mut |hit| hits.push(hit)),
        Err(DocError::Unsupported(_))
    ));
    assert!(hits.is_empty());
}

#[test]
fn open_reports_metadata_progress_and_resets_on_failure() {
    let Some(factory) = runtime_factory() else {
        return;
    };
    let path = fixture_path();
    let mut engine = factory.build().expect("构建");
    let mut progress = Vec::new();
    let info = engine
        .open(
            &DocSource::File(path.clone()),
            &OpenOpts::default(),
            &mut |value| progress.push(value),
        )
        .expect("打开双页 PDF");
    assert_eq!(engine.kind(), EngineKind::Pdf);
    assert_eq!(engine.capabilities(), Capabilities::RENDER_BITMAP);
    assert_eq!(info.title, "two_pages.pdf");
    assert_eq!(info.page_count, 2);
    assert_eq!(info.size_bytes, fs::metadata(&path).expect("元数据").len());
    assert_eq!(info.encoding, None);
    assert_eq!(engine.page_count(), 2);
    assert_eq!(progress.first().copied(), Some(0.0));
    assert_eq!(progress.last().copied(), Some(1.0));
    assert!(progress.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(engine.outline().is_empty());

    let corrupt = temp_file("broken.pdf", b"%PDF-1.4\nthis is not a valid document\n");
    let error = engine
        .open(
            &DocSource::File(corrupt.0.clone()),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect_err("损坏 PDF 应失败");
    assert!(matches!(error, DocError::Format(_)), "{error:?}");
    assert_eq!(engine.page_count(), 0);
    assert!(
        engine
            .render_tile(&request(TileRect {
                x: 0,
                y: 0,
                w: 1,
                h: 1
            }))
            .is_none()
    );

    let missing = std::env::temp_dir().join("freader-pdf-file-does-not-exist.pdf");
    let error = engine
        .open(&DocSource::File(missing), &OpenOpts::default(), &mut |_| {})
        .expect_err("缺失文件应失败");
    assert!(matches!(error, DocError::Io(_)), "{error:?}");

    let empty = temp_file("empty.pdf", b"");
    let error = engine
        .open(
            &DocSource::File(empty.0.clone()),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect_err("空文件应失败");
    assert!(matches!(error, DocError::Format(_)), "{error:?}");

    let writable = OpenOpts {
        read_only: false,
        ..OpenOpts::default()
    };
    let error = engine
        .open(&DocSource::File(path.clone()), &writable, &mut |_| {})
        .expect_err("只读引擎应拒绝可写打开");
    assert!(matches!(error, DocError::Unsupported(_)), "{error:?}");
    assert_eq!(engine.page_count(), 0);

    engine
        .open(&DocSource::File(path), &OpenOpts::default(), &mut |_| {})
        .expect("失败后应能重新打开");
    assert_eq!(engine.page_count(), 2);
}

#[test]
fn page_sizes_scale_integer_percent_and_invalid_pages_are_zero() {
    let Some(factory) = runtime_factory() else {
        return;
    };
    let engine = open(&factory, &fixture_path());
    assert_eq!(
        engine.page_size(PageId(0), ZoomLevel::default()),
        PageSize {
            width: 200,
            height: 120
        }
    );
    let half = ZoomLevel::from_percent(50).expect("50% 是合法缩放");
    assert_eq!(
        engine.page_size(PageId(0), half),
        PageSize {
            width: 100,
            height: 60
        }
    );
    let large = ZoomLevel::from_percent(150).expect("150% 是合法缩放");
    assert_eq!(
        engine.page_size(PageId(0), large),
        PageSize {
            width: 300,
            height: 180
        }
    );
    assert_eq!(
        engine.page_size(PageId(1), ZoomLevel::default()),
        PageSize {
            width: 120,
            height: 200
        }
    );
    assert_eq!(
        engine.page_size(PageId(2), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert_eq!(
        engine.page_size(PageId(usize::MAX), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert!(
        engine
            .render_tile(&TileRequest {
                page: PageId(1),
                ..request(TileRect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1
                })
            })
            .is_some()
    );
    assert!(
        engine
            .render_tile(&TileRequest {
                page: PageId(2),
                ..request(TileRect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1
                })
            })
            .is_none()
    );
}

#[test]
fn renders_rgba_tiles_in_pdf_page_coordinates_and_rejects_bad_rects() {
    let Some(factory) = runtime_factory() else {
        return;
    };
    let engine = open(&factory, &fixture_path());
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];

    let page = engine
        .render_tile(&request(TileRect {
            x: 0,
            y: 0,
            w: 200,
            h: 120,
        }))
        .expect("完整渲染第一页");
    assert_eq!((page.width, page.height, page.stride), (200, 120, 800));
    assert!(page.is_valid());
    assert_color(&page, 0, 0, red);
    assert_color(&page, 199, 39, red);
    assert_color(&page, 0, 40, [255, 255, 255, 255]);
    assert_color(&page, 199, 79, [255, 255, 255, 255]);
    assert_color(&page, 0, 80, blue);
    assert_color(&page, 199, 119, blue);
    assert_eq!(pixel(&page, 10, 10)[3], 255, "清屏背景应完全不透明");

    let top_right = engine
        .render_tile(&request(TileRect {
            x: 150,
            y: 10,
            w: 50,
            h: 30,
        }))
        .expect("裁剪顶部红色双带");
    assert_eq!((top_right.width, top_right.height), (50, 30));
    assert_color(&top_right, 0, 0, red);
    assert_color(&top_right, 49, 29, red);

    let bottom = engine
        .render_tile(&TileRequest {
            epoch: 7,
            ..request(TileRect {
                x: 0,
                y: 90,
                w: 40,
                h: 30,
            })
        })
        .expect("裁剪底部蓝色带");
    assert_eq!((bottom.width, bottom.height), (40, 30));
    assert_color(&bottom, 0, 0, blue);
    assert_color(&bottom, 39, 29, blue);

    let second = engine
        .render_tile(&TileRequest {
            page: PageId(1),
            zoom: ZoomLevel::from_percent(50).expect("50%"),
            rect: TileRect {
                x: 0,
                y: 0,
                w: 60,
                h: 100,
            },
            epoch: 1,
        })
        .expect("渲染第二页 50% 全页");
    assert_eq!((second.width, second.height), (60, 100));
    assert_color(&second, 0, 0, [0, 153, 0, 255]);
    assert_color(&second, 59, 99, [0, 153, 0, 255]);

    let rects = [
        TileRect {
            x: 0,
            y: 0,
            w: 0,
            h: 1,
        },
        TileRect {
            x: 0,
            y: 0,
            w: 1,
            h: 0,
        },
        TileRect {
            x: 200,
            y: 0,
            w: 1,
            h: 1,
        },
        TileRect {
            x: 190,
            y: 0,
            w: 11,
            h: 1,
        },
        TileRect {
            x: 0,
            y: 110,
            w: 1,
            h: 11,
        },
        TileRect {
            x: u32::MAX,
            y: 0,
            w: 1,
            h: 1,
        },
    ];
    for rect in rects {
        assert!(engine.render_tile(&request(rect)).is_none(), "{rect:?}");
    }
}

#[test]
fn factory_builds_independent_engines_that_can_render_from_worker_threads() {
    let Some(factory) = runtime_factory() else {
        return;
    };
    let path = fixture_path();
    let worker_factory = factory.clone();
    let worker_path = path.clone();
    let worker = thread::spawn(move || {
        let engine = open(&worker_factory, &worker_path);
        let bitmap = engine
            .render_tile(&request(TileRect {
                x: 150,
                y: 10,
                w: 50,
                h: 30,
            }))
            .expect("工作线程渲染");
        assert_color(&bitmap, 0, 0, [255, 0, 0, 255]);
        assert_color(&bitmap, 49, 29, [255, 0, 0, 255]);
    });

    let local = open(&factory, &path);
    assert!(
        local
            .render_tile(&request(TileRect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            }))
            .is_some()
    );
    worker.join().expect("渲染线程不应 panic");

    let mut untouched = factory.build().expect("再次构建独立引擎");
    assert_eq!(untouched.page_count(), 0);
    assert!(
        untouched
            .render_tile(&request(TileRect {
                x: 0,
                y: 0,
                w: 1,
                h: 1
            }))
            .is_none()
    );
    untouched
        .open(&DocSource::File(path), &OpenOpts::default(), &mut |_| {})
        .expect("独立引擎可自行打开");
}
