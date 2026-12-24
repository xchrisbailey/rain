//! `Cmd+K` Quick Switcher & Command Palette modal overlay backed by server FTS5 search.

use rain_core::{PagePath, SearchHit, ThemePreset};
use rune::{
    El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;

/// State for the `Cmd+K` Quick Switcher & Command Palette.
#[derive(Clone, Debug)]
pub struct PaletteState {
    pub query: TextEdit,
    pub hits: Vec<SearchHit>,
    pub selected: usize,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            query: TextEdit::new(""),
            hits: Vec::new(),
            selected: 0,
        }
    }
}

/// Quick actions surfaced in the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    ViewHome,
    NewPage,
    NewFolder,
    MovePage,
    TogglePinPage,
    ViewTodos,
    ViewCalendar,
    CalendarSettings,
    SyncCalendars,
    ToggleSidebar,
    ToggleBacklinks,
    ToggleTheme,
    ThemeAtelier,
    ThemeSunshower,
    ThemeCloudberry,
    ThemeGreenhouse,
    ConnectDevice,
    RevealVault,
}

impl PaletteAction {
    pub const ALL: &'static [Self] = &[
        Self::ViewHome,
        Self::NewPage,
        Self::NewFolder,
        Self::MovePage,
        Self::TogglePinPage,
        Self::ViewTodos,
        Self::ViewCalendar,
        Self::CalendarSettings,
        Self::SyncCalendars,
        Self::ToggleSidebar,
        Self::ToggleBacklinks,
        Self::ToggleTheme,
        Self::ThemeAtelier,
        Self::ThemeSunshower,
        Self::ThemeCloudberry,
        Self::ThemeGreenhouse,
        Self::ConnectDevice,
        Self::RevealVault,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ViewHome => "Go to Home",
            Self::NewPage => "New Page",
            Self::NewFolder => "New Folder...",
            Self::MovePage => "Move Page to Folder...",
            Self::TogglePinPage => "Pin / Unpin Current Page",
            Self::ViewTodos => "View All Todos",
            Self::ViewCalendar => "View Calendar",
            Self::CalendarSettings => "Calendar Settings...",
            Self::SyncCalendars => "Sync Calendars",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::ToggleBacklinks => "Toggle Backlinks",
            Self::ToggleTheme => "Cycle Light / Dark",
            Self::ThemeAtelier => "Theme: Atelier (Studio)",
            Self::ThemeSunshower => "Theme: Sunshower Glass",
            Self::ThemeCloudberry => "Theme: Cloudberry Plush",
            Self::ThemeGreenhouse => "Theme: Prism Greenhouse",
            Self::ConnectDevice => "Connect Device...",
            Self::RevealVault => "Reveal Vault in Finder",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::ViewHome => "⌘0",
            Self::NewPage => "⌘N",
            Self::NewFolder => "",
            Self::MovePage => "",
            Self::TogglePinPage => "",
            Self::ViewTodos => "⌘2",
            Self::ViewCalendar => "⌘3",
            Self::CalendarSettings => "",
            Self::SyncCalendars => "",
            Self::ToggleSidebar => "⌘\\",
            Self::ToggleBacklinks => "⌘⇧B",
            Self::ToggleTheme => "",
            Self::ThemeAtelier => "",
            Self::ThemeSunshower => "",
            Self::ThemeCloudberry => "",
            Self::ThemeGreenhouse => "",
            Self::ConnectDevice => "⌘⇧P",
            Self::RevealVault => "",
        }
    }
}

/// Unified entry shown in the palette list.
#[derive(Clone, Debug)]
pub enum PaletteEntry {
    Hit(SearchHit),
    CreatePage(String),
    Action(PaletteAction),
}

