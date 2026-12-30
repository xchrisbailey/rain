use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rain_client::RainClient;
use rain_core::{ActivitySource, PagePath, VaultEvent};
use rain_server::{RainServer, ServerConfig};
use tempfile::TempDir;

fn config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.enable_watcher = false;
    cfg
}

#[tokio::test]
async fn activity_history_source_tags_restore_and_ws_broadcast() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(config(&tmp)).await.unwrap();
    let base = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let app_client = RainClient::new(&base, &token).with_source(ActivitySource::App);
    let cli_client = RainClient::new(&base, &token).with_source(ActivitySource::Cli);
    assert_eq!(app_client.source(), ActivitySource::App);
    assert_eq!(cli_client.source(), ActivitySource::Cli);

    let page = PagePath::new("History.md").unwrap();
    app_client
        .create_page(&page, Some("History"), Some("seed"))
        .await
        .unwrap();
    let activity = app_client.list_activity(Some(10)).await.unwrap();
    assert_eq!(activity[0].action, "page.created");
    assert_eq!(activity[0].source, ActivitySource::App);
    assert_eq!(activity[0].path, "History.md");
    assert!(activity[0].timestamp.contains('T'));

    cli_client
        .update_page_markdown(&page, "alpha\nbeta\n", None)
        .await
        .unwrap();
    cli_client
        .update_page_markdown(&page, "alpha\nBETA\ngamma\n", None)
        .await
        .unwrap();
    let activity = cli_client.list_activity(Some(10)).await.unwrap();
    assert!(activity.len() >= 3);
    assert_eq!(activity[0].action, "page.updated");
    assert_eq!(activity[0].source, ActivitySource::Cli);
    assert!(activity[0].snapshot_id.is_some());

    let history = cli_client.list_page_history(&page).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].source, ActivitySource::Cli);
    assert_eq!(history[0].summary, "Before edit");
    let snapshot_id = history[0].id.clone();
    let diff = cli_client
        .diff_page_snapshot(&page, &snapshot_id)
        .await
        .unwrap();
    assert_eq!(diff.snapshot.id, snapshot_id);
    assert_eq!(diff.added_lines, 2);
    assert_eq!(diff.removed_lines, 1);
    assert!(diff.lines.iter().any(|line| line.text == "BETA"));
    assert!(diff.lines.iter().any(|line| line.text == "gamma"));

    // Raw REST call with an explicit X-Rain-Source header tags the mutation.
    let http = reqwest::Client::new();
    let response = http
        .put(format!("{base}/v1/pages/History.md"))
        .bearer_auth(&token)
        .header("X-Rain-Source", "app")
        .json(&serde_json::json!({ "markdown": "alpha\nBETA\ngamma\ndelta\n" }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let activity = app_client.list_activity(Some(1)).await.unwrap();
    assert_eq!(activity[0].source, ActivitySource::App);
    assert_eq!(activity[0].action, "page.updated");

    // Missing X-Rain-Source defaults to Unknown.
    let response = http
        .put(format!("{base}/v1/pages/History.md"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "markdown": "alpha\nBETA\ngamma\ndelta\n" }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let activity = app_client.list_activity(Some(1)).await.unwrap();
    assert_eq!(activity[0].source, ActivitySource::Unknown);

    // MCP tool mutations are tagged as Mcp.
    let mcp_response = cli_client
        .mcp_call(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "write_page",
                "arguments": {
                    "path": "History.md",
                    "markdown": "alpha\nBETA\ngamma\ndelta\nepsilon\n"
                }
            }
        }))
        .await
        .unwrap()
        .unwrap();
    assert!(mcp_response["result"].is_object());
    let activity = app_client.list_activity(Some(1)).await.unwrap();
    assert_eq!(activity[0].source, ActivitySource::Mcp);
    assert_eq!(activity[0].action, "page.updated");
    assert_eq!(activity[0].path, "History.md");

    // REST activity/history envelopes.
    let activity_json: serde_json::Value = http
        .get(format!("{base}/v1/activity?limit=2"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(activity_json["entries"].as_array().unwrap().len(), 2);
    let history_json: serde_json::Value = http
        .get(format!("{base}/v1/pages/History.md/history"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!history_json["snapshots"].as_array().unwrap().is_empty());

    // Subscribe before restore so the PageUpdated broadcast is captured.
    let mut sub = app_client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let restored = app_client
        .restore_page_snapshot(&page, &snapshot_id)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("History.md")).unwrap(),
        "alpha\nbeta\n"
    );
    let event = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        event,
        VaultEvent::PageUpdated { path, rev } if path == page && rev == restored.rev
    ));
    let activity = app_client.list_activity(Some(1)).await.unwrap();
    assert_eq!(activity[0].action, "page.restored");
    assert_eq!(activity[0].source, ActivitySource::App);
    assert_eq!(
        activity[0].snapshot_id.as_deref(),
        Some(snapshot_id.as_str())
    );

    // Restoring captured the pre-restore page, making the restore undoable.
    let after_restore = app_client.list_page_history(&page).await.unwrap();
    let pre_restore = after_restore
        .iter()
        .find(|snapshot| snapshot.summary == "Before restore")
        .expect("pre-restore snapshot");
    let diff_after = app_client
        .diff_page_snapshot(&page, &snapshot_id)
        .await
        .unwrap();
    assert_eq!(diff_after.added_lines, 0);
    assert_eq!(diff_after.removed_lines, 0);
    app_client
        .restore_page_snapshot(&page, &pre_restore.id)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("History.md")).unwrap(),
        "alpha\nBETA\ngamma\ndelta\nepsilon\n"
    );

    handle.shutdown().await;
}
