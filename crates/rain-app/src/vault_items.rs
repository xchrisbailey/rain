//! Shared Vault Item lookup, recents, pins, and badge styling for Pages and Spreadsheets.

use std::collections::{BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use rain_core::{PageSummary, SpreadsheetSummary, VaultItemPath};
use rune::{Color, Icon};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Title, folder and metadata common to a Page or Spreadsheet row.
#[derive(Clone, Debug)]
pub struct VaultItemInfo {
    pub item: VaultItemPath,
    pub title: String,
    pub folder: Option<String>,
    pub open_todos: usize,
    pub updated_at: Option<DateTime<Utc>>,
}

impl VaultItemInfo {
    #[must_use]
    pub fn from_page(page: &PageSummary) -> Self {
        Self {
            item: VaultItemPath::Page(page.path.clone()),
            title: page.title.clone(),
            folder: page.path.folder().map(str::to_owned),
            open_todos: page.open_todos,
            updated_at: page.updated_at.as_deref().and_then(parse_time),
        }
    }

    #[must_use]
    pub fn from_spreadsheet(sheet: &SpreadsheetSummary) -> Self {
        Self {
            item: VaultItemPath::Spreadsheet(sheet.path.clone()),
            title: sheet.path.file_stem().to_owned(),
            folder: sheet.path.folder().map(str::to_owned),
            open_todos: 0,
            updated_at: None,
        }
    }

    #[must_use]
    pub fn icon(&self) -> &'static Icon {
        match self.item {
            VaultItemPath::Page(_) => &icons::FILE_TEXT,
            VaultItemPath::Spreadsheet(_) => &icons::SHEET,
        }
    }

    #[must_use]
    pub fn is_spreadsheet(&self) -> bool {
        self.item.is_spreadsheet()
    }
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Looks up a cached Page or Spreadsheet by its typed vault path.
#[must_use]
pub fn item_info(state: &RainApp, item: &VaultItemPath) -> Option<VaultItemInfo> {
    match item {
        VaultItemPath::Page(path) => state
            .pages
            .iter()
            .find(|p| p.path == *path)
            .map(VaultItemInfo::from_page),
        VaultItemPath::Spreadsheet(path) => state
            .spreadsheets
            .iter()
            .find(|s| s.path == *path)
            .map(VaultItemInfo::from_spreadsheet),
    }
}

/// Saved pinned paths resolved to existing cached items, in pin order.
#[must_use]
pub fn pinned_items(state: &RainApp) -> Vec<VaultItemInfo> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in &state.pinned_pages {
        if !seen.insert(raw.clone()) {
            continue;
        }
        if let Some(item) = VaultItemPath::parse(raw)
            && let Some(info) = item_info(state, &item)
        {
            out.push(info);
        }
    }
    out
}

/// Recent Vault Items across both kinds: saved recent opens first, then Pages by
/// updated time, then remaining Spreadsheets by path.
#[must_use]
pub fn recent_items(state: &RainApp, limit: usize) -> Vec<VaultItemInfo> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in &state.recent_items {
        if out.len() >= limit {
            break;
        }
        if !seen.insert(raw.clone()) {
            continue;
        }
        if let Some(item) = VaultItemPath::parse(raw)
            && let Some(info) = item_info(state, &item)
        {
            out.push(info);
        }
    }
    // Runs on every view, so sort only the Pages that can still fit.
    let wanted = limit - out.len();
    if wanted == 0 {
        return out;
    }
    let newest_first = |a: &&PageSummary, b: &&PageSummary| {
        b.updated_at
            .as_deref()
            .cmp(&a.updated_at.as_deref())
            .then_with(|| a.path.cmp(&b.path))
    };
    let mut pages: Vec<&PageSummary> = state
        .pages
        .iter()
        .filter(|p| !seen.contains(p.path.as_str()))
        .collect();
    if pages.len() > wanted {
        pages.select_nth_unstable_by(wanted - 1, newest_first);
        pages.truncate(wanted);
    }
    pages.sort_by(newest_first);
    for page in pages {
        if out.len() >= limit {
            break;
        }
        if seen.insert(page.path.as_str().to_owned()) {
            out.push(VaultItemInfo::from_page(page));
        }
    }
    let mut sheets: Vec<&SpreadsheetSummary> = state
        .spreadsheets
        .iter()
        .filter(|s| !seen.contains(s.path.as_str()))
        .collect();
    sheets.sort_by(|a, b| a.path.cmp(&b.path));
    for sheet in sheets {
        if out.len() >= limit {
            break;
        }
        if seen.insert(sheet.path.as_str().to_owned()) {
            out.push(VaultItemInfo::from_spreadsheet(sheet));
        }
    }
    out
}

/// Badge colors and glyph for a Vault Item tile (folder color for Pages, own icon for Sheets).
#[must_use]
pub fn item_badge(
    state: &RainApp,
    palette: &ThemePalette,
    info: &VaultItemInfo,
) -> (Color, Color, &'static Icon) {
    if info.is_spreadsheet() {
        if let Some(folder) = info.folder.as_deref() {
            let meta = state.folders.iter().find(|f| f.path.as_str() == folder);
            let (fg, bg) = palette.folder_color(meta.and_then(|m| m.color.as_deref()));
            return (fg, bg, &icons::SHEET);
        }
        return (palette.accent, palette.accent_soft, &icons::SHEET);
    }
    if let Some(folder) = info.folder.as_deref() {
        let meta = state.folders.iter().find(|f| f.path.as_str() == folder);
        let (fg, bg) = palette.folder_color(meta.and_then(|m| m.color.as_deref()));
        let ic = icons::folder_icon_by_slug(meta.and_then(|m| m.icon.as_deref()));
        (fg, bg, ic)
    } else {
        (palette.fg_muted, palette.well, &icons::FILE_TEXT)
    }
}

/// Counts Pages and Spreadsheets inside a folder prefix (including descendants).
#[must_use]
pub fn folder_counts(state: &RainApp, folder: &str) -> (usize, usize) {
    let prefix = format!("{folder}/");
    let pages = state
        .pages
        .iter()
        .filter(|p| p.path.as_str().starts_with(&prefix))
        .count();
    let sheets = state
        .spreadsheets
        .iter()
        .filter(|s| s.path.as_str().starts_with(&prefix))
        .count();
    (pages, sheets)
}
