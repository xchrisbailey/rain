use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rain_core::{CellRange, EditBatch, EditOp, SortColumn, SortDirection, SpreadsheetRevision};
use rain_server::{RainServer, ServerConfig};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

fn config(tmp: &TempDir, timeout: Duration) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.enable_watcher = false;
    cfg.spreadsheet_calculation_timeout = timeout;
    cfg
}

fn sort_op() -> EditOp {
    EditOp::Sort {
        sheet: "Data".into(),
        range: CellRange::parse_a1("A1:B4").unwrap(),
        columns: vec![SortColumn {
            column: 2,
            direction: SortDirection::Asc,
        }],
        heading_row: true,
        restore: None,
    }
}

#[tokio::test]
async fn sort_is_one_batch_with_two_events_reversal_conflict_and_indexing() {
    let tmp = TempDir::new().unwrap();
    let path = "Sort.sheet";
    let original = "# rain-spreadsheet 1\n\n@sheet Data\n@format B2:B4 \"$#,##0.00\"\n@rows 1\nItem\tAmount\nBeta\t20\nAlpha\t5\nGamma\t10\n";
    fs::write(tmp.path().join(path), original).unwrap();
    let handle = RainServer::start(config(&tmp, Duration::from_secs(10)))
        .await
        .unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let mut events = handle.subscribe_events();

    let overview: Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev = SpreadsheetRevision::new(overview["rev"].as_u64().unwrap());
    let response: Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev,
            ops: vec![sort_op()],
            allow_changed_results: false,
            own_revs: Vec::new(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["calculated"], true, "{response}");
    assert!(
        response["changed_ranges"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
    );
    let new_rev = SpreadsheetRevision::new(response["rev"].as_u64().unwrap());
    assert!(new_rev.value() > rev.value());

    // Two events with the same revision.
    let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(first, rain_core::VaultEvent::SpreadsheetUpdated { rev: r, .. } if r == new_rev)
    );
    assert!(
        matches!(second, rain_core::VaultEvent::SpreadsheetUpdated { rev: r, .. } if r == new_rev)
    );

    let after = fs::read_to_string(tmp.path().join(path)).unwrap();
    assert!(after.contains("Alpha\t5"), "{after}");
    assert!(after.contains("Beta\t20"), "{after}");
    assert!(after.contains("Gamma\t10"), "{after}");
    // Sorting moved rows, so the displayed formats moved too.
    let cells: Value = client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/read?sheet=Data&range=A1:B4"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let displayed = |a1: &str| -> String {
        cells["cells"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cell| cell["cell"] == a1)
            .map(|cell| cell["displayed"].as_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    assert_eq!(displayed("A2"), "Alpha");
    assert_eq!(displayed("B2"), "$5.00");

    // Indexing and search pick up the sorted order.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let search: Value = client
            .get(format!("{base}/v1/search?q=Gamma&limit=10"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if search["indexing"] == false {
            let hits = search["hits"].as_array().cloned().unwrap_or_default();
            if let Some(hit) = hits.iter().find(|hit| hit["kind"] == "spreadsheet") {
                assert_eq!(hit["cell"], "A3", "{hit}");
                assert_eq!(hit["sheet"], "Data", "{hit}");
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "search did not index the sorted order: {search}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Undo from the reversal restores the file byte for byte.
    let reverse = response["reverse"].clone();
    let undone: Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&reverse)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undone["calculated"], true, "{undone}");
    assert_eq!(fs::read_to_string(tmp.path().join(path)).unwrap(), original);

    // A stale batch touching the sorted range conflicts.
    let stale = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev,
            ops: vec![EditOp::SetCells {
                sheet: "Data".into(),
                cells: serde_json::from_value(json!({"A2": "Changed"})).unwrap(),
            }],
            allow_changed_results: false,
            own_revs: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn sort_refuses_when_calculated_results_are_unavailable_in_time() {
    let tmp = TempDir::new().unwrap();
    let path = "Slow.sheet";
    let mut text = String::from(
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nItem\tAmount\tWork\nB\t2\t=1+1\nA\t1\t=1+1\n",
    );
    for row in 4..=3000 {
        let _ = row;
        text.push_str(&format!("R{row}\t{row}\t=SUM(1,2,3,4,5)*ROW()\n"));
    }
    fs::write(tmp.path().join(path), &text).unwrap();
    let handle = RainServer::start(config(&tmp, Duration::from_millis(1)))
        .await
        .unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let before = fs::read_to_string(tmp.path().join(path)).unwrap();
    let overview: Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev = SpreadsheetRevision::new(overview["rev"].as_u64().unwrap());
    let response = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev,
            ops: vec![EditOp::Sort {
                sheet: "Data".into(),
                range: CellRange::parse_a1("A1:B3000").unwrap(),
                columns: vec![SortColumn {
                    column: 2,
                    direction: SortDirection::Asc,
                }],
                heading_row: true,
                restore: None,
            }],
            allow_changed_results: false,
            own_revs: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error(), "{}", response.status());
    let body = response.text().await.unwrap();
    assert!(body.contains("Cannot sort"), "{body}");
    assert!(body.contains("not available in time"), "{body}");
    assert_eq!(fs::read_to_string(tmp.path().join(path)).unwrap(), before);
    handle.shutdown().await;
}
