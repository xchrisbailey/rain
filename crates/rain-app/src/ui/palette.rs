//! `Cmd+K` Quick Switcher & Command Palette modal overlay backed by server FTS5 search.

use std::collections::HashSet;
use std::time::Instant;

use rain_core::{
    CellRef, PageExportFormat, PagePath, SearchHit, SpreadsheetPath, ThemePreset, VaultItemPath,
};
use rune::{
    El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text,
    text_input,
};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// State for the `Cmd+K` Quick Switcher & Command Palette.
#[derive(Clone, Debug)]
pub struct PaletteState {
    pub query: TextEdit,
    pub hits: Vec<SearchHit>,
    pub selected: usize,
    pub indexing: bool,
    pub search_generation: u64,
    pub search_pending: bool,
    pub next_refresh: Option<Instant>,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            query: TextEdit::new(""),
            hits: Vec::new(),
            selected: 0,
            indexing: false,
            search_generation: 0,
            search_pending: false,
            next_refresh: None,
        }
    }
}

/// Quick actions surfaced in the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    ViewHome,
    OpenDailyNote,
    NewPage,
    NewFromTemplate,
    ClipWebPage,
    QuickCapture,
    ImportMarkdownFolder,
    NewSpreadsheet,
    ImportFile,
    ExportSpreadsheet,
    ExportPageHtml,
    ExportPagePdf,
    NewFolder,
    MovePage,
    TogglePinPage,
    ViewTodos,
    ViewCalendar,
    ViewTrash,
    OpenHistory,
    OpenGraph,
    OpenLocalGraph,
    OpenViews,
    CalendarSettings,
    SyncCalendars,
    ToggleSidebar,
    ToggleSplitView,
    OpenInSplit,
    SwapSplitPanes,
    ToggleBacklinks,
    OpenOutline,
    TogglePageProperties,
    ToggleTheme,
    ThemeAtelier,
    ThemeSunshower,
    ThemeCloudberry,
    ThemeGreenhouse,
    OpenSettings,
    ConnectDevice,
    RevealVault,
}

