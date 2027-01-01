//! Monoline SVG vector icons for Rain's desktop chrome.
//!
//! All stroked paths explicitly specify `fill="none"` so Rune's SVG renderer keeps them
//! crisp at 1x and 2x across Light and Dark palettes.

use rune::Icon;

/// Rain brand mark: a teardrop hovering above an open book (`viewBox 0 0 20 20`).
pub static RAIN_MARK: Icon = Icon {
    name: "rain-mark",
    view: 20.0,
    body: r#"<path d="M10 2.1C10 2.1 13.1 5.6 13.1 7.6A3.1 3.1 0 0 1 6.9 7.6C6.9 5.6 10 2.1 10 2.1Z" fill="currentColor"/><path d="M2.6 12.2C5.2 11.4 7.7 12.2 10 14.2C12.3 12.2 14.8 11.4 17.4 12.2V16.6C14.8 15.8 12.3 16.5 10 18.1C7.7 16.5 5.2 15.8 2.6 16.6Z" stroke="currentColor" stroke-width="1.45" stroke-linejoin="round" fill="none"/><path d="M10 14.2V18.0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" fill="none"/>"#,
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

/// Split View glyph: two side-by-side panes.
pub static SPLIT_VIEW: Icon = Icon {
    name: "rain-split-view",
    view: 16.0,
    body: r#"<rect x="2" y="2.25" width="12" height="11.5" rx="2" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M8 2.25V13.75" stroke="currentColor" stroke-width="1.3" fill="none"/>"#,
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

/// Knowledge Graph network icon: three connected nodes.
pub static GRAPH: Icon = Icon {
    name: "rain-graph",
    view: 16.0,
    body: r#"<circle cx="8" cy="3.6" r="1.9" stroke="currentColor" stroke-width="1.3" fill="none"/><circle cx="3.8" cy="11.7" r="1.9" stroke="currentColor" stroke-width="1.3" fill="none"/><circle cx="12.2" cy="11.7" r="1.9" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M6.9 5.2L4.7 9.9M9.1 5.2L11.3 9.9M5.7 11.7H10.3" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" fill="none"/>"#,
};

/// Document page icon.
pub static FILE_TEXT: Icon = Icon {
    name: "rain-file-text",
    view: 16.0,
    body: r#"<path d="M4.2 2.25H9.3L12.5 5.45V12.5C12.5 13.2 11.95 13.75 11.25 13.75H4.2C3.5 13.75 2.95 13.2 2.95 12.5V3.5C2.95 2.8 3.5 2.25 4.2 2.25Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M9 2.4V5.6H12.2M5.4 8.5H10M5.4 11H8.4" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Spreadsheet grid icon.
pub static SHEET: Icon = Icon {
    name: "rain-sheet",
    view: 16.0,
    body: r#"<rect x="2" y="2.25" width="12" height="11.5" rx="2" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M2 6H14M2 9.75H14M6.4 2.25V13.75M10 2.25V13.75" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" fill="none"/>"#,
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

/// Briefcase icon for Work / project folders.
pub static BRIEFCASE: Icon = Icon {
    name: "rain-briefcase",
    view: 16.0,
    body: r#"<rect x="2" y="4.5" width="12" height="8.5" rx="1.6" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M5.5 4.5V3.4C5.5 2.75 6.05 2.25 6.7 2.25H9.3C9.95 2.25 10.5 2.75 10.5 3.4V4.5M2 8.2H14" stroke="currentColor" stroke-width="1.3" fill="none"/>"#,
};

/// Open book icon for Reading / Notes / Wiki folders.
pub static BOOK: Icon = Icon {
    name: "rain-book",
    view: 16.0,
    body: r#"<path d="M8 4.2C6.8 3.2 4.8 2.9 2.25 3.2V12.2C4.8 11.9 6.8 12.2 8 13.2C9.2 12.2 11.2 11.9 13.75 12.2V3.2C11.2 2.9 9.2 3.2 8 4.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M8 4.2V13.2" stroke="currentColor" stroke-width="1.3" fill="none"/>"#,
};

/// Sparkles icon for Ideas / AI / Highlights folders.
pub static SPARKLES: Icon = Icon {
    name: "rain-sparkles",
    view: 16.0,
    body: r#"<path d="M8 2.1L9.35 6.1L13.35 7.45L9.35 8.8L8 12.8L6.65 8.8L2.65 7.45L6.65 6.1L8 2.1Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M12.6 2.2V4.4M11.5 3.3H13.7" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" fill="none"/>"#,
};

/// Code brackets icon for Engineering / Dev folders.
pub static CODE: Icon = Icon {
    name: "rain-code",
    view: 16.0,
    body: r#"<path d="M5.6 4.5L2.25 8L5.6 11.5M10.4 4.5L13.75 8L10.4 11.5M8.9 3.1L7.1 12.9" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Home icon for Personal / Life folders.
pub static HOME: Icon = Icon {
    name: "rain-home",
    view: 16.0,
    body: r#"<path d="M2.4 7.3L8 2.5L13.6 7.3V12.6C13.6 13.2 13.1 13.7 12.5 13.7H3.5C2.9 13.7 2.4 13.2 2.4 12.6V7.3Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M6.2 13.7V9.4H9.8V13.7" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Star icon for Favorites / Priority folders.
pub static STAR: Icon = Icon {
    name: "rain-star",
    view: 16.0,
    body: r#"<path d="M8 2.2L9.8 5.9L13.85 6.45L10.9 9.25L11.6 13.3L8 11.35L4.4 13.3L5.1 9.25L2.15 6.45L6.2 5.9L8 2.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Heart icon for Health / Journal folders.
pub static HEART: Icon = Icon {
    name: "rain-heart",
    view: 16.0,
    body: r#"<path d="M8 13.2L3.2 8.4C1.9 7.1 1.9 4.9 3.3 3.6C4.6 2.4 6.6 2.6 8 4.1C9.4 2.6 11.4 2.4 12.7 3.6C14.1 4.9 14.1 7.1 12.8 8.4L8 13.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Bookmark icon for Reference / Saved folders.
pub static BOOKMARK: Icon = Icon {
    name: "rain-bookmark",
    view: 16.0,
    body: r#"<path d="M4 2.5H12V13.6L8 10.7L4 13.6V2.5Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Stacked layers icon for Archive / Resources folders.
pub static LAYERS: Icon = Icon {
    name: "rain-layers",
    view: 16.0,
    body: r#"<path d="M8 2.4L13.6 5.4L8 8.4L2.4 5.4L8 2.4Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M2.4 8L8 11L13.6 8M2.4 10.6L8 13.6L13.6 10.6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Compass icon for Travel / Explore folders.
pub static COMPASS: Icon = Icon {
    name: "rain-compass",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M10.4 5.6L9.1 9.1L5.6 10.4L6.9 6.9L10.4 5.6Z" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round" fill="none"/>"#,
};

/// Terminal prompt icon for Ops / Scripts folders.
pub static TERMINAL: Icon = Icon {
    name: "rain-terminal",
    view: 16.0,
    body: r#"<rect x="2" y="2.6" width="12" height="10.8" rx="1.8" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M4.6 6.1L6.9 8L4.6 9.9M8.2 10H11.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Move-to-folder icon for page move action.
pub static MOVE_FOLDER: Icon = Icon {
    name: "rain-move-folder",
    view: 16.0,
    body: r#"<path d="M2.25 4.2C2.25 3.5 2.8 2.95 3.5 2.95H6.3L7.7 4.55H12.5C13.2 4.55 13.75 5.1 13.75 5.8V11.8C13.75 12.5 13.2 13.05 12.5 13.05H3.5C2.8 13.05 2.25 12.5 2.25 11.8V4.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M6.2 8.9H10.4M8.7 7.1L10.5 8.9L8.7 10.7" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Sliders / edit icon for folder customization.
pub static SLIDERS: Icon = Icon {
    name: "rain-sliders",
    view: 16.0,
    body: r#"<path d="M2.5 4.8H6.2M8.8 4.8H13.5M2.5 11.2H7.2M9.8 11.2H13.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/><circle cx="7.5" cy="4.8" r="1.4" stroke="currentColor" stroke-width="1.3" fill="none"/><circle cx="8.5" cy="11.2" r="1.4" stroke="currentColor" stroke-width="1.3" fill="none"/>"#,
};

/// Monoline thumbtack outline icon for pinning pages.
pub static PIN: Icon = Icon {
    name: "rain-pin",
    view: 16.0,
    body: r#"<path d="M6.2 2.4H9.8L9.4 6.2L11.8 8.3V9.5H4.2V8.3L6.6 6.2L6.2 2.4Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M8 9.5V13.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

/// Filled thumbtack icon indicating a pinned page.
pub static PIN_FILLED: Icon = Icon {
    name: "rain-pin-filled",
    view: 16.0,
    body: r#"<path d="M5.7 2.2H10.3L9.8 6.0L12.1 8.1V9.7H8.65V13.7C8.65 14.05 8.36 14.35 8 14.35C7.64 14.35 7.35 14.05 7.35 13.7V9.7H3.9V8.1L6.2 6.0L5.7 2.2Z" fill="currentColor"/>"#,
};

/// Calendar icon for Schedule card and Calendar agenda view.
pub static CALENDAR: Icon = Icon {
    name: "rain-calendar",
    view: 16.0,
    body: r#"<rect x="2.25" y="3.25" width="11.5" height="10.5" rx="2" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M2.25 6.6H13.75M5.3 2V4.3M10.7 2V4.3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

/// Sunrise-over-horizon icon for Today / Daily Note navigation.
pub static TODAY: Icon = Icon {
    name: "rain-today",
    view: 16.0,
    body: r#"<path d="M2.25 11.75H13.75" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/><path d="M4.6 11.75A3.4 3.4 0 0 1 11.4 11.75" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/><path d="M8 3.25V5.1M3.6 6.2L4.9 7.5M12.4 6.2L11.1 7.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

/// Horizontal ellipsis icon (`⋯`) for row overflow menus.
pub static MORE_HORIZONTAL: Icon = Icon {
    name: "rain-more-horizontal",
    view: 16.0,
    body: r#"<circle cx="3.75" cy="8" r="1.15" fill="currentColor"/><circle cx="8" cy="8" r="1.15" fill="currentColor"/><circle cx="12.25" cy="8" r="1.15" fill="currentColor"/>"#,
};

/// Circular refresh arrow icon for calendar sync.
pub static REFRESH: Icon = Icon {
    name: "rain-refresh",
    view: 16.0,
    body: r#"<path d="M13 8A5 5 0 1 1 11.45 4.4L13 5.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M13 2.9V5.8H10.1" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Curated folder icon picker catalog: `(slug, label, icon)`.
pub const FOLDER_ICONS: &[(&str, &str, &Icon)] = &[
    ("folder", "Folder", &FOLDER),
    ("briefcase", "Work", &BRIEFCASE),
    ("book", "Notes", &BOOK),
    ("sparkles", "Ideas", &SPARKLES),
    ("code", "Code", &CODE),
    ("home", "Personal", &HOME),
    ("star", "Starred", &STAR),
    ("heart", "Health", &HEART),
    ("bookmark", "Saved", &BOOKMARK),
    ("layers", "Archive", &LAYERS),
    ("compass", "Explore", &COMPASS),
    ("terminal", "Terminal", &TERMINAL),
];

/// Resolves a stored folder icon slug to a [`Icon`], defaulting to [`FOLDER`].
#[must_use]
pub fn folder_icon_by_slug(slug: Option<&str>) -> &'static Icon {
    let Some(s) = slug else {
        return &FOLDER;
    };
    FOLDER_ICONS
        .iter()
        .find(|(k, _, _)| *k == s)
        .map_or(&FOLDER, |(_, _, ic)| *ic)
}

/// Info glyph for Note callouts.
pub static INFO: Icon = Icon {
    name: "rain-info",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M8 7.3V11.2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" fill="none"/><circle cx="8" cy="5.1" r="0.75" fill="currentColor"/>"#,
};

/// Lightbulb glyph for Tip callouts.
pub static LIGHTBULB: Icon = Icon {
    name: "rain-lightbulb",
    view: 16.0,
    body: r#"<path d="M6.2 9.7C5.1 8.8 4.5 7.7 4.5 6.3A3.5 3.5 0 0 1 11.5 6.3C11.5 7.7 10.9 8.8 9.8 9.7L9.4 11.1H6.6L6.2 9.7Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M6.8 13H9.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

/// Four-point sparkle glyph for Important callouts.
pub static SPARK: Icon = Icon {
    name: "rain-spark",
    view: 16.0,
    body: r#"<path d="M8 2.4L9.35 6.65L13.6 8L9.35 9.35L8 13.6L6.65 9.35L2.4 8L6.65 6.65L8 2.4Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"#,
};

/// Warning triangle glyph for Warning callouts.
pub static WARNING_TRIANGLE: Icon = Icon {
    name: "rain-warning-triangle",
    view: 16.0,
    body: r#"<path d="M8 2.8L13.5 12.5H2.5L8 2.8Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M8 6.3V9.3" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" fill="none"/><circle cx="8" cy="11.1" r="0.7" fill="currentColor"/>"#,
};

/// Octagon alert glyph for Caution callouts.
pub static STOP_OCTAGON: Icon = Icon {
    name: "rain-stop-octagon",
    view: 16.0,
    body: r#"<path d="M5.5 2.5H10.5L13.5 5.5V10.5L10.5 13.5H5.5L2.5 10.5V5.5L5.5 2.5Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/><path d="M8 5.3V8.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" fill="none"/><circle cx="8" cy="10.6" r="0.7" fill="currentColor"/>"#,
};
