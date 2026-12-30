//! Structured Database Views workspace (`Cmd+Shift+V`): Table and Kanban Board over Frontmatter.

use rain_core::{PagePath, PageQueryRow, SavedView, SavedViewLayout, compute_rollups};
use rune::{
    Color, El, Family, Key, PayloadHoverPhase, ScrollSpec, TextEdit, TextStyle, Tx, col,
    edit_access_opt, el, icon, row, text, text_input,
};

use crate::app::{RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

const TABULAR: &str = "'tnum' 1";

/// In-app drag payload carrying a Board card's Page path onto another column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedCard(pub PagePath);

/// State for the Database Views workspace surface.
#[derive(Clone, Debug)]
pub struct DatabaseViewState {
    pub saved_views: Vec<SavedView>,
    pub active_view_id: Option<String>,
    pub active_spec: SavedView,
    pub rows: Vec<PageQueryRow>,
    pub loading: bool,
    pub editing_cell: Option<(rain_core::PagePath, String, TextEdit)>,
    pub creating: bool,
    pub name_input: TextEdit,
    pub folder_input: TextEdit,
    pub tag_input: TextEdit,
    pub columns_input: TextEdit,
    pub group_by_input: TextEdit,
    pub error: Option<String>,
    pub dragging_card: Option<PagePath>,
    pub drag_over_column: Option<String>,
}

impl Default for DatabaseViewState {
    fn default() -> Self {
        Self {
            saved_views: Vec::new(),
            active_view_id: None,
            active_spec: default_saved_view(),
            rows: Vec::new(),
            loading: false,
            editing_cell: None,
            creating: false,
            name_input: TextEdit::new(""),
            folder_input: TextEdit::new(""),
            tag_input: TextEdit::new(""),
            columns_input: TextEdit::new(""),
            group_by_input: TextEdit::new("status"),
            error: None,
            dragging_card: None,
            drag_over_column: None,
        }
    }
}

/// Working default view shown before any saved view exists.
#[must_use]
pub fn default_saved_view() -> SavedView {
    SavedView {
        id: String::new(),
        name: "All Pages".to_owned(),
        layout: SavedViewLayout::Table,
        folder: None,
        tag: None,
        columns: Vec::new(),
        group_by: "status".to_owned(),
        sort_by: Some("title".to_owned()),
        sort_desc: false,
        rollups: std::collections::BTreeMap::new(),
    }
}

/// Lowercase URL- and key-safe slug for a view id, column value, or property token.
#[must_use]
pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            pending_dash = !out.is_empty();
        }
    }
    out
}

fn property_value<'a>(row: &'a PageQueryRow, key: &str) -> Option<&'a str> {
    if let Some(value) = row.properties.get(key) {
        return Some(value.as_str());
    }
    row.properties
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

