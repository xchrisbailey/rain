//! Headless Spreadsheet screenshots for visual review in light and dark themes.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath, ThemeMode, ThemePreset};
use rain_server::{RainServer, ServerConfig};
use rune::App;
use rune::tooling::{HeadlessStepper, HeadlessStepperConfig};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use crate::spreadsheet::{HEADING_HEIGHT, ROW_HEIGHT, SHEET_GRID_KEY};
use crate::spreadsheet_edit::{
    CellConflict, EditOrigin, EditPurpose, OptimisticCell, OverlayKind, PendingCell, PendingEdit,
};
use crate::ui::grid::{GridCellPos, GridSelection, viewport_key};

const SIZE: (f32, f32) = (1280.0, 820.0);

#[derive(Clone, Copy)]
enum Shot {
    BudgetKept,
    Range,
    Typing,
    Conflict,
    FailedSave,
    Bottom,
    Damaged,
    SidebarFolders,
    Home,
    Palette,
    Backlinks,
    ToolbarFormatted,
    ColorMenu,
    NarrowWindow,
    PercentEdit,
}

/// Captures Spreadsheet and organise-in-app screenshots into `dir` (light and dark).
pub fn run_sheet_shots(dir: &str) -> Result<(), String> {
    let out = Path::new(dir);
    fs::create_dir_all(out).map_err(|e| format!("create screenshot dir: {e}"))?;
    for (mode, label) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        for (shot, file, name) in [
            (Shot::BudgetKept, Some("Budget.sheet"), "budget"),
            (Shot::Range, Some("Budget.sheet"), "range"),
            (Shot::Typing, Some("Budget.sheet"), "typing"),
            (Shot::Conflict, Some("Budget.sheet"), "conflict"),
            (Shot::FailedSave, Some("Budget.sheet"), "failed-save"),
            (Shot::Bottom, Some("Bottom.sheet"), "last-rows"),
            (Shot::Damaged, Some("Damaged.sheet"), "damaged"),
            (Shot::SidebarFolders, None, "sidebar-folders"),
            (Shot::Home, None, "home"),
            (Shot::Palette, None, "palette"),
            (Shot::Backlinks, Some("Budget.sheet"), "backlinks"),
            (
                Shot::ToolbarFormatted,
                Some("Budget.sheet"),
                "toolbar-formatted",
            ),
            (Shot::ColorMenu, Some("Budget.sheet"), "color-menu"),
            (Shot::NarrowWindow, Some("Budget.sheet"), "narrow"),
            (Shot::PercentEdit, Some("Percent.sheet"), "percent-edit"),
        ] {
            capture(out, mode, label, file, name, shot)
                .map_err(|e| format!("{name}-{label}: {e}"))?;
        }
    }
    Ok(())
}

