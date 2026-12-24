//! Headless Spreadsheet screenshots for visual review in light and dark themes.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath, ThemeMode, ThemePreset};
use rain_server::{RainServer, ServerConfig};
use rune::tooling::{HeadlessStepper, HeadlessStepperConfig};
use rune::{App, SaveFileChoice};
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
    RowMenu,
    ColumnMenu,
    TabMenu,
    RenameInPlace,
    InsertAnyway,
    ManyTabsNarrow,
    ThreeRefs,
    PickOtherSheet,
    ErrorExplanation,
    ErrorNarrow,
    CopyOutline,
    FillPreviewDrag,
    FillResult,
    PasteRefused,
    ImportReport,
    ImportRefused,
    ImportCsv,
    ImportTakenName,
    ImportDropTarget,
    ExportDone,
    SortMenu,
    SortDialog,
    SortDialogNarrow,
    SortRefused,
    FilterList,
    FilteredTable,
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
            (Shot::RowMenu, Some("Menus.sheet"), "row-menu"),
            (Shot::ColumnMenu, Some("Menus.sheet"), "column-menu"),
            (Shot::TabMenu, Some("Menus.sheet"), "tab-menu"),
            (Shot::RenameInPlace, Some("Menus.sheet"), "rename-in-place"),
            (Shot::InsertAnyway, Some("Refusal.sheet"), "insert-anyway"),
            (
                Shot::ManyTabsNarrow,
                Some("ManyTabs.sheet"),
                "many-tabs-narrow",
            ),
            (
                Shot::ThreeRefs,
                Some("References.sheet"),
                "three-references",
            ),
            (
                Shot::PickOtherSheet,
                Some("References.sheet"),
                "pick-other-sheet",
            ),
            (
                Shot::ErrorExplanation,
                Some("Errors.sheet"),
                "error-explanation",
            ),
            (Shot::ErrorNarrow, Some("Errors.sheet"), "error-narrow"),
            (Shot::CopyOutline, Some("Clipboard.sheet"), "copy-outline"),
            (
                Shot::FillPreviewDrag,
                Some("Clipboard.sheet"),
                "fill-preview",
            ),
            (Shot::FillResult, Some("Clipboard.sheet"), "fill-result"),
            (Shot::PasteRefused, Some("Clipboard.sheet"), "refused-paste"),
            (Shot::ImportReport, None, "import-report"),
            (Shot::ImportRefused, None, "import-refused"),
            (Shot::ImportCsv, None, "import-csv"),
            (Shot::ImportTakenName, None, "import-taken-name"),
            (Shot::ImportDropTarget, None, "import-drop-target"),
            (Shot::ExportDone, Some("Budget.sheet"), "export-done"),
            (Shot::SortMenu, Some("SortFilter.sheet"), "sort-menu"),
            (Shot::SortDialog, Some("SortFilter.sheet"), "sort-dialog"),
            (
                Shot::SortDialogNarrow,
                Some("SortFilter.sheet"),
                "sort-dialog-narrow",
            ),
            (Shot::SortRefused, Some("RefusedSort.sheet"), "sort-refused"),
            (Shot::FilterList, Some("SortFilter.sheet"), "filter-list"),
            (
                Shot::FilteredTable,
                Some("SortFilter.sheet"),
                "filtered-table",
            ),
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
            | Shot::ExportDone
            | Shot::SortMenu
            | Shot::SortDialog
            | Shot::SortDialogNarrow
            | Shot::FilterList
            | Shot::FilteredTable
            | Shot::SortRefused
    ) {
        crate::smoke::write_spreadsheet_fixtures(tmp.path())?;
    }
    if matches!(shot, Shot::SortRefused) {
        fs::write(
            tmp.path().join("RefusedSort.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\tCalc\nBeta\t20\t=A3\nAlpha\t5\t=1\nGamma\t10\t=1\n",
        )
        .map_err(|e| format!("screenshot fixture RefusedSort.sheet: {e}"))?;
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
        Shot::RowMenu
            | Shot::ColumnMenu
            | Shot::TabMenu
            | Shot::RenameInPlace
            | Shot::InsertAnyway
            | Shot::ManyTabsNarrow
    ) {
        write_sheet_menu_fixtures(tmp.path())?;
    }
    if matches!(
        shot,
        Shot::CopyOutline | Shot::FillPreviewDrag | Shot::FillResult | Shot::PasteRefused
    ) {
        fs::write(
            tmp.path().join("Clipboard.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:C1 bold\n@rows 1\n1\t10\t=A1*B1\t=SUM(A1:A2)\t\t=SEQUENCE(2,2)\n2\t20\n3\t30\n",
        )
        .map_err(|e| format!("screenshot fixture Clipboard.sheet: {e}"))?;
    }
    if matches!(
        shot,
        Shot::SidebarFolders
            | Shot::Home
            | Shot::Palette
            | Shot::Backlinks
            | Shot::ImportDropTarget
    ) {
        write_organise_fixtures(tmp.path(), matches!(shot, Shot::Palette | Shot::Backlinks))?;
    }
    if matches!(
        shot,
        Shot::ThreeRefs | Shot::PickOtherSheet | Shot::ErrorExplanation | Shot::ErrorNarrow
    ) {
        write_pick_fixtures(tmp.path())?;
    }
    let incoming = TempDir::new().map_err(|e| format!("incoming dir: {e}"))?;
    if matches!(shot, Shot::ImportTakenName) {
        fs::write(
            tmp.path().join("expenses.sheet"),
            "# rain-spreadsheet 1\n\n@sheet expenses\n@rows 1\nName\n",
        )
        .map_err(|e| format!("screenshot fixture expenses.sheet: {e}"))?;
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
        Shot::NarrowWindow | Shot::ManyTabsNarrow | Shot::ErrorNarrow | Shot::SortDialogNarrow => {
            (760.0, 560.0)
        }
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
        Shot::ImportReport => {
            let source = incoming.path().join("report_groups.xlsx");
            fs::write(
                &source,
                include_bytes!("../tests/fixtures/report_groups.xlsx"),
            )
            .map_err(|e| format!("fixture: {e}"))?;
            stepper.update(move |app, _tx| app.begin_import_path(source, None));
            wait_for(&mut stepper, "import report", |app| {
                app.import_modal().is_some_and(|modal| modal.report_ready())
            })?;
        }
        Shot::ImportRefused => {
            let source = incoming.path().join("locked.xlsx");
            fs::write(&source, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1locked")
                .map_err(|e| format!("fixture: {e}"))?;
            stepper.update(move |app, _tx| app.begin_import_path(source, None));
            wait_for(&mut stepper, "refused import", |app| {
                app.file_message_modal().is_some()
            })?;
        }
        Shot::ImportCsv | Shot::ImportTakenName => {
            let source = incoming.path().join("expenses.csv");
            fs::write(
                &source,
                "Date;Description;Amount;Balance;Code\n2024-01-05;Rent;\"-1.450,00\";\"2.540,00\";00412\n2024-02-05;Groceries;\"-512,40\";\"2.027,60\";00413\n",
            )
            .map_err(|e| format!("fixture: {e}"))?;
            stepper.update(move |app, _tx| app.begin_import_path(source, None));
            wait_for(&mut stepper, "csv report", |app| {
                app.import_modal().is_some_and(|modal| modal.report_ready())
            })?;
            if matches!(shot, Shot::ImportTakenName) {
                stepper.update(|app, _tx| {
                    let modal = app.import_modal_mut();
                    modal.name.replace_text("expenses".to_owned());
                    modal.name_auto = false;
                });
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
        }
        Shot::ImportDropTarget => {
            stepper.update(|app, _tx| {
                app.refresh_folders();
                app.refresh_pages();
                app.refresh_spreadsheets();
            });
            wait_for(&mut stepper, "drop fixtures listed", |app| {
                app.pages.iter().any(|p| p.path.as_str() == "Work/Plan.md")
            })?;
            let rect = stepper
                .runtime()
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("sidebar-folder-Work"))
                .map(|e| e.rect)
                .ok_or_else(|| "Work folder row missing".to_owned())?;
            let source = incoming.path().join("import_groups.xlsx");
            fs::write(
                &source,
                include_bytes!("../tests/fixtures/import_groups.xlsx"),
            )
            .map_err(|e| format!("fixture: {e}"))?;
            stepper.runtime_mut().drag_files(
                vec![source],
                Some((rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5)),
            );
            wait_for(&mut stepper, "folder file drop hover", |app| {
                app.file_transfer.file_drop_target.is_some()
            })?;
            stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
        }
        Shot::ExportDone => {
            let path = path.expect("spreadsheet path");
            stepper.update(|app, _tx| app.open_spreadsheet(path));
            wait_for(&mut stepper, "budget loaded for export", |app| {
                app.active_view == ActiveView::Spreadsheet
                    && app.spreadsheet.active_sheet_name() == Some("Budget")
                    && app.export_applicable()
            })?;
            stepper.update(|app, _tx| {
                app.request_export();
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
                if stepper.runtime().file_dialog().is_some() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("save dialog did not open".to_owned());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let downloads = incoming.path().join("Downloads");
            fs::create_dir_all(&downloads).map_err(|e| format!("Downloads dir: {e}"))?;
            let dest = downloads.join("Budget.xlsx");
            stepper
                .runtime_mut()
                .resolve_save_file_dialog(Some(SaveFileChoice {
                    path: dest,
                    filter_index: Some(0),
                }))
                .map_err(|e| format!("resolve save dialog: {e}"))?;
            wait_for(&mut stepper, "export done message", |app| {
                app.export_done_modal().is_some()
            })?;
        }
        _ => {
            let path = path.expect("spreadsheet path");
            stepper.update(|app, _tx| app.open_spreadsheet(path));
        }
    }
    match shot {
        Shot::SidebarFolders
        | Shot::Home
        | Shot::Palette
        | Shot::Backlinks
        | Shot::ImportReport
        | Shot::ImportRefused
        | Shot::ImportCsv
        | Shot::ImportTakenName
        | Shot::ImportDropTarget
        | Shot::ExportDone => {}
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
        Shot::RowMenu | Shot::ColumnMenu | Shot::TabMenu | Shot::RenameInPlace => {
            wait_for(&mut stepper, "menus sheet loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .contains_key(&CellRef::parse_a1("A1").unwrap())
                    && app.spreadsheet.chrome.grid_rect.is_some()
            })?;
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
            match shot {
                Shot::RowMenu => {
                    stepper.update(|app, tx| {
                        app.spreadsheet.set_selection(GridSelection {
                            anchor: GridCellPos::new(23, 0),
                            focus: GridCellPos::new(25, 0),
                            kind: crate::ui::grid::GridSelectionKind::Rows,
                        });
                        let rect = app
                            .spreadsheet
                            .chrome
                            .grid_rect
                            .unwrap_or([300.0, 200.0, 700.0, 500.0]);
                        let anchor = [
                            rect[0] + 36.0,
                            rect[1] + HEADING_HEIGHT + 23.0 * ROW_HEIGHT + 13.0,
                        ];
                        app.open_row_heading_menu(23, anchor, tx);
                    });
                }
                Shot::ColumnMenu => {
                    stepper.update(|app, tx| {
                        app.spreadsheet.set_selection(GridSelection {
                            anchor: GridCellPos::new(0, 1),
                            focus: GridCellPos::new(0, 2),
                            kind: crate::ui::grid::GridSelectionKind::Columns,
                        });
                        let rect = app
                            .spreadsheet
                            .chrome
                            .grid_rect
                            .unwrap_or([300.0, 200.0, 700.0, 500.0]);
                        let anchor = [rect[0] + 190.0, rect[1] + 12.0];
                        app.open_column_heading_menu(1, anchor, tx);
                    });
                }
                Shot::TabMenu => {
                    stepper.update(|app, tx| {
                        let rect = app
                            .spreadsheet
                            .chrome
                            .tab_rects
                            .get(&1)
                            .copied()
                            .unwrap_or([360.0, 770.0, 90.0, 24.0]);
                        app.open_sheet_menu(1, [rect[0], rect[1] + rect[3]], tx);
                    });
                }
                _ => {
                    stepper.update(|app, tx| {
                        app.start_sheet_rename(0, tx);
                    });
                }
            }
        }
        Shot::InsertAnyway => {
            wait_for(&mut stepper, "refusal sheet loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .get(&CellRef::parse_a1("H1").unwrap())
                        .is_some_and(|cell| cell.displayed == "16")
                    && app.spreadsheet.chrome.grid_rect.is_some()
            })?;
            stepper.update(|app, tx| {
                app.spreadsheet.set_selection(GridSelection {
                    anchor: GridCellPos::new(1, 0),
                    focus: GridCellPos::new(1, 0),
                    kind: crate::ui::grid::GridSelectionKind::Rows,
                });
                let rect = app
                    .spreadsheet
                    .chrome
                    .grid_rect
                    .unwrap_or([300.0, 200.0, 700.0, 500.0]);
                let anchor = [rect[0] + 36.0, rect[1] + HEADING_HEIGHT + ROW_HEIGHT + 12.0];
                app.open_row_heading_menu(1, anchor, tx);
                app.run_sheet_menu_action(
                    crate::sheet_actions::SheetMenuAction::InsertRowsAbove,
                    tx,
                );
            });
            wait_for(&mut stepper, "result change refusal", |app| {
                app.spreadsheet.chrome.result_refusal.is_some()
            })?;
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
        }
        Shot::ThreeRefs | Shot::PickOtherSheet | Shot::ErrorExplanation | Shot::ErrorNarrow => {
            wait_for(&mut stepper, "picking sheet loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .contains_key(&CellRef::parse_a1("A1").unwrap())
                    && app.spreadsheet.chrome.grid_rect.is_some()
            })?;
            if matches!(shot, Shot::ErrorNarrow) {
                stepper.update(|app, _tx| app.set_sidebar_open(true));
            }
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
            match shot {
                Shot::ThreeRefs => {
                    stepper.update(|app, _tx| {
                        app.spreadsheet.set_selection(GridSelection::single(5, 0));
                        app.spreadsheet.sync_edit_to_selection();
                        let text = "=B2+B3+C4".to_owned();
                        app.spreadsheet.edit.buffer.replace_text(text.clone());
                        app.spreadsheet.edit.formula_buffer.replace_text(text);
                        let len = app.spreadsheet.edit.buffer.text.len();
                        app.spreadsheet.edit.buffer.set_caret(len);
                        app.spreadsheet.edit.formula_buffer.set_caret(len);
                        app.handle_sheet_editor_changed_from(EditOrigin::Cell);
                    });
                }
                Shot::PickOtherSheet => {
                    stepper.update(|app, _tx| {
                        app.spreadsheet.set_selection(GridSelection::single(5, 0));
                        app.spreadsheet.sync_edit_to_selection();
                        let text = "=SUM(B2:B3)+'My Sheet'!B2:C2".to_owned();
                        app.spreadsheet.edit.buffer.replace_text(text.clone());
                        app.spreadsheet.edit.formula_buffer.replace_text(text);
                        let len = app.spreadsheet.edit.buffer.text.len();
                        app.spreadsheet.edit.buffer.set_caret(len);
                        app.spreadsheet.edit.formula_buffer.set_caret(len);
                        app.handle_sheet_editor_changed_from(EditOrigin::Cell);
                        app.switch_sheet(1);
                    });
                }
                _ => {
                    stepper.update(|app, _tx| {
                        app.spreadsheet.set_selection(GridSelection::single(1, 2));
                        app.spreadsheet.sync_edit_to_selection();
                    });
                    wait_for(&mut stepper, "error cell shown", |app| {
                        app.spreadsheet
                            .cells
                            .get(&CellRef::parse_a1("C2").unwrap())
                            .is_some_and(|cell| cell.error.is_some())
                    })?;
                }
            }
        }
        Shot::ManyTabsNarrow => {
            wait_for(&mut stepper, "many tabs loaded", |app| {
                app.spreadsheet
                    .overview
                    .as_ref()
                    .is_some_and(|overview| overview.sheets.len() == 12)
                    && app.spreadsheet.active_sheet_name().is_some()
            })?;
            stepper.update(|app, _tx| app.switch_sheet(1));
            for _ in 0..5 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
        }
        Shot::CopyOutline | Shot::FillPreviewDrag | Shot::FillResult | Shot::PasteRefused => {
            wait_for(&mut stepper, "clipboard sheet loaded", |app| {
                app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .get(&CellRef::parse_a1("C1").unwrap())
                        .is_some_and(|cell| cell.displayed == "10")
                    && app.spreadsheet.chrome.grid_rect.is_some()
            })?;
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
            match shot {
                Shot::CopyOutline => {
                    stepper.update(|app, _tx| {
                        let range = rain_core::CellRange::parse_a1("A1:B2").unwrap();
                        app.spreadsheet.set_selection(GridSelection::cells(
                            GridCellPos::new(0, 0),
                            GridCellPos::new(1, 1),
                        ));
                        app.spreadsheet.clipboard.active =
                            Some(crate::sheet_clipboard::ActiveSheetClipboard {
                                path: SpreadsheetPath::new("Clipboard.sheet").unwrap(),
                                sheet: "Data".to_owned(),
                                range,
                                cut: false,
                            });
                    });
                }
                Shot::FillPreviewDrag => {
                    stepper.update(|app, _tx| {
                        let path = SpreadsheetPath::new("Clipboard.sheet").unwrap();
                        let source = rain_core::CellRange::parse_a1("A1:A2").unwrap();
                        let target = rain_core::CellRange::parse_a1("A3:A4").unwrap();
                        app.spreadsheet.set_selection(GridSelection::cells(
                            GridCellPos::new(0, 0),
                            GridCellPos::new(1, 0),
                        ));
                        app.spreadsheet.clipboard.fill_drag =
                            Some(crate::sheet_clipboard::FillDragState {
                                path: path.clone(),
                                sheet: "Data".to_owned(),
                                source,
                                pointer: (500.0, 400.0),
                            });
                        app.spreadsheet.clipboard.fill_preview =
                            Some(crate::sheet_clipboard::FillPreview {
                                path,
                                sheet: "Data".to_owned(),
                                source,
                                target,
                                label: "4".to_owned(),
                            });
                    });
                }
                Shot::FillResult => {
                    stepper.update(|app, _tx| {
                        let path = SpreadsheetPath::new("Clipboard.sheet").unwrap();
                        app.enqueue_clipboard_ops(
                            path,
                            vec![rain_core::EditOp::Fill {
                                sheet: "Data".to_owned(),
                                source: rain_core::CellRange::parse_a1("A1:A2").unwrap(),
                                target: rain_core::CellRange::parse_a1("A3:A5").unwrap(),
                                skip_rows: Vec::new(),
                            }],
                        );
                    });
                    wait_for(&mut stepper, "fill result", |app| {
                        app.spreadsheet.edit.in_flight.is_none()
                            && app.spreadsheet.edit.queue.is_empty()
                            && app
                                .spreadsheet
                                .cells
                                .get(&CellRef::parse_a1("A5").unwrap())
                                .is_some_and(|cell| cell.displayed == "5")
                    })?;
                }
                Shot::PasteRefused => {
                    stepper.update(|app, _tx| {
                        app.spreadsheet.set_selection(GridSelection::single(1, 5));
                        let block = rain_core::block_from_tsv(&[vec!["x".to_owned()]], |field| {
                            Some(rain_core::CellValue::Text(field.to_owned()))
                        });
                        app.start_paste_block(block);
                    });
                    wait_for(&mut stepper, "paste refusal notice", |app| {
                        app.spreadsheet.edit.notice.is_some()
                    })?;
                }
                _ => {}
            }
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
        }
        Shot::SortMenu
        | Shot::SortDialog
        | Shot::SortDialogNarrow
        | Shot::SortRefused
        | Shot::FilterList
        | Shot::FilteredTable => {
            wait_for(&mut stepper, "sort/filter sheet loaded", |app| {
                app.active_view == ActiveView::Spreadsheet
                    && app.spreadsheet.active_sheet_name() == Some("Data")
                    && app
                        .spreadsheet
                        .cells
                        .get(&CellRef::parse_a1("A1").unwrap())
                        .is_some_and(|cell| cell.displayed == "Name")
                    && (matches!(shot, Shot::SortRefused)
                        || app
                            .spreadsheet
                            .cells
                            .get(&CellRef::parse_a1("D2").unwrap())
                            .is_some_and(|cell| cell.displayed == "40"))
                    && app.spreadsheet.chrome.grid_rect.is_some()
            })?;
            for _ in 0..2 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
            match shot {
                Shot::SortMenu => {
                    stepper.update(|app, tx| {
                        let rect = app
                            .spreadsheet
                            .chrome
                            .grid_rect
                            .unwrap_or([40.0, 140.0, 1200.0, 560.0]);
                        app.open_column_heading_menu(1, [rect[0] + 160.0, rect[1] + 12.0], tx);
                    });
                }
                Shot::SortDialog | Shot::SortDialogNarrow => {
                    stepper.update(|app, tx| {
                        app.open_sort_dialog(1, rain_core::SortDirection::Asc, true, tx);
                        if let Some(dialog) = app.spreadsheet.sort_dialog.as_mut() {
                            dialog.order = vec![
                                rain_core::SortColumn {
                                    column: 2,
                                    direction: rain_core::SortDirection::Asc,
                                },
                                rain_core::SortColumn {
                                    column: 3,
                                    direction: rain_core::SortDirection::Desc,
                                },
                            ];
                        }
                        if matches!(shot, Shot::SortDialogNarrow) {
                            app.sort_dialog_open_dropdown(
                                1,
                                crate::sheet_sort::SortField::Direction,
                                tx,
                            );
                        }
                    });
                }
                Shot::SortRefused => {
                    stepper.update(|app, tx| {
                        app.open_sort_dialog(1, rain_core::SortDirection::Asc, false, tx);
                    });
                    stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
                    stepper.update(|app, tx| app.apply_sort_dialog(tx));
                    wait_for(&mut stepper, "sort refusal notice", |app| {
                        app.spreadsheet
                            .edit
                            .notice
                            .as_deref()
                            .is_some_and(|notice| notice.contains("Cannot sort"))
                    })?;
                }
                Shot::FilterList => {
                    stepper.update(|app, tx| app.open_filter_panel(1, tx));
                    wait_for(&mut stepper, "filter values", |app| {
                        app.spreadsheet
                            .filters
                            .panel
                            .as_ref()
                            .is_some_and(|panel| panel.selection_initialized)
                    })?;
                }
                Shot::FilteredTable => {
                    stepper.update(|app, tx| app.open_filter_panel(1, tx));
                    wait_for(&mut stepper, "filter values", |app| {
                        app.spreadsheet
                            .filters
                            .panel
                            .as_ref()
                            .is_some_and(|panel| panel.selection_initialized)
                    })?;
                    stepper.update(|app, tx| {
                        app.filter_panel_set_condition(
                            crate::sheet_filter::FilterCondition::Number {
                                op: crate::sheet_filter::NumberOp::MoreThan,
                                a: String::new(),
                                b: String::new(),
                            },
                        );
                        if let Some(panel) = app.spreadsheet.filters.panel.as_mut() {
                            panel.condition_a.replace_text("15".to_owned());
                        }
                        app.filter_panel_apply(tx);
                    });
                    wait_for(&mut stepper, "filter applied", |app| {
                        app.spreadsheet
                            .active_sheet_filter()
                            .is_some_and(|filter| filter.shown_table_rows() == 1)
                    })?;
                }
                _ => {}
            }
            for _ in 0..3 {
                stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            }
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

fn write_pick_fixtures(vault: &Path) -> Result<(), String> {
    fs::write(
        vault.join("References.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=140 B=110 C=110\n@format A1:C1 bold\n@rows 1\nCategory\tPlanned\tActual\nRent\t1450\t1450\nGroceries\t600\t512.4\nTransport\t120\t86\n\n@sheet My Sheet\n@columns A=120 B=120 C=120\n@rows 1\nItem\tQ1\tQ2\nUtilities\t180\t203.15\n",
    )
    .map_err(|e| format!("screenshot fixture References.sheet: {e}"))?;
    fs::write(
        vault.join("Errors.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=110 C=150\n@format A1:C1 bold\n@rows 1\nItem\tCheck\tTotal\nRent\t=1/0\t=B2\n",
    )
    .map_err(|e| format!("screenshot fixture Errors.sheet: {e}"))?;
    Ok(())
}

fn write_sheet_menu_fixtures(vault: &Path) -> Result<(), String> {
    let rows = [
        ("Rent", "1450", "1450"),
        ("Groceries", "600", "512.4"),
        ("Utilities", "180", "203.15"),
        ("Transport", "120", "86"),
        ("Eating out", "200", "241.8"),
        ("Insurance", "140", "140"),
        ("Phone", "45", "45"),
        ("Internet", "60", "60"),
        ("Subscriptions", "35", "42.5"),
        ("Gym", "50", "50"),
        ("Books", "30", "18"),
        ("Clothes", "80", "62"),
        ("Gifts", "40", "55"),
        ("Savings", "500", "500"),
        ("Emergency fund", "200", "200"),
        ("Pension", "300", "300"),
        ("Childcare", "450", "450"),
        ("Pets", "60", "48"),
        ("Garden", "25", "0"),
        ("Fuel", "90", "104"),
        ("Parking", "30", "18"),
        ("Repairs", "75", "120"),
        ("Cleaning", "40", "40"),
        ("Laundry", "20", "15"),
        ("Streaming", "25", "25"),
        ("Music", "15", "15"),
        ("Cloud storage", "10", "10"),
        ("Software", "35", "35"),
    ];
    let mut menus = String::from(
        "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96 C=80\n@frozen rows=1\n@format A1:C1 bold\n@rows 1\nCategory\tPlanned\tActual\n",
    );
    for (name, planned, actual) in rows {
        menus.push_str(&format!("{name}\t{planned}\t{actual}\n"));
    }
    menus.push_str(
        "Total\t=SUM(B2:B29)\t=SUM(C2:C29)\n\n@sheet Summary\n@rows 1\nMeasure\tValue\nSpent\t=Data!C30\n",
    );
    fs::write(vault.join("Menus.sheet"), menus)
        .map_err(|e| format!("screenshot fixture Menus.sheet: {e}"))?;
    fs::write(
        vault.join("Refusal.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=96 B=96 C=96 D=96 E=96 F=96 G=96 H=130\n@rows 1 H\n=SUM(A3:INDEX(A:F,4,2))\n@rows 3\n5\t4\n@rows 4\n\t7\n",
    )
    .map_err(|e| format!("screenshot fixture Refusal.sheet: {e}"))?;
    let names = [
        "Quarterly Budget 2026",
        "Projected Spending",
        "Annual Summary 2026",
        "Cash Flow Forecast",
        "Savings Tracker",
        "Travel Budget",
        "Home Renovation",
        "Grocery Planning",
        "Subscriptions List",
        "Income by Month",
        "Tax Estimate 2026",
        "Notes and Assumptions",
    ];
    let mut text = String::from("# rain-spreadsheet 1\n");
    for (index, name) in names.iter().enumerate() {
        text.push_str(&format!(
            "\n@sheet {name}\n@rows 1\nLabel\t{} \n",
            index + 1
        ));
    }
    fs::write(vault.join("ManyTabs.sheet"), text)
        .map_err(|e| format!("screenshot fixture ManyTabs.sheet: {e}"))?;
    Ok(())
}
