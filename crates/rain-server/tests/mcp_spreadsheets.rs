use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use futures_util::StreamExt as _;
use rain_core::{CellRef, SpreadsheetPath, VaultEvent};
use rain_server::mcp::JsonRpcResponse;
use rain_server::{RainServer, ServerConfig};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

fn ephemeral_config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg
}

async fn rpc(client: &Client, mcp_url: &str, token: &str, req: Value) -> JsonRpcResponse {
    client
        .post(mcp_url)
        .bearer_auth(token)
        .json(&req)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn call_tool(
    client: &Client,
    mcp_url: &str,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let resp = rpc(
        client,
        mcp_url,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    )
    .await;
    resp.result.unwrap()
}

fn ok_json(result: &Value) -> Value {
    assert_eq!(result["isError"], false, "tool failed: {result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn err_json(result: &Value) -> Value {
    assert_eq!(
        result["isError"], true,
        "tool unexpectedly succeeded: {result}"
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
}

#[tokio::test]
async fn mcp_spreadsheet_tool_list_is_exact() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let resp = rpc(
        &client,
        &mcp_url,
        handle.local_token(),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let mut names: Vec<String> = resp.result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "add_todo",
            "append_blocks",
            "apply_template",
            "create_event_note",
            "create_folder",
            "create_page",
            "create_spreadsheet",
            "delete_folder",
            "delete_page",
            "delete_view",
            "edit_spreadsheet",
            "export_page",
            "get_backlinks",
            "get_graph",
            "list_calendar_events",
            "list_calendars",
            "list_folders",
            "list_pages",
            "list_spreadsheets",
            "list_tags",
            "list_templates",
            "list_todos",
            "list_views",
            "open_daily_note",
            "query_pages",
            "read_cells",
            "read_page",
            "read_spreadsheet",
            "rename_folder",
            "rename_page",
            "search_pages",
            "set_page_property",
            "set_sheet_charts",
            "set_sheet_conditional_formats",
            "toggle_todo",
            "update_folder_meta",
            "upsert_view",
            "write_page",
        ]
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_spreadsheet_budget_create_read_and_edit() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();

    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Work/Budget" }),
        )
        .await,
    );
    assert_eq!(created["path"], "Work/Budget.sheet");
    let base_rev = created["rev"].as_u64().unwrap();
    assert!(base_rev > 0);

    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Work/Budget" }),
        )
        .await,
    );
    assert_eq!(overview["rev"], base_rev);
    assert_eq!(overview["sheets"][0]["name"], "Sheet1");
    assert_eq!(overview["sheets"][0]["cells"], 0);
    assert!(overview["sheets"][0]["used_range"].is_null());
    assert_eq!(overview["sheets"][0]["first_rows"], json!([]));

    let edited = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Work/Budget",
                "base_rev": base_rev,
                "ops": [
                    { "op": "set_cells", "sheet": "Sheet1", "cells": {
                        "A1": "Category", "B1": "Planned",
                        "A2": "Rent", "B2": 1450, "C2": "=B2*2"
                    }},
                    { "op": "format", "sheet": "Sheet1", "range": "A1:C1", "format": { "bold": true } }
                ]
            }),
        )
        .await,
    );
    let edited_rev = edited["rev"].as_u64().unwrap();
    assert!(edited_rev > base_rev);
    assert_eq!(edited["calculated"], true);
    assert_eq!(edited["changed_total"], 5);
    assert!(
        edited.get("reverse").is_none(),
        "reverse should be omitted by default"
    );
    let c2 = edited["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cell| cell["sheet"] == "Sheet1" && cell["cell"] == "C2")
        .unwrap();
    assert_eq!(c2["contents"], "=B2*2");
    assert_eq!(c2["displayed"], "2900");
    assert_eq!(c2["type"], "number");

    let cells = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Work/Budget", "sheet": "Sheet1", "range": "A1:C2" }),
        )
        .await,
    );
    assert_eq!(cells["rev"], edited_rev);
    assert_eq!(cells["sheet"], "Sheet1");
    assert_eq!(cells["range"], "A1:C2");
    let returned = cells["cells"].as_array().unwrap();
    assert_eq!(returned.len(), 5, "empty cells are left out: {cells}");
    assert!(returned.iter().all(|cell| cell["cell"] != "C1"));
    let c2 = returned.iter().find(|cell| cell["cell"] == "C2").unwrap();
    assert_eq!(c2["contents"], "=B2*2");
    assert_eq!(c2["displayed"], "2900");
    assert_eq!(c2["type"], "number");
    assert!(cells.get("next").is_none());

    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Work/Budget" }),
        )
        .await,
    );
    assert_eq!(overview["rev"], edited_rev);
    assert_eq!(overview["sheets"][0]["cells"], 5);
    assert_eq!(overview["sheets"][0]["used_range"], "A1:C2");
    let first_rows = overview["sheets"][0]["first_rows"].as_array().unwrap();
    assert_eq!(first_rows.len(), 2);
    assert_eq!(first_rows[0]["row"], 1);
    assert_eq!(first_rows[0]["cells"][0]["cell"], "A1");
    assert_eq!(first_rows[0]["cells"][0]["contents"], "Category");
    assert_eq!(overview["sheets"][0]["errors"], json!([]));

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_cell_emptied_by_an_insert_is_reported_without_contents() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Move.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nfirst\n=1+1\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();
    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Move" }),
        )
        .await,
    );
    let edited = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Move",
                "base_rev": overview["rev"],
                "ops": [{ "op": "insert_rows", "sheet": "S", "row": 2, "count": 1 }]
            }),
        )
        .await,
    );
    let emptied = edited["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cell| cell["cell"] == "A2")
        .unwrap_or_else(|| panic!("A2 missing: {edited}"));
    assert_eq!(emptied["type"], "empty");
    assert_eq!(emptied["contents"], "");
    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_spreadsheet_refusals_are_actionable() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();

    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Budget" }),
        )
        .await,
    );
    let r1 = created["rev"].as_u64().unwrap();

    // base_rev is required, with an explanation of why.
    let missing = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({ "path": "Budget", "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": 1 } }] }),
        )
        .await,
    );
    assert_eq!(missing["kind"], "missing_argument");
    assert_eq!(missing["argument"], "base_rev");
    assert!(
        missing["next"]
            .as_str()
            .unwrap()
            .contains("read_spreadsheet")
    );

    let first = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": r1,
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "first" } }]
            }),
        )
        .await,
    );
    let r2 = first["rev"].as_u64().unwrap();
    let second = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": r2,
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "second" } }]
            }),
        )
        .await,
    );
    let r3 = second["rev"].as_u64().unwrap();
    assert!(r3 > r2);

    // Stale edit is refused with changed cells, current revision, and a next step.
    let conflict = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": r2,
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "third" } }]
            }),
        )
        .await,
    );
    assert_eq!(conflict["kind"], "conflict");
    assert_eq!(conflict["current_rev"], r3);
    assert_eq!(conflict["base_rev"], r2);
    assert_eq!(conflict["cells"], json!(["Sheet1!A1"]));
    let next = conflict["next"].as_str().unwrap();
    assert!(
        next.contains("read_spreadsheet") && next.contains(&format!("base_rev: {r3}")),
        "{next}"
    );
    let message = conflict["message"].as_str().unwrap();
    assert!(
        message.contains("Sheet1!A1") && message.contains("base_rev"),
        "{message}"
    );

    // Read again for the current revision, then retry succeeds.
    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Budget" }),
        )
        .await,
    );
    assert_eq!(overview["rev"], r3);
    let retried = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": overview["rev"],
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "third" } }]
            }),
        )
        .await,
    );
    assert!(retried["rev"].as_u64().unwrap() > r3);
    let current_rev = retried["rev"].as_u64().unwrap();

    // Unknown Sheet on read and edit lists the Sheets that exist.
    let unknown_read = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Budget", "sheet": "Missing" }),
        )
        .await,
    );
    assert_eq!(unknown_read["kind"], "unknown_sheet");
    assert_eq!(unknown_read["available_sheets"], json!(["Sheet1"]));
    assert!(unknown_read["next"].as_str().unwrap().contains("add_sheet"));
    let unknown_edit = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": current_rev,
                "ops": [{ "op": "set_cells", "sheet": "Missing", "cells": { "A1": 1 } }]
            }),
        )
        .await,
    );
    assert_eq!(unknown_edit["kind"], "unknown_sheet");
    assert_eq!(unknown_edit["available_sheets"], json!(["Sheet1"]));

    // Bad ranges on read and format op explain allowed forms.
    let bad_read = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Budget", "range": "not-a-range" }),
        )
        .await,
    );
    assert_eq!(bad_read["kind"], "bad_range");
    assert!(bad_read["next"].as_str().unwrap().contains("A1"));
    let bad_format = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": current_rev,
                "ops": [{ "op": "format", "sheet": "Sheet1", "range": "nonsense", "format": { "bold": true } }]
            }),
        )
        .await,
    );
    assert_eq!(bad_format["kind"], "bad_range");
    assert!(bad_format["message"].as_str().unwrap().contains("allowed"));

    // Limits are refusals with the maximum and what to do next.
    let too_many_cells = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Budget", "limit": 2001 }),
        )
        .await,
    );
    assert_eq!(too_many_cells["kind"], "limit");
    assert_eq!(too_many_cells["argument"], "limit");
    assert_eq!(too_many_cells["max"], 2000);
    let too_many_chars = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Budget", "max_chars": 40000 }),
        )
        .await,
    );
    assert_eq!(too_many_chars["kind"], "limit");
    assert_eq!(too_many_chars["argument"], "max_chars");
    let mut huge_cells = serde_json::Map::new();
    for column in 1..=10_001u32 {
        huge_cells.insert(CellRef::new(1, column).to_a1(), json!(1));
    }
    let too_big_batch = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": current_rev,
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": huge_cells }]
            }),
        )
        .await,
    );
    assert_eq!(too_big_batch["kind"], "limit");
    assert_eq!(too_big_batch["max_cells"], 10000);

    // Positional formula result change is refused with old/new and accepted explicitly.
    let data = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Data", "sheet": "Data" }),
        )
        .await,
    );
    let data1 = data["rev"].as_u64().unwrap();
    let data_edit = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Data",
                "base_rev": data1,
                "ops": [{ "op": "set_cells", "sheet": "Data", "cells": {
                    "A3": 5, "B3": 4, "B4": 7, "H1": "=SUM(A3:INDEX(A:F,4,2))"
                }}]
            }),
        )
        .await,
    );
    let data2 = data_edit["rev"].as_u64().unwrap();
    let insert = json!({ "op": "insert_rows", "sheet": "Data", "row": 2, "count": 1 });
    let result_refusal = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({ "path": "Data", "base_rev": data2, "ops": [insert] }),
        )
        .await,
    );
    assert_eq!(result_refusal["kind"], "result_change");
    assert_eq!(result_refusal["current_rev"], data2);
    assert_eq!(result_refusal["total"], 1);
    assert_eq!(result_refusal["changes"][0]["sheet"], "Data");
    assert_eq!(result_refusal["changes"][0]["cell"], "H1");
    assert_eq!(result_refusal["changes"][0]["old"], "16");
    assert_eq!(result_refusal["changes"][0]["new"], "9");
    assert!(
        result_refusal["next"]
            .as_str()
            .unwrap()
            .contains("allow_changed_results: true")
    );
    let allowed = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Data",
                "base_rev": data2,
                "allow_changed_results": true,
                "ops": [insert]
            }),
        )
        .await,
    );
    assert_eq!(allowed["calculated"], true);
    let h1 = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Data", "sheet": "Data", "range": "H1" }),
        )
        .await,
    );
    assert_eq!(h1["cells"][0]["displayed"], "9");

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_read_cells_paginates_bounds_text_and_marks_kept_and_errors() {
    let tmp = TempDir::new().unwrap();
    let kept_file = "# rain-spreadsheet 1\n\n@sheet Data\n@kept C1 =WEBSERVICE(\"https://example.test/x\")\n@rows 1\n=1/0\t=1+1\t9\t".to_owned()
        + &"x".repeat(500)
        + "\n";
    fs::write(tmp.path().join("Kept.sheet"), kept_file.as_bytes()).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();

    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Kept" }),
        )
        .await,
    );
    let sheet = &overview["sheets"][0];
    assert_eq!(sheet["name"], "Data");
    assert_eq!(sheet["cells"], 4);
    assert_eq!(sheet["used_range"], "A1:D1");
    assert_eq!(sheet["kept_values"], 1);
    assert_eq!(sheet["kept_cells"], json!(["C1"]));
    assert!(
        overview["kept_values_note"]
            .as_str()
            .unwrap()
            .contains("Kept Values")
    );
    assert_eq!(sheet["errors"][0]["cell"], "A1");
    assert_eq!(sheet["errors"][0]["error"], "#DIV/0!");
    assert_eq!(sheet["errors"][0]["type"], "error");
    assert_eq!(sheet["first_rows"][0]["cells"][2]["kept"], true);
    assert_eq!(sheet["first_rows"][0]["cells"][3]["truncated"], true);
    assert!(overview["hint"].as_str().unwrap().contains("max_chars"));

    let cells = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Kept" }),
        )
        .await,
    );
    assert_eq!(cells["sheet"], "Data");
    assert_eq!(cells["range"], "A1:D1");
    assert_eq!(cells["cells"].as_array().unwrap().len(), 4);
    let a1 = &cells["cells"][0];
    assert_eq!(a1["cell"], "A1");
    assert_eq!(a1["contents"], "=1/0");
    assert_eq!(a1["displayed"], "#DIV/0!");
    assert_eq!(a1["type"], "error");
    assert_eq!(a1["error"], "#DIV/0!");
    let c1 = &cells["cells"][2];
    assert_eq!(c1["contents"], "=WEBSERVICE(\"https://example.test/x\")");
    assert_eq!(c1["displayed"], "9");
    assert_eq!(c1["kept"], true);
    let d1 = &cells["cells"][3];
    assert_eq!(d1["contents"].as_str().unwrap().chars().count(), 200);
    assert_eq!(d1["truncated"], true);
    assert!(
        cells["kept_values_note"]
            .as_str()
            .unwrap()
            .contains("Kept Values")
    );
    let hint = cells["hint"].as_str().unwrap();
    assert!(hint.contains("200") && hint.contains("32767"), "{hint}");

    let full = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Kept", "range": "D1", "max_chars": 600 }),
        )
        .await,
    );
    let d1 = &full["cells"][0];
    assert_eq!(d1["contents"].as_str().unwrap().chars().count(), 500);
    assert!(d1.get("truncated").is_none());
    assert!(full.get("hint").is_none());

    // Pagination: 2100 cells, at most 2000 per reply with a cursor.
    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Big", "sheet": "Rows" }),
        )
        .await,
    );
    let mut cells_map = serde_json::Map::new();
    let mut value = 1;
    for row in 1..=21u32 {
        for column in 1..=100u32 {
            cells_map.insert(CellRef::new(row, column).to_a1(), json!(value));
            value += 1;
        }
    }
    let edited = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Big",
                "base_rev": created["rev"],
                "ops": [{ "op": "set_cells", "sheet": "Rows", "cells": cells_map }]
            }),
        )
        .await,
    );
    assert_eq!(edited["changed_total"], 2100);
    let default_page = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Big" }),
        )
        .await,
    );
    assert_eq!(default_page["cells"].as_array().unwrap().len(), 200);
    assert!(default_page["next"].is_string());
    let capped = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Big", "limit": 2000 }),
        )
        .await,
    );
    assert_eq!(capped["cells"].as_array().unwrap().len(), 2000);
    let next = capped["next"].as_str().unwrap().to_owned();
    let rest = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Big", "from": next }),
        )
        .await,
    );
    assert_eq!(rest["cells"].as_array().unwrap().len(), 100);
    assert!(rest.get("next").is_none());
    let first_cell = &capped["cells"][0];
    assert_eq!(first_cell["cell"], "A1");
    assert_eq!(first_cell["contents"], "1");
    let last_cell = &rest["cells"][99];
    assert_eq!(last_cell["cell"], "CV21");

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_damaged_and_newer_files_are_read_only_and_refuse_edits() {
    let tmp = TempDir::new().unwrap();
    let damaged = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nbad\\q\n";
    let newer = "# rain-spreadsheet 2\n\n@sheet Future\n@rows 1\nnewer file\n";
    fs::write(tmp.path().join("Bad.sheet"), damaged).unwrap();
    fs::write(tmp.path().join("Future.sheet"), newer).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();

    for (path, expected_line, raw) in [("Bad", 5usize, damaged), ("Future", 1, newer)] {
        let overview = ok_json(
            &call_tool(
                &client,
                &mcp_url,
                token,
                "read_spreadsheet",
                json!({ "path": path }),
            )
            .await,
        );
        assert_eq!(overview["sheets"], json!([]));
        assert_eq!(overview["problem"]["line"], expected_line);
        assert_eq!(overview["text"], raw);
        assert!(overview["hint"].as_str().unwrap().contains("read-only"));
        let rev = overview["rev"].as_u64().unwrap();

        let cells = err_json(
            &call_tool(
                &client,
                &mcp_url,
                token,
                "read_cells",
                json!({ "path": path }),
            )
            .await,
        );
        assert_eq!(cells["kind"], "damaged");
        assert_eq!(cells["problem"]["line"], expected_line);

        let edit = err_json(
            &call_tool(
                &client,
                &mcp_url,
                token,
                "edit_spreadsheet",
                json!({
                    "path": path,
                    "base_rev": rev,
                    "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "x" } }]
                }),
            )
            .await,
        );
        assert_eq!(edit["kind"], "damaged");
        assert!(
            edit["message"]
                .as_str()
                .unwrap()
                .contains(&format!("line {expected_line}"))
        );
        assert!(edit["next"].as_str().unwrap().contains("read_spreadsheet"));
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("Bad.sheet")).unwrap(),
        damaged
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("Future.sheet")).unwrap(),
        newer
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_search_returns_labelled_page_and_spreadsheet_hits() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();

    ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_page",
            json!({ "path": "Notes.md", "body": "The zebrafigures budget is linked here." }),
        )
        .await,
    );
    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Budget", "sheet": "Budget" }),
        )
        .await,
    );
    ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": created["rev"],
                "ops": [{ "op": "set_cells", "sheet": "Budget", "cells": {
                    "A1": "Item", "B1": "Amount", "A2": "zebrafigures", "B2": 42
                }}]
            }),
        )
        .await,
    );

    let mut hits = Vec::new();
    for _ in 0..40 {
        let result = ok_json(
            &call_tool(
                &client,
                &mcp_url,
                token,
                "search_pages",
                json!({ "query": "zebrafigures", "limit": 20 }),
            )
            .await,
        );
        hits = result["hits"].as_array().unwrap().clone();
        if hits.iter().any(|hit| hit["kind"] == "spreadsheet") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let page_hit = hits
        .iter()
        .find(|hit| hit["kind"] == "page")
        .expect("page hit");
    assert_eq!(page_hit["path"], "Notes.md");
    assert!(page_hit["title"].is_string());
    assert!(page_hit["snippet"].is_string());
    assert!(page_hit["score"].is_number());
    let sheet_hit = hits
        .iter()
        .find(|hit| hit["kind"] == "spreadsheet")
        .expect("spreadsheet hit");
    assert_eq!(sheet_hit["path"], "Budget.sheet");
    assert_eq!(sheet_hit["sheet"], "Budget");
    assert_eq!(sheet_hit["cell"], "A2");
    assert!(sheet_hit["row"].as_str().unwrap().contains("zebrafigures"));
    assert!(sheet_hit["snippet"].is_string());

    // A spreadsheet hit can be passed straight to read_cells.
    let cells = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({
                "path": sheet_hit["path"],
                "sheet": sheet_hit["sheet"],
                "range": sheet_hit["cell"]
            }),
        )
        .await,
    );
    assert_eq!(cells["cells"][0]["contents"], "zebrafigures");

    handle.shutdown().await;
}

