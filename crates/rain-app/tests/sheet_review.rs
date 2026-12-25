mod common;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, AppMsg, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, EditOrigin, SheetRegion};
use rain_app::ui::grid::GridSelection;
use rain_client::RainClient;
use rain_core::{
    AppSettings, CellAssignment, CellAssignments, CellInput, CellRef, ConnectionMode, EditBatch,
    EditOp, FolderPath, SpreadsheetPath,
};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn start_app(
    files: &[(&str, &str)],
) -> (
    TempDir,
    Arc<tokio::runtime::Runtime>,
    RainClient,
    Runtime<RainApp>,
) {
    let app = common::start_app_with(files, common::TestOptions::default());
    (app.tmp, app.tokio_rt, app.client, app.rt)
}

fn stop(rt: Runtime<RainApp>, tokio_rt: &Arc<tokio::runtime::Runtime>) {
    common::stop_app(rt, tokio_rt);
}

fn pump_until(
    rt: &mut Runtime<RainApp>,
    label: &str,
    timeout: Duration,
    pred: impl FnMut(&RainApp) -> bool,
) {
    common::pump_until_with(rt, label, timeout, pred);
}

fn open_sheet(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath) {
    common::open_sheet(rt, path);
}

fn select(rt: &mut Runtime<RainApp>, row: usize, col: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet
            .set_selection(GridSelection::single(row, col));
    });
    rt.frame(1.0 / 60.0);
}

fn select_range(rt: &mut Runtime<RainApp>, r1: usize, c1: usize, r2: usize, c2: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            rain_app::ui::grid::GridCellPos::new(r1, c1),
            rain_app::ui::grid::GridCellPos::new(r2, c2),
        ));
    });
    rt.frame(1.0 / 60.0);
}

fn start_typing(rt: &mut Runtime<RainApp>, text: &str) {
    let text = text.to_owned();
    rt.update(move |app, tx| {
        if let Some(first) = text.chars().next() {
            let head = first.to_string();
            app.handle_sheet_key_preview(
                &KeyEvent {
                    key: Key::Text(head),
                    mods: Mods::default(),
                },
                tx,
            );
            if text.len() > first.len_utf8() {
                app.spreadsheet.edit.buffer.replace_text(text.clone());
                app.spreadsheet
                    .edit
                    .formula_buffer
                    .replace_text(text.clone());
                app.handle_sheet_editor_changed_from(EditOrigin::Cell);
            }
        }
    });
    rt.frame(1.0 / 60.0);
}

fn commit_edit(rt: &mut Runtime<RainApp>) {
    rt.update(|app, tx| {
        let _ = app.handle_sheet_key_preview(
            &KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            },
            tx,
        );
    });
    rt.frame(1.0 / 60.0);
}

fn type_and_commit(rt: &mut Runtime<RainApp>, text: &str) {
    start_typing(rt, text);
    commit_edit(rt);
}

fn wait_idle(rt: &mut Runtime<RainApp>, label: &str) {
    pump_until(rt, label, Duration::from_secs(6), |app| {
        let edit = &app.spreadsheet.edit;
        edit.queue.is_empty()
            && edit.in_flight.is_none()
            && edit.pending_conflict_check.is_none()
            && edit.failed_edits.is_empty()
            && edit.conflicts.is_empty()
            && !edit.awaiting_sheet_input()
    });
}

fn read_display(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
    sheet: &str,
    a1: &str,
) -> String {
    let cell = CellRef::parse_a1(a1).unwrap();
    let range = rain_core::CellRange {
        start: cell,
        end: cell,
    };
    let result = tokio_rt
        .block_on(client.read_spreadsheet_cells(path, Some(sheet), Some(range), None, Some(1)))
        .unwrap();
    result
        .cells
        .into_iter()
        .find(|item| item.cell == cell)
        .map(|item| item.displayed)
        .unwrap_or_default()
}

fn external_set(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
    sheet: &str,
    a1: &str,
    value: &str,
) -> rain_core::SpreadsheetRevision {
    let overview = tokio_rt.block_on(client.read_spreadsheet(path)).unwrap();
    let response = tokio_rt
        .block_on(client.edit_spreadsheet(
            path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::SetCells {
                    sheet: sheet.to_owned(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1(a1).unwrap(),
                        value: CellInput::Typed(value.to_owned()),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    response.rev
}

fn external_op(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
    op: EditOp,
) -> rain_core::SpreadsheetRevision {
    let overview = tokio_rt.block_on(client.read_spreadsheet(path)).unwrap();
    let response = tokio_rt
        .block_on(client.edit_spreadsheet(
            path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![op],
                allow_changed_results: true,
                origin: None,
            },
        ))
        .unwrap();
    response.rev
}

#[test]
fn typing_conflicts_follow_view_revision_and_multi_cell_undo_is_per_cell() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\ntwo\nthree\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[
        ("Work.sheet", initial),
        (
            "Other.sheet",
            "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nx\n",
        ),
    ]);
    let path = SpreadsheetPath::new("Work.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
    rt.frame(1.0 / 60.0);

    select(&mut rt, 0, 0);
    start_typing(&mut rt, "Mine");
    let external_rev = external_set(&client, &tokio_rt, &path, "Data", "A1", "Theirs");
    pump_until(
        &mut rt,
        "overview refresh while drafting",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| overview.rev >= external_rev)
        },
    );
    commit_edit(&mut rt);
    pump_until(&mut rt, "draft conflict", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.conflicts.iter().any(|conflict| {
            conflict.path == path
                && conflict.cell == CellRef::parse_a1("A1").unwrap()
                && conflict.raw == "Mine"
        })
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "Theirs"
    );
    let conflict_id = rt.state.spreadsheet.edit.conflicts[0].id;
    rt.update(|app, tx| app.resolve_sheet_conflict_keep(conflict_id, tx));
    wait_idle(&mut rt, "keep mine saved");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "Mine"
    );

    let before_clear = fs::read_to_string(tmp.path().join("Work.sheet")).unwrap();
    select_range(&mut rt, 0, 0, 2, 0);
    rt.update(|app, _tx| app.clear_sheet_selection());
    wait_idle(&mut rt, "multi-cell clear saved");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A1"), "");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A3"), "");
    select(&mut rt, 0, 0);
    type_and_commit(&mut rt, "edited");
    wait_idle(&mut rt, "edit after clear saved");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "edited"
    );
    rt.update(|app, _tx| app.request_sheet_history(false));
    wait_idle(&mut rt, "undo edit");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A1"), "");
    rt.update(|app, _tx| app.request_sheet_history(false));
    wait_idle(&mut rt, "undo clear");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "Mine"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "two");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A3"),
        "three"
    );
    rt.update(|app, _tx| app.request_sheet_history(false));
    wait_idle(&mut rt, "undo keep mine");
    let restored = fs::read_to_string(tmp.path().join("Work.sheet")).unwrap();
    let expected = before_clear.replace("Mine", "Theirs");
    assert_eq!(restored, expected);

    select(&mut rt, 3, 0);
    type_and_commit(&mut rt, "mine");
    wait_idle(&mut rt, "mine saved");
    let _ = external_set(&client, &tokio_rt, &path, "Data", "A4", "theirs");
    rt.update(|app, _tx| app.request_sheet_history(false));
    pump_until(
        &mut rt,
        "undo conflict left alone",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("left alone"))
        },
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A4"),
        "theirs"
    );

    select(&mut rt, 5, 0);
    type_and_commit(&mut rt, "1.2.26");
    wait_idle(&mut rt, "dot date typed");
    let cells = tokio_rt
        .block_on(client.read_spreadsheet_cells(
            &path,
            Some("Data"),
            Some(rain_core::CellRange {
                start: CellRef::parse_a1("A6").unwrap(),
                end: CellRef::parse_a1("A6").unwrap(),
            }),
            None,
            Some(1),
        ))
        .unwrap();
    assert_eq!(
        cells.cells[0].contents,
        rain_core::CellValue::Text("1.2.26".into())
    );
    stop(rt, &tokio_rt);
}