fn wait_for(
    stepper: &mut HeadlessStepper<RainApp>,
    label: &str,
    pred: impl Fn(&RainApp) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
        if pred(stepper.state()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {label}"));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn capture(
    out: &Path,
    mode: ThemeMode,
    label: &str,
    file: Option<&str>,
    name: &str,
    shot: Shot,
) -> Result<(), String> {
    let tmp = TempDir::new().map_err(|e| format!("temp vault: {e}"))?;
    if matches!(
        shot,
        Shot::BudgetKept
            | Shot::Range
            | Shot::Typing
            | Shot::Conflict
            | Shot::FailedSave
            | Shot::Bottom
            | Shot::Damaged
            | Shot::Palette
            | Shot::Backlinks
            | Shot::ToolbarFormatted
            | Shot::ColorMenu
            | Shot::NarrowWindow
    ) {
        crate::smoke::write_spreadsheet_fixtures(tmp.path())?;
    }
    if matches!(shot, Shot::PercentEdit) {
        fs::write(
            tmp.path().join("Percent.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:A3 \"0.0%\"\n@rows 1\n0.05\tName\n0.011\tRate\n=0.05\tFormula\n",
        )
        .map_err(|e| format!("screenshot fixture Percent.sheet: {e}"))?;
    }
    if matches!(
        shot,
        Shot::SidebarFolders | Shot::Home | Shot::Palette | Shot::Backlinks
    ) {
        write_organise_fixtures(tmp.path(), matches!(shot, Shot::Palette | Shot::Backlinks))?;
    }
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?,
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
    cfg.enable_watcher = false;
    let handle = tokio_rt
        .block_on(RainServer::start(cfg))
        .map_err(|e| format!("server: {e}"))?;
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let mut settings = AppSettings {
        theme: mode,
        theme_preset: ThemePreset::Atelier,
        ..AppSettings::default()
    };
    if matches!(shot, Shot::Home) {
        settings.pinned_pages = vec!["Work/Plan.md".to_owned(), "Work/Forecast.sheet".to_owned()];
    }
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state =
        RainApp::from_existing_client(Arc::clone(&tokio_rt), client, conn, settings, settings_path)
            .map_err(|e| format!("app: {e}"))?;
    let app = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar());
    let size = match shot {
        Shot::NarrowWindow => (760.0, 560.0),
        _ => SIZE,
    };
    let mut stepper: HeadlessStepper<RainApp> = app
        .headless_stepper(HeadlessStepperConfig {
            size: Some(size),
            scale: 2.0,
            dark: matches!(mode, ThemeMode::Dark),
            ..HeadlessStepperConfig::default()
        })
        .map_err(|e| format!("headless stepper: {e}"))?;
    let path = match file {
        Some(file) => Some(SpreadsheetPath::new(file).map_err(|e| e.to_string())?),
        None => None,
    };
    match shot {
        Shot::SidebarFolders => {
            stepper.update(|app, _tx| {
                app.refresh_folders();
                app.refresh_pages();
                app.refresh_spreadsheets();
            });
            wait_for(&mut stepper, "folder fixtures listed", |app| {
                app.folders
                    .iter()
                    .any(|f| f.path.as_str() == "Work/Finance")
                    && app
                        .spreadsheets
                        .iter()
                        .any(|s| s.path.as_str() == "Work/Forecast.sheet")
                    && app.pages.iter().any(|p| p.path.as_str() == "Work/Plan.md")
            })?;
            stepper.update(|app, _tx| {
                app.open_spreadsheet(SpreadsheetPath::new("Work/Forecast.sheet").unwrap());
            });
            wait_for(&mut stepper, "folder sheet loaded", |app| {
                app.active_view == ActiveView::Spreadsheet && app.spreadsheet.overview.is_some()
            })?;
        }
        Shot::Home => {
            wait_for(&mut stepper, "home pinned sheet", |app| {
                app.active_view == ActiveView::Home
                    && app
                        .spreadsheets
                        .iter()
                        .any(|s| s.path.as_str() == "Work/Forecast.sheet")
            })?;
        }
        Shot::Palette => {
            stepper.update(|app, _tx| {
                app.open_palette();
                app.palette.query.replace_text("Budget");
                app.refresh_palette_search();
            });
            wait_for(&mut stepper, "mixed palette hits", |app| {
                !app.palette.indexing
                    && app
                        .palette
                        .hits
                        .iter()
                        .any(|h| matches!(h, rain_core::SearchHit::Page(_)))
                    && app
                        .palette
                        .hits
                        .iter()
                        .any(|h| matches!(h, rain_core::SearchHit::Spreadsheet(_)))
            })?;
            stepper.update(|app, _tx| {
                let entries = crate::ui::palette::build_entries(app);
                if let Some(index) = entries.iter().position(|entry| {
                    matches!(
                        entry,
                        crate::ui::palette::PaletteEntry::Hit(rain_core::SearchHit::Spreadsheet(_))
                    )
                }) {
                    app.palette.selected = index;
                }
            });
        }
        Shot::Backlinks => {
            stepper.update(|app, _tx| {
                app.open_spreadsheet(SpreadsheetPath::new("Budget.sheet").unwrap());
                app.set_backlinks_open(true);
                app.refresh_backlinks();
            });
            wait_for(&mut stepper, "sheet backlinks loaded", |app| {
                app.spreadsheet.overview.is_some()
                    && app
                        .backlinks
                        .for_item
                        .as_ref()
                        .is_some_and(|i| i.as_str() == "Budget.sheet")
                    && !app.backlinks.backlinks.is_empty()
            })?;
        }
        _ => {
            let path = path.expect("spreadsheet path");
            stepper.update(|app, _tx| app.open_spreadsheet(path));
        }
    }
    match shot {
        Shot::SidebarFolders | Shot::Home | Shot::Palette | Shot::Backlinks => {}
        Shot::Damaged => {
            wait_for(&mut stepper, "damaged view", |app| {
                app.active_view == ActiveView::Spreadsheet
                    && app.spreadsheet.damaged_problem.is_some()
            })?;
        }
        Shot::Bottom => {
            wait_for(&mut stepper, "bottom sheet ready", |app| {
                app.spreadsheet.active_sheet_name() == Some("Bottom")
                    && app.spreadsheet.grid.viewport_size().1 > 0.0
            })?;
            stepper.update(|app, tx| {
                let (_, vh) = app.spreadsheet.grid.viewport_size();
                let total = f64::from(HEADING_HEIGHT)
                    + f64::from(rain_core::MAX_ROWS) * f64::from(ROW_HEIGHT);
                let y = (total - f64::from(vh)).max(0.0);
                tx.scroll_to_instant_f64(viewport_key(SHEET_GRID_KEY), 0.0, y);
                app.spreadsheet
                    .set_selection(GridSelection::single(rain_core::MAX_ROWS as usize - 1, 0));
            });
            wait_for(&mut stepper, "last rows loaded", |app| {
                app.spreadsheet
                    .cells
                    .contains_key(&CellRef::parse_a1("A1048576").unwrap())
            })?;
        }
        Shot::PercentEdit => {
            wait_for(&mut stepper, "percent sheet loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .contains_key(&CellRef::parse_a1("A1").unwrap())
            })?;
            stepper.update(|app, _tx| {
                app.spreadsheet.set_selection(GridSelection::single(0, 0));
                app.spreadsheet.sync_edit_to_selection();
                app.begin_sheet_edit_current();
            });
        }
        Shot::BudgetKept
        | Shot::Range
        | Shot::Typing
        | Shot::Conflict
        | Shot::FailedSave
        | Shot::ToolbarFormatted
        | Shot::ColorMenu
        | Shot::NarrowWindow => {
            wait_for(&mut stepper, "budget loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Budget")
                    && app
                        .spreadsheet
                        .cells
                        .contains_key(&CellRef::parse_a1("A1").unwrap())
            })?;
            match shot {
                Shot::Typing => {
                    stepper.update(|app, _tx| {
                        app.spreadsheet.set_selection(GridSelection::single(1, 1));
                        app.spreadsheet.edit.set_both_buffers("1250", false);
                        app.spreadsheet.edit.buffer.replace_text("1250".to_owned());
                        app.spreadsheet
                            .edit
                            .formula_buffer
                            .replace_text("1250".to_owned());
                        app.handle_sheet_editor_changed_from(EditOrigin::Cell);
                    });
                }
                Shot::Conflict => {
                    stepper.update(|app, _tx| {
                        let path = app.spreadsheet.path.clone().unwrap();
                        let cell = CellRef::parse_a1("B2").unwrap();
                        app.spreadsheet.set_selection(GridSelection::single(1, 1));
                        if let Some(cell_state) = app.spreadsheet.cells.get_mut(&cell) {
                            cell_state.displayed = "2000".to_owned();
                        }
                        let id = app.spreadsheet.edit.next_id();
                        app.spreadsheet
                            .edit
                            .overlays
                            .entry(path.clone())
                            .or_default()
                            .entry("Budget".to_owned())
                            .or_default()
                            .insert(
                                cell,
                                OptimisticCell {
                                    owner: id,
                                    raw: "1250".to_owned(),
                                    typed: "1250".to_owned(),
                                    kind: OverlayKind::Conflict,
                                },
                            );
                        let base_rev = app.spreadsheet.rev.unwrap_or_default();
                        app.spreadsheet.edit.conflicts.push(CellConflict {
                            id,
                            path,
                            sheet: "Budget".to_owned(),
                            cell,
                            raw: "1250".to_owned(),
                            typed: "1250".to_owned(),
                            base_rev,
                            deleted: false,
                        });
                        app.spreadsheet.edit.buffer.replace_text("1250".to_owned());
                        app.spreadsheet
                            .edit
                            .formula_buffer
                            .replace_text("1250".to_owned());
                        app.spreadsheet.edit.buffer.set_selection(0, 4);
                        app.spreadsheet.edit.formula_buffer.set_selection(0, 4);
                    });
                }
                Shot::FailedSave => {
                    stepper.update(|app, _tx| {
                        let path = app.spreadsheet.path.clone().unwrap();
                        let cell = CellRef::parse_a1("B2").unwrap();
                        app.spreadsheet.set_selection(GridSelection::single(1, 1));
                        let id = app.spreadsheet.edit.next_id();
                        app.spreadsheet
                            .edit
                            .overlays
                            .entry(path.clone())
                            .or_default()
                            .entry("Budget".to_owned())
                            .or_default()
                            .insert(
                                cell,
                                OptimisticCell {
                                    owner: id,
                                    raw: "1250".to_owned(),
                                    typed: "1250".to_owned(),
                                    kind: OverlayKind::Unsaved,
                                },
                            );
                        let base_rev = app.spreadsheet.rev.unwrap_or_default();
                        app.spreadsheet.edit.add_failed_edit(
                            path.clone(),
                            "Could not save: connection refused".to_owned(),
                            PendingEdit {
                                id,
                                path,
                                purpose: EditPurpose::User,
                                cells: vec![PendingCell {
                                    sheet: "Budget".to_owned(),
                                    cell,
                                    raw: "1250".to_owned(),
                                    typed: "1250".to_owned(),
                                }],
                                ops: Vec::new(),
                                batch: None,
                                base_rev: Some(base_rev),
                            },
                        );
                        app.spreadsheet.edit.buffer.replace_text("1250".to_owned());
                        app.spreadsheet
                            .edit
                            .formula_buffer
                            .replace_text("1250".to_owned());
                        app.spreadsheet.edit.buffer.set_selection(0, 4);
                        app.spreadsheet.edit.formula_buffer.set_selection(0, 4);
                    });
                }
                _ => {
                    let selection = match shot {
                        Shot::BudgetKept => GridSelection::single(1, 4),
                        Shot::ToolbarFormatted | Shot::NarrowWindow => GridSelection::single(1, 1),
                        Shot::ColorMenu => GridSelection::single(4, 0),
                        _ => GridSelection::cells(GridCellPos::new(1, 1), GridCellPos::new(4, 2)),
                    };
                    stepper.update(move |app, _tx| app.spreadsheet.set_selection(selection));
                    let stats_deadline = Instant::now() + Duration::from_secs(4);
                    loop {
                        stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
                        if stepper.state().spreadsheet.stats.is_some()
                            || Instant::now() >= stats_deadline
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }
            }
        }
    }
    if matches!(shot, Shot::ColorMenu) {
        stepper.update(|app, _tx| {
            app.spreadsheet.toolbar.menu =
                Some(crate::ui::spreadsheet_toolbar::ToolbarMenu::FillColor);
        });
    }
    for _ in 0..3 {
        stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
    }
    let frame = stepper
        .read_rgba_buffer()
        .map_err(|e| format!("read pixels: {e}"))?;
    let png = rune::encode_png_rgba8(frame.width, frame.height, &frame.bytes)
        .map_err(|e| format!("encode png: {e}"))?;
    let path = out.join(format!("{name}-{label}.png"));
    fs::write(&path, png).map_err(|e| format!("write {}: {e}", path.display()))?;
    if let Some(task) = stepper.state_mut().ws_task.take() {
        task.abort();
    }
    let server = stepper.state_mut().connection.embedded_server.take();
    drop(stepper);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
    println!("wrote {}", path.display());
    Ok(())
}