fn validate_schema(instance: &Value, schema: &Value, path: &str) -> Result<(), String> {
    if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
        let mut matches = 0;
        let mut last_error = String::new();
        for branch in one_of {
            match validate_schema(instance, branch, path) {
                Ok(()) => matches += 1,
                Err(error) => last_error = error,
            }
        }
        if matches == 1 {
            return Ok(());
        }
        return Err(format!(
            "{path}: expected exactly one oneOf branch to match, matched {matches}; last error: {last_error}"
        ));
    }
    if let Some(expected) = schema.get("const")
        && instance != expected
    {
        return Err(format!("{path}: expected const {expected}, got {instance}"));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array)
        && !options.iter().any(|option| option == instance)
    {
        return Err(format!("{path}: {instance} is not in enum {options:?}"));
    }
    if let Some(kind) = schema.get("type").and_then(Value::as_str) {
        let ok = match kind {
            "object" => instance.is_object(),
            "array" => instance.is_array(),
            "string" => instance.is_string(),
            "number" => instance.is_number(),
            "integer" => instance.is_i64() || instance.is_u64(),
            "boolean" => instance.is_boolean(),
            "null" => instance.is_null(),
            other => return Err(format!("{path}: unsupported schema type {other}")),
        };
        if !ok {
            return Err(format!("{path}: expected type {kind}, got {instance}"));
        }
    }
    if let Some(value) = instance.as_i64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_i64)
            && value < min
        {
            return Err(format!("{path}: {value} < minimum {min}"));
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_i64)
            && value > max
        {
            return Err(format!("{path}: {value} > maximum {max}"));
        }
    }
    if let Some(value) = instance.as_str()
        && let Some(min) = schema.get("minLength").and_then(Value::as_u64)
        && value.chars().count() < min as usize
    {
        return Err(format!("{path}: string shorter than minLength {min}"));
    }
    if let Some(array) = instance.as_array() {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && array.len() < min as usize
        {
            return Err(format!("{path}: array shorter than minItems {min}"));
        }
        if let Some(items) = schema.get("items") {
            for (index, item) in array.iter().enumerate() {
                validate_schema(item, items, &format!("{path}[{index}]"))?;
            }
        }
    }
    if let Some(object) = instance.as_object() {
        if let Some(min) = schema.get("minProperties").and_then(Value::as_u64)
            && object.len() < min as usize
        {
            return Err(format!("{path}: object has fewer than minProperties {min}"));
        }
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for field in required {
                let field = field
                    .as_str()
                    .ok_or_else(|| format!("{path}: non-string required"))?;
                if !object.contains_key(field) {
                    return Err(format!("{path}: missing required field {field}"));
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        for (key, value) in object {
            if let Some(property_schema) = properties.and_then(|map| map.get(key)) {
                validate_schema(value, property_schema, &format!("{path}.{key}"))?;
            } else if let Some(additional) = schema.get("additionalProperties") {
                match additional {
                    Value::Bool(false) => {
                        return Err(format!("{path}: unexpected property {key}"));
                    }
                    Value::Object(_) => {
                        validate_schema(value, additional, &format!("{path}.{key}"))?;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn tool_examples(tool: &Value) -> Vec<Value> {
    let mut examples = Vec::new();
    if let Some(array) = tool["inputSchema"]["examples"].as_array() {
        examples.extend(array.iter().cloned());
    }
    if let Some(description) = tool["description"].as_str()
        && let Some((_, example)) = description.split_once("Example arguments: ")
    {
        examples.push(serde_json::from_str(example.trim()).expect("description example JSON"));
    }
    examples
}

#[tokio::test]
async fn mcp_spreadsheet_schemas_describe_every_operation_and_examples_work() {
    let specs = rain_server::mcp::tool_specs();
    let spec = |name: &str| {
        specs
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
            .clone()
    };
    let edit = spec("edit_spreadsheet");
    let ops_schema = &edit["inputSchema"]["properties"]["ops"];
    let items = &ops_schema["items"]["oneOf"];
    let branches = items.as_array().unwrap();
    let mut op_names: Vec<String> = branches
        .iter()
        .map(|branch| {
            branch["properties"]["op"]["const"]
                .as_str()
                .expect("op const")
                .to_owned()
        })
        .collect();
    op_names.sort();
    assert_eq!(
        op_names,
        vec![
            "add_sheet",
            "clear_cells",
            "delete_columns",
            "delete_rows",
            "delete_sheet",
            "fill",
            "format",
            "insert_columns",
            "insert_rows",
            "move_sheet",
            "rename_sheet",
            "set_cells",
            "set_column_widths",
            "set_frozen",
            "sort",
        ]
    );
    for branch in branches {
        let op = branch["properties"]["op"]["const"].as_str().unwrap();
        assert!(
            branch["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{op} needs a description"
        );
        let properties = branch["properties"].as_object().unwrap();
        for (field, schema) in properties {
            if field != "op" {
                assert!(
                    schema["description"]
                        .as_str()
                        .is_some_and(|text| !text.is_empty()),
                    "{op}.{field} needs a description"
                );
            }
        }
        assert_eq!(branch["additionalProperties"], false, "{op}");
    }

    // Every tool example from descriptions and schema examples validates.
    for tool in &specs {
        let name = tool["name"].as_str().unwrap();
        let examples = tool_examples(tool);
        if matches!(
            name,
            "list_spreadsheets"
                | "read_spreadsheet"
                | "read_cells"
                | "create_spreadsheet"
                | "edit_spreadsheet"
                | "search_pages"
        ) {
            assert!(!examples.is_empty(), "{name} needs an example");
        }
        for example in &examples {
            validate_schema(example, &tool["inputSchema"], name).unwrap_or_else(|error| {
                panic!("{name} example {example} invalid against schema: {error}")
            });
        }
    }

    // Worked examples actually run against a real server.
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();
    let fixture = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Work/Budget", "sheet": "Budget" }),
        )
        .await,
    );
    assert_eq!(fixture["path"], "Work/Budget.sheet");

    for tool in &specs {
        let name = tool["name"].as_str().unwrap();
        if !matches!(
            name,
            "list_spreadsheets"
                | "read_spreadsheet"
                | "read_cells"
                | "create_spreadsheet"
                | "edit_spreadsheet"
                | "search_pages"
        ) {
            continue;
        }
        let mut seen: Vec<Value> = Vec::new();
        for mut example in tool_examples(tool) {
            if seen.contains(&example) {
                continue;
            }
            seen.push(example.clone());
            if name == "edit_spreadsheet" {
                let overview = ok_json(
                    &call_tool(
                        &client,
                        &mcp_url,
                        token,
                        "read_spreadsheet",
                        json!({ "path": "Work/Budget.sheet" }),
                    )
                    .await,
                );
                example["base_rev"] = overview["rev"].clone();
            }
            let result = call_tool(&client, &mcp_url, token, name, example.clone()).await;
            assert_eq!(
                result["isError"], false,
                "{name} example {example} failed: {result}"
            );
        }
    }

    // One worked example per operation validates and runs.
    let op_examples: Vec<(&str, Value)> = vec![
        (
            "set_cells",
            json!({ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": 5, "B1": "=A1*2" } }),
        ),
        (
            "clear_cells",
            json!({ "op": "clear_cells", "sheet": "Sheet1", "cells": ["A1"] }),
        ),
        (
            "insert_rows",
            json!({ "op": "insert_rows", "sheet": "Sheet1", "row": 2, "count": 1 }),
        ),
        (
            "delete_rows",
            json!({ "op": "delete_rows", "sheet": "Sheet1", "row": 2, "count": 1 }),
        ),
        (
            "insert_columns",
            json!({ "op": "insert_columns", "sheet": "Sheet1", "column": 2, "count": 1 }),
        ),
        (
            "delete_columns",
            json!({ "op": "delete_columns", "sheet": "Sheet1", "column": 2, "count": 1 }),
        ),
        ("add_sheet", json!({ "op": "add_sheet", "name": "Second" })),
        (
            "rename_sheet",
            json!({ "op": "rename_sheet", "sheet": "Second", "name": "Renamed" }),
        ),
        (
            "move_sheet",
            json!({ "op": "move_sheet", "sheet": "Renamed", "index": 0 }),
        ),
        (
            "delete_sheet",
            json!({ "op": "delete_sheet", "sheet": "Renamed" }),
        ),
        (
            "format",
            json!({ "op": "format", "sheet": "Sheet1", "range": "B2:C5", "format": { "bold": true, "fill": "blue", "align": "right" } }),
        ),
        (
            "set_column_widths",
            json!({ "op": "set_column_widths", "sheet": "Sheet1", "widths": { "B": 90, "D": null } }),
        ),
        (
            "set_frozen",
            json!({ "op": "set_frozen", "sheet": "Sheet1", "frozen": { "rows": 1, "columns": 1 } }),
        ),
        (
            "fill",
            json!({ "op": "fill", "sheet": "Sheet1", "source": "B1", "target": "B2:B3" }),
        ),
        (
            "sort",
            json!({ "op": "sort", "sheet": "Sheet1", "range": "A1:B1", "columns": [{ "column": 1, "direction": "asc" }], "heading_row": false }),
        ),
    ];
    for (name, example) in &op_examples {
        let wrapped = json!([example]);
        validate_schema(&wrapped, ops_schema, name)
            .unwrap_or_else(|error| panic!("{name} example invalid against ops schema: {error}"));
    }
    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Ops", "sheet": "Sheet1" }),
        )
        .await,
    );
    let mut rev = created["rev"].as_u64().unwrap();
    for (name, example) in &op_examples {
        let result = call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({ "path": "Ops", "base_rev": rev, "ops": [example] }),
        )
        .await;
        assert_eq!(result["isError"], false, "{name} failed: {result}");
        let reply = ok_json(&result);
        rev = reply["rev"].as_u64().unwrap();
    }

    handle.shutdown().await;
}

async fn rest_edit(
    client: &Client,
    base: &str,
    token: &str,
    path: &str,
    base_rev: u64,
    cells: Value,
    sheet: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(token)
        .json(&json!({
            "base_rev": base_rev,
            "ops": [{ "op": "set_cells", "sheet": sheet, "cells": cells }]
        }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn mcp_slow_spreadsheet_tools_do_not_block_rest_or_other_tools() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(500);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let mcp_url = format!("{base}/mcp");
    let token = handle.local_token();

    ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_page",
            json!({ "path": "Other.md", "title": "Other", "body": "Fast to read." }),
        )
        .await,
    );
    let other = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Other", "sheet": "Sheet1" }),
        )
        .await,
    );
    ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Other",
                "base_rev": other["rev"],
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "fast" } }]
            }),
        )
        .await,
    );
    let slow = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Slow", "sheet": "Sheet1" }),
        )
        .await,
    );

    tokio::time::sleep(Duration::from_millis(150)).await;
    let ws_url = format!("ws://{}/v1/events", handle.addr());
    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(req).await.unwrap();

    let slow_formula = {
        let mut terms = Vec::new();
        for index in 0..60u32 {
            let column_letters = |column: u32| {
                let a1 = CellRef::new(1, column).to_a1();
                a1.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned()
            };
            let a = column_letters(index * 2 + 1);
            let b = column_letters(index * 2 + 2);
            terms.push(format!("SUMPRODUCT({a}100:{a}900000,{b}100:{b}900000)"));
        }
        format!("={}", terms.join("+"))
    };
    let edit_task = tokio::spawn({
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let token = token.to_owned();
        let base_rev = slow["rev"].clone();
        let slow_formula = slow_formula.clone();
        async move {
            call_tool(
                &client,
                &mcp_url,
                &token,
                "edit_spreadsheet",
                json!({
                    "path": "Slow",
                    "base_rev": base_rev,
                    "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": {
                        "B1": slow_formula
                    }}]
                }),
            )
            .await
        }
    });

    let slow_path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let mut edit_rev = None;
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(message) = ws.next().await {
            if let Ok(WsMessage::Text(text)) = message
                && let Ok(VaultEvent::SpreadsheetUpdated { path, rev, .. }) =
                    serde_json::from_str::<VaultEvent>(&text)
                && path == slow_path
            {
                edit_rev = Some(rev);
                break;
            }
        }
    })
    .await
    .expect("waiting for the committed edit event");
    assert!(edit_rev.is_some());

    // Each REST read and other MCP tool answers while the slow calculation runs.
    let page = client
        .get(format!("{base}/v1/pages/Other.md"))
        .bearer_auth(token)
        .timeout(Duration::from_millis(400))
        .send()
        .await
        .expect("REST page read blocked behind the MCP edit");
    assert_eq!(page.status(), StatusCode::OK);
    let sheet = client
        .get(format!("{base}/v1/spreadsheets/Other.sheet"))
        .bearer_auth(token)
        .timeout(Duration::from_millis(400))
        .send()
        .await
        .expect("REST Spreadsheet read blocked behind the MCP edit");
    assert_eq!(sheet.status(), StatusCode::OK);
    let search = tokio::time::timeout(
        Duration::from_millis(400),
        call_tool(
            &client,
            &mcp_url,
            token,
            "search_pages",
            json!({ "query": "fast" }),
        ),
    )
    .await
    .expect("MCP search blocked behind the MCP edit");
    assert_eq!(search["isError"], false);
    let created = tokio::time::timeout(
        Duration::from_millis(400),
        call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "MadeDuringEdit", "sheet": "Sheet1" }),
        ),
    )
    .await
    .expect("MCP create_spreadsheet blocked behind the MCP edit");
    assert_eq!(created["isError"], false);
    assert!(
        !edit_task.is_finished(),
        "slow edit must still be waiting for its calculation"
    );
    let edit_result = edit_task.await.unwrap();
    assert_eq!(edit_result["isError"], false, "{edit_result}");
    let edit_json = ok_json(&edit_result);
    assert_eq!(edit_json["calculated"], false, "{edit_json}");
    assert!(
        edit_json["calculation_problem"]
            .as_str()
            .unwrap()
            .contains("took too long"),
        "{edit_json}"
    );

    // MCP read_cells calculates outside the lock too.
    let read_cells_task = tokio::spawn({
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let token = token.to_owned();
        async move {
            call_tool(
                &client,
                &mcp_url,
                &token,
                "read_cells",
                json!({ "path": "Slow", "sheet": "Sheet1", "range": "A1:B1" }),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let page = tokio::time::timeout(
        Duration::from_millis(400),
        client
            .get(format!("{base}/v1/pages/Other.md"))
            .bearer_auth(token)
            .send(),
    )
    .await
    .expect("REST page read blocked behind MCP read_cells");
    assert_eq!(page.unwrap().status(), StatusCode::OK);
    let search = tokio::time::timeout(
        Duration::from_millis(400),
        call_tool(
            &client,
            &mcp_url,
            token,
            "search_pages",
            json!({ "query": "fast" }),
        ),
    )
    .await
    .expect("MCP search blocked behind MCP read_cells");
    assert_eq!(search["isError"], false);
    let created = tokio::time::timeout(
        Duration::from_millis(400),
        call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "MadeDuringRead", "sheet": "Sheet1" }),
        ),
    )
    .await
    .expect("MCP create_spreadsheet blocked behind MCP read_cells");
    assert_eq!(created["isError"], false);
    assert!(
        !read_cells_task.is_finished(),
        "slow read_cells must still be waiting for its calculation"
    );
    let read_cells_result = read_cells_task.await.unwrap();
    assert_eq!(read_cells_result["isError"], false, "{read_cells_result}");
    let read_cells_json = ok_json(&read_cells_result);
    assert_eq!(read_cells_json["path"], "Slow.sheet");
    assert!(
        read_cells_json["cells"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cell| cell["cell"] == "B1"),
        "{read_cells_json}"
    );

    // MCP read_spreadsheet calculates outside the lock too.
    let read_overview_task = tokio::spawn({
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let token = token.to_owned();
        async move {
            call_tool(
                &client,
                &mcp_url,
                &token,
                "read_spreadsheet",
                json!({ "path": "Slow" }),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let page = tokio::time::timeout(
        Duration::from_millis(400),
        client
            .get(format!("{base}/v1/pages/Other.md"))
            .bearer_auth(token)
            .send(),
    )
    .await
    .expect("REST page read blocked behind MCP read_spreadsheet");
    assert_eq!(page.unwrap().status(), StatusCode::OK);
    let sheet = tokio::time::timeout(
        Duration::from_millis(400),
        client
            .get(format!("{base}/v1/spreadsheets/Other.sheet"))
            .bearer_auth(token)
            .send(),
    )
    .await
    .expect("REST Spreadsheet read blocked behind MCP read_spreadsheet");
    assert_eq!(sheet.unwrap().status(), StatusCode::OK);
    let search = tokio::time::timeout(
        Duration::from_millis(400),
        call_tool(
            &client,
            &mcp_url,
            token,
            "search_pages",
            json!({ "query": "fast" }),
        ),
    )
    .await
    .expect("MCP search blocked behind MCP read_spreadsheet");
    assert_eq!(search["isError"], false);
    assert!(
        !read_overview_task.is_finished(),
        "slow read_spreadsheet must still be waiting for its calculation"
    );
    let read_overview_result = read_overview_task.await.unwrap();
    assert_eq!(
        read_overview_result["isError"], false,
        "{read_overview_result}"
    );
    let read_overview_json = ok_json(&read_overview_result);
    assert_eq!(read_overview_json["path"], "Slow.sheet");
    assert_eq!(read_overview_json["sheets"][0]["name"], "Sheet1");

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_and_rest_concurrent_edits_keep_different_cells_and_refuse_same_cell() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let mcp_url = format!("{base}/mcp");
    let token = handle.local_token();

    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Concurrent", "sheet": "Sheet1" }),
        )
        .await,
    );
    let base_rev = created["rev"].as_u64().unwrap();

    // Different cells from the same base revision: both accepted, neither lost.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mcp_future = {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let token = token.to_owned();
        let barrier = std::sync::Arc::clone(&barrier);
        async move {
            barrier.wait().await;
            call_tool(
                &client,
                &mcp_url,
                &token,
                "edit_spreadsheet",
                json!({
                    "path": "Concurrent",
                    "base_rev": base_rev,
                    "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "from mcp" } }]
                }),
            )
            .await
        }
    };
    let rest_future = {
        let client = client.clone();
        let base = base.to_owned();
        let token = token.to_owned();
        let barrier = std::sync::Arc::clone(&barrier);
        async move {
            barrier.wait().await;
            rest_edit(
                &client,
                &base,
                &token,
                "Concurrent.sheet",
                base_rev,
                json!({ "B1": "from rest" }),
                "Sheet1",
            )
            .await
        }
    };
    let (mcp_result, rest_response) = tokio::join!(mcp_future, rest_future);
    assert_eq!(mcp_result["isError"], false, "{mcp_result}");
    assert!(
        rest_response.status().is_success(),
        "REST edit failed: {}",
        rest_response.status()
    );

    let overview = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_spreadsheet",
            json!({ "path": "Concurrent" }),
        )
        .await,
    );
    let rev = overview["rev"].as_u64().unwrap();
    let cells = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Concurrent", "sheet": "Sheet1", "range": "A1:B1" }),
        )
        .await,
    );
    let values: Vec<(String, String)> = cells["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cell| {
            (
                cell["cell"].as_str().unwrap().to_owned(),
                cell["displayed"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        values.contains(&("A1".to_owned(), "from mcp".to_owned())),
        "{values:?}"
    );
    assert!(
        values.contains(&("B1".to_owned(), "from rest".to_owned())),
        "{values:?}"
    );

    // Same cell from the same base revision: one wins, the other gets a refusal.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mcp_future = {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let token = token.to_owned();
        let barrier = std::sync::Arc::clone(&barrier);
        async move {
            barrier.wait().await;
            call_tool(
                &client,
                &mcp_url,
                &token,
                "edit_spreadsheet",
                json!({
                    "path": "Concurrent",
                    "base_rev": rev,
                    "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": "mcp wins" } }]
                }),
            )
            .await
        }
    };
    let rest_future = {
        let client = client.clone();
        let base = base.to_owned();
        let token = token.to_owned();
        let barrier = std::sync::Arc::clone(&barrier);
        async move {
            barrier.wait().await;
            rest_edit(
                &client,
                &base,
                &token,
                "Concurrent.sheet",
                rev,
                json!({ "A1": "rest wins" }),
                "Sheet1",
            )
            .await
        }
    };
    let (mcp_result, rest_response) = tokio::join!(mcp_future, rest_future);
    let mcp_ok = mcp_result["isError"] == false;
    let rest_ok = rest_response.status().is_success();
    assert!(
        mcp_ok ^ rest_ok,
        "exactly one same-cell edit should win: mcp={mcp_result}, rest={}",
        rest_response.status()
    );
    let winner = if mcp_ok { "mcp wins" } else { "rest wins" };
    if mcp_ok {
        assert_eq!(
            rest_response.status(),
            StatusCode::CONFLICT,
            "losing REST edit should be a conflict"
        );
    } else {
        let refused = err_json(&mcp_result);
        assert_eq!(refused["kind"], "conflict", "{refused}");
        assert_eq!(refused["cells"], json!(["Sheet1!A1"]), "{refused}");
        assert!(refused["current_rev"].as_u64().unwrap() > rev, "{refused}");
    }
    let cells = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Concurrent", "sheet": "Sheet1", "range": "A1:B1" }),
        )
        .await,
    );
    let a1 = cells["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cell| cell["cell"] == "A1")
        .unwrap();
    assert_eq!(a1["displayed"], winner);
    let b1 = cells["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cell| cell["cell"] == "B1")
        .unwrap();
    assert_eq!(
        b1["displayed"], "from rest",
        "the other cell's concurrent edit must survive"
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_fill_is_agent_visible_with_small_replies_and_private_ops_refused() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token();
    let created = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "create_spreadsheet",
            json!({ "path": "Fill" }),
        )
        .await,
    );
    let mut rev = created["rev"].as_u64().unwrap();
    let set = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Fill", "base_rev": rev,
                "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "B2": "=ROW()*2" } }]
            }),
        )
        .await,
    );
    rev = set["rev"].as_u64().unwrap();
    let filled = call_tool(
        &client,
        &mcp_url,
        token,
        "edit_spreadsheet",
        json!({
            "path": "Fill", "base_rev": rev,
            "ops": [{ "op": "fill", "sheet": "Sheet1", "source": "B2", "target": "B3:B500" }]
        }),
    )
    .await;
    assert_eq!(filled["isError"], false, "{filled}");
    let reply = ok_json(&filled);
    assert_eq!(reply["changed_total"], 498);
    assert!(filled["content"][0]["text"].as_str().unwrap().len() < 60_000);
    assert!(reply.get("reverse").is_none());
    let read = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "read_cells",
            json!({ "path": "Fill", "sheet": "Sheet1", "range": "B500" }),
        )
        .await,
    );
    assert_eq!(read["cells"][0]["displayed"], "1000");

    for private in ["paste", "restore_cells"] {
        let refused = err_json(
            &call_tool(
                &client,
                &mcp_url,
                token,
                "edit_spreadsheet",
                json!({
                    "path": "Fill", "base_rev": reply["rev"],
                    "ops": [{ "op": private, "sheet": "Sheet1" }]
                }),
            )
            .await,
        );
        assert_eq!(refused["kind"], "unsupported_operation");
        let text = refused["message"].as_str().unwrap().to_ascii_lowercase();
        assert!(
            text.contains("use ") && (text.contains("set_cells") || text.contains("fill")),
            "{refused}"
        );
    }
    let unknown = err_json(
        &call_tool(
            &client,
            &mcp_url,
            token,
            "edit_spreadsheet",
            json!({
                "path": "Fill", "base_rev": reply["rev"],
                "ops": [{ "op": "no_such_op", "sheet": "Sheet1" }]
            }),
        )
        .await,
    );
    let all = unknown.to_string().to_ascii_lowercase();
    assert!(all.contains("fill"), "{unknown}");
    assert!(!all.contains("paste"), "{unknown}");
    assert!(!all.contains("restore_cells"), "{unknown}");

    let specs = rain_server::mcp::tool_specs();
    let edit = specs
        .iter()
        .find(|tool| tool["name"] == "edit_spreadsheet")
        .unwrap();
    let branches = edit["inputSchema"]["properties"]["ops"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert!(
        branches
            .iter()
            .any(|branch| branch["properties"]["op"]["const"] == "fill")
    );
    assert!(
        !branches
            .iter()
            .any(|branch| branch["properties"]["op"]["const"] == "paste")
    );
    assert!(
        !branches
            .iter()
            .any(|branch| branch["properties"]["op"]["const"] == "restore_cells")
    );
    handle.shutdown().await;
}