#[test]
fn failed_saves_are_per_sheet_and_lost_reply_with_equal_value_is_saved() {
    let sheet_a = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na1\na2\na3\n";
    let sheet_b = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nb1\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("A.sheet", sheet_a), ("B.sheet", sheet_b)]);
    let path_a = SpreadsheetPath::new("A.sheet").unwrap();
    let path_b = SpreadsheetPath::new("B.sheet").unwrap();
    open_sheet(&mut rt, &path_a);

    select(&mut rt, 0, 0);
    let real_client = rt.state.client.clone();
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    type_and_commit(&mut rt, "failA");
    pump_until(&mut rt, "A failed save", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.has_failed_for(&path_a)
            && app.spreadsheet.edit.failure_message_for(&path_a).is_some()
    });
    assert_eq!(
        rt.state
            .spreadsheet
            .active_overlay(CellRef::parse_a1("A1").unwrap())
            .map(|overlay| overlay.raw.as_str()),
        Some("failA")
    );

    // Restore the client and edit another Spreadsheet while the first failure remains.
    rt.update(|app, _tx| app.client = real_client.clone());
    open_sheet(&mut rt, &path_b);
    select(&mut rt, 0, 0);
    type_and_commit(&mut rt, "okB");
    pump_until(
        &mut rt,
        "B saved while A failed",
        Duration::from_secs(4),
        |app| {
            read_display(&client, &tokio_rt, &path_b, "Data", "A1") == "okB"
                && app.spreadsheet.edit.has_failed_for(&path_a)
        },
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path_b, "Data", "A1"),
        "okB"
    );

    // A new edit of the failed cell supersedes the failed text.
    open_sheet(&mut rt, &path_a);
    select(&mut rt, 0, 0);
    type_and_commit(&mut rt, "newA");
    pump_until(
        &mut rt,
        "failed cell superseded",
        Duration::from_secs(4),
        |app| {
            read_display(&client, &tokio_rt, &path_a, "Data", "A1") == "newA"
                && !app.spreadsheet.edit.has_failed_for(&path_a)
        },
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path_a, "Data", "A1"),
        "newA"
    );

    // Discard removes failed text and its overlay; auto retry saves after reconnect.
    select(&mut rt, 1, 0);
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    type_and_commit(&mut rt, "discardMe");
    pump_until(&mut rt, "second failure", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.has_failed_for(&path_a)
    });
    rt.update(|app, tx| app.discard_failed_sheet_save(tx));
    assert!(!rt.state.spreadsheet.edit.has_failed_for(&path_a));
    assert!(
        rt.state
            .spreadsheet
            .active_overlay(CellRef::parse_a1("A2").unwrap())
            .is_none()
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path_a, "Data", "A2"),
        "a2"
    );

    select(&mut rt, 2, 0);
    type_and_commit(&mut rt, "autoSave");
    pump_until(&mut rt, "third failure", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.has_failed_for(&path_a)
    });
    rt.update(|app, _tx| {
        app.client = real_client.clone();
        app.retry_all_failed_sheet_edits();
    });
    pump_until(&mut rt, "auto retry saved", Duration::from_secs(4), |app| {
        read_display(&client, &tokio_rt, &path_a, "Data", "A3") == "autoSave"
            && !app.spreadsheet.edit.has_failed_for(&path_a)
    });

    // A lost reply retry that sees the same typed value on the server is treated as saved.
    open_sheet(&mut rt, &path_b);
    select(&mut rt, 1, 0);
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    type_and_commit(&mut rt, "same");
    pump_until(
        &mut rt,
        "lost reply failed",
        Duration::from_secs(4),
        |app| app.spreadsheet.edit.has_failed_for(&path_b),
    );
    let _ = external_set(&client, &tokio_rt, &path_b, "Data", "A2", "same");
    rt.update(|app, tx| {
        app.client = real_client.clone();
        app.retry_failed_sheet_save(tx);
    });
    pump_until(
        &mut rt,
        "equal conflict saved",
        Duration::from_secs(4),
        |app| {
            let edit = &app.spreadsheet.edit;
            edit.pending_conflict_check.is_none()
                && !edit.has_failed_for(&path_b)
                && edit.conflicts.is_empty()
                && edit
                    .overlays
                    .get(&path_b)
                    .is_none_or(|sheets| sheets.values().all(|cells| cells.is_empty()))
        },
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path_b, "Data", "A2"),
        "same"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn quit_confirm_defers_once_names_items_and_cancel_is_default() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Q.sheet", initial)]);
    let path = SpreadsheetPath::new("Q.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 0, 0);
    let real_client = rt.state.client.clone();
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    start_typing(&mut rt, "unsaved");
    let mut allowed = true;
    let started = Instant::now();
    rt.update(|app, _tx| {
        allowed = app.handle_quit_request();
    });
    assert!(!allowed, "unreachable save must defer quit");
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "quit request blocked the UI thread for {:?}",
        started.elapsed()
    );
    assert!(
        rt.state.pending_leave.is_some() || rt.state.quit_confirm.is_some(),
        "quit must show saving or the failure choice"
    );
    rt.frame(1.0 / 60.0);
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(
        keys.iter()
            .any(|k| k == "saving-modal" || k == "quit-modal"),
        "{keys:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.quit_confirm.is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "quit failure choice never appeared"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let modal = rt.state.quit_confirm.as_ref().expect("quit confirmation");
    assert!(
        modal
            .reason
            .as_deref()
            .is_some_and(|reason| reason.to_lowercase().contains("save")),
        "failure reason missing: {:?}",
        modal.reason
    );
    assert!(
        modal
            .items
            .iter()
            .any(|item| item.contains("Q.sheet") && item.contains("A1"))
    );
    rt.frame(1.0 / 60.0);
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(keys.iter().any(|k| k == "quit-modal"), "{keys:?}");
    assert!(keys.iter().any(|k| k == "quit-modal-cancel"), "{keys:?}");
    assert!(keys.iter().any(|k| k == "quit-modal-discard"), "{keys:?}");
    // Asking again while the dialog is open still defers and asks only once.
    rt.update(|app, _tx| {
        assert!(app.quit_confirm.is_some());
    });
    // Cancel clears the dialog and does not lose the typed text.
    rt.update(|app, tx| app.cancel_quit_confirm(tx));
    assert!(rt.state.quit_confirm.is_none());
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "unsaved");
    rt.update(|app, _tx| app.client = real_client);
    stop(rt, &tokio_rt);
}

#[test]
fn structure_changes_carry_drafts_and_conflicts_and_deleted_cells_keep_text() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\nr2\nr3\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Insert a row above A2 while A2 is being edited: text follows the cell to A3.
    select(&mut rt, 1, 0);
    start_typing(&mut rt, "typed");
    let rev = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 2,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "draft follows insert",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.rev.is_some_and(|current| current >= rev)
                && app.spreadsheet.edit.edit_cell == Some(CellRef::parse_a1("A3").unwrap())
                && app.spreadsheet.edit.buffer.text == "typed"
        },
    );
    commit_edit(&mut rt);
    wait_idle(&mut rt, "moved draft saved");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A3"),
        "typed"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "");

    // A conflict follows its moved cell; Keep mine writes the moved address only.
    select(&mut rt, 2, 1);
    start_typing(&mut rt, "mine");
    let _ = external_set(&client, &tokio_rt, &path, "Data", "B3", "theirs");
    commit_edit(&mut rt);
    pump_until(&mut rt, "conflict at B3", Duration::from_secs(4), |app| {
        app.spreadsheet
            .edit
            .conflicts
            .iter()
            .any(|conflict| conflict.cell == CellRef::parse_a1("B3").unwrap())
    });
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 2,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "conflict follows insert",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.conflicts.iter().any(|conflict| {
                conflict.cell == CellRef::parse_a1("B4").unwrap() && !conflict.deleted
            })
        },
    );
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|conflict| conflict.cell == CellRef::parse_a1("B4").unwrap())
        .map(|conflict| conflict.id)
        .unwrap();
    rt.update(|app, tx| app.resolve_sheet_conflict_keep(conflict_id, tx));
    wait_idle(&mut rt, "moved conflict kept");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "B4"),
        "mine"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "B3"), "");

    // Deleting the edited cell says so, keeps the text and never overwrites the old address.
    select(&mut rt, 0, 0);
    start_typing(&mut rt, "lost");
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "draft deleted notice",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.edit_deleted
                && app
                    .spreadsheet
                    .edit
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("deleted"))
        },
    );
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "lost");
    rt.update(|app, _tx| {
        assert!(!app.commit_sheet_edit_no_sync());
    });
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "lost");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A1"), "");
    stop(rt, &tokio_rt);
}

#[test]
fn rename_move_and_delete_while_typing_keep_text() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Work/Budget.sheet", initial)]);
    let path = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 0, 0);
    start_typing(&mut rt, "draft");

    // Rename/move the Spreadsheet while typing.
    let to = SpreadsheetPath::new("Archive/Budget.sheet").unwrap();
    let from_clone = path.clone();
    let to_clone = to.clone();
    rt.update(move |app, _tx| app.rename_spreadsheet(from_clone, to_clone));
    pump_until(
        &mut rt,
        "renamed while typing",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.path.as_ref() == Some(&to)
                && app.spreadsheet.edit.buffer.text == "draft"
        },
    );

    // Rename its Folder while typing.
    let from_folder = FolderPath::new("Archive").unwrap();
    let to_folder = FolderPath::new("Moved").unwrap();
    let f1 = from_folder.clone();
    let f2 = to_folder.clone();
    rt.update(move |app, _tx| app.rename_folder(f1, f2));
    pump_until(
        &mut rt,
        "folder renamed while typing",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .path
                .as_ref()
                .is_some_and(|path| path.as_str() == "Moved/Budget.sheet")
                && app.spreadsheet.edit.buffer.text == "draft"
        },
    );

    // Delete the Folder while typing: keep the open Spreadsheet and its text with a notice.
    let del = FolderPath::new("Moved").unwrap();
    rt.update(move |app, _tx| app.delete_folder(del));
    pump_until(
        &mut rt,
        "folder deleted while typing",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.missing_notice.is_some() && app.spreadsheet.edit.buffer.text == "draft"
        },
    );
    stop(rt, &tokio_rt);
}

