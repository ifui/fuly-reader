//! 真实 `PDFium` 到阅读窗口的异步 tile 链路测试。
//!
//! 未找到 `PDFium` 动态库时明确跳过；CI 中应设置 `FREADER_PDFIUM_PATH` 或以
//! `--nocapture` 确认测试没有跳过。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use freader_core::engine::{
    DocEngine, DocSource, EngineFactory, OpenOpts, PageId, TileRect, TileRequest, ZoomLevel,
};
use freader_pdf::PdfiumFactory;
use freader_ui::ReaderApp;
use fui::Rect;
use fui_test::{Harness, Role, Setup};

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

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../engines/freader-pdf/tests/fixtures/two_pages.pdf")
}

fn wait_for_tiles(
    harness: &mut Harness<ReaderApp>,
    count: usize,
    accept: impl Fn(Rect) -> bool,
) -> Vec<Rect> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        harness.advance(Duration::from_millis(16));
        let shown = harness
            .all(Role::Image)
            .iter()
            .map(|element| element.rect())
            .filter(|rect| accept(*rect))
            .collect::<Vec<_>>();
        if shown.len() >= count {
            return shown;
        }
        assert!(
            Instant::now() < deadline,
            "等待 PDFium 异步 tile 超时：期望至少 {count} 个，实际 {} 个",
            shown.len()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn assert_tile_matches_oracle(
    harness: &Harness<ReaderApp>,
    oracle: &dyn DocEngine,
    page: PageId,
    zoom: ZoomLevel,
    tile: TileRect,
    screen: Rect,
) {
    let request = TileRequest {
        page,
        zoom,
        rect: tile,
        epoch: 0,
    };
    let expected = oracle.render_tile(&request).expect("基准引擎应能渲染 tile");
    assert_eq!((expected.width, expected.height), (tile.w, tile.h));
    let (left, top) = (screen.x as u32, screen.y as u32);
    assert_eq!(screen.x.fract(), 0.0, "tile 横向必须落在整像素");
    assert_eq!(screen.y.fract(), 0.0, "tile 纵向必须落在整像素");
    assert_eq!((screen.w as u32, screen.h as u32), (tile.w, tile.h));

    let snapshot = harness.snapshot();
    assert_eq!((snapshot.width, snapshot.height), (1000, 1000));
    for y in 0..tile.h {
        for x in 0..tile.w {
            let source = y as usize * expected.stride as usize + x as usize * 4;
            let rgba = &expected.pixels[source..source + 4];
            let expected_rgb =
                (u32::from(rgba[0]) << 16) | (u32::from(rgba[1]) << 8) | u32::from(rgba[2]);
            let shown =
                snapshot.pixels[((top + y) * snapshot.width + left + x) as usize] & 0x00ff_ffff;
            assert_eq!(
                shown, expected_rgb,
                "UI tile 像素与 PDFium 直接渲染不一致：tile=({},{}) 局部=({x},{y})",
                tile.x, tile.y
            );
        }
    }
}

#[test]
fn pdfium_pages_are_rendered_as_async_tiles_at_max_zoom() {
    let Some(library) = runtime_library() else {
        eprintln!("跳过真实 PDFium 阅读窗口测试：未找到动态库");
        return;
    };
    let factory = PdfiumFactory::with_library_path(library);
    let engine = factory.build().expect("应能构建 PDFium 引擎");
    let app = ReaderApp::load(engine, &fixture_path());
    let mut harness = Harness::with(Setup::new().size(1000, 1000), app);
    let mut oracle = factory.build().expect("应能构建基准 PDFium 引擎");
    oracle
        .open(
            &DocSource::File(fixture_path()),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect("基准引擎应能打开同一份 PDF");

    // 连续纵向滚动页同时展示后面的页；这里只确认首屏已有真实 PDFium tile。
    wait_for_tiles(&mut harness, 1, |_| true);
    assert!(harness.find(Role::Label, "1 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 100%").is_some());

    for _ in 0..12 {
        harness.click(Role::Button, "放大");
    }
    assert!(harness.find(Role::Label, "缩放 400%").is_some());
    // 第一页 400% 是 800×480；第二页仍在其下方预取/视口内，不能按全窗口图片总数断言。
    let mut first_page = wait_for_tiles(&mut harness, 2, |rect| rect.h == 480.0);
    first_page.sort_by(|left, right| left.x.total_cmp(&right.x));
    assert_eq!((first_page[0].w, first_page[0].h), (512.0, 480.0));
    assert_eq!((first_page[1].w, first_page[1].h), (288.0, 480.0));
    assert_eq!(first_page[0].x + first_page[0].w, first_page[1].x);
    assert_eq!(first_page[0].y, first_page[1].y);
    let zoom = ZoomLevel::from_percent(400).expect("400% 是合法缩放");
    assert_tile_matches_oracle(
        &harness,
        &*oracle,
        PageId(0),
        zoom,
        TileRect {
            x: 0,
            y: 0,
            w: 512,
            h: 480,
        },
        first_page[0],
    );
    assert_tile_matches_oracle(
        &harness,
        &*oracle,
        PageId(0),
        zoom,
        TileRect {
            x: 512,
            y: 0,
            w: 288,
            h: 480,
        },
        first_page[1],
    );

    harness.click(Role::Button, "下一页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    // 翻到第二页后，上一个页面可能仍在 512px 预取边距内；按第二页的 480px 列宽筛选。
    let mut second_page = wait_for_tiles(&mut harness, 2, |rect| rect.w == 480.0);
    second_page.sort_by(|left, right| left.y.total_cmp(&right.y));
    assert_eq!((second_page[0].w, second_page[0].h), (480.0, 512.0));
    assert_eq!((second_page[1].w, second_page[1].h), (480.0, 288.0));
    assert_eq!(second_page[0].y + second_page[0].h, second_page[1].y);
    assert_eq!(second_page[0].x, second_page[1].x);
    assert_tile_matches_oracle(
        &harness,
        &*oracle,
        PageId(1),
        zoom,
        TileRect {
            x: 0,
            y: 0,
            w: 480,
            h: 512,
        },
        second_page[0],
    );
    assert_tile_matches_oracle(
        &harness,
        &*oracle,
        PageId(1),
        zoom,
        TileRect {
            x: 0,
            y: 512,
            w: 480,
            h: 288,
        },
        second_page[1],
    );
}