impl PaletteAction {
    pub const ALL: &'static [Self] = &[
        Self::ViewHome,
        Self::OpenDailyNote,
        Self::NewPage,
        Self::NewFromTemplate,
        Self::ClipWebPage,
        Self::QuickCapture,
        Self::ImportMarkdownFolder,
        Self::NewSpreadsheet,
        Self::ImportFile,
        Self::ExportSpreadsheet,
        Self::ExportPageHtml,
        Self::ExportPagePdf,
        Self::NewFolder,
        Self::MovePage,
        Self::TogglePinPage,
        Self::ViewTodos,
        Self::ViewCalendar,
        Self::ViewTrash,
        Self::OpenHistory,
        Self::OpenGraph,
        Self::OpenLocalGraph,
        Self::OpenViews,
        Self::CalendarSettings,
        Self::SyncCalendars,
        Self::ToggleSidebar,
        Self::ToggleSplitView,
        Self::OpenInSplit,
        Self::SwapSplitPanes,
        Self::ToggleBacklinks,
        Self::OpenOutline,
        Self::TogglePageProperties,
        Self::ToggleTheme,
        Self::ThemeAtelier,
        Self::ThemeSunshower,
        Self::ThemeCloudberry,
        Self::ThemeGreenhouse,
        Self::OpenSettings,
        Self::ConnectDevice,
        Self::RevealVault,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ViewHome => "Go to Home",
            Self::OpenDailyNote => "Open Today's Daily Note",
            Self::NewPage => "New Page",
            Self::NewFromTemplate => "New Page from Template...",
            Self::ClipWebPage => "Clip Web Page...",
            Self::QuickCapture => "Quick Capture...",
            Self::ImportMarkdownFolder => "Import Markdown / Obsidian Folder...",
            Self::NewSpreadsheet => "New Spreadsheet",
            Self::ImportFile => "Import Spreadsheet...",
            Self::ExportSpreadsheet => "Export Spreadsheet...",
            Self::ExportPageHtml => "Export Page as HTML...",
            Self::ExportPagePdf => "Export Page as PDF...",
            Self::NewFolder => "New Folder...",
            Self::MovePage => "Move Page to Folder...",
            Self::TogglePinPage => "Pin / Unpin Current Page",
            Self::ViewTodos => "View All Todos",
            Self::ViewCalendar => "View Calendar",
            Self::ViewTrash => "View Trash",
            Self::OpenHistory => "Activity & Version History...",
            Self::OpenGraph => "Open Knowledge Graph",
            Self::OpenLocalGraph => "Open Local Graph for Current Page",
            Self::OpenViews => "Open Database Views",
            Self::CalendarSettings => "Calendar Settings...",
            Self::SyncCalendars => "Sync Calendars",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::ToggleSplitView => "Toggle Split View",
            Self::OpenInSplit => "Open in Split View",
            Self::SwapSplitPanes => "Swap Split Panes",
            Self::ToggleBacklinks => "Toggle Backlinks",
            Self::OpenOutline => "Show Page Outline",
            Self::TogglePageProperties => "Toggle Page Properties",
            Self::ToggleTheme => "Cycle Light / Dark",
            Self::ThemeAtelier => "Theme: Atelier (Studio)",
            Self::ThemeSunshower => "Theme: Sunshower Glass",
            Self::ThemeCloudberry => "Theme: Cloudberry Plush",
            Self::ThemeGreenhouse => "Theme: Prism Greenhouse",
            Self::OpenSettings => "Open Settings...",
            Self::ConnectDevice => "Connect Device...",
            Self::RevealVault => "Reveal Vault in Finder",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::ViewHome => "⌘0",
            Self::OpenDailyNote => "⌘D",
            Self::NewPage => "⌘N",
            Self::NewFromTemplate => "",
            Self::ClipWebPage => "⌘⇧U",
            Self::QuickCapture => "⌘⇧N",
            Self::ImportMarkdownFolder => "",
            Self::NewSpreadsheet => "",
            Self::ImportFile => "⌘⇧I",
            Self::ExportSpreadsheet => "⌘⇧E",
            Self::ExportPageHtml => "",
            Self::ExportPagePdf => "",
            Self::NewFolder => "",
            Self::MovePage => "",
            Self::TogglePinPage => "",
            Self::ViewTodos => "⌘2",
            Self::ViewCalendar => "⌘3",
            Self::ViewTrash => "⌘4",
            Self::OpenHistory => "⌘⇧H",
            Self::OpenGraph => "⌘⇧G",
            Self::OpenLocalGraph => "",
            Self::OpenViews => "⌘⇧V",
            Self::CalendarSettings => "",
            Self::SyncCalendars => "",
            Self::ToggleSidebar => "",
            Self::ToggleSplitView => "⌘\\",
            Self::OpenInSplit => "",
            Self::SwapSplitPanes => "",
            Self::ToggleBacklinks => "⌘⇧B",
            Self::OpenOutline => "",
            Self::TogglePageProperties => "",
            Self::ToggleTheme => "",
            Self::ThemeAtelier => "",
            Self::ThemeSunshower => "",
            Self::ThemeCloudberry => "",
            Self::ThemeGreenhouse => "",
            Self::OpenSettings => "⌘,",
            Self::ConnectDevice => "⌘⇧P",
            Self::RevealVault => "",
        }
    }
}

/// Unified entry shown in the palette list.
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteEntry {
    Hit(SearchHit),
    TagFilter(String),
    CreatePage(String),
    CreateSpreadsheet(String),
    Action(PaletteAction),
}

/// Folds duplicate Spreadsheet hits for the same Sheet and cell into one entry.
#[must_use]
pub(crate) fn dedupe_hits(hits: Vec<SearchHit>) -> Vec<SearchHit> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        if let SearchHit::Spreadsheet(sheet) = &hit
            && !seen.insert((sheet.path.clone(), sheet.sheet.clone(), sheet.cell.clone()))
        {
            continue;
        }
        out.push(hit);
    }
    out
}