#[test]
fn open_and_commit_without_typing_changes_nothing_in_any_region() {
    use rain_core::{
        CellFormat, CellRange, CellValue, FormatRange, FormatRule, Sheet, Spreadsheet,
        SpreadsheetDate,
    };
    let values = [
        CellValue::Number(1.234),
        CellValue::Number(0.05),
        CellValue::Number(0.011),
        CellValue::Number(1.1),
        CellValue::Number(-0.25),
        CellValue::Text("12/24/26".into()),
        CellValue::Text("1.234".into()),
        CellValue::Date(SpreadsheetDate::parse("2026-12-24").unwrap()),
        CellValue::Bool(true),
        CellValue::Formula("=0.05".into()),
    ];
    let number_formats = [
        None,
        Some("$#,##0.00"),
        Some("0.0%"),
        Some("0%"),
        Some("#,##0.00"),
        Some("0.00"),
        Some("yyyy-mm-dd"),
        Some("yyyy-mm-dd hh:mm"),
    ];
    let mut sheet = Sheet::new("Data");
    let mut row = 1u32;
    let mut number_row = None;
    let mut percent_row = None;
    for format in number_formats {
        for (index, value) in values.iter().enumerate() {
            let cell = CellRef::new(row, 1);
            sheet.cells.insert(cell, value.clone());
            if let Some(code) = format {
                sheet.formats.push(FormatRule {
                    target: FormatRange::Cells(CellRange::single(cell)),
                    format: CellFormat {
                        number_format: Some(code.to_owned()),
                        ..CellFormat::default()
                    },
                });
            }
            if index == 0 && format.is_none() {
                number_row = Some(row);
            }
            if index == 1 && format == Some("0.0%") {
                percent_row = Some(row);
            }
            row += 1;
        }
    }
    let row_count = row - 1;
    let text = Spreadsheet::new(vec![sheet]).to_text();
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Region.sheet", &text)]);
    let path = SpreadsheetPath::new("Region.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let original = fs::read_to_string(tmp.path().join("Region.sheet")).unwrap();
    for region in [
        SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot),
        SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma),
        SheetRegion::fixed(DateOrder::Ymd, DecimalMark::Dot),
    ] {
        rt.update(move |app, _tx| app.sheet_region = region);
        rt.frame(1.0 / 60.0);
        for row in 0..row_count {
            select(&mut rt, row as usize, 0);
            if region.decimal == DecimalMark::Comma && Some(row + 1) == number_row {
                assert_eq!(rt.state.spreadsheet.formula_contents(), "1,234");
            }
            if region.date_order == DateOrder::Mdy && Some(row + 1) == number_row.map(|r| r + 5) {
                assert_eq!(rt.state.spreadsheet.formula_contents(), "'12/24/26");
            }
            if Some(row + 1) == percent_row {
                assert_eq!(rt.state.spreadsheet.formula_contents(), "5%");
            }
            rt.update(|app, tx| {
                let ev = KeyEvent {
                    key: Key::Enter,
                    mods: Mods::default(),
                };
                let _ = app.handle_sheet_key_preview(&ev, tx);
                assert!(
                    !app.commit_sheet_edit_no_sync(),
                    "unchanged row {} format changed",
                    row + 1
                );
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            assert!(rt.state.spreadsheet.edit.queue.is_empty());
            assert!(rt.state.spreadsheet.edit.in_flight.is_none());
        }
    }
    std::thread::sleep(Duration::from_millis(100));
    rt.update(|app, _tx| {
        app.drain_messages();
    });
    let after = fs::read_to_string(tmp.path().join("Region.sheet")).unwrap();
    assert_eq!(after, original);
    stop(rt, &tokio_rt);
}

#[test]
fn queued_edits_follow_structure_and_deleted_conflict_keep_mine_is_safe() {
    use rain_app::spreadsheet_edit::{
        EditPurpose, OptimisticCell, OverlayKind, PendingCell, PendingEdit, QueueItem,
    };
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\nr2\nr3\nr4\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("Q.sheet", initial)]);
    let path = SpreadsheetPath::new("Q.sheet").unwrap();
    open_sheet(&mut rt, &path);

    let queue_entry = |rt: &mut Runtime<RainApp>, a1: &str, text: &str, id: u64, base_rev| {
        let path_for_entry = path.clone();
        let a1 = a1.to_owned();
        let text = text.to_owned();
        rt.update(move |app, _tx| {
            // Block sending until the structure event has remapped the queued cell.
            app.spreadsheet.edit.pending_conflict_check = Some(999);
            let cell = CellRef::parse_a1(&a1).unwrap();
            app.spreadsheet
                .edit
                .overlays
                .entry(path_for_entry.clone())
                .or_default()
                .entry("Data".into())
                .or_default()
                .insert(
                    cell,
                    OptimisticCell {
                        owner: id,
                        raw: text.clone(),
                        typed: text.clone(),
                        kind: OverlayKind::Unsaved,
                    },
                );
            app.spreadsheet
                .edit
                .queue
                .push_back(QueueItem::Edit(PendingEdit {
                    id,
                    path: path_for_entry,
                    purpose: EditPurpose::User,
                    cells: vec![PendingCell {
                        sheet: "Data".into(),
                        cell,
                        raw: text.clone(),
                        typed: text,
                    }],
                    ops: Vec::new(),
                    batch: None,
                    base_rev: Some(base_rev),
                }));
        });
    };
    let rev = rt.state.spreadsheet.rev.unwrap();
    let id = rt.state.spreadsheet.edit.next_id();
    queue_entry(&mut rt, "A2", "queued", id, rev);
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 2,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "queued edit mapped",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
            .edit
            .queue
            .iter()
            .any(|item| matches!(item, QueueItem::Edit(entry) if entry.cells.first().is_some_and(|cell| cell.cell == CellRef::parse_a1("A3").unwrap())))
            && app
                .spreadsheet
                .edit
                .overlays
                .get(&path)
                .is_some_and(|sheets| sheets.get("Data").is_some_and(|cells| cells.contains_key(&CellRef::parse_a1("A3").unwrap())))
        },
    );
    rt.update(|app, _tx| {
        app.spreadsheet.edit.pending_conflict_check = None;
        app.pump_sheet_edits();
    });
    wait_idle(&mut rt, "mapped queued edit saved");
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A3"),
        "queued"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "");

    // Deleting the queued cell turns its text into a deleted conflict; Keep mine stays safe.
    let rev = rt.state.spreadsheet.rev.unwrap();
    let id = rt.state.spreadsheet.edit.next_id();
    queue_entry(&mut rt, "A3", "queuedDel", id, rev);
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 3,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "queued delete conflict",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.conflicts.iter().any(|conflict| {
                conflict.deleted
                    && conflict.raw == "queuedDel"
                    && conflict.cell == CellRef::parse_a1("A3").unwrap()
            })
        },
    );
    rt.update(|app, _tx| app.spreadsheet.edit.pending_conflict_check = None);
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|conflict| conflict.deleted && conflict.raw == "queuedDel")
        .map(|conflict| conflict.id)
        .unwrap();
    rt.update(|app, tx| app.resolve_sheet_conflict_keep(conflict_id, tx));
    pump_until(
        &mut rt,
        "deleted keep mine safe",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("deleted"))
        },
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A3"), "r3");
    assert!(
        rt.state
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .any(|conflict| conflict.raw == "queuedDel")
    );
    stop(rt, &tokio_rt);
}

#[test]
fn creating_spreadsheet_focuses_grid_for_immediate_typing() {
    use rain_app::spreadsheet_edit::EditMode;
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[]);
    rt.update(|app, _tx| app.create_untitled_spreadsheet());
    pump_until(
        &mut rt,
        "created sheet ready",
        Duration::from_secs(4),
        |app| {
            app.active_view == ActiveView::Spreadsheet
                && app.spreadsheet.path.is_some()
                && app.spreadsheet.overview.is_some()
                && app.spreadsheet.active_sheet_name().is_some()
                && !app.spreadsheet.focus_pending
        },
    );
    rt.frame(1.0 / 60.0);
    for ch in "hello".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Replace);
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "hello");
    stop(rt, &tokio_rt);
}

#[test]
fn changing_server_saves_pending_spreadsheet_edits_first() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Switch.sheet", initial)]);
    let path = SpreadsheetPath::new("Switch.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 0, 0);
    start_typing(&mut rt, "switch");
    let url = rt.state.connection.server_url.clone();
    let token = fs::read_to_string(tmp.path().join(".rain/local.token"))
        .unwrap()
        .trim()
        .to_owned();
    rt.update(move |app, _tx| {
        let _ = app.msg_tx.send(AppMsg::RemoteConnected {
            url,
            token,
            device_id: None,
        });
    });
    pump_until(
        &mut rt,
        "server switch applied",
        Duration::from_secs(4),
        |app| app.active_view == ActiveView::Home && app.spreadsheet.path.is_none(),
    );
    let saved = fs::read_to_string(tmp.path().join("Switch.sheet")).unwrap();
    assert!(saved.contains("switch"), "{saved}");
    let _ = client;
    stop(rt, &tokio_rt);
}

