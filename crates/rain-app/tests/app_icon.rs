//! Verification tests for Rain's embedded Cloudy Notebook macOS app icon assets.

use std::fs;
use std::path::Path;

#[test]
fn embedded_app_icon_png_is_1024_rgba() {
    let png = rain_app::icon::APP_ICON_PNG;
    assert!(png.len() > 26, "PNG too small to hold signature and IHDR");
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n", "invalid PNG signature");
    assert_eq!(&png[12..16], b"IHDR", "first PNG chunk must be IHDR");

    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    let color_type = png[25];

    assert_eq!(width, 1024);
    assert_eq!(height, 1024);
    assert_eq!(color_type, 6, "expected RGBA PNG (color type 6)");
}

#[test]
fn bundle_icns_exists_with_apple_magic() {
    let icns_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.icns");
    let bytes = fs::read(&icns_path).expect("assets/AppIcon.icns must exist");
    assert!(
        bytes.len() > 10_000,
        "AppIcon.icns looks unexpectedly small"
    );
    assert_eq!(&bytes[0..4], b"icns", "invalid .icns magic header");
}

#[cfg(target_os = "macos")]
#[test]
fn apply_app_icon_decodes_cleanly() {
    rain_app::icon::apply_app_icon().expect("AppKit NSImage should decode embedded AppIcon.png");
}