/// Builds the ordered list of palette entries for the current query and FTS5 hits.
#[must_use]
pub fn build_entries(state: &RainApp) -> Vec<PaletteEntry> {
    let query = state.palette.query.text.trim();
    let q_lower = query.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut seen_sheets = HashSet::new();

    let tag_prefix = query.strip_prefix('#').map(str::to_ascii_lowercase);
    let tag_mode = tag_prefix.is_some();
    for tag in &state.tags {
        let name_lower = tag.tag.to_ascii_lowercase();
        let matches = match &tag_prefix {
            Some(prefix) => {
                prefix.is_empty() || name_lower.starts_with(prefix) || name_lower.contains(prefix)
            }
            None => {
                !q_lower.is_empty() && (name_lower == q_lower || name_lower.starts_with(&q_lower))
            }
        };
        if matches {
            out.push(PaletteEntry::TagFilter(tag.tag.clone()));
        }
    }

    if !tag_mode {
        for hit in &state.palette.hits {
            if let SearchHit::Spreadsheet(sheet) = hit
                && !seen_sheets.insert((
                    sheet.path.clone(),
                    sheet.sheet.clone(),
                    sheet.cell.clone(),
                ))
            {
                continue;
            }
            out.push(PaletteEntry::Hit(hit.clone()));
        }

        if !query.is_empty() {
            let exact_page = state.pages.iter().any(|p| {
                p.title.to_ascii_lowercase() == q_lower
                    || p.path.file_stem().eq_ignore_ascii_case(query)
                    || p.path.as_str().eq_ignore_ascii_case(query)
            });
            let exact_sheet = state.spreadsheets.iter().any(|s| {
                s.path.file_stem().eq_ignore_ascii_case(query)
                    || s.path.as_str().eq_ignore_ascii_case(query)
                    || s.path
                        .as_str()
                        .eq_ignore_ascii_case(&format!("{query}.sheet"))
            });
            if !exact_page && !exact_sheet {
                if q_lower.ends_with(".sheet") {
                    out.push(PaletteEntry::CreateSpreadsheet(query.to_owned()));
                } else {
                    out.push(PaletteEntry::CreatePage(query.to_owned()));
                }
            }
        }
    }

    for action in PaletteAction::ALL {
        if *action == PaletteAction::ExportSpreadsheet && !state.export_applicable() {
            continue;
        }
        if *action == PaletteAction::SwapSplitPanes && !state.split_pane.open {
            continue;
        }
        if matches!(
            action,
            PaletteAction::ExportPageHtml | PaletteAction::ExportPagePdf
        ) && !state.page_export_applicable()
        {
            continue;
        }
        if q_lower.is_empty() || action.label().to_ascii_lowercase().contains(&q_lower) {
            out.push(PaletteEntry::Action(*action));
        }
    }

    out
}

/// Executes the currently selected palette entry and closes the palette.
pub fn execute_selected(app: &mut RainApp) -> bool {
    let entries = build_entries(app);
    if entries.is_empty() {
        return false;
    }
    let idx = app.palette.selected.min(entries.len() - 1);
    let entry = entries[idx].clone();
    execute_entry(app, entry);
    true
}