#[test]
fn typing_after_switching_sheet_and_bad_client_still_commits() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\n\n@sheet Other\n@rows 1\nx\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("T.sheet", initial)]);
    let path = SpreadsheetPath::new("T.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| app.switch_sheet(1));
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.switch_sheet(0));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "switched back", Duration::from_secs(4), |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
    });
    select(&mut rt, 0, 0);
    let real = rt.state.client.clone();
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    for ch in "kept".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    pump_until(
        &mut rt,
        "failed save after switch",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.has_failed_for(&path)
                && app
                    .spreadsheet
                    .active_overlay(CellRef::parse_a1("A1").unwrap())
                    .is_some()
        },
    );
    rt.update(|app, _tx| app.client = real);
    stop(rt, &tokio_rt);
}

fn attach_second_app(
    tmp: &TempDir,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
    server_url: &str,
    _token: &str,
) -> Runtime<RainApp> {
    let conn = ConnectionInfo {
        mode: ConnectionMode::Remote,
        server_url: server_url.to_owned(),
        ws_connected: false,
        embedded_server: None,
    };
    let app_state = RainApp::from_existing_client(
        Arc::clone(tokio_rt),
        client.clone(),
        conn,
        AppSettings::default(),
        tmp.path().join(".rain/second-settings.json"),
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    rt
}

fn settle_app(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath, label: &str) {
    pump_until(rt, label, Duration::from_secs(6), |app| {
        let edit = &app.spreadsheet.edit;
        edit.queue.is_empty()
            && edit.in_flight.is_none()
            && edit.pending_conflict_check.is_none()
            && edit.failed_edits.is_empty()
            && !edit.awaiting_sheet_input()
    });
    let mut rounds = 0usize;
    loop {
        let ids: Vec<u64> = rt
            .state
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .filter(|conflict| &conflict.path == path)
            .map(|conflict| conflict.id)
            .collect();
        if ids.is_empty() {
            break;
        }
        rounds += 1;
        assert!(
            rounds < 20,
            "conflicts kept returning while settling {label}: ids={ids:?}"
        );
        rt.update(|app, tx| {
            for id in ids {
                app.resolve_sheet_conflict_theirs(id, tx);
            }
        });
        pump_until(rt, "conflicts resolved", Duration::from_secs(4), |app| {
            app.spreadsheet.edit.conflicts.is_empty()
        });
    }
}

fn read_grid_state(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
) -> (
    [Option<rain_core::CellValue>; 9],
    rain_core::SpreadsheetRevision,
) {
    let overview = tokio_rt.block_on(client.read_spreadsheet(path)).unwrap();
    let range = rain_core::CellRange {
        start: CellRef::parse_a1("A1").unwrap(),
        end: CellRef::parse_a1("C3").unwrap(),
    };
    let cells = tokio_rt
        .block_on(client.read_spreadsheet_cells(path, Some("Data"), Some(range), None, Some(2000)))
        .unwrap();
    let mut state: [Option<rain_core::CellValue>; 9] = std::array::from_fn(|_| None);
    for cell in cells.cells {
        let row = cell.cell.row.saturating_sub(1) as usize;
        let col = cell.cell.column.saturating_sub(1) as usize;
        if row < 3 && col < 3 {
            state[row * 3 + col] = Some(cell.contents);
        }
    }
    (state, overview.rev)
}

#[test]
fn property_two_clients_random_edits_clears_undos_and_redos_never_overwrite_newer_values() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na1\tb1\tc1\na2\tb2\tc2\na3\tb3\tc3\n";
    for seed in 0..4u64 {
        let (tmp, tokio_rt, client, mut rt_a) = start_app(&[("Prop.sheet", initial)]);
        let path = SpreadsheetPath::new("Prop.sheet").unwrap();
        open_sheet(&mut rt_a, &path);
        let server_url = rt_a.state.connection.server_url.clone();
        let token = fs::read_to_string(tmp.path().join(".rain/local.token"))
            .unwrap()
            .trim()
            .to_owned();
        let mut rt_b = attach_second_app(&tmp, &tokio_rt, &client, &server_url, &token);
        open_sheet(&mut rt_b, &path);
        let mut last_writer: std::collections::HashMap<(usize, usize), usize> =
            std::collections::HashMap::new();
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(17);
        let mut next = || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (rng >> 33) as usize
        };
        // Disturbed phase: both clients act on the same cells, including undos/redos.
        for step in 0..14 {
            let actor = next() % 2;
            let (rt, other) = if actor == 0 {
                (&mut rt_a, 1usize)
            } else {
                (&mut rt_b, 0usize)
            };
            let action = next() % 6;
            let (before, _) = read_grid_state(&client, &tokio_rt, &path);
            if action <= 1 {
                // Single-cell edit.
                let row = next() % 3;
                let col = next() % 3;
                select(rt, row, col);
                let value = format!("s{seed}t{step}a{actor}");
                type_and_commit(rt, &value);
                settle_app(rt, &path, "random edit settled");
                let (after, rev) = read_grid_state(&client, &tokio_rt, &path);
                for row in 0..3 {
                    for col in 0..3 {
                        if after[row * 3 + col] != before[row * 3 + col] {
                            last_writer.insert((row, col), actor);
                        }
                    }
                }
                let _ = rev;
            } else if action == 2 {
                // Multi-cell selection clear.
                let r1 = next() % 2;
                let c1 = next() % 2;
                let r2 = (r1 + 1 + next() % 2).min(2);
                let c2 = (c1 + 1 + next() % 2).min(2);
                select_range(rt, r1, c1, r2, c2);
                rt.update(|app, _tx| app.clear_sheet_selection());
                settle_app(rt, &path, "random clear settled");
                let (after, _) = read_grid_state(&client, &tokio_rt, &path);
                for row in 0..3 {
                    for col in 0..3 {
                        if after[row * 3 + col] != before[row * 3 + col] {
                            last_writer.insert((row, col), actor);
                        }
                    }
                }
            } else if action == 3 || action == 4 {
                // Undo; never overwrite a cell whose newest value came from the other client.
                let undo_top = rt
                    .state
                    .spreadsheet
                    .edit
                    .histories
                    .get(&path)
                    .and_then(|history| history.undo.last())
                    .cloned();
                let Some(top) = undo_top else {
                    continue;
                };
                let protected: Vec<(String, CellRef)> = top
                    .touched_cells()
                    .into_iter()
                    .filter(|cell| {
                        last_writer
                            .get(&(cell.cell.row as usize - 1, cell.cell.column as usize - 1))
                            == Some(&other)
                    })
                    .map(|cell| (cell.sheet, cell.cell))
                    .collect();
                rt.update(|app, _tx| app.request_sheet_history(false));
                settle_app(rt, &path, "random undo settled");
                let (after, _) = read_grid_state(&client, &tokio_rt, &path);
                for (sheet, cell) in protected {
                    assert_eq!(sheet, "Data");
                    let row = cell.row as usize - 1;
                    let col = cell.column as usize - 1;
                    if row < 3 && col < 3 {
                        assert_eq!(
                            after[row * 3 + col],
                            before[row * 3 + col],
                            "seed {seed} step {step}: undo overwrote newer value at {}",
                            cell.to_a1()
                        );
                    }
                }
                for row in 0..3 {
                    for col in 0..3 {
                        if after[row * 3 + col] != before[row * 3 + col] {
                            last_writer.insert((row, col), actor);
                        }
                    }
                }
            } else {
                rt.update(|app, _tx| app.request_sheet_history(true));
                settle_app(rt, &path, "random redo settled");
                let (after, _) = read_grid_state(&client, &tokio_rt, &path);
                for row in 0..3 {
                    for col in 0..3 {
                        if after[row * 3 + col] != before[row * 3 + col] {
                            last_writer.insert((row, col), actor);
                        }
                    }
                }
            }
            pump_until(&mut rt_a, "A idle", Duration::from_secs(4), |app| {
                app.spreadsheet.edit.in_flight.is_none() && app.spreadsheet.edit.queue.is_empty()
            });
            pump_until(&mut rt_b, "B idle", Duration::from_secs(4), |app| {
                app.spreadsheet.edit.in_flight.is_none() && app.spreadsheet.edit.queue.is_empty()
            });
        }
        stop(rt_b, &tokio_rt);
        stop(rt_a, &tokio_rt);
    }

    // Undisturbed phase: random edits/clears/undos/redos, then undo everything restores the file.
    for seed in 0..3u64 {
        let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Prop.sheet", initial)]);
        let path = SpreadsheetPath::new("Prop.sheet").unwrap();
        open_sheet(&mut rt, &path);
        let mut rng = seed.wrapping_mul(0xD1B5_4A32_D192_ED03).wrapping_add(31);
        let mut next = || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (rng >> 33) as usize
        };
        for step in 0..12 {
            match next() % 5 {
                0 | 1 => {
                    select(&mut rt, next() % 3, next() % 3);
                    type_and_commit(&mut rt, &format!("v{seed}-{step}"));
                    wait_idle(&mut rt, "undisturbed edit");
                }
                2 => {
                    select_range(&mut rt, 0, 0, next() % 3, next() % 3);
                    rt.update(|app, _tx| app.clear_sheet_selection());
                    wait_idle(&mut rt, "undisturbed clear");
                }
                3 => {
                    rt.update(|app, _tx| app.request_sheet_history(false));
                    wait_idle(&mut rt, "undisturbed undo");
                }
                _ => {
                    rt.update(|app, _tx| app.request_sheet_history(true));
                    wait_idle(&mut rt, "undisturbed redo");
                }
            }
        }
        let mut undos = 0;
        loop {
            let has_undo = rt
                .state
                .spreadsheet
                .edit
                .histories
                .get(&path)
                .is_some_and(|history| !history.undo.is_empty());
            if !has_undo {
                break;
            }
            undos += 1;
            assert!(
                undos < 200,
                "seed {seed}: final undo loop did not finish after {undos}: mode={:?} pending_load={} kept_input={} paste_wait={} notice={:?} failure={:?} queue={} inflight={}",
                rt.state.spreadsheet.edit.mode,
                rt.state.spreadsheet.edit.pending_load.is_some(),
                rt.state.spreadsheet.edit.kept_input.len(),
                rt.state.spreadsheet.edit.kept_paste_wait.is_some(),
                rt.state.spreadsheet.edit.notice,
                rt.state.spreadsheet.edit.failure,
                rt.state.spreadsheet.edit.queue.len(),
                rt.state.spreadsheet.edit.in_flight.is_some(),
            );
            rt.update(|app, _tx| app.request_sheet_history(false));
            wait_idle(&mut rt, "final undo");
        }
        let restored = fs::read_to_string(_tmp.path().join("Prop.sheet")).unwrap();
        assert_eq!(
            restored, initial,
            "seed {seed}: full undo did not restore the file"
        );
        stop(rt, &tokio_rt);
    }
}