fn minimal_documented_op(op: &str) -> Value {
    match op {
        "set_cells" => json!({ "op": op, "sheet": "Sheet1", "cells": { "A1": 1 } }),
        "clear_cells" => json!({ "op": op, "sheet": "Sheet1", "cells": ["A1"] }),
        "format" => json!({
            "op": op,
            "sheet": "Sheet1",
            "range": "A1",
            "format": { "bold": true }
        }),
        "set_column_widths" => json!({ "op": op, "sheet": "Sheet1", "widths": { "B": 90 } }),
        "set_frozen" => json!({
            "op": op,
            "sheet": "Sheet1",
            "frozen": { "rows": 1, "columns": 0 }
        }),
        "sort" => json!({
            "op": op,
            "sheet": "Sheet1",
            "range": "A1:A1",
            "columns": [{ "column": 1, "direction": "asc" }]
        }),
        "insert_rows" | "delete_rows" => {
            json!({ "op": op, "sheet": "Sheet1", "row": 1, "count": 1 })
        }
        "insert_columns" | "delete_columns" => {
            json!({ "op": op, "sheet": "Sheet1", "column": 1, "count": 1 })
        }
        "add_sheet" => json!({ "op": op, "name": "Other" }),
        "rename_sheet" => json!({ "op": op, "sheet": "Sheet1", "name": "Other" }),
        "move_sheet" => json!({ "op": op, "sheet": "Sheet1", "index": 0 }),
        "delete_sheet" => json!({ "op": op, "sheet": "Sheet1" }),
        "fill" => json!({
            "op": op,
            "sheet": "Sheet1",
            "source": "A1",
            "target": "A2:A3"
        }),
        other => panic!("add a minimal op for {other}"),
    }
}