/// Executes a specific [`PaletteEntry`] and closes the palette.
pub fn execute_entry(app: &mut RainApp, entry: PaletteEntry) {
    app.palette_open = false;
    app.palette.query.clear();
    app.palette.selected = 0;
    app.palette.indexing = false;
    app.palette.search_pending = false;
    app.palette.next_refresh = None;
    match entry {
        PaletteEntry::Hit(hit) => match hit {
            SearchHit::Page(hit) => {
                app.open_page(hit.path.as_str());
            }
            SearchHit::Spreadsheet(hit) => {
                let cell = CellRef::parse_a1(&hit.cell).ok();
                app.open_spreadsheet_at(hit.path, Some(&hit.sheet), cell);
            }
        },
        PaletteEntry::TagFilter(tag) => {
            app.set_tag_filter(Some(tag));
        }
        PaletteEntry::CreatePage(title) => {
            if let Ok(path) = PagePath::normalize_with_extension(&title) {
                app.create_page(path, Some(title), None);
            }
        }
        PaletteEntry::CreateSpreadsheet(title) => {
            if let Ok(path) = SpreadsheetPath::normalize_with_extension(&title) {
                app.create_spreadsheet(path);
            }
        }
        PaletteEntry::Action(action) => match action {
            PaletteAction::ViewHome => app.open_home_view(),
            PaletteAction::OpenDailyNote => app.open_daily_note(None),
            PaletteAction::NewPage => app.create_untitled_page(),
            PaletteAction::NewFromTemplate => app.open_template_modal(),
            PaletteAction::ClipWebPage => app.open_clip_modal(),
            PaletteAction::QuickCapture => app.open_capture_modal(),
            PaletteAction::ImportMarkdownFolder => app.open_import_md_modal(),
            PaletteAction::NewSpreadsheet => app.create_untitled_spreadsheet(),
            PaletteAction::ImportFile => app.request_import(),
            PaletteAction::ExportSpreadsheet => {
                app.request_export();
            }
            PaletteAction::ExportPageHtml => {
                app.request_page_export(PageExportFormat::Html);
            }
            PaletteAction::ExportPagePdf => {
                app.request_page_export(PageExportFormat::Pdf);
            }
            PaletteAction::NewFolder => app.open_create_folder_modal(None),
            PaletteAction::MovePage => {
                let item = if let Some(doc) = app.doc.as_ref() {
                    Some(VaultItemPath::Page(doc.path.clone()))
                } else if app.active_view == crate::app::ActiveView::Spreadsheet {
                    app.spreadsheet.path.clone().map(VaultItemPath::Spreadsheet)
                } else {
                    None
                };
                if let Some(item) = item {
                    app.open_move_item_modal(item);
                }
            }
            PaletteAction::TogglePinPage => {
                let item = if let Some(doc) = app.doc.as_ref() {
                    Some(VaultItemPath::Page(doc.path.clone()))
                } else if app.active_view == crate::app::ActiveView::Spreadsheet {
                    app.spreadsheet.path.clone().map(VaultItemPath::Spreadsheet)
                } else {
                    None
                };
                if let Some(item) = item {
                    app.toggle_pin_item(&item);
                }
            }
            PaletteAction::ViewTodos => app.open_todos_view(),
            PaletteAction::ViewCalendar => app.open_calendar_view(),
            PaletteAction::ViewTrash => app.open_trash_view(),
            PaletteAction::OpenHistory => {
                app.open_history_modal(crate::app::HistoryModalTab::Activity);
            }
            PaletteAction::OpenGraph => app.open_graph_view(false),
            PaletteAction::OpenLocalGraph => app.open_graph_view(true),
            PaletteAction::OpenViews => app.open_database_views(),
            PaletteAction::CalendarSettings => app.open_calendar_modal(),
            PaletteAction::SyncCalendars => app.sync_calendar(),
            PaletteAction::ToggleSidebar => {
                let next = !app.sidebar_open;
                app.set_sidebar_open(next);
            }
            PaletteAction::ToggleSplitView => app.toggle_split_view(),
            PaletteAction::OpenInSplit => {
                if let Some(target) = app.active_primary_target() {
                    app.open_in_split(target);
                } else {
                    app.toggle_split_view();
                }
            }
            PaletteAction::SwapSplitPanes => app.swap_split_pane(),
            PaletteAction::ToggleBacklinks => app.toggle_backlinks(),
            PaletteAction::OpenOutline => app.open_outline_panel(),
            PaletteAction::TogglePageProperties => app.toggle_properties_inspector(),
            PaletteAction::ToggleTheme => app.cycle_theme(),
            PaletteAction::ThemeAtelier => app.set_theme_preset(ThemePreset::Atelier),
            PaletteAction::ThemeSunshower => app.set_theme_preset(ThemePreset::Sunshower),
            PaletteAction::ThemeCloudberry => app.set_theme_preset(ThemePreset::Cloudberry),
            PaletteAction::ThemeGreenhouse => app.set_theme_preset(ThemePreset::Greenhouse),
            PaletteAction::OpenSettings => app.open_settings_modal(),
            PaletteAction::ConnectDevice => app.open_pair_modal(),
            PaletteAction::RevealVault => app.reveal_vault_in_finder(),
        },
    }
}