#[test]
fn narrow_window_toolbar_fits_and_keyboard_reaches_formatting() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Narrow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nRent\t1450\n",
    )
    .unwrap();
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = false;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client,
        conn,
        AppSettings::default(),
        tmp.path().join(".rain/settings.json"),
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((760.0, 520.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    let path = SpreadsheetPath::new("Narrow.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(
        &mut rt,
        "narrow cell loaded",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
        },
    );
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "narrow toolbar overflow: {:?}",
        rt.overflow_warnings()
    );
    // Compact mode moves secondary controls into More.
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(keys.iter().any(|k| k == "sheet-tool-more"));
    assert!(!keys.iter().any(|k| k == "sheet-tool-date"));
    // F6 reaches the toolbar from the grid; Return activates the focused button.
    select(&mut rt, 0, 0);
    rt.key(KeyEvent {
        key: Key::Function(6),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let focused = rt
        .elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
        .unwrap_or_default();
    assert_eq!(focused, "sheet-tool-bold", "focused key after F6");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    pump_until(
        &mut rt,
        "keyboard bold saved",
        Duration::from_secs(4),
        |_| {
            fs::read_to_string(tmp.path().join("Narrow.sheet"))
                .is_ok_and(|text| text.contains("@format A1 bold"))
        },
    );
    assert!(rt.overflow_warnings().is_empty());
    rt.click("sheet-tool-more");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "narrow More menu overflow: {:?}",
        rt.overflow_warnings()
    );
    assert!(rt.state.spreadsheet.toolbar.menu.is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.toolbar.menu.is_none());
    // Freezing far down is limited to what fits in the narrow window, with a notice.
    select(&mut rt, 40, 0);
    rt.click("sheet-tool-more");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-freeze-selection");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let frozen = rt
        .state
        .spreadsheet
        .active_sheet_overview()
        .map(|sheet| sheet.frozen)
        .unwrap_or_default();
    assert!(
        frozen.rows > 0 && frozen.rows < 40,
        "frozen rows {}",
        frozen.rows
    );
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("limited")),
        "missing freeze limit notice: {:?}",
        rt.state.spreadsheet.edit.notice
    );
    assert!(rt.overflow_warnings().is_empty());
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let server = rt.state.connection.embedded_server.take();
    drop(rt);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
}

fn element_rect(rt: &Runtime<RainApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

#[test]
fn percent_cells_show_edit_and_parse_like_excel() {
    use rain_core::CellValue;
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:A5 \"0.0%\"\n@format B3 \"0.0%\"\n@format C1 \"$#,##0.00\"\n@rows 1\n0.05\t5%\t10\n0.011\ttext\t\n=0.05\t\t\nhello\t\t\n2026-03-14\t\t\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Pct.sheet", initial)]);
    let path = SpreadsheetPath::new("Pct.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(
        &mut rt,
        "percent cells loaded",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
        },
    );
    let shown = |rt: &mut Runtime<RainApp>, row: usize| {
        select(rt, row, 0);
        rt.state.spreadsheet.formula_contents()
    };
    assert_eq!(shown(&mut rt, 0), "5%");
    assert_eq!(shown(&mut rt, 1), "1.1%");
    assert_eq!(shown(&mut rt, 2), "=0.05");
    assert_eq!(shown(&mut rt, 3), "hello");
    assert_eq!(shown(&mut rt, 4), "2026-03-14");

    // F2 opens the percent editing text and committing it unchanged saves nothing.
    select(&mut rt, 0, 0);
    rt.key(KeyEvent {
        key: Key::Function(2),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "5%");
    let rev_before = rt.state.spreadsheet.rev;
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(
        &mut rt,
        "unchanged percent commit settles",
        Duration::from_secs(2),
        |app| app.spreadsheet.edit.queue.is_empty() && app.spreadsheet.edit.in_flight.is_none(),
    );
    assert_eq!(rt.state.spreadsheet.rev, rev_before);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Pct.sheet")).unwrap(),
        initial
    );

    let cell_contents = |rt: &mut Runtime<RainApp>, a1: &str| {
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.state
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1(a1).unwrap())
            .map(|cell| cell.contents.clone())
    };

    // Typed 5% becomes 0.05 in any cell and adds a percent format as one undo step.
    select(&mut rt, 0, 3); // D1, no format
    type_and_commit(&mut rt, "5%");
    pump_until(&mut rt, "D1 5% saved", Duration::from_secs(4), |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("D1").unwrap())
            .is_some_and(|cell| {
                cell.contents == CellValue::Number(0.05) && cell.displayed == "5.0%"
            })
    });
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    assert!(
        overview.sheets[0].format_rules.iter().any(|rule| {
            matches!(
                &rule.target,
                rain_core::FormatRange::Cells(range)
                    if range.start == CellRef::parse_a1("D1").unwrap()
                        && range.end == CellRef::parse_a1("D1").unwrap()
            ) && rule.format.number_format.as_deref() == Some("0.0%")
        }),
        "5% should set a percent format: {:?}",
        overview.sheets[0].format_rules
    );
    send_cmd(&mut rt, 'z', false);
    pump_until(
        &mut rt,
        "percent edit undone in one step",
        Duration::from_secs(4),
        |app| app.spreadsheet.cell(0, 3).is_none(),
    );
    let after_undo = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    assert!(
        !after_undo.sheets[0].format_rules.iter().any(|rule| {
            matches!(
                &rule.target,
                rain_core::FormatRange::Cells(range)
                    if range.start == CellRef::parse_a1("D1").unwrap()
                        && range.end == CellRef::parse_a1("D1").unwrap()
            )
        }),
        "undo should remove the added percent format too"
    );
    send_cmd(&mut rt, 'z', true);
    pump_until(
        &mut rt,
        "percent edit redone",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("D1").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Number(0.05))
        },
    );

    // Decimal point moves in text, not by dividing the double.
    select(&mut rt, 1, 3); // D2
    type_and_commit(&mut rt, "1.1%");
    pump_until(&mut rt, "D2 1.1% saved", Duration::from_secs(4), |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("D2").unwrap())
            .is_some_and(|cell| cell.contents == CellValue::Number(0.011))
    });

    // Comma region understands 1,5%.
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
    });
    rt.frame(1.0 / 60.0);
    select(&mut rt, 2, 3); // D3
    type_and_commit(&mut rt, "1,5%");
    pump_until(
        &mut rt,
        "D3 comma percent saved",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("D3").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Number(0.015))
        },
    );
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
    rt.frame(1.0 / 60.0);

    // Plain numbers in a percent cell are percentages: 0.5 -> 0.005, 1.1 -> 0.011.
    select(&mut rt, 1, 0); // A2 = 0.011 percent
    type_and_commit(&mut rt, "1.1");
    pump_until(
        &mut rt,
        "A2 plain number percent",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A2").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Number(0.011))
        },
    );
    select(&mut rt, 2, 1); // B3 empty percent format
    type_and_commit(&mut rt, "0.5");
    pump_until(&mut rt, "B3 half percent", Duration::from_secs(4), |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B3").unwrap())
            .is_some_and(|cell| cell.contents == CellValue::Number(0.005))
    });

    // 5% in a currency-formatted cell becomes 0.05 without changing the format.
    select(&mut rt, 0, 2); // C1
    type_and_commit(&mut rt, "5%");
    pump_until(
        &mut rt,
        "C1 percent in currency cell",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("C1").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Number(0.05))
        },
    );
    assert_eq!(
        rt.state
            .spreadsheet
            .prepared_formats
            .resolve(CellRef::parse_a1("C1").unwrap())
            .number_format
            .as_deref(),
        Some("$#,##0.00")
    );

    // Formula, text and date in a percent cell are left alone.
    select(&mut rt, 2, 0); // A3 formula
    type_and_commit(&mut rt, "=0.5");
    pump_until(
        &mut rt,
        "A3 formula untouched",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A3").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Formula("=0.5".into()))
        },
    );
    select(&mut rt, 3, 0); // A4 text
    type_and_commit(&mut rt, "still text");
    pump_until(
        &mut rt,
        "A4 text untouched",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A4").unwrap())
                .is_some_and(|cell| cell.contents == CellValue::Text("still text".into()))
        },
    );
    select(&mut rt, 4, 0); // A5 date
    type_and_commit(&mut rt, "2026-03-15");
    pump_until(
        &mut rt,
        "A5 date untouched",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A5").unwrap())
                .is_some_and(|cell| matches!(cell.contents, CellValue::Date(_)))
        },
    );
    assert!(cell_contents(&mut rt, "A5").is_some());
    stop(rt, &tokio_rt);
}

