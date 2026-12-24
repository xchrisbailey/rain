use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rain_client::RainClient;
use rain_core::{SpreadsheetPath, VaultEvent};
use rain_server::{RainServer, ServerConfig};
use serde_json::{Value, json};
use tempfile::TempDir;

async fn mcp(client: &RainClient, name: &str, arguments: Value) -> Value {
    let response = client
        .mcp_call(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .await
        .unwrap()
        .expect("response");
    let result = response["result"].clone();
    assert_eq!(result["isError"], false, "MCP tool failed: {result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn mcp_edit_publishes_two_spreadsheet_updated_events_with_same_rev() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let created = mcp(
        &client,
        "create_spreadsheet",
        json!({ "path": "Budget", "sheet": "Budget" }),
    )
    .await;
    let first = mcp(
        &client,
        "edit_spreadsheet",
        json!({
            "path": "Budget",
            "base_rev": created["rev"],
            "ops": [{ "op": "set_cells", "sheet": "Budget", "cells": { "A1": 1, "B1": "=A1*2" } }]
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    let edited = mcp(
        &client,
        "edit_spreadsheet",
        json!({
            "path": "Budget",
            "base_rev": first["rev"],
            "ops": [{ "op": "set_cells", "sheet": "Budget", "cells": { "A1": 5 } }]
        }),
    )
    .await;
    let rev = edited["rev"].as_u64().unwrap();
    assert_eq!(
        edited["changed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cell| cell["cell"] == "B1")
            .unwrap()["displayed"],
        "10"
    );

    let path = SpreadsheetPath::new("Budget.sheet").unwrap();
    let mut updates = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                match sub.recv().await {
                    Some(VaultEvent::SpreadsheetUpdated {
                        path: event_path,
                        rev: event_rev,
                        changed_ranges,
                        structure,
                    }) if event_path == path => return (event_rev, changed_ranges, structure),
                    Some(_) => continue,
                    None => panic!("event stream ended"),
                }
            }
        })
        .await
        .expect("waiting for SpreadsheetUpdated");
        updates.push(event);
    }
    assert_eq!(updates[0].0.value(), rev);
    assert_eq!(updates[1].0.value(), rev);
    assert_eq!(updates[0].2, None);
    // First event covers the edited cell; the second adds the changed result.
    let first_has_b1 = updates[0].1.iter().any(|range| {
        range.sheet == "Budget" && range.range.contains(rain_core::CellRef::new(1, 2))
    });
    assert!(
        !first_has_b1,
        "first event should carry edited cells only: {:?}",
        updates[0].1
    );
    let second_has_b1 = updates[1].1.iter().any(|range| {
        range.sheet == "Budget" && range.range.contains(rain_core::CellRef::new(1, 2))
    });
    assert!(
        second_has_b1,
        "second event should carry changed results: {:?}",
        updates[1].1
    );

    // No stray echo arrives for the same edit.
    let extra = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            match sub.recv().await {
                Some(VaultEvent::SpreadsheetUpdated {
                    path: event_path, ..
                }) if event_path == path => {
                    return true;
                }
                Some(_) => continue,
                None => return false,
            }
        }
    })
    .await;
    assert!(extra.is_err(), "unexpected extra SpreadsheetUpdated event");

    sub.close().await;
    handle.shutdown().await;
}