/// Builds the ordered list of palette entries for the current query and FTS5 hits.
#[must_use]
pub fn build_entries(state: &RainApp) -> Vec<PaletteEntry> {
    let query = state.palette.query.text.trim();
    let q_lower = query.to_ascii_lowercase();
    let mut out = Vec::new();

    for hit in &state.palette.hits {
        out.push(PaletteEntry::Hit(hit.clone()));
    }

    if !query.is_empty() {
        let exact_match = state.pages.iter().any(|p| {
            p.title.to_ascii_lowercase() == q_lower
                || p.path.file_stem().eq_ignore_ascii_case(query)
                || p.path.as_str().eq_ignore_ascii_case(query)
        });
        if !exact_match {
            out.push(PaletteEntry::CreatePage(query.to_owned()));
        }
    }

    for action in PaletteAction::ALL {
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
    match entry {
        PaletteEntry::Hit(hit) => match hit {
            SearchHit::Page(hit) => {
                app.open_page(hit.path.as_str());
            }
            SearchHit::Spreadsheet(hit) => {
                app.status_notice = Some(format!(
                    "{}!{} is in Spreadsheet {} (opening Spreadsheets comes later)",
                    hit.sheet, hit.cell, hit.path
                ));
            }
        },
        PaletteEntry::CreatePage(title) => {
            if let Ok(path) = PagePath::normalize_with_extension(&title) {
                app.create_page(path, Some(title), None);
            }
        }
        PaletteEntry::Action(action) => match action {
            PaletteAction::ViewHome => app.open_home_view(),
            PaletteAction::NewPage => app.create_untitled_page(),
            PaletteAction::NewFolder => app.open_create_folder_modal(None),
            PaletteAction::MovePage => {
                if let Some(page) = app.doc.as_ref().map(|d| d.path.clone()) {
                    app.open_move_page_modal(page);
                }
            }
            PaletteAction::TogglePinPage => {
                if let Some(page) = app.doc.as_ref().map(|d| d.path.clone()) {
                    app.toggle_pin_page(&page);
                }
            }
            PaletteAction::ViewTodos => app.open_todos_view(),
            PaletteAction::ViewCalendar => app.open_calendar_view(),
            PaletteAction::CalendarSettings => app.open_calendar_modal(),
            PaletteAction::SyncCalendars => app.sync_calendar(),
            PaletteAction::ToggleSidebar => {
                app.sidebar_open = !app.sidebar_open;
                app.settings.sidebar_open = app.sidebar_open;
            }
            PaletteAction::ToggleBacklinks => app.toggle_backlinks(),
            PaletteAction::ToggleTheme => app.cycle_theme(),
            PaletteAction::ThemeAtelier => app.set_theme_preset(ThemePreset::Atelier),
            PaletteAction::ThemeSunshower => app.set_theme_preset(ThemePreset::Sunshower),
            PaletteAction::ThemeCloudberry => app.set_theme_preset(ThemePreset::Cloudberry),
            PaletteAction::ThemeGreenhouse => app.set_theme_preset(ThemePreset::Greenhouse),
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
                .label("Search pages or run a command")
                .w_full()
                .px(12.0)
                .py(10.0),
        )
        .color(palette.fg)
        .placeholder("Search pages or run a command...", palette.fg_subtle)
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
                PaletteEntry::Hit(hit) => {
                    let (title, snippet, location) = match &hit {
                        SearchHit::Page(hit) => (
                            hit.title.clone(),
                            hit.snippet.clone(),
                            hit.path.as_str().to_owned(),
                        ),
                        SearchHit::Spreadsheet(hit) => (
                            format!("Spreadsheet · {}", hit.title),
                            hit.row.clone(),
                            format!("{}!{}", hit.sheet, hit.cell),
                        ),
                    };
                    let mut left = col().grow(1.0).min_w(0.0).gap(1.0).child(
                        text(title)
                            .font(if is_sel { title_style } else { body_style })
                            .color(palette.fg),
                    );
                    if !snippet.is_empty() {
                        left = left.child(
                            el().w_full().clip_x().child(
                                text(snippet)
                                    .font(snippet_style)
                                    .color(palette.fg_subtle)
                                    .truncate(),
                            ),
                        );
                    }
                    item_row = item_row
                        .child(left)
                        .child(text(location).font(kbd_style).color(palette.fg_subtle));
                }
                PaletteEntry::CreatePage(name) => {
                    item_row = item_row.child(
                        text(format!("Create page \"{name}\""))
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

    let dialog = palette
        .style_modal(
            col()
                .key("palette-modal")
                .role("dialog")
                .label("Quick Switcher")
                .w(560.0)
                .max_h(460.0)
                .padding(14.0)
                .gap(10.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.palette_open = false;
        })
        .on_key(handle_key)
        .child(input)
        .child(list);

    el().key("palette-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