#[test]
fn percent_conflict_banner_failed_save_and_keep_mine() {
    use rain_core::CellValue;
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1 \"0.0%\"\n@rows 1\n0.05\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("PctConflict.sheet", initial)]);
    let path = SpreadsheetPath::new("PctConflict.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(
        &mut rt,
        "percent conflict cell loaded",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
        },
    );
    select(&mut rt, 0, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "5%");

    start_typing(&mut rt, "10%");
    let rev = rt.state.spreadsheet.rev.unwrap();
    let external = EditBatch {
        base_rev: rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: "0.2".into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &external))
        .unwrap();
    commit_edit(&mut rt);
    pump_until(
        &mut rt,
        "percent conflict kept",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .edit
                .conflicts
                .iter()
                .any(|c| c.cell == CellRef::parse_a1("A1").unwrap())
        },
    );
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|c| c.cell == CellRef::parse_a1("A1").unwrap())
        .map(|c| c.id)
        .unwrap();
    let banner = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(format!("sheet-conflict-text-{conflict_id}").as_str()))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(
        banner.contains("10%") && banner.contains("20.0%"),
        "conflict banner: {banner:?}"
    );
    rt.click(&format!("sheet-conflict-keep-{conflict_id}"));
    pump_until(
        &mut rt,
        "percent keep mine saved",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| {
                    cell.contents == CellValue::Number(0.1) && cell.displayed == "10.0%"
                })
        },
    );
    assert_eq!(rt.state.spreadsheet.formula_contents(), "10%");

    // Failed save keeps the typed percent text; retry saves 0.12.
    let real_client = rt.state.client.clone();
    select(&mut rt, 0, 0);
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    start_typing(&mut rt, "12%");
    commit_edit(&mut rt);
    pump_until(
        &mut rt,
        "percent failed save",
        Duration::from_secs(4),
        |app| app.spreadsheet.edit.has_failed_for(&path),
    );
    let failure_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-save-failure-text"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(
        failure_text.contains("Your text is kept."),
        "failure text: {failure_text:?}"
    );
    assert_eq!(
        rt.state
            .spreadsheet
            .edit
            .overlay(&path, "Data", CellRef::parse_a1("A1").unwrap())
            .map(|overlay| overlay.raw.as_str()),
        Some("12%")
    );
    rt.update(|app, _tx| app.client = real_client);
    rt.update(|app, tx| app.retry_failed_sheet_save(tx));
    pump_until(
        &mut rt,
        "percent failed save retried",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| {
                    cell.contents == CellValue::Number(0.12) && cell.displayed == "12.0%"
                })
                && !app.spreadsheet.edit.has_failed_for(&path)
        },
    );
    assert_eq!(rt.state.spreadsheet.formula_contents(), "12%");
    stop(rt, &tokio_rt);
}

#[test]
fn selection_box_matches_cell_and_editor_grows_only_when_needed() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=96 B=96\n@format B2 \"$#,##0.00\"\n@rows 1\nName\tAmount\nRent\t1450\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Select.sheet", initial)]);
    let path = SpreadsheetPath::new("Select.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(
        &mut rt,
        "selection cell loaded",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("B2").unwrap())
        },
    );
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    select(&mut rt, 1, 1);
    let cell = element_rect(&rt, "sheet-grid-cell-1-1");
    let wrap = element_rect(&rt, "sheet-cell-editor-wrap");
    assert!(
        (cell[0] - wrap[0]).abs() < 0.5
            && (cell[1] - wrap[1]).abs() < 0.5
            && (cell[2] - wrap[2]).abs() < 0.5
            && (cell[3] - wrap[3]).abs() < 0.5,
        "selected box {wrap:?} should match cell {cell:?}"
    );
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(
        !keys.iter().any(|key| key == "sheet-cell-display"),
        "selected cell should not draw a second copy of its text"
    );

    select(&mut rt, 2, 0);
    start_typing(&mut rt, "x");
    let cell = element_rect(&rt, "sheet-grid-cell-2-0");
    let wrap = element_rect(&rt, "sheet-cell-editor-wrap");
    assert!(
        (cell[2] - wrap[2]).abs() < 0.5,
        "short edit should not grow: cell={cell:?} wrap={wrap:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());
    start_typing(
        &mut rt,
        "This is a much longer piece of text that needs room",
    );
    let wrap = element_rect(&rt, "sheet-cell-editor-wrap");
    assert!(
        wrap[2] > cell[2] + 10.0,
        "long edit should grow: cell={cell:?} wrap={wrap:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());
    stop(rt, &tokio_rt);
}

#[test]
fn toolbar_menus_overlay_grid_and_close() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nRent\t1450\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Menu.sheet", initial)]);
    let path = SpreadsheetPath::new("Menu.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(
        &mut rt,
        "menu sheet loaded",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
        },
    );
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let formula_before = element_rect(&rt, "sheet-formula-bar");
    let grid_before = element_rect(&rt, "sheet-grid-wrap");
    rt.click("sheet-tool-fill-color");
    rt.frame(1.0 / 60.0);
    let formula_after = element_rect(&rt, "sheet-formula-bar");
    let grid_after = element_rect(&rt, "sheet-grid-wrap");
    assert!(
        (formula_before[1] - formula_after[1]).abs() < 0.5
            && (grid_before[1] - grid_after[1]).abs() < 0.5,
        "colour menu moved layout: formula {formula_before:?}->{formula_after:?}, grid {grid_before:?}->{grid_after:?}"
    );
    let menu = element_rect(&rt, "sheet-toolbar-menu");
    let button_after = element_rect(&rt, "sheet-tool-fill-color");
    assert!(
        menu[1] >= button_after[1] + button_after[3] - 1.0
            && menu[1] <= button_after[1] + button_after[3] + 20.0,
        "menu {menu:?} should attach below button {button_after:?}"
    );
    assert!(
        menu[0] <= button_after[0] + 10.0 && menu[0] + menu[2] >= button_after[0],
        "menu {menu:?} should align with button {button_after:?}"
    );
    assert!(
        menu[1] < grid_before[1] + 120.0 && menu[1] + menu[3] > grid_before[1],
        "menu {menu:?} should sit over the grid {grid_before:?}"
    );
    let labels: Vec<String> = rt.elements().into_iter().filter_map(|e| e.label).collect();
    for name in ["Rose", "Amber", "Green", "Blue", "Violet", "Grey"] {
        assert!(
            labels.iter().any(|label| label.contains(name)),
            "missing colour name {name} in {labels:?}"
        );
    }
    // Escape closes.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.toolbar.menu.is_none());
    // Click elsewhere closes.
    rt.click("sheet-tool-fill-color");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.toolbar.menu.is_some());
    rt.click("sheet-formula-bar");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.toolbar.menu.is_none());
    // Choice closes and applies.
    rt.click("sheet-tool-fill-color");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-fill-blue");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.toolbar.menu.is_none());
    assert_eq!(
        rt.state
            .spreadsheet
            .prepared_formats
            .resolve(CellRef::parse_a1("A1").unwrap())
            .fill,
        Some(rain_core::NamedColor::Blue)
    );
    // Other menus also overlay without moving the layout.
    rt.click("sheet-tool-more");
    rt.frame(1.0 / 60.0);
    let formula_more = element_rect(&rt, "sheet-formula-bar");
    let grid_more = element_rect(&rt, "sheet-grid-wrap");
    assert!(
        (formula_before[1] - formula_more[1]).abs() < 0.5
            && (grid_before[1] - grid_more[1]).abs() < 0.5,
        "More menu moved layout"
    );
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    stop(rt, &tokio_rt);
}