#[tokio::test]
async fn mcp_edit_refuses_restore_origins_and_unknown_fields_by_name_at_every_level() {
    let tmp = TempDir::new().unwrap();
    let initial = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n2\n";
    fs::write(tmp.path().join("S.sheet"), initial).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let token = handle.local_token().to_owned();
    let read = ok_json(
        &call_tool(
            &client,
            &mcp_url,
            &token,
            "read_spreadsheet",
            json!({ "path": "S" }),
        )
        .await,
    );
    let rev = read["rev"].as_u64().unwrap();
    let specs = rain_server::mcp::tool_specs();
    let edit_schema = specs
        .iter()
        .find(|tool| tool["name"] == "edit_spreadsheet")
        .unwrap()["inputSchema"]["properties"]["ops"]["items"]["oneOf"]
        .as_array()
        .unwrap()
        .clone();
    let mut ops: Vec<String> = edit_schema
        .iter()
        .map(|branch| {
            branch["properties"]["op"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    ops.sort();
    assert_eq!(ops.len(), 15);

    for op_name in &ops {
        for (field, value) in [
            ("restore", json!({ "sheet": { "cells": { "A1": 99 } } })),
            ("bogus_extra", json!(1)),
        ] {
            let mut op = minimal_documented_op(op_name);
            op.as_object_mut().unwrap().insert(field.to_owned(), value);
            let refused = err_json(
                &call_tool(
                    &client,
                    &mcp_url,
                    &token,
                    "edit_spreadsheet",
                    json!({ "path": "S", "base_rev": rev, "ops": [op] }),
                )
                .await,
            );
            assert_eq!(
                refused["kind"], "invalid_edit",
                "{op_name}.{field}: {refused}"
            );
            let message = refused["message"].as_str().unwrap();
            assert!(
                message.contains(field) && message.contains("unknown field"),
                "{op_name}.{field}: {message}"
            );
        }
    }

    // Top-level origins are refused by name as well.
    for field in ["origin", "origins"] {
        let refused = err_json(
            &call_tool(
                &client,
                &mcp_url,
                &token,
                "edit_spreadsheet",
                json!({
                    "path": "S",
                    "base_rev": rev,
                    "ops": [minimal_documented_op("set_cells")],
                    field: "window-a"
                }),
            )
            .await,
        );
        let message = refused["message"].as_str().unwrap();
        assert!(
            message.contains("unknown field") && message.contains(field),
            "{message}"
        );
    }

    // Nested hidden or unknown fields are refused by name too.
    let nested_cases = [
        (
            "set_cells explicit assignment",
            json!({ "op": "set_cells", "sheet": "Sheet1", "cells": [{ "cell": "A1", "value": 1, "restore": {} }] }),
            "restore",
        ),
        (
            "clear_cells explicit target",
            json!({ "op": "clear_cells", "sheet": "Sheet1", "cells": [{ "cell": "A1", "extra": 1 }] }),
            "extra",
        ),
        (
            "format attributes",
            json!({ "op": "format", "sheet": "Sheet1", "range": "A1", "format": { "bold": true, "restore": {} } }),
            "restore",
        ),
        (
            "format range object",
            json!({ "op": "format", "sheet": "Sheet1", "range": { "kind": "cells", "range": "A1", "restore": {} }, "format": { "bold": true } }),
            "restore",
        ),
        (
            "format colour object",
            json!({ "op": "format", "sheet": "Sheet1", "range": "A1", "format": { "fill": { "named": "blue", "restore": {} } } }),
            "restore",
        ),
        (
            "set_column_widths explicit item",
            json!({ "op": "set_column_widths", "sheet": "Sheet1", "widths": [{ "column": 1, "width": 90, "restore": {} }] }),
            "restore",
        ),
        (
            "sort columns item",
            json!({ "op": "sort", "sheet": "Sheet1", "range": "A1:A1", "columns": [{ "column": 1, "direction": "asc", "restore": {} }] }),
            "restore",
        ),
        (
            "set_frozen object",
            json!({ "op": "set_frozen", "sheet": "Sheet1", "frozen": { "rows": 0, "columns": 0, "restore": {} } }),
            "restore",
        ),
    ];
    for (label, op, field) in nested_cases {
        let refused = err_json(
            &call_tool(
                &client,
                &mcp_url,
                &token,
                "edit_spreadsheet",
                json!({ "path": "S", "base_rev": rev, "ops": [op] }),
            )
            .await,
        );
        let message = refused["message"].as_str().unwrap();
        assert!(
            message.contains("unknown field") && message.contains(field),
            "{label}: {message}"
        );
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    handle.shutdown().await;
}