fn write_organise_fixtures(vault: &Path, with_budget_notes: bool) -> Result<(), String> {
    for folder in ["Work", "Work/Finance"] {
        fs::create_dir_all(vault.join(folder))
            .map_err(|e| format!("screenshot fixture folder {folder}: {e}"))?;
    }
    fs::write(
        vault.join("Work/Plan.md"),
        "# Plan\n\nBudget planning notes for the team.\n",
    )
    .map_err(|e| format!("screenshot fixture Plan.md: {e}"))?;
    fs::write(
        vault.join("Work/Finance/Notes.md"),
        "# Finance Notes\n\nNotes beside the forecast.\n",
    )
    .map_err(|e| format!("screenshot fixture Notes.md: {e}"))?;
    fs::write(
        vault.join("Work/Forecast.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Forecast\n@rows 1\nQuarter\tAmount\nQ1\t1200\nQ2\t1350\n",
    )
    .map_err(|e| format!("screenshot fixture Forecast.sheet: {e}"))?;
    if with_budget_notes {
        fs::write(
            vault.join("Budget Notes.md"),
            "# Budget Notes\n\nSee [[Budget]] and [[Budget.sheet]].\n",
        )
        .map_err(|e| format!("screenshot fixture Budget Notes.md: {e}"))?;
    }
    Ok(())
}