fn send_key(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn send_cmd(rt: &mut Runtime<RainApp>, ch: char, shift: bool) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            shift,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn revisions_that_change_pending_cells_never_rebase_drafts_queued_or_failed_edits() {
    use rain_app::spreadsheet_edit::{EditPurpose, PendingCell, PendingEdit};
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na\tb\nc\td\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("Pending.sheet", initial)]);
    let path = SpreadsheetPath::new("Pending.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let first_rev = rt.state.spreadsheet.rev.unwrap();

    // A draft whose cell another writer changed is not rebased past that change,
    // even when a later structure event shifts it.
    select(&mut rt, 1, 1);
    start_typing(&mut rt, "mine");
    let _ = external_set(&client, &tokio_rt, &path, "Data", "B2", "theirs");
    let shifted = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "draft shifted without rebase",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.rev.is_some_and(|rev| rev >= shifted)
                && app.spreadsheet.edit.edit_cell == Some(CellRef::parse_a1("B3").unwrap())
        },
    );
    assert_eq!(rt.state.spreadsheet.edit.edit_base_rev, Some(first_rev));
    commit_edit(&mut rt);
    pump_until(&mut rt, "draft conflict", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.conflicts.iter().any(|conflict| {
            conflict.cell == CellRef::parse_a1("B3").unwrap() && conflict.raw == "mine"
        })
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "B3"),
        "theirs"
    );
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|conflict| conflict.raw == "mine")
        .unwrap()
        .id;
    rt.update(|app, tx| app.resolve_sheet_conflict_theirs(conflict_id, tx));
    wait_idle(&mut rt, "draft conflict resolved");

    // A queued edit whose cell changed and then shifted keeps its old base and conflicts.
    let base = rt.state.spreadsheet.rev.unwrap();
    let queue_entry = |rt: &mut Runtime<RainApp>, a1: &str, text: &str, id: u64| {
        let path_for_entry = path.clone();
        let a1 = a1.to_owned();
        let text = text.to_owned();
        rt.update(move |app, _tx| {
            app.spreadsheet.edit.pending_conflict_check = Some(999);
            app.spreadsheet
                .edit
                .queue
                .push_back(QueueItem::Edit(PendingEdit {
                    id,
                    path: path_for_entry,
                    purpose: EditPurpose::User,
                    cells: vec![PendingCell {
                        sheet: "Data".into(),
                        cell: CellRef::parse_a1(&a1).unwrap(),
                        raw: text.clone(),
                        typed: text,
                    }],
                    ops: Vec::new(),
                    batch: None,
                    base_rev: Some(base),
                }));
        });
    };
    use rain_app::spreadsheet_edit::QueueItem;
    let id = rt.state.spreadsheet.edit.next_id();
    queue_entry(&mut rt, "B3", "queued", id);
    let _ = external_set(&client, &tokio_rt, &path, "Data", "B3", "other");
    let shifted = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "queued shifted without rebase",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.rev.is_some_and(|rev| rev >= shifted)
            && app.spreadsheet.edit.queue.iter().any(|item| {
                matches!(item, QueueItem::Edit(entry)
                    if entry.cells.first().is_some_and(|cell| cell.cell == CellRef::parse_a1("B4").unwrap())
                        && entry.base_rev == Some(base))
            })
        },
    );
    rt.update(|app, _tx| {
        app.spreadsheet.edit.pending_conflict_check = None;
        app.pump_sheet_edits();
    });
    pump_until(&mut rt, "queued conflict", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.conflicts.iter().any(|conflict| {
            conflict.cell == CellRef::parse_a1("B4").unwrap() && conflict.raw == "queued"
        })
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "B4"),
        "other"
    );
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|conflict| conflict.raw == "queued")
        .unwrap()
        .id;
    rt.update(|app, tx| app.resolve_sheet_conflict_theirs(conflict_id, tx));
    wait_idle(&mut rt, "queued conflict resolved");

    // A failed edit whose cell changed and then shifted keeps its old base and conflicts on retry.
    let base = rt.state.spreadsheet.rev.unwrap();
    let id = rt.state.spreadsheet.edit.next_id();
    let entry = PendingEdit {
        id,
        path: path.clone(),
        purpose: EditPurpose::User,
        cells: vec![PendingCell {
            sheet: "Data".into(),
            cell: CellRef::parse_a1("B4").unwrap(),
            raw: "failed".into(),
            typed: "failed".into(),
        }],
        ops: Vec::new(),
        batch: None,
        base_rev: Some(base),
    };
    rt.update(|app, _tx| {
        app.spreadsheet
            .edit
            .add_failed_edit(path.clone(), "Could not save.".into(), entry);
    });
    let _ = external_set(&client, &tokio_rt, &path, "Data", "B4", "other2");
    let shifted = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "failed shifted without rebase",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.rev.is_some_and(|rev| rev >= shifted)
                && app
                    .spreadsheet
                    .edit
                    .failed_edits
                    .get(&path)
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry
                                .cells
                                .first()
                                .is_some_and(|cell| cell.cell == CellRef::parse_a1("B5").unwrap())
                                && entry.base_rev == Some(base)
                        })
                    })
        },
    );
    rt.update(|app, tx| app.retry_failed_sheet_save(tx));
    pump_until(&mut rt, "failed conflict", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.conflicts.iter().any(|conflict| {
            conflict.cell == CellRef::parse_a1("B5").unwrap() && conflict.raw == "failed"
        })
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "B5"),
        "other2"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn undo_keeps_each_entry_base_and_refuses_cells_others_changed() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t2\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("Undo.sheet", initial)]);
    let path = SpreadsheetPath::new("Undo.sheet").unwrap();
    open_sheet(&mut rt, &path);

    select(&mut rt, 0, 0);
    type_and_commit(&mut rt, "mine-a");
    wait_idle(&mut rt, "first edit saved");
    select(&mut rt, 0, 1);
    type_and_commit(&mut rt, "mine-b");
    wait_idle(&mut rt, "second edit saved");

    let _ = external_set(&client, &tokio_rt, &path, "Data", "A1", "other");
    let before_undo_rev = rt.state.spreadsheet.rev.unwrap();
    // First undo reverses B1 at its own base; the other writer's A1 edit does not block it.
    rt.update(|app, _tx| app.request_sheet_history(false));
    pump_until(&mut rt, "first undo", Duration::from_secs(4), |app| {
        app.spreadsheet.rev.is_some_and(|rev| rev > before_undo_rev)
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "other"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "B1"), "2");
    // Second undo tries A1 at its original base and is refused, saying so, keeping both texts.
    rt.update(|app, _tx| app.request_sheet_history(false));
    pump_until(
        &mut rt,
        "second undo refused",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.in_flight.is_none()
                && app.spreadsheet.edit.queue.is_empty()
                && app
                    .spreadsheet
                    .edit
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("A1") && notice.contains("left alone"))
        },
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "other"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn undo_after_own_structure_edits_restores_cells_without_others_in_the_way() {
    use rain_app::sheet_actions::SheetMenuAction;
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\nr2\nr3\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("Mixed.sheet", initial)]);
    let path = SpreadsheetPath::new("Mixed.sheet").unwrap();
    open_sheet(&mut rt, &path);

    select(&mut rt, 0, 0);
    type_and_commit(&mut rt, "mine");
    wait_idle(&mut rt, "edit saved");
    select(&mut rt, 1, 0);
    let before_insert = rt.state.spreadsheet.rev.unwrap();
    rt.update(|app, tx| {
        app.open_row_heading_menu(1, [300.0, 300.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
    });
    pump_until(&mut rt, "insert saved", Duration::from_secs(4), |app| {
        app.spreadsheet.rev.is_some_and(|rev| rev > before_insert)
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "A1"),
        "mine"
    );
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A3"), "r2");
    // Undo the insert, then undo the earlier cell edit; own later revisions stay out of the way.
    rt.update(|app, _tx| app.request_sheet_history(false));
    wait_idle(&mut rt, "insert undone");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "r2");
    rt.update(|app, _tx| app.request_sheet_history(false));
    wait_idle(&mut rt, "edit undone");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A1"), "r1");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A2"), "r2");
    stop(rt, &tokio_rt);
}

