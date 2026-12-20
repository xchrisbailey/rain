//! Monoline SVG vector icons for Rain's desktop chrome.
//!
//! All stroked paths explicitly specify `fill="none"` so Rune's SVG renderer keeps them
//! crisp at 1x and 2x across Light and Dark palettes.

use rune::Icon;

/// Rain brand mark: three crisp diagonal raindrop pills (`viewBox 0 0 20 20`).
pub static RAIN_MARK: Icon = Icon {
    name: "rain-mark",
    view: 20.0,
    body: r#"<path d="M7.2 4.2L5.1 10.2" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" fill="none"/><path d="M12.1 3.6L8.4 14.4" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" fill="none"/><path d="M15.6 8.2L12.8 16.2" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" fill="none"/>"#,
};

/// Plus sign for primary creation actions.
pub static PLUS: Icon = Icon {
    name: "rain-plus",
    view: 16.0,
    body: r#"<path d="M8 3.25V12.75M3.25 8H12.75" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" fill="none"/>"#,
};

/// Magnifying glass for search / Quick Switcher.
pub static SEARCH: Icon = Icon {
    name: "rain-search",
    view: 16.0,
    body: r#"<circle cx="7.2" cy="7.2" r="4.3" stroke="currentColor" stroke-width="1.4" fill="none"/><path d="M10.4 10.4L13.5 13.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" fill="none"/>"#,
};

/// Sidebar toggle glyph.
pub static PANEL_LEFT: Icon = Icon {
    name: "rain-panel-left",
    view: 16.0,
    body: r#"<rect x="2" y="2.5" width="12" height="11" rx="2" stroke="currentColor" stroke-width="1.35" fill="none"/><path d="M6 2.5V13.5" stroke="currentColor" stroke-width="1.35" fill="none"/>"#,
};

/// Inbox tray glyph.
pub static INBOX: Icon = Icon {
    name: "rain-inbox",
    view: 16.0,
    body: r#"<path d="M2.2 9.2L3.8 3.6C3.95 3.1 4.4 2.75 4.95 2.75H11.05C11.6 2.75 12.05 3.1 12.2 3.6L13.8 9.2V12C13.8 12.7 13.2 13.25 12.5 13.25H3.5C2.8 13.25 2.2 12.7 2.2 12V9.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" fill="none"/><path d="M2.2 9.2H5.6L6.6 10.75H9.4L10.4 9.2H13.8" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" fill="none"/>"#,
};

/// Rounded square checkbox with checkmark for Todos.
pub static CHECK_SQUARE: Icon = Icon {
    name: "rain-check-square",
    view: 16.0,
    body: r#"<rect x="2.25" y="2.25" width="11.5" height="11.5" rx="2.5" stroke="currentColor" stroke-width="1.35" fill="none"/><path d="M5.2 8.2L7.1 10.1L10.9 5.9" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Document page icon.
pub static FILE_TEXT: Icon = Icon {
    name: "rain-file-text",
    view: 16.0,
    body: r#"<path d="M4.2 2.25H9.3L12.5 5.45V12.5C12.5 13.2 11.95 13.75 11.25 13.75H4.2C3.5 13.75 2.95 13.2 2.95 12.5V3.5C2.95 2.8 3.5 2.25 4.2 2.25Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M9 2.4V5.6H12.2M5.4 8.5H10M5.4 11H8.4" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Closed folder icon.
pub static FOLDER: Icon = Icon {
    name: "rain-folder",
    view: 16.0,
    body: r#"<path d="M2.25 4.2C2.25 3.5 2.8 2.95 3.5 2.95H6.3L7.7 4.55H12.5C13.2 4.55 13.75 5.1 13.75 5.8V11.8C13.75 12.5 13.2 13.05 12.5 13.05H3.5C2.8 13.05 2.25 12.5 2.25 11.8V4.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Open folder icon for Reveal Vault action.
pub static FOLDER_OPEN: Icon = Icon {
    name: "rain-folder-open",
    view: 16.0,
    body: r#"<path d="M2.25 5.2V4.1C2.25 3.45 2.78 2.95 3.42 2.95H6.1L7.4 4.4H11.9C12.55 4.4 13.05 4.92 13.05 5.55V6.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M2.05 6.8H13.95L12.75 12.05C12.6 12.65 12.08 13.05 11.48 13.05H3.8C3.18 13.05 2.65 12.62 2.52 12L2.05 6.8Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Downward disclosure chevron.
pub static CHEVRON_DOWN: Icon = Icon {
    name: "rain-chevron-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.25L8 9.75L11.5 6.25" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Rightward disclosure chevron.
pub static CHEVRON_RIGHT: Icon = Icon {
    name: "rain-chevron-right",
    view: 16.0,
    body: r#"<path d="M6.25 4.5L9.75 8L6.25 11.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Clock glyph for Recent section.
pub static CLOCK: Icon = Icon {
    name: "rain-clock",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M8 4.8V8.1L10.3 9.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Pencil edit icon for inline page rename.
pub static PENCIL: Icon = Icon {
    name: "rain-pencil",
    view: 16.0,
    body: r#"<path d="M9.8 3.6L12.4 6.2L5.6 13H3V10.4L9.8 3.6Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Trash can icon for page deletion.
pub static TRASH: Icon = Icon {
    name: "rain-trash",
    view: 16.0,
    body: r#"<path d="M3 4.5H13M6.2 4.5V3.1C6.2 2.7 6.55 2.35 6.95 2.35H9.05C9.45 2.35 9.8 2.7 9.8 3.1V4.5M4.6 4.5L5.2 12.6C5.25 13.25 5.8 13.75 6.45 13.75H9.55C10.2 13.75 10.75 13.25 10.8 12.6L11.4 4.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Paired devices / mobile-and-desktop icon.
pub static DEVICES: Icon = Icon {
    name: "rain-devices",
    view: 16.0,
    body: r#"<rect x="2" y="3.2" width="8.5" height="6.8" rx="1.4" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M4.2 12.2H8.4M6.3 10V12.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/><rect x="10.2" y="6.8" width="3.8" height="6.2" rx="1" stroke="currentColor" stroke-width="1.25" fill="none"/>"#,
};

/// External / open arrow icon.
pub static ARROW_UP_RIGHT: Icon = Icon {
    name: "rain-arrow-up-right",
    view: 16.0,
    body: r#"<path d="M5 11L11 5M6.2 5H11V9.8" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Sun icon for Light theme mode.
pub static SUN: Icon = Icon {
    name: "rain-sun",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.8" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M8 2.1V3.4M8 12.6V13.9M2.1 8H3.4M12.6 8H13.9M3.8 3.8L4.7 4.7M11.3 11.3L12.2 12.2M12.2 3.8L11.3 4.7M4.7 11.3L3.8 12.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" fill="none"/>"#,
};

/// Crescent moon icon for Dark theme mode.
pub static MOON: Icon = Icon {
    name: "rain-moon",
    view: 16.0,
    body: r#"<path d="M12.8 9.8A5.2 5.2 0 1 1 6.2 3.2A4.1 4.1 0 0 0 12.8 9.8Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Monitor icon for System theme mode.
pub static MONITOR: Icon = Icon {
    name: "rain-monitor",
    view: 16.0,
    body: r#"<rect x="2" y="2.8" width="12" height="8" rx="1.5" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M5.6 13.2H10.4M8 10.8V13.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};