fn handle_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let count = build_entries(app).len();
    match ev.key {
        Key::Escape => {
            app.palette_open = false;
            true
        }
        Key::Down if count > 0 => {
            app.palette.selected = (app.palette.selected + 1) % count;
            true
        }
        Key::Up if count > 0 => {
            app.palette.selected = if app.palette.selected == 0 {
                count - 1
            } else {
                app.palette.selected - 1
            };
            true
        }
        Key::Enter => execute_selected(app),
        _ => false,
    }
}

/// Renders the `Cmd+K` Quick Switcher & Command Palette overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let body_style = palette.ui_font(13.5, 450.0);
    let title_style = palette.ui_font(13.5, 600.0);
    let snippet_style = palette.ui_font(11.5, 400.0);
    let kbd_style = TextStyle::new(11.0, 500.0).family(Family::Mono);

    let entries = build_entries(state);
    let selected = if entries.is_empty() {
        0
    } else {
        state.palette.selected.min(entries.len() - 1)
    };

    let input = palette
        .style_well(
            text_input(&state.palette.query, body_style)
                .key("palette-input")
                .label("Search pages, spreadsheets or run a command")
                .w_full()
                .px(12.0)
                .py(10.0),
        )
        .color(palette.fg)
        .placeholder(
            "Search pages, spreadsheets or run a command...",
            palette.fg_subtle,
        )
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit(|app: &mut RainApp| &mut app.palette.query)
        .on_input_change(|app: &mut RainApp, _tx| {
            app.palette.selected = 0;
            app.refresh_palette_search();
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            execute_selected(app);
        })
        .on_input_key(handle_key);

    let mut list = col()
        .key("palette-list")
        .role("listbox")
        .w_full()
        .max_h(340.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());

    if entries.is_empty() {
        list = list.child(
            el().key("palette-empty")
                .w_full()
                .py(16.0)
                .center()
                .child(text("No matches").font(body_style).color(palette.fg_subtle)),
        );
    } else {
        for (i, entry) in entries.into_iter().enumerate() {
            let is_sel = i == selected;
            let e_clone = entry.clone();
            let mut item_row = palette
                .style_nav_item(
                    row()
                        .key(format!("palette-entry-{i}"))
                        .role("option")
                        .w_full()
                        .min_w(0.0)
                        .px(10.0)
                        .py(7.0)
                        .gap(8.0)
                        .justify_between()
                        .center_y(),
                    is_sel,
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    execute_entry(app, e_clone.clone());
                });

            match entry {
                PaletteEntry::Hit(hit) => match hit {
                    SearchHit::Page(hit) => {
                        let mut left = col().grow(1.0).min_w(0.0).gap(1.0).child(
                            el().w_full().clip_x().child(
                                text(hit.title.clone())
                                    .font(if is_sel { title_style } else { body_style })
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        );
                        if !hit.snippet.is_empty() {
                            left = left.child(
                                el().w_full().clip_x().child(
                                    text(hit.snippet.clone())
                                        .font(snippet_style)
                                        .color(palette.fg_subtle)
                                        .truncate(),
                                ),
                            );
                        }
                        item_row = item_row
                            .child(icon(&icons::FILE_TEXT, 13.0).color(palette.fg_muted))
                            .child(left)
                            .child(
                                text(hit.path.as_str().to_owned())
                                    .font(kbd_style)
                                    .color(palette.fg_subtle),
                            );
                    }
                    SearchHit::Spreadsheet(hit) => {
                        let mut left = col().grow(1.0).min_w(0.0).gap(1.0).child(
                            row()
                                .w_full()
                                .min_w(0.0)
                                .gap(6.0)
                                .center_y()
                                .child(
                                    el().key(format!("palette-hit-sheet-badge-{i}"))
                                        .px(5.0)
                                        .py(1.0)
                                        .radius(4.0)
                                        .fill(palette.accent_soft)
                                        .shrink()
                                        .child(
                                            text("Sheet")
                                                .font(
                                                    TextStyle::new(10.0, 640.0)
                                                        .family(Family::Sans),
                                                )
                                                .color(palette.accent),
                                        ),
                                )
                                .child(
                                    el().grow(1.0).min_w(0.0).clip_x().child(
                                        text(hit.title.clone())
                                            .font(if is_sel { title_style } else { body_style })
                                            .color(palette.fg)
                                            .truncate(),
                                    ),
                                ),
                        );
                        if !hit.row.is_empty() {
                            left = left.child(
                                el().w_full().clip_x().child(
                                    text(hit.row.clone())
                                        .font(snippet_style)
                                        .color(palette.fg_muted)
                                        .truncate(),
                                ),
                            );
                        }
                        item_row = item_row
                            .child(icon(&icons::SHEET, 13.0).color(palette.accent))
                            .child(left)
                            .child(
                                el().px(5.0)
                                    .py(1.0)
                                    .radius(4.0)
                                    .fill(palette.well)
                                    .border(1.0, palette.border)
                                    .child(
                                        text(format!("{}!{}", hit.sheet, hit.cell))
                                            .font(kbd_style)
                                            .color(palette.fg_muted),
                                    ),
                            );
                    }
                },
                PaletteEntry::TagFilter(tag) => {
                    item_row = item_row
                        .child(
                            el().w(24.0)
                                .center()
                                .child(text("#").font(title_style).color(palette.accent)),
                        )
                        .child(
                            el().grow(1.0).min_w(0.0).clip_x().child(
                                text(format!("Filter pages by #{tag}"))
                                    .font(if is_sel { title_style } else { body_style })
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        )
                        .child(
                            el().px(5.0)
                                .py(1.0)
                                .radius(4.0)
                                .fill(palette.accent_soft)
                                .shrink()
                                .child(text("Tag").font(kbd_style).color(palette.accent)),
                        );
                }
                PaletteEntry::CreatePage(name) => {
                    item_row = item_row
                        .child(icon(&icons::FILE_TEXT, 13.0).color(palette.accent))
                        .child(
                            text(format!("Create page \"{name}\""))
                                .font(title_style)
                                .color(palette.accent),
                        );
                }
                PaletteEntry::CreateSpreadsheet(name) => {
                    item_row = item_row
                        .child(icon(&icons::SHEET, 13.0).color(palette.accent))
                        .child(
                            text(format!("Create spreadsheet \"{name}\""))
                                .font(title_style)
                                .color(palette.accent),
                        );
                }
                PaletteEntry::Action(action) => {
                    item_row = item_row.child(
                        text(action.label())
                            .font(if is_sel { title_style } else { body_style })
                            .color(palette.fg),
                    );
                    let hint = action.hint();
                    if !hint.is_empty() {
                        item_row = item_row.child(
                            el().px(5.0)
                                .py(1.0)
                                .radius(4.0)
                                .fill(palette.well)
                                .border(1.0, palette.border)
                                .child(text(hint).font(kbd_style).color(palette.fg_muted)),
                        );
                    }
                }
            }
            list = list.child(item_row);
        }
    }

    let mut dialog = palette
        .style_modal(
            col()
                .key("palette-modal")
                .role("dialog")
                .label("Quick Switcher")
                .w(560.0)
                .max_h(480.0)
                .padding(14.0)
                .gap(10.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.palette_open = false;
        })
        .on_key(handle_key)
        .child(input);
    if state.palette.indexing {
        dialog = dialog.child(
            row()
                .key("palette-indexing")
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::CLOCK, 12.0).color(palette.accent))
                .child(
                    text("Indexing Spreadsheets... results refresh as they are found")
                        .font(snippet_style)
                        .color(palette.accent)
                        .truncate(),
                ),
        );
    }
    dialog = dialog.child(list);

    el().key("palette-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
