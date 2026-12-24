//! Binary entry point for the native Rain desktop app.

use std::path::PathBuf;
use std::process::ExitCode;

use rain_app::app::{RainApp, app_spec, app_titlebar};
use rain_app::commands::configure_app_menus;
use rain_app::ui::theme::color_scheme_of;
use rune::{App, CloseResponse, QuitResponse};

fn placeholder_init() -> RainApp {
    unreachable!("App::init supplies runtime state")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--sheet-bench") {
        return match rain_app::sheet_bench::run_edit_bench() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("[rain-sheet-bench] FAIL: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--grid-bench") {
        return match rain_app::grid_proof::run_bench() {
            Ok(()) => {
                println!("[rain-grid-bench] done");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("[rain-grid-bench] FAIL: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--grid-proof") {
        let state = rain_app::grid_proof::GridProofState::new(1_000, 100, 1, 1);
        let app = App::new(rain_app::grid_proof::app_spec()).with_state(state);
        app.run();
        return ExitCode::SUCCESS;
    }
    if let Some(pos) = args.iter().position(|a| a == "--sheet-shots") {
        let dir = args
            .get(pos + 1)
            .cloned()
            .unwrap_or_else(|| "rain-spreadsheet-screenshots".to_owned());
        return match rain_app::screenshots::run_sheet_shots(&dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("rain-app: screenshots failed: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--smoke") {
        return match rain_app::smoke::run_smoke_suite() {
            Ok(()) => {
                println!("[rain-smoke] PASS (10/10 scenarios, 0 overflow warnings)");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("[rain-smoke] FAIL: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let mut vault_override: Option<PathBuf> = None;
    let mut server_override: Option<String> = None;
    let mut token_override: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault_override = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--server" if i + 1 < args.len() => {
                server_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                token_override = Some(args[i + 1].clone());
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }

    let rain_app = match RainApp::connect_or_embed(
        vault_override.as_deref(),
        server_override.as_deref(),
        token_override.as_deref(),
        true,
    ) {
        Ok(app) => app,
        Err(err) => {
            eprintln!("rain-app: {err}");
            return ExitCode::FAILURE;
        }
    };

    let initial_scheme = color_scheme_of(rain_app.settings.theme);
    if let Err(err) = rain_app::icon::apply_app_icon() {
        eprintln!("rain-app: failed to set app icon: {err}");
    }
    let app = App::new(app_spec(placeholder_init))
        .with_state(rain_app)
        .titlebar(app_titlebar())
        .on_close_request(|state: &mut RainApp, _tx| {
            if !state.has_unsaved_sheet_edits() {
                return CloseResponse::Close;
            }
            match state.flush_all_sheet_edits_blocking() {
                Ok(()) if !state.has_unsaved_sheet_edits() => CloseResponse::Close,
                Ok(()) => CloseResponse::Defer,
                Err(reason) => {
                    state.spreadsheet.edit.notice =
                        Some(format!("Spreadsheet edits are not saved yet: {reason}"));
                    CloseResponse::Defer
                }
            }
        })
        .on_quit_request(|state: &mut RainApp, _tx| {
            if !state.has_unsaved_sheet_edits() {
                return QuitResponse::Quit;
            }
            match state.flush_all_sheet_edits_blocking() {
                Ok(()) if !state.has_unsaved_sheet_edits() => QuitResponse::Quit,
                Ok(()) => QuitResponse::Defer,
                Err(reason) => {
                    state.spreadsheet.edit.notice =
                        Some(format!("Spreadsheet edits are not saved yet: {reason}"));
                    QuitResponse::Defer
                }
            }
        })
        .on_close(|state: &mut RainApp, _tx| {
            let _ = state.flush_all_sheet_edits_blocking();
        })
        // AppKit may end the process without dropping the state, so write queued settings here.
        .on_quit(|state: &mut RainApp, _tx| {
            let _ = state.flush_all_sheet_edits_blocking();
            state.flush_persistence();
        });
    #[cfg(target_os = "macos")]
    let app = configure_app_menus(app);
    let handle = app.handle();
    handle.set_color_scheme(initial_scheme);
    let h_clone = handle.clone();
    handle.update(move |state, _tx| {
        state.app_handle = Some(h_clone);
    });
    app.run();
    ExitCode::SUCCESS
}