fn capitalize_label(raw: &str) -> String {
    let mut chars = raw.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().collect::<String>();
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

fn short_label(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    let mut out: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

struct BoardColumn {
    value: Option<String>,
    label: String,
    slug: String,
}

fn board_columns(state: &DatabaseViewState) -> Vec<BoardColumn> {
    let raw_group = state.active_spec.group_by.trim();
    let group = if raw_group.is_empty() {
        "status"
    } else {
        raw_group
    };
    let mut values: Vec<String> = Vec::new();
    for row in &state.rows {
        let Some(raw) = property_value(row, group) else {
            continue;
        };
        let value = raw.trim();
        if !value.is_empty()
            && !values
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(value))
        {
            values.push(value.to_owned());
        }
    }
    values.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    if values.is_empty() {
        let defaults: &[&str] = if group.eq_ignore_ascii_case("status") {
            &["todo", "doing", "done"]
        } else if group.eq_ignore_ascii_case("priority") {
            &["low", "medium", "high"]
        } else {
            &["done"]
        };
        values.extend(defaults.iter().map(|value| (*value).to_owned()));
    }
    let mut used_slugs: Vec<String> = Vec::new();
    let mut unique_slug = |label: &str| -> String {
        let base = slugify(label);
        let base = if base.is_empty() {
            "column".to_owned()
        } else {
            base
        };
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while used_slugs.iter().any(|slug| slug == &candidate) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        used_slugs.push(candidate.clone());
        candidate
    };
    let mut columns = Vec::with_capacity(values.len() + 1);
    for value in values {
        let slug = unique_slug(&value);
        columns.push(BoardColumn {
            label: value.clone(),
            slug,
            value: Some(value),
        });
    }
    let no_label = format!("No {group}");
    let no_slug = unique_slug(&no_label);
    columns.push(BoardColumn {
        value: None,
        label: no_label,
        slug: no_slug,
    });
    columns
}

/// Renders the Database Views workspace beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 520.0);
    let tiny_style = palette.ui_font(10.5, 560.0);
    let mono_style = TextStyle::new(11.5, 500.0)
        .family(Family::Mono)
        .features(TABULAR);

    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };

    let mut top_left = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        top_left = top_left.child(
            palette
                .style_control(
                    el().key("topbar-sidebar-btn")
                        .role("button")
                        .label("Show Sidebar")
                        .px(8.0)
                        .py(3.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.set_sidebar_open(true);
                })
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(icon(&icons::PANEL_LEFT, 13.0).color(palette.fg_muted))
                        .child(text("Sidebar").font(small_style).color(palette.fg_muted)),
                ),
        );
    }
    top_left = top_left
        .child(crate::ui::nav_history_buttons(state, palette))
        .child(
            text("Views")
                .font(palette.ui_font(13.0, 620.0))
                .color(palette.fg),
        )
        .child(
            el().key("views-count")
                .px(6.0)
                .py(1.5)
                .radius(palette.badge_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(state.views.rows.len().to_string())
                        .font(mono_style)
                        .color(palette.fg_muted),
                ),
        );

    let layout_button = |layout: SavedViewLayout, key: &'static str, label: &'static str| {
        let active = state.views.active_spec.layout == layout;
        palette
            .style_control(
                el().key(key)
                    .role("tab")
                    .label(label)
                    .px(9.0)
                    .py(4.0)
                    .fill(if active {
                        palette.surface_active
                    } else {
                        palette.well
                    })
                    .border(
                        1.0,
                        if active {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .hover(palette.surface_hover),
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.set_views_layout(layout);
            })
            .child(text(label).font(small_style).color(if active {
                palette.fg
            } else {
                palette.fg_muted
            }))
    };

    let mut top_actions = row()
        .key("views-topbar-actions")
        .gap(8.0)
        .center_y()
        .child(
            row()
                .key("views-layout-toggle")
                .gap(4.0)
                .center_y()
                .child(layout_button(
                    SavedViewLayout::Table,
                    "views-layout-table",
                    "Table",
                ))
                .child(layout_button(
                    SavedViewLayout::Board,
                    "views-layout-board",
                    "Board",
                )),
        )
        .child(
            palette
                .style_control(
                    el().key("views-new-btn")
                        .role("button")
                        .label("New View")
                        .px(9.0)
                        .py(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_new_view_form();
                })
                .child(
                    text(
                        if state.views.saved_views.is_empty()
                            && state.views.active_view_id.is_none()
                        {
                            "+ Save View"
                        } else {
                            "+ New View"
                        },
                    )
                    .font(small_style)
                    .color(palette.fg),
                ),
        );
    if state.views.active_view_id.is_some() {
        top_actions = top_actions.child(
            palette
                .style_control(
                    el().key("views-delete-btn")
                        .role("button")
                        .label("Delete View")
                        .px(8.0)
                        .py(5.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.danger_soft),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.delete_active_view();
                })
                .child(text("Delete").font(small_style).color(palette.danger)),
        );
    }

    let topbar = row()
        .key("views-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(10.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(top_left)
        .child(top_actions);

    let filter_pill = |key: String, label: &str, active: bool| {
        palette
            .style_control(
                el().key(key)
                    .role("tab")
                    .label(label.to_owned())
                    .px(8.0)
                    .py(3.5)
                    .fill(if active {
                        palette.surface_active
                    } else {
                        palette.well
                    })
                    .border(
                        1.0,
                        if active {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .hover(palette.surface_hover),
            )
            .child(text(label).font(small_style).color(if active {
                palette.fg
            } else {
                palette.fg_muted
            }))
    };

    let mut filter_bar = row()
        .key("views-filter-bar")
        .w_full()
        .h(38.0)
        .min_h(38.0)
        .pl(leading_pad)
        .pr(16.0)
        .gap(6.0)
        .center_y()
        .scroll_x();
    let default_pill = filter_pill(
        "views-tab-all".to_owned(),
        "All Pages",
        state.views.active_view_id.is_none(),
    )
    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
        app.select_saved_view(None);
    });
    filter_bar = filter_bar.child(default_pill);

    for saved in &state.views.saved_views {
        let id = saved.id.clone();
        let active = state.views.active_view_id.as_deref() == Some(id.as_str());
        let pill = filter_pill(format!("views-tab-{}", saved.id), &saved.name, active).on_press(
            move |app: &mut RainApp, _tx: &mut Tx| {
                app.select_saved_view(Some(id.clone()));
            },
        );
        filter_bar = filter_bar.child(pill);
    }

    filter_bar = filter_bar.child(
        el().key("views-filter-sep-folders")
            .w(1.0)
            .h(18.0)
            .fill(palette.border),
    );
    let all_folders = state.views.active_spec.folder.is_none();
    filter_bar = filter_bar.child(
        filter_pill(
            "views-filter-folder-all".to_owned(),
            "All folders",
            all_folders,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.set_view_folder_filter(None);
        }),
    );
    for folder in &state.folders {
        let path = folder.path.as_str().to_owned();
        let active = state.views.active_spec.folder.as_deref() == Some(path.as_str());
        let label = folder.path.name().to_owned();
        let target = path.clone();
        filter_bar = filter_bar.child(
            filter_pill(format!("views-filter-folder-{path}"), &label, active).on_press(
                move |app: &mut RainApp, _tx: &mut Tx| {
                    if app.views.active_spec.folder.as_deref() == Some(target.as_str()) {
                        app.set_view_folder_filter(None);
                    } else {
                        app.set_view_folder_filter(Some(target.clone()));
                    }
                },
            ),
        );
    }

    filter_bar = filter_bar.child(
        el().key("views-filter-sep-tags")
            .w(1.0)
            .h(18.0)
            .fill(palette.border),
    );
    let all_tags = state.views.active_spec.tag.is_none();
    filter_bar = filter_bar.child(
        filter_pill("views-filter-tag-all".to_owned(), "All tags", all_tags).on_press(
            |app: &mut RainApp, _tx: &mut Tx| {
                app.set_view_tag_filter(None);
            },
        ),
    );
    for tag in &state.tags {
        let name = tag.tag.clone();
        let active = state.views.active_spec.tag.as_deref() == Some(name.as_str());
        let target = name.clone();
        filter_bar = filter_bar.child(
            filter_pill(
                format!("views-filter-tag-{name}"),
                &format!("#{name}"),
                active,
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                if app.views.active_spec.tag.as_deref() == Some(target.as_str()) {
                    app.set_view_tag_filter(None);
                } else {
                    app.set_view_tag_filter(Some(target.clone()));
                }
            }),
        );
    }
    let sort_label = match state.views.active_spec.sort_by.as_deref() {
        Some(key) if !key.is_empty() => format!(
            "Sort: {key} {}",
            if state.views.active_spec.sort_desc {
                "↓"
            } else {
                "↑"
            }
        ),
        _ => "Sort: default".to_owned(),
    };
    filter_bar = filter_bar.child(
        el().key("views-sort-indicator")
            .px(6.0)
            .py(3.0)
            .child(text(sort_label).font(mono_style).color(palette.fg_subtle)),
    );

    let mut root = col()
        .key("views-root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(topbar)
        .child(filter_bar);

    if state.views.creating {
        root = root.child(create_form(state, palette, body_style, small_style));
    }
    if let Some(error) = state.views.error.as_deref() {
        root = root.child(
            el().key("views-error")
                .w_full()
                .pl(16.0)
                .pr(16.0)
                .pt(6.0)
                .child(
                    text(error.to_owned())
                        .font(small_style)
                        .color(palette.danger)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    let content = match state.views.active_spec.layout {
        SavedViewLayout::Table => table_view(state, palette, body_style, small_style),
        SavedViewLayout::Board => board_view(state, palette, body_style, small_style, tiny_style),
    };
    root.child(content)
}

fn create_form(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let field = |key: &'static str,
                 label: &'static str,
                 edit: &TextEdit,
                 accessor: fn(&mut RainApp) -> &mut TextEdit,
                 grow: f32| {
        col()
            .key(format!("{key}-field"))
            .grow(grow)
            .min_w(0.0)
            .gap(3.0)
            .child(text(label).font(small_style).color(palette.fg_muted))
            .child(
                text_input(edit, body_style)
                    .key(key)
                    .label(label)
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(5.0)
                    .radius(palette.well_radius)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .color(palette.fg)
                    .placeholder(label, palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit(accessor),
            )
    };

    let row_one = row()
        .key("views-create-row-1")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(field(
            "views-create-name",
            "View name",
            &state.views.name_input,
            |app| &mut app.views.name_input,
            1.4,
        ))
        .child(field(
            "views-create-folder",
            "Folder filter (optional)",
            &state.views.folder_input,
            |app| &mut app.views.folder_input,
            1.0,
        ))
        .child(field(
            "views-create-tag",
            "Tag filter (optional)",
            &state.views.tag_input,
            |app| &mut app.views.tag_input,
            0.8,
        ));

    let row_two = row()
        .key("views-create-row-2")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(field(
            "views-create-columns",
            "Table columns (comma-separated)",
            &state.views.columns_input,
            |app| &mut app.views.columns_input,
            2.0,
        ))
        .child(field(
            "views-create-group-by",
            "Group by (Board)",
            &state.views.group_by_input,
            |app| &mut app.views.group_by_input,
            1.0,
        ));

    let actions = row()
        .key("views-create-actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            palette
                .style_cta(
                    el().key("views-create-submit")
                        .role("button")
                        .label("Save View")
                        .px(11.0)
                        .py(5.0),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.submit_new_view_form();
                })
                .child(text("Save View").font(small_style).color(palette.cta_fg)),
        )
        .child(
            palette
                .style_control(
                    el().key("views-create-cancel")
                        .role("button")
                        .label("Cancel")
                        .px(10.0)
                        .py(5.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.cancel_new_view_form();
                })
                .child(text("Cancel").font(small_style).color(palette.fg_muted)),
        );

    let mut form = palette.style_card(
        col()
            .key("views-create-form")
            .w_full()
            .min_w(0.0)
            .padding(12.0)
            .gap(8.0)
            .child(
                text("New saved view")
                    .font(palette.ui_font(13.0, 620.0))
                    .color(palette.fg),
            )
            .child(row_one)
            .child(row_two),
    );
    if let Some(error) = state.views.error.as_deref() {
        form = form.child(
            el().key("views-create-error").w_full().child(
                text(error.to_owned())
                    .font(small_style)
                    .color(palette.danger)
                    .wrap(),
            ),
        );
    }
    form.child(actions)
}

fn table_view(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let columns = &state.views.active_spec.columns;
    let computed = compute_rollups(&state.views.rows, &state.views.active_spec.rollups);
    let sort_header = |column: &str, label: &str, grow: f32| {
        let active = state
            .views
            .active_spec
            .sort_by
            .as_deref()
            .is_some_and(|current| current.eq_ignore_ascii_case(column));
        let arrow = if active {
            if state.views.active_spec.sort_desc {
                " ↓"
            } else {
                " ↑"
            }
        } else {
            ""
        };
        let press_column = column.to_owned();
        let label_text = format!("{label}{arrow}");
        palette
            .style_control(
                el().key(format!("views-sort-{column}"))
                    .role("button")
                    .label(format!("Sort by {label}"))
                    .grow(grow)
                    .min_w(0.0)
                    .clip_x()
                    .px(6.0)
                    .py(4.0)
                    .fill(if active {
                        palette.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette.surface_hover),
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.toggle_view_sort(&press_column);
            })
            .child(
                el().w_full().min_w(0.0).clip_x().child(
                    text(label_text)
                        .font(small_style)
                        .color(if active { palette.fg } else { palette.fg_muted })
                        .truncate(),
                ),
            )
    };

    let mut header = row()
        .key("views-table-header")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .px(8.0)
        .py(4.0)
        .radius(palette.control_radius)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(sort_header("title", "Title", 2.0));
    for column in columns {
        header = header.child(sort_header(column, &capitalize_label(column), 1.0));
    }
    header = header.child(sort_header("tags", "Tags", 1.0));

    let mut table = col()
        .key("views-table")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(4.0)
        .scroll(ScrollSpec::default())
        .child(header);

    if state.views.rows.is_empty() {
        table = table.child(
            el().key("views-empty").w_full().py(28.0).center().child(
                text("No matching pages")
                    .font(body_style)
                    .color(palette.fg_subtle),
            ),
        );
    }

    for (idx, row_data) in state.views.rows.iter().enumerate() {
        let mut row_el = row()
            .key(format!("views-row-{idx}"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .px(8.0)
            .py(5.0)
            .radius(palette.control_radius)
            .fill(if idx % 2 == 0 {
                palette.surface
            } else {
                Color::TRANSPARENT
            });

        let open_path = row_data.path.clone();
        row_el = row_el.child(
            palette
                .style_control(
                    el().key(format!("views-open-{idx}"))
                        .role("button")
                        .label(format!("Open {}", row_data.title))
                        .grow(2.0)
                        .min_w(0.0)
                        .clip_x()
                        .px(4.0)
                        .py(2.0)
                        .fill(Color::TRANSPARENT)
                        .hover(palette.surface_hover),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.open_page(open_path.as_str());
                })
                .child(
                    el().w_full().min_w(0.0).clip_x().child(
                        text(row_data.title.clone())
                            .font(palette.ui_font(13.0, 560.0))
                            .color(palette.fg)
                            .truncate(),
                    ),
                ),
        );

        for column in columns {
            let current = property_value(row_data, column).unwrap_or("").to_owned();
            let editing = state
                .views
                .editing_cell
                .as_ref()
                .is_some_and(|(path, key, _)| {
                    path == &row_data.path && key.eq_ignore_ascii_case(column)
                });
            let mut slot = el()
                .key(format!("views-cell-slot-{idx}-{column}"))
                .grow(1.0)
                .min_w(0.0);
            if editing {
                let edit = state
                    .views
                    .editing_cell
                    .as_ref()
                    .map(|(_, _, edit)| edit)
                    .expect("editing cell exists");
                let input = text_input(edit, body_style)
                    .key("views-cell-input")
                    .label(format!("Edit {column}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .px(6.0)
                    .py(3.0)
                    .radius(palette.control_radius)
                    .fill(palette.well)
                    .border(1.0, palette.accent)
                    .color(palette.fg)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .autofocus()
                    .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                        app.views.editing_cell.as_mut().map(|(_, _, edit)| edit)
                    }))
                    .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                        app.commit_views_cell_edit();
                    })
                    .on_input_key(|app: &mut RainApp, ev, _tx| match ev.key {
                        Key::Escape => {
                            app.views.editing_cell = None;
                            true
                        }
                        Key::Enter => {
                            app.commit_views_cell_edit();
                            true
                        }
                        _ => false,
                    });
                let save_btn = palette
                    .style_cta(
                        el().key("views-cell-save")
                            .role("button")
                            .label("Save property")
                            .px(7.0)
                            .py(3.0),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.commit_views_cell_edit();
                    })
                    .child(text("Save").font(small_style).color(palette.cta_fg));
                slot = slot.child(
                    row()
                        .key(format!("views-cell-edit-{idx}-{column}"))
                        .w_full()
                        .min_w(0.0)
                        .gap(4.0)
                        .center_y()
                        .child(input)
                        .child(save_btn),
                );
            } else {
                let path = row_data.path.clone();
                let key_owned = column.clone();
                let initial = current.clone();
                let cell_label = if current.is_empty() {
                    "—".to_owned()
                } else {
                    current.clone()
                };
                let cell = palette
                    .style_control(
                        el().key(format!("views-cell-{idx}-{column}"))
                            .role("button")
                            .label(format!("Edit {column}"))
                            .w_full()
                            .min_w(0.0)
                            .clip_x()
                            .px(6.0)
                            .py(3.0)
                            .fill(Color::TRANSPARENT)
                            .hover(palette.surface_hover),
                    )
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.views.editing_cell = Some((
                            path.clone(),
                            key_owned.clone(),
                            TextEdit::new(initial.clone()),
                        ));
                        tx.focus("views-cell-input", false);
                    })
                    .child(
                        el().w_full().min_w(0.0).clip_x().child(
                            text(cell_label)
                                .font(body_style)
                                .color(if current.is_empty() {
                                    palette.fg_subtle
                                } else {
                                    palette.fg
                                })
                                .truncate(),
                        ),
                    );
                slot = slot.child(cell);
            }
            row_el = row_el.child(slot);
        }

        // Tags pill area (truncated cleanly).
        let tags_label = if row_data.tags.is_empty() {
            "—".to_owned()
        } else {
            format!(
                "#{}",
                row_data
                    .tags
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" #")
            )
        };
        let tags_child = if row_data.tags.is_empty() {
            el().w_full().min_w(0.0).clip_x().child(
                text(tags_label)
                    .font(body_style)
                    .color(palette.fg_subtle)
                    .truncate(),
            )
        } else {
            el().w_full()
                .min_w(0.0)
                .clip_x()
                .px(6.0)
                .py(2.0)
                .radius(palette.badge_radius)
                .fill(palette.pill_bg)
                .child(
                    text(tags_label)
                        .font(small_style)
                        .color(palette.pill_fg)
                        .truncate(),
                )
        };
        row_el = row_el.child(
            el().key(format!("views-cell-tags-{idx}"))
                .grow(1.0)
                .min_w(0.0)
                .clip_x()
                .child(tags_child),
        );

        table = table.child(row_el);
    }

    let row_count = state.views.rows.len();
    let mut footer = row()
        .key("views-rollup-footer")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .px(8.0)
        .py(4.0)
        .radius(palette.control_radius)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(
            el().key("views-rollup-title")
                .grow(2.0)
                .min_w(0.0)
                .clip_x()
                .px(6.0)
                .py(3.0)
                .child(
                    text(format!(
                        "{row_count} {}",
                        if row_count == 1 { "page" } else { "pages" }
                    ))
                    .font(small_style)
                    .color(palette.fg_muted)
                    .truncate(),
                ),
        );
    for column in columns {
        let active = state
            .views
            .active_spec
            .rollups
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(column))
            .map(|(key, op)| (*op, computed.get(key).cloned()));
        let is_active = active.is_some();
        let display = match active {
            Some((op, Some(value))) => format!("{} {value}", op.label()),
            Some((op, None)) => format!("{} —", op.label()),
            None => "Calc".to_owned(),
        };
        let press_column = column.clone();
        footer = footer.child(
            palette
                .style_control(
                    el().key(format!("views-rollup-cell-{column}"))
                        .role("button")
                        .label(format!("Cycle rollup for {}", capitalize_label(column)))
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .px(6.0)
                        .py(3.0)
                        .fill(if is_active {
                            palette.accent_soft
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(palette.surface_hover),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.cycle_view_rollup(&press_column);
                })
                .child(
                    el().w_full().min_w(0.0).clip_x().child(
                        text(display)
                            .font(small_style)
                            .color(if is_active {
                                palette.accent
                            } else {
                                palette.fg_subtle
                            })
                            .truncate(),
                    ),
                ),
        );
    }
    footer = footer.child(el().key("views-rollup-tags").grow(1.0).min_w(0.0));
    table = table.child(footer);

    table
}