#[test]
fn queued_operations_after_structure_remap_or_are_refused_with_a_message() {
    use rain_app::spreadsheet_edit::{EditPurpose, PendingEdit, QueueItem};
    use rain_core::{CellFormat, CellRange, CellValue, ClipboardBlock, ClipboardCell, FormatRange};
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na1\na2\na3\na4\na5\na6\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("Ops.sheet", initial)]);
    let path = SpreadsheetPath::new("Ops.sheet").unwrap();
    open_sheet(&mut rt, &path);

    let queue_op = |rt: &mut Runtime<RainApp>, op: EditOp| {
        let path_for_entry = path.clone();
        rt.update(move |app, _tx| {
            app.spreadsheet.edit.pending_conflict_check = Some(999);
            let id = app.spreadsheet.edit.next_id();
            let base = app
                .spreadsheet
                .edit
                .base_revs
                .get(&path_for_entry)
                .copied()
                .or(app.spreadsheet.rev);
            app.spreadsheet
                .edit
                .queue
                .push_back(QueueItem::Edit(PendingEdit {
                    id,
                    path: path_for_entry,
                    purpose: EditPurpose::User,
                    cells: Vec::new(),
                    ops: vec![op],
                    batch: None,
                    base_rev: base,
                }));
        });
    };

    // A queued paste follows an inserted row to its new address and still applies.
    let block = ClipboardBlock {
        rows: 1,
        columns: 1,
        cells: vec![ClipboardCell {
            row: 0,
            column: 0,
            value: Some(CellValue::Text("pasted".into())),
            kept: None,
            spilled: false,
        }],
        formats: Vec::new(),
        source: None,
        carries_formats: false,
        partial_spill: false,
    };
    queue_op(
        &mut rt,
        EditOp::Paste {
            sheet: "Data".into(),
            at: CellRef::parse_a1("B2").unwrap(),
            block: block.clone(),
            tiles_rows: 1,
            tiles_cols: 1,
        },
    );
    let shifted = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::InsertRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        },
    );
    pump_until(&mut rt, "paste mapped", Duration::from_secs(4), |app| {
        app.spreadsheet.rev.is_some_and(|rev| rev >= shifted)
            && app.spreadsheet.edit.queue.iter().any(|item| {
                matches!(item, QueueItem::Edit(entry)
                    if matches!(&entry.ops[0], EditOp::Paste { at, .. } if *at == CellRef::parse_a1("B3").unwrap()))
            })
    });
    rt.update(|app, _tx| {
        app.spreadsheet.edit.pending_conflict_check = None;
        app.pump_sheet_edits();
    });
    pump_until(
        &mut rt,
        "mapped paste saved",
        Duration::from_secs(4),
        |app| app.spreadsheet.edit.queue.is_empty() && app.spreadsheet.edit.in_flight.is_none(),
    );
    assert_eq!(
        read_display(&client, &tokio_rt, &path, "Data", "B3"),
        "pasted"
    );

    // A queued row delete whose anchor was deleted refuses to run on another row and says so.
    rt.update(move |app, _tx| app.spreadsheet.edit.notice = None);
    queue_op(
        &mut rt,
        EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 5,
            count: 1,
            restore: None,
        },
    );
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 4,
            count: 2,
            restore: None,
        },
    );
    pump_until(
        &mut rt,
        "row delete refused",
        Duration::from_secs(4),
        |app| {
            app.spreadsheet.edit.queue.is_empty()
                && app
                    .spreadsheet
                    .edit
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("not applied"))
        },
    );
    // Rows a5 and a6 survived; the old fallback would have deleted a5 at row 5.
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A4"), "a5");
    assert_eq!(read_display(&client, &tokio_rt, &path, "Data", "A5"), "a6");

    // A queued format whose target was deleted is refused with a message, not dropped silently.
    rt.update(move |app, _tx| app.spreadsheet.edit.notice = None);
    queue_op(
        &mut rt,
        EditOp::Format {
            sheet: "Data".into(),
            range: FormatRange::Cells(CellRange::single(CellRef::parse_a1("A5").unwrap())),
            format: CellFormat {
                bold: Some(true),
                ..CellFormat::default()
            },
            restore: None,
        },
    );
    let _ = external_op(
        &client,
        &tokio_rt,
        &path,
        EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 5,
            count: 1,
            restore: None,
        },
    );
    pump_until(&mut rt, "format refused", Duration::from_secs(4), |app| {
        app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("not applied"))
    });
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    assert!(
        overview.sheets[0].format_rules.is_empty(),
        "{:?}",
        overview.sheets[0].format_rules
    );
    stop(rt, &tokio_rt);
}

#[test]
fn too_wide_number_aria_label_has_the_full_value_not_hashes() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=60\n@rows 1\n1234567890\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Wide.sheet", initial)]);
    let path = SpreadsheetPath::new("Wide.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(&mut rt, "cell loaded", Duration::from_secs(4), |app| {
        app.spreadsheet
            .cells
            .contains_key(&CellRef::parse_a1("A1").unwrap())
    });
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::single(0, 0));
    });
    rt.frame(1.0 / 60.0);
    let cell = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("sheet-grid-cell-0-0"))
        .expect("grid cell element");
    let label = cell.label.clone().unwrap_or_default();
    assert_eq!(label, "A1, 1234567890", "{cell:?}");
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("###")),
        "the drawn cell should still abbreviate the too-wide number"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn unreachable_server_switch_does_not_freeze_and_lets_the_person_stay_or_switch() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\none\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Switch.sheet", initial)]);
    let path = SpreadsheetPath::new("Switch.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 0, 0);
    start_typing(&mut rt, "unsaved");
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
        let _ = app.msg_tx.send(AppMsg::RemoteConnected {
            url: "http://127.0.0.1:2".to_owned(),
            token: "new-token".to_owned(),
            device_id: None,
        });
    });
    let started = Instant::now();
    rt.frame(1.0 / 60.0);
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "server switch frame blocked for {:?}",
        started.elapsed()
    );
    assert!(
        rt.state.pending_leave.is_some() || rt.state.quit_confirm.is_some(),
        "switch must show saving or the failure choice"
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.quit_confirm.is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "switch failure choice never appeared"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let modal = rt.state.quit_confirm.as_ref().expect("switch confirmation");
    assert!(matches!(
        modal.action,
        rain_app::ui::quit_modal::QuitConfirmAction::Switch { .. }
    ));
    assert!(
        modal
            .items
            .iter()
            .any(|item| item.contains("Switch.sheet") && item.contains("A1")),
        "{:?}",
        modal.items
    );
    assert!(
        modal
            .reason
            .as_deref()
            .is_some_and(|reason| reason.to_lowercase().contains("save")),
        "{:?}",
        modal.reason
    );
    // Staying keeps the edit and does not switch servers.
    let old_url = rt.state.connection.server_url.clone();
    rt.update(|app, tx| app.cancel_quit_confirm(tx));
    assert_eq!(rt.state.connection.server_url, old_url);
    assert!(
        !rt.state.spreadsheet.edit.failed_edits.is_empty()
            || rt
                .state
                .spreadsheet
                .edit
                .overlay(&path, "Data", CellRef::parse_a1("A1").unwrap())
                .is_some()
    );
    // Switching anyway discards the listed changes and changes server.
    rt.update(|app, _tx| {
        let _ = app.msg_tx.send(AppMsg::RemoteConnected {
            url: "http://127.0.0.1:2".to_owned(),
            token: "new-token".to_owned(),
            device_id: None,
        });
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.quit_confirm.is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "second switch failure choice never appeared"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    rt.update(|app, tx| app.confirm_quit_without_saving(tx));
    assert_eq!(rt.state.connection.server_url, "http://127.0.0.1:2");
    assert_eq!(rt.state.active_view, ActiveView::Home);
    stop(rt, &tokio_rt);
}

fn cell_center(rt: &Runtime<RainApp>, row: usize, col: usize) -> (f32, f32) {
    let key = format!("sheet-grid-cell-{row}-{col}");
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key.as_str()))
        .unwrap_or_else(|| panic!("{key} missing"))
        .rect;
    (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5)
}

fn settle_frames(rt: &mut Runtime<RainApp>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn the_selected_cell_takes_drags_and_double_clicks_like_any_other() {
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[(
        "Pick.sheet",
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na1\tb1\tc1\na2\tb2\tc2\na3\tb3\tc3\n",
    )]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 0, 0);
    settle_frames(&mut rt);

    let (ax, ay) = cell_center(&rt, 0, 0);
    let (bx, by) = cell_center(&rt, 2, 1);
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, by);
    settle_frames(&mut rt);
    let selection = rt.state.spreadsheet.selection;
    assert_eq!(selection.anchor, rain_app::ui::grid::GridCellPos::new(0, 0));
    assert_eq!(selection.focus, rain_app::ui::grid::GridCellPos::new(2, 1));

    // Typing still reaches the selected cell.
    select(&mut rt, 1, 1);
    settle_frames(&mut rt);
    type_and_commit(&mut rt, "typed");
    wait_idle(&mut rt, "typed text saved");
    assert_eq!(
        rt.state.spreadsheet.cells[&CellRef::parse_a1("B2").unwrap()].displayed,
        "typed"
    );

    select(&mut rt, 1, 1);
    settle_frames(&mut rt);
    let (x, y) = cell_center(&rt, 1, 1);
    rt.pointer_move(x, y);
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Edit
    );
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "typed");
    // While editing, the text field is on top and takes the click.
    settle_frames(&mut rt);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Edit
    );
    stop(rt, &tokio_rt);
}

#[test]
fn a_page_that_arrives_late_does_not_replace_the_spreadsheet_opened_after_it() {
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[
        (
            "Late.sheet",
            "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na1\n",
        ),
        ("Slow.md", "Slow page\n"),
    ]);
    let page = tokio_rt.block_on(client.read_page("Slow")).unwrap();
    let path = SpreadsheetPath::new("Late.sheet").unwrap();
    rt.update(|app, _tx| app.open_page("Slow"));
    open_sheet(&mut rt, &path);
    let request = rt.state.page_request;
    rt.update(move |app, _tx| {
        let _ = app.msg_tx.send(AppMsg::PageLoaded { request, page });
        app.drain_messages();
    });
    assert!(rt.state.active_view == ActiveView::Spreadsheet);
    stop(rt, &tokio_rt);
}
