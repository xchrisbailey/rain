//! Embedded Cloudy Notebook application icon and runtime registration helper.

/// Master 1024x1024 transparent RGBA macOS squircle icon PNG.
pub const APP_ICON_PNG: &[u8] = include_bytes!("../assets/AppIcon.png");

/// Sets Rain's Dock and application-switcher icon via Rune's platform API.
pub fn apply_app_icon() -> Result<(), String> {
    rune::set_app_icon(APP_ICON_PNG)
}