fn board_view(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
    tiny_style: TextStyle,
) -> El {
    let group_key = {
        let raw = state.views.active_spec.group_by.trim();
        if raw.is_empty() { "status" } else { raw }
    };
    let columns = board_columns(&state.views);
    let mut board_row = row()
        .key("views-board")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .scroll_x();

    for column in &columns {
        let mut column_header = row()
            .key(format!("views-board-col-header-{}", column.slug))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .justify_between()
            .center_y()
            .child(
                el().grow(1.0).min_w(0.0).clip_x().child(
                    text(column.label.clone())
                        .font(palette.ui_font(12.5, 620.0))
                        .color(palette.fg)
                        .truncate(),
                ),
            );

        let mut matching: Vec<(usize, &PageQueryRow)> = Vec::new();
        for (row_idx, row_data) in state.views.rows.iter().enumerate() {
            let raw_value = property_value(row_data, group_key)
                .map(str::trim)
                .unwrap_or("");
            let in_column = match &column.value {
                Some(value) => raw_value.eq_ignore_ascii_case(value),
                None => raw_value.is_empty(),
            };
            if in_column {
                matching.push((row_idx, row_data));
            }
        }
        column_header = column_header.child(
            el().key(format!("views-board-count-{}", column.slug))
                .px(6.0)
                .py(1.0)
                .radius(palette.badge_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(matching.len().to_string())
                        .font(TextStyle::new(10.5, 500.0).family(Family::Mono))
                        .color(palette.fg_muted),
                ),
        );

        let mut cards = col()
            .key(format!("views-board-cards-{}", column.slug))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(8.0)
            .scroll(ScrollSpec::default());
        if matching.is_empty() {
            cards = cards.child(
                el().key(format!("views-board-empty-{}", column.slug))
                    .w_full()
                    .py(12.0)
                    .center()
                    .child(text("No pages").font(small_style).color(palette.fg_subtle)),
            );
        }
        for (row_idx, row_data) in matching {
            let open_path = row_data.path.clone();
            let is_dragging = state.views.dragging_card.as_ref() == Some(&row_data.path);
            let card_drag_path = row_data.path.clone();
            let card_drag_title = row_data.title.clone();
            let mut card = col()
                .key(format!("views-card-{row_idx}"))
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .gap(5.0)
                .radius(palette.control_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .opacity(if is_dragging { 0.55 } else { 1.0 })
                .drag_payload(DraggedCard(card_drag_path))
                .drag_preview_label(card_drag_title)
                .on_payload_drag_start(|app: &mut RainApp, payload, _tx| {
                    if let Some(dragged) = payload.downcast_ref::<DraggedCard>() {
                        app.views.dragging_card = Some(dragged.0.clone());
                    }
                })
                .on_payload_drag_end(|app: &mut RainApp, _outcome, _tx| {
                    app.views.dragging_card = None;
                    app.views.drag_over_column = None;
                })
                .child(
                    palette
                        .style_control(
                            el().key(format!("views-card-open-{row_idx}"))
                                .role("button")
                                .label(format!("Open {}", row_data.title))
                                .w_full()
                                .min_w(0.0)
                                .clip_x()
                                .px(3.0)
                                .py(2.0)
                                .fill(Color::TRANSPARENT)
                                .hover(palette.surface_hover),
                        )
                        .drag_payload(DraggedCard(row_data.path.clone()))
                        .drag_preview_label(row_data.title.clone())
                        .on_payload_drag_start(|app: &mut RainApp, payload, _tx| {
                            if let Some(dragged) = payload.downcast_ref::<DraggedCard>() {
                                app.views.dragging_card = Some(dragged.0.clone());
                            }
                        })
                        .on_payload_drag_end(|app: &mut RainApp, _outcome, _tx| {
                            app.views.dragging_card = None;
                            app.views.drag_over_column = None;
                        })
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_page(open_path.as_str());
                        })
                        .child(
                            el().w_full().min_w(0.0).clip_x().child(
                                text(row_data.title.clone())
                                    .font(palette.ui_font(13.0, 580.0))
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        ),
                );
            if !row_data.tags.is_empty() {
                let tags_label = format!(
                    "#{}",
                    row_data
                        .tags
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" #")
                );
                card = card.child(
                    el().key(format!("views-card-tags-{row_idx}"))
                        .w_full()
                        .min_w(0.0)
                        .clip_x()
                        .px(5.0)
                        .py(1.5)
                        .radius(palette.badge_radius)
                        .fill(palette.pill_bg)
                        .child(
                            text(tags_label)
                                .font(small_style)
                                .color(palette.pill_fg)
                                .truncate(),
                        ),
                );
            } else {
                card = card.child(
                    el().key(format!("views-card-tags-empty-{row_idx}"))
                        .w_full()
                        .min_w(0.0)
                        .clip_x()
                        .child(
                            text("—")
                                .font(body_style)
                                .color(palette.fg_subtle)
                                .truncate(),
                        ),
                );
            }
            let mut moves = row()
                .key(format!("views-card-moves-{row_idx}"))
                .w_full()
                .min_w(0.0)
                .flex_wrap()
                .gap(4.0)
                .center_y();
            for target in &columns {
                if target.slug == column.slug {
                    continue;
                }
                let target_value = target.value.clone();
                let target_label = short_label(&target.label, 12);
                moves = moves.child(
                    palette
                        .style_control(
                            el().key(format!("views-card-move-{row_idx}-{}", target.slug))
                                .role("button")
                                .label(format!("Move to {}", target.label))
                                .px(5.0)
                                .py(2.0)
                                .fill(palette.surface)
                                .border(1.0, palette.border)
                                .hover(palette.surface_hover),
                        )
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.move_view_card(row_idx, target_value.clone());
                        })
                        .child(
                            text(format!("→ {target_label}"))
                                .font(tiny_style)
                                .color(palette.fg_muted),
                        ),
                );
            }
            card = card.child(moves);
            cards = cards.child(card);
        }

        let drag_over = state.views.drag_over_column.as_deref() == Some(column.slug.as_str());
        let hover_slug = column.slug.clone();
        let leave_slug = column.slug.clone();
        let drop_value = column.value.clone();
        let column_el = col()
            .key(format!("views-board-col-{}", column.slug))
            .w(240.0)
            .min_w(240.0)
            .h_full()
            .min_h(0.0)
            .padding(10.0)
            .gap(8.0)
            .radius(palette.card_radius)
            .fill(if drag_over {
                palette.accent_soft
            } else {
                palette.surface
            })
            .border(
                palette.card_border_width,
                if drag_over {
                    palette.accent
                } else {
                    palette.border
                },
            )
            .accepts_payload(|_app: &RainApp, payload| payload.is::<DraggedCard>())
            .on_payload_hover(move |app: &mut RainApp, hover, _tx| match hover.phase() {
                PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                    app.views.drag_over_column = Some(hover_slug.clone());
                }
                PayloadHoverPhase::Leave => {
                    if app.views.drag_over_column.as_deref() == Some(leave_slug.as_str()) {
                        app.views.drag_over_column = None;
                    }
                }
            })
            .on_payload_drop_as::<RainApp, DraggedCard>(move |app, dragged, _pt, _tx| {
                let key = app.views.active_spec.group_by.clone();
                app.set_view_cell_property(dragged.0.clone(), key, drop_value.clone());
            })
            .child(column_header)
            .child(cards);
        board_row = board_row.child(column_el);
    }

    col()
        .key("views-board-wrap")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .child(board_row)
}
