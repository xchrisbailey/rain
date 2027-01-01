use rain_core::{GitCommitResult, GitStatus, GitSyncResult};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt as _;
use rain_core::{MarkdownImportPlan, MarkdownImportResult, Page, PagePath, VaultEvent};
use rain_server::mcp::JsonRpcResponse;
use rain_server::protocol::{
    AddTodoResponse, BacklinksResponse, ConflictResponse, DeviceListResponse, HealthResponse,
    PageListResponse, PairClaimResponse, PairStartResponse, SearchResponse, TodoListResponse,
    VaultInfoResponse,
};
use rain_server::{RainServer, ServerConfig};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

fn ephemeral_config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg
}

#[tokio::test]
async fn clip_endpoint_html_override_events_and_ssrf_guard() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let mut events = handle.subscribe_events();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // SSRF target without an HTML override is refused before any network access.
    let blocked: serde_json::Value = client
        .post(format!("{base}/v1/clip"))
        .bearer_auth(tok)
        .json(&json!({ "url": "http://127.0.0.1/secret" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        blocked["error"].as_str().unwrap().contains("not allowed"),
        "{blocked}"
    );
    let scheme: reqwest::Response = client
        .post(format!("{base}/v1/clip"))
        .bearer_auth(tok)
        .json(&json!({ "url": "file:///etc/passwd", "html": "<p>x</p>" }))
        .send()
        .await
        .unwrap();
    assert_eq!(scheme.status(), StatusCode::BAD_REQUEST);

    let html = r#"<html><head><meta property="og:title" content="Clip Test"></head><body><article><h1>Clip Test</h1><p>Hello <strong>world</strong> with <a href="/next">link</a>.</p><ul><li>One</li></ul></article></body></html>"#;
    let resp = client
        .post(format!("{base}/v1/clip"))
        .bearer_auth(tok)
        .json(&json!({
            "url": "https://example.com/post",
            "tags": ["research", "clipped"],
            "html": html,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let page: Page = resp.json().await.unwrap();
    assert_eq!(page.path.as_str(), "Clippings/Clip Test.md");
    let disk = fs::read_to_string(tmp.path().join(page.path.as_str())).unwrap();
    assert!(disk.contains("source: https://example.com/post"), "{disk}");
    assert!(disk.contains("clipped_at:"), "{disk}");
    assert!(disk.contains("tags: [clipped, research]"), "{disk}");
    assert!(disk.contains("# Clip Test"), "{disk}");
    assert!(disk.contains("**world**"), "{disk}");
    assert!(disk.contains("[link](https://example.com/next)"), "{disk}");
    assert!(disk.contains("- One"), "{disk}");

    let mut saw_page = false;
    let mut saw_folders = false;
    for _ in 0..2 {
        match tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            VaultEvent::PageCreated { path, .. } => {
                assert_eq!(path, page.path);
                saw_page = true;
            }
            VaultEvent::FoldersChanged => saw_folders = true,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(saw_page && saw_folders);

    // A second default clip with the same title gets a unique suffix.
    let resp = client
        .post(format!("{base}/v1/clip"))
        .bearer_auth(tok)
        .json(&json!({ "url": "https://example.com/post", "html": html }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let second: Page = resp.json().await.unwrap();
    assert_eq!(second.path.as_str(), "Clippings/Clip Test 2.md");

    // Explicit path and folder creation.
    let resp = client
        .post(format!("{base}/v1/clip"))
        .bearer_auth(tok)
        .json(&json!({
            "url": "https://example.com/other",
            "path": "Work/Clipped/Note.md",
            "html": html,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let custom: Page = resp.json().await.unwrap();
    assert_eq!(custom.path.as_str(), "Work/Clipped/Note.md");
    assert!(tmp.path().join("Work/Clipped/Note.md").is_file());

    handle.shutdown().await;
}

#[tokio::test]
async fn attachments_upload_fetch_list_auth_and_headers() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // Unauthenticated calls are rejected.
    assert_eq!(
        client
            .get(format!("{base}/v1/attachments"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{base}/v1/attachments?name=x.png"))
            .body(vec![1u8, 2, 3])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\npng-body";
    let uploaded: rain_core::AttachmentInfo = client
        .post(format!("{base}/v1/attachments?name=shot.png"))
        .bearer_auth(tok)
        .body(PNG.to_vec())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(uploaded.path.as_str().starts_with("attachments/shot-"));
    assert_eq!(uploaded.mime_type, "image/png");
    assert!(uploaded.is_image);
    assert_eq!(uploaded.size_bytes, PNG.len() as u64);

    let svg_bytes =
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"4\" height=\"4\"/></svg>"
            .to_vec();
    let svg_resp = client
        .post(format!("{base}/v1/attachments?name=icon.svg"))
        .bearer_auth(tok)
        .body(svg_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), StatusCode::CREATED);
    let svg_info: rain_core::AttachmentInfo = svg_resp.json().await.unwrap();
    assert_eq!(svg_info.mime_type, "image/svg+xml");

    let listed: rain_server::protocol::AttachmentListResponse = client
        .get(format!("{base}/v1/attachments"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.attachments.len(), 2);

    let resp = client
        .get(format!("{base}/v1/attachments/{}", svg_info.path.as_str()))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "image/svg+xml");
    assert_eq!(
        resp.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert_eq!(
        resp.headers().get("content-security-policy").unwrap(),
        "default-src 'none'; sandbox"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), svg_bytes.as_slice());

    // Traversal and disallowed extensions are rejected with 400.
    for bad in [
        "..%2F..%2Fetc%2Fpasswd",
        "attachments%2F..%2F..%2Fsecret.png",
        "attachments%2Fnote.md",
        "attachments%2Fbook.sheet",
    ] {
        let resp = client
            .get(format!("{base}/v1/attachments/{bad}"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "bad path {bad}");
    }
    let missing = client
        .get(format!("{base}/v1/attachments/attachments/missing.png"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    handle.shutdown().await;
}
#[tokio::test]
async fn rest_lifecycle_and_optimistic_conflict() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // Public health endpoint requires no auth.
    let health: HealthResponse = client
        .get(format!("{base}/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health.status, "ok");

    // Protected route rejects unauthenticated calls.
    let unauth = client.get(format!("{base}/v1/pages")).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Create nested page.
    let created: Page = client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({
            "path": "projects/rain.md",
            "title": "Rain Spec",
            "body": "Initial body mentioning [[Inbox]].\n"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created.path.as_str(), "projects/rain.md");
    assert_eq!(created.rev.value(), 1);

    // Append markdown.
    let appended: Page = client
        .post(format!("{base}/v1/pages/projects/rain.md/append"))
        .bearer_auth(tok)
        .json(&json!({
            "markdown": "Appended paragraph about astrophysics.",
            "base_rev": created.rev.value()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(appended.rev.value(), 2);

    // Stale PUT returns 409 Conflict with latest revision and page body without mutating disk.
    let disk_before = fs::read_to_string(tmp.path().join("projects/rain.md")).unwrap();
    let conflict_resp = client
        .put(format!("{base}/v1/pages/projects/rain.md"))
        .bearer_auth(tok)
        .json(&json!({
            "markdown": "# Rain Spec\n\nStale overwrite\n",
            "base_rev": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);
    let conflict: ConflictResponse = conflict_resp.json().await.unwrap();
    assert_eq!(conflict.current_rev.value(), 2);
    assert_eq!(conflict.current_page.rev.value(), 2);
    assert_eq!(
        fs::read_to_string(tmp.path().join("projects/rain.md")).unwrap(),
        disk_before
    );

    // Add todo (auto-creates inbox.md) and toggle it.
    let added_todo: AddTodoResponse = client
        .post(format!("{base}/v1/todos"))
        .bearer_auth(tok)
        .json(&json!({ "text": "Ship server" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(added_todo.page.path.as_str(), "inbox.md");

    let open_todos: TodoListResponse = client
        .get(format!("{base}/v1/todos?filter=open"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open_todos.todos.len(), 1);

    let toggled = client
        .post(format!("{base}/v1/todos/toggle"))
        .bearer_auth(tok)
        .json(&json!({
            "page": added_todo.page.path.as_str(),
            "block_index": added_todo.block_index,
            "checked": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(toggled.status(), StatusCode::OK);

    // Search hits astrophysics.
    let search: SearchResponse = client
        .get(format!("{base}/v1/search?q=astrophysics&limit=10"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search.hits.len(), 1);
    assert!(matches!(
        &search.hits[0],
        rain_core::SearchHit::Page(hit) if hit.path.as_str() == "projects/rain.md"
    ));

    // Backlinks for inbox.md include projects/rain.md.
    let bl: BacklinksResponse = client
        .get(format!("{base}/v1/backlinks/inbox.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bl.backlinks.len(), 1);
    assert_eq!(bl.backlinks[0].source_path.as_str(), "projects/rain.md");

    // Rename page and verify vault info + list + delete.
    let renamed: Page = client
        .post(format!("{base}/v1/pages/projects/rain.md/rename"))
        .bearer_auth(tok)
        .json(&json!({ "to": "projects/rain-v1.md", "update_links": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed.path.as_str(), "projects/rain-v1.md");

    let info: VaultInfoResponse = client
        .get(format!("{base}/v1/vault"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info.page_count, 2);

    let del = client
        .delete(format!("{base}/v1/pages/projects/rain-v1.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    let pages: PageListResponse = client
        .get(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 1);

    handle.shutdown().await;
}

#[tokio::test]
async fn pairing_single_use_expiry_and_device_revocation() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.advertise_host = Some("host.example.ts.net".into());
    cfg.pairing_ttl = Duration::from_millis(250);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // Start pairing session.
    let start: PairStartResponse = client
        .post(format!("{base}/v1/pair/start"))
        .bearer_auth(tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        start
            .uri
            .starts_with("rain://pair?url=http://host.example.ts.net:")
    );
    assert!(start.uri.contains(&format!("&code={}", start.code)));
    assert!(!start.qr_modules.is_empty());

    // Claim succeeds once.
    let claimed: PairClaimResponse = client
        .post(format!("{base}/v1/pair/claim"))
        .json(&json!({
            "code": start.code,
            "device_name": "Test MacBook"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Second claim of the same code is rejected.
    let second = client
        .post(format!("{base}/v1/pair/claim"))
        .json(&json!({
            "code": start.code,
            "device_name": "Attacker"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::UNAUTHORIZED);

    // Paired device token authenticates protected routes.
    let ok = client
        .get(format!("{base}/v1/pages"))
        .bearer_auth(&claimed.token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);

    // Device appears in list.
    let devices: DeviceListResponse = client
        .get(format!("{base}/v1/devices"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].id, claimed.device_id);
    assert!(!devices.devices[0].revoked);

    // Revoking immediately invalidates the device token.
    let revoked = client
        .delete(format!("{base}/v1/devices/{}", claimed.device_id))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::OK);

    let after_revoke = client
        .get(format!("{base}/v1/pages"))
        .bearer_auth(&claimed.token)
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), StatusCode::UNAUTHORIZED);

    // Expired pairing code is rejected.
    let expiring: PairStartResponse = client
        .post(format!("{base}/v1/pair/start"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(320)).await;
    let expired_claim = client
        .post(format!("{base}/v1/pair/claim"))
        .json(&json!({
            "code": expiring.code,
            "device_name": "Late Device"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(expired_claim.status(), StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
}

#[tokio::test]
async fn websocket_delivers_rest_and_external_fsevents_updates() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // Give FSEvents a brief settle window after server start.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let ws_url = format!("ws://{}/v1/events", handle.addr());
    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {tok}").parse().unwrap());
    let (mut ws, _) = connect_async(req).await.unwrap();

    // REST mutation triggers PageCreated over WS.
    client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({ "path": "Live.md", "title": "Live", "body": "initial" }))
        .send()
        .await
        .unwrap();

    let ev1 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(Ok(WsMessage::Text(txt))) = ws.next().await
                && let Ok(ev) = serde_json::from_str::<VaultEvent>(&txt)
            {
                return ev;
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        ev1,
        VaultEvent::PageCreated { path, .. } if path == PagePath::new("Live.md").unwrap()
    ));

    // External .md write on disk triggers re-indexing and broadcasts over WS.
    fs::write(tmp.path().join("External.md"), "# External\n\ndisk edit\n").unwrap();
    let ev2 = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Some(Ok(WsMessage::Text(txt))) = ws.next().await
                && let Ok(ev) = serde_json::from_str::<VaultEvent>(&txt)
                && matches!(&ev, VaultEvent::PageCreated { path, .. } | VaultEvent::PageUpdated { path, .. } if path.as_str() == "External.md")
            {
                return ev;
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        ev2,
        VaultEvent::PageCreated { .. } | VaultEvent::PageUpdated { .. }
    ));

    handle.shutdown().await;
}

#[tokio::test]
async fn streamable_http_mcp_tools_and_resources() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let tok = handle.local_token();

    // initialize
    let init: JsonRpcResponse = client
        .post(&mcp_url)
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(init.result.unwrap()["protocolVersion"].is_string());

    // tools/list returns all 38 tools (including the Spreadsheet tools).
    let tools_resp: JsonRpcResponse = client
        .post(&mcp_url)
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = tools_resp.result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 38);
    for expected in [
        "list_pages",
        "read_page",
        "create_page",
        "write_page",
        "append_blocks",
        "rename_page",
        "delete_page",
        "search_pages",
        "list_todos",
        "add_todo",
        "toggle_todo",
        "get_backlinks",
        "list_folders",
        "create_folder",
        "update_folder_meta",
        "rename_folder",
        "delete_folder",
        "list_calendars",
        "list_calendar_events",
        "create_event_note",
        "open_daily_note",
        "list_spreadsheets",
        "read_spreadsheet",
        "read_cells",
        "create_spreadsheet",
        "edit_spreadsheet",
        "query_pages",
        "set_page_property",
        "get_graph",
        "list_templates",
        "apply_template",
        "list_views",
        "upsert_view",
        "delete_view",
        "export_page",
        "set_sheet_conditional_formats",
        "set_sheet_charts",
    ] {
        assert!(
            tools.contains(&expected.to_owned()),
            "missing tool {expected}"
        );
    }
    for forbidden in [
        "import_spreadsheet",
        "export_spreadsheet",
        "rename_spreadsheet",
        "delete_spreadsheet",
    ] {
        assert!(
            !tools.contains(&forbidden.to_owned()),
            "spreadsheet tool should not be offered: {forbidden}"
        );
    }

    // tools/call create_page + resources/list + resources/read.
    let create: JsonRpcResponse = client
        .post(&mcp_url)
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "create_page",
                "arguments": {
                    "path": "Agent.md",
                    "title": "Agent Note",
                    "body": "Written over MCP"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(create.result.unwrap()["isError"], false);

    let res_list: JsonRpcResponse = client
        .post(&mcp_url)
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        res_list.result.unwrap()["resources"][0]["uri"],
        "rain://page/Agent.md"
    );

    let res_read: JsonRpcResponse = client
        .post(&mcp_url)
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/read",
            "params": { "uri": "rain://page/Agent.md" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        res_read.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Written over MCP")
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn streamable_http_mcp_rename_and_delete_page() {
    use serde_json::Value;

    async fn call(
        client: &Client,
        mcp_url: &str,
        token: &str,
        name: &str,
        arguments: Value,
    ) -> Value {
        let resp: JsonRpcResponse = client
            .post(mcp_url)
            .bearer_auth(token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        resp.result.unwrap()
    }

    fn payload(result: &Value) -> Value {
        assert_eq!(result["isError"], false, "tool failed: {result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let mcp_url = format!("{base}/mcp");
    let tok = handle.local_token();

    let created = call(
        &client,
        &mcp_url,
        tok,
        "create_page",
        json!({ "path": "Projects/Plan", "title": "Plan", "body": "Ship it" }),
    )
    .await;
    assert_eq!(payload(&created)["path"], "Projects/Plan.md");
    let created = call(
        &client,
        &mcp_url,
        tok,
        "create_page",
        json!({ "path": "Notes/Ref", "title": "Ref", "body": "See [[Projects/Plan]] for details" }),
    )
    .await;
    assert_eq!(payload(&created)["path"], "Notes/Ref.md");

    let mut rx = handle.subscribe_events();

    // rename_page rewrites incoming wikilinks and broadcasts PageRenamed.
    let renamed = call(
        &client,
        &mcp_url,
        tok,
        "rename_page",
        json!({ "from": "Projects/Plan", "to": "Archive/Plan 2", "update_links": true }),
    )
    .await;
    let renamed = payload(&renamed);
    assert_eq!(renamed["page"]["path"], "Archive/Plan 2.md");
    assert_eq!(renamed["updated_referrers"], json!(["Notes/Ref.md"]));
    assert!(!tmp.path().join("Projects/Plan.md").exists());
    assert!(tmp.path().join("Archive/Plan 2.md").is_file());
    let referrer = fs::read_to_string(tmp.path().join("Notes/Ref.md")).unwrap();
    assert!(referrer.contains("[[Archive/Plan 2]]"), "{referrer}");
    assert!(!referrer.contains("Projects/Plan"), "{referrer}");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let VaultEvent::PageRenamed { from, to, .. } = rx.recv().await.unwrap() {
                assert_eq!(from.as_str(), "Projects/Plan.md");
                assert_eq!(to.as_str(), "Archive/Plan 2.md");
                break;
            }
        }
    })
    .await
    .expect("PageRenamed event not broadcast");

    // delete_page moves the page to .rain/trash/ and broadcasts PageDeleted + TrashChanged.
    let deleted = call(
        &client,
        &mcp_url,
        tok,
        "delete_page",
        json!({ "path": "Notes/Ref" }),
    )
    .await;
    let deleted = payload(&deleted);
    assert_eq!(deleted["deleted"], "Notes/Ref.md");
    assert_eq!(deleted["trashed"], true);
    assert!(!tmp.path().join("Notes/Ref.md").exists());
    let trash_dir = tmp.path().join(".rain/trash");
    assert!(
        fs::read_dir(&trash_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .ends_with("Notes__Ref.md")),
        "trashed file missing from {trash_dir:?}"
    );
    let listed: Value = client
        .get(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["original_path"] == "Notes/Ref.md"),
        "{listed}"
    );
    let pages = payload(&call(&client, &mcp_url, tok, "list_pages", json!({})).await);
    assert!(
        !pages["pages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|page| page["path"] == "Notes/Ref.md"),
        "{pages}"
    );
    let mut saw_deleted = false;
    let mut saw_trash = false;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !(saw_deleted && saw_trash) {
            match rx.recv().await.unwrap() {
                VaultEvent::PageDeleted { path } => {
                    assert_eq!(path.as_str(), "Notes/Ref.md");
                    saw_deleted = true;
                }
                VaultEvent::TrashChanged => saw_trash = true,
                _ => {}
            }
        }
    })
    .await
    .expect("PageDeleted and TrashChanged events not broadcast");

    // Traversal paths are refused as MCP tool errors.
    for (tool, args) in [
        ("rename_page", json!({ "from": "../escape", "to": "Safe" })),
        (
            "rename_page",
            json!({ "from": "Archive/Plan 2", "to": "../escape" }),
        ),
        ("delete_page", json!({ "path": "../escape" })),
        ("delete_page", json!({ "path": ".rain/trash/x" })),
    ] {
        let refused = call(&client, &mcp_url, tok, tool, args).await;
        assert_eq!(
            refused["isError"], true,
            "{tool} should refuse bad path: {refused}"
        );
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn calendar_rest_mcp_and_idempotent_meeting_notes() {
    use chrono::{Duration, Utc};
    use rain_core::{
        CalendarEvent, CalendarEventStatus, CalendarPermission, CalendarProviderKind,
        CalendarSource, VaultEvent,
    };
    use rain_server::calendar::MockCalendarProvider;
    use serde_json::Value;
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let now = Utc::now();
    let start_a = (now + Duration::hours(1)).to_rfc3339();
    let end_a = (now + Duration::hours(2)).to_rfc3339();
    let uid_a = format!("ev-a@{start_a}");
    let start_b = (now + Duration::hours(3)).to_rfc3339();
    let end_b = (now + Duration::hours(4)).to_rfc3339();
    let uid_b = format!("ev-b@{start_b}");

    let mock = Arc::new(MockCalendarProvider::new(
        CalendarPermission::NotDetermined,
        vec![
            CalendarSource {
                id: "icloud-work".into(),
                provider: CalendarProviderKind::AppleEventKit,
                account: "iCloud".into(),
                title: "Work".into(),
                color_hex: Some("#2563EB".into()),
                read_only: false,
                enabled: true,
            },
            CalendarSource {
                id: "gmail-home".into(),
                provider: CalendarProviderKind::AppleEventKit,
                account: "Gmail".into(),
                title: "Personal".into(),
                color_hex: Some("#16A34A".into()),
                read_only: false,
                enabled: true,
            },
        ],
        vec![
            CalendarEvent {
                uid: uid_a.clone(),
                event_id: "ev-a".into(),
                calendar_id: "icloud-work".into(),
                calendar_title: "Work".into(),
                account: "iCloud".into(),
                color_hex: Some("#2563EB".into()),
                title: "Sprint Planning".into(),
                start_at: start_a,
                end_at: end_a,
                all_day: false,
                location: Some("Room 4".into()),
                url: None,
                notes: None,
                status: CalendarEventStatus::Confirmed,
                linked_page: None,
            },
            CalendarEvent {
                uid: uid_b.clone(),
                event_id: "ev-b".into(),
                calendar_id: "gmail-home".into(),
                calendar_title: "Personal".into(),
                account: "Gmail".into(),
                color_hex: Some("#16A34A".into()),
                title: "Coffee Chat".into(),
                start_at: start_b,
                end_at: end_b,
                all_day: false,
                location: None,
                url: None,
                notes: None,
                status: CalendarEventStatus::Confirmed,
                linked_page: None,
            },
        ],
    ));

    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
    cfg.enable_watcher = false;
    cfg.calendar_provider = Some(mock);

    let handle = RainServer::start(cfg).await.unwrap();
    let mut rx = handle.subscribe_events();
    let client = Client::new();
    let tok = handle.local_token();
    let base = handle.base_url();

    // Initially NotDetermined.
    let status: Value = client
        .get(format!("{base}/v1/calendar/status"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["status"]["permission"], "not_determined");

    // Request access transitions mock NotDetermined -> Authorized and syncs immediately.
    let req_acc: Value = client
        .post(format!("{base}/v1/calendar/request-access"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(req_acc["status"]["permission"], "authorized");
    assert_eq!(req_acc["status"]["calendar_count"], 2);
    assert_eq!(req_acc["status"]["event_count"], 2);

    let ev = tokio::time::timeout(Duration::seconds(2).to_std().unwrap(), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, VaultEvent::CalendarChanged);

    // Disable Gmail calendar via preferences and confirm filtering.
    client
        .put(format!("{base}/v1/calendar/preferences"))
        .bearer_auth(tok)
        .json(&json!({ "disabled_calendar_ids": ["gmail-home"] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let evs_resp: Value = client
        .get(format!("{base}/v1/calendar/events"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(evs_resp["events"].as_array().unwrap().len(), 1);
    assert_eq!(evs_resp["events"][0]["title"], "Sprint Planning");

    // Idempotent event note creation over REST and MCP.
    let note1: Value = client
        .post(format!("{base}/v1/calendar/event-note"))
        .bearer_auth(tok)
        .json(&json!({ "event_uid": uid_a }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let note_path = note1["path"].as_str().unwrap().to_owned();
    assert!(note_path.starts_with("Events/"), "{note_path}");

    let mcp_note: JsonRpcResponse = client
        .post(format!("{base}/mcp"))
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "create_event_note",
                "arguments": { "event_uid": uid_a }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mcp_res = mcp_note.result.unwrap();
    assert_eq!(mcp_res["isError"], false);
    let parsed_note: Value =
        serde_json::from_str(mcp_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_note["path"].as_str().unwrap(), note_path);

    // MCP list_calendar_events returns the linked page.
    let mcp_evs: JsonRpcResponse = client
        .post(format!("{base}/mcp"))
        .bearer_auth(tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "list_calendar_events",
                "arguments": { "include_disabled": true }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parsed_evs: Value = serde_json::from_str(
        mcp_evs.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_evs["events"].as_array().unwrap().len(), 2);
    assert!(
        parsed_evs["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["linked_page"].as_str() == Some(note_path.as_str()))
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn spreadsheet_spill_formats_update_through_server_and_csv_export() {
    use rain_core::{CellFormat, CellRange, CellRef, EditBatch, FormatRange, SpreadsheetRevision};
    let tmp = TempDir::new().unwrap();
    let path = "SpillFormats.sheet";
    fs::write(
        tmp.path().join(path),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=SEQUENCE(2,3)*1000\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let overview: serde_json::Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev = SpreadsheetRevision::new(overview["rev"].as_u64().unwrap());
    let format_op = |a1: &str, number_format: &str| rain_core::EditOp::Format {
        sheet: "S".into(),
        range: FormatRange::Cells(CellRange::single(CellRef::parse_a1(a1).unwrap())),
        format: CellFormat {
            number_format: Some(number_format.into()),
            ..CellFormat::default()
        },
        restore: None,
    };
    let edited: serde_json::Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev,
            ops: vec![format_op("A1", "$#,##0.00"), format_op("B1", "0.0%")],
            allow_changed_results: false,
            origin: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited["calculated"], true, "{edited}");
    let cells: rain_core::spreadsheet::SpreadsheetCells = client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/read?sheet=S&range=A1:C2"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let displayed = |a1: &str| {
        cells
            .cells
            .iter()
            .find(|cell| cell.cell == CellRef::parse_a1(a1).unwrap())
            .unwrap_or_else(|| panic!("missing {a1}: {:?}", cells.cells))
            .displayed
            .clone()
    };
    assert_eq!(displayed("A1"), "$1,000.00");
    assert_eq!(displayed("B1"), "200000.0%");
    assert_eq!(displayed("C1"), "$3,000.00");
    assert_eq!(displayed("A2"), "$4,000.00");
    assert_eq!(displayed("B2"), "$5,000.00");
    assert_eq!(displayed("C2"), "$6,000.00");
    let csv = client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/export?format=csv&sheet=S"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        csv,
        "\"$1,000.00\",200000.0%,\"$3,000.00\"\r\n\"$4,000.00\",\"$5,000.00\",\"$6,000.00\"\r\n"
    );

    let rev2 = SpreadsheetRevision::new(edited["rev"].as_u64().unwrap());
    let reformatted: serde_json::Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev2,
            ops: vec![format_op("A1", "#,##0")],
            allow_changed_results: false,
            origin: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reformatted["calculated"], true, "{reformatted}");
    assert_eq!(reformatted["changed_results_known"], true);
    assert!(
        reformatted["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["cell"] == "C1" && change["displayed"] == "3,000"),
        "{reformatted}"
    );
    let csv = client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/export?format=csv&sheet=S"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        csv,
        "\"1,000\",200000.0%,\"3,000\"\r\n\"4,000\",\"5,000\",\"6,000\"\r\n"
    );
}

#[tokio::test]
async fn a_client_cannot_list_revisions_as_own_to_skip_another_writers_edit() {
    use rain_core::{
        CellAssignment, CellAssignments, CellRef, EditBatch, EditOp, SpreadsheetRevision,
    };
    let tmp = TempDir::new().unwrap();
    let path = "co.sheet";
    fs::write(
        tmp.path().join(path),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let overview: serde_json::Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev = SpreadsheetRevision::new(overview["rev"].as_u64().unwrap());
    let edit = |base_rev, raw: &str, origin: Option<&str>| EditBatch {
        base_rev,
        ops: vec![EditOp::SetCells {
            sheet: "Sheet1".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: raw.to_owned().into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: origin.map(str::to_owned),
    };
    let first: serde_json::Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&edit(rev, "10", Some("window-a")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev_after_first = first["rev"].as_u64().unwrap();
    // A raw body that names the first revision as `own_revs` gets no special treatment.
    let body = serde_json::json!({
        "base_rev": rev.value(),
        "ops": [{ "op": "set_cells", "sheet": "Sheet1", "cells": { "A1": 99 } }],
        "own_revs": [rev_after_first],
    });
    let reply = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::CONFLICT);
    let conflict: serde_json::Value = reply.json().await.unwrap();
    assert_eq!(conflict["cells"][0]["cell"], "A1", "{conflict}");
    // Another origin at the same old base is refused too.
    let reply = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&edit(rev, "99", Some("window-b")))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::CONFLICT);
    // The same window's own cell edit is skipped, and origins stay out of the reply.
    let reply = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&edit(rev, "20", Some("window-a")))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let text = reply.text().await.unwrap();
    assert!(
        !text.contains("window-a") && !text.contains("origin"),
        "{text}"
    );
    let cells = fs::read_to_string(tmp.path().join(path)).unwrap();
    assert!(cells.contains("20"), "{cells}");
}

#[tokio::test]
async fn reversing_a_sort_keeps_later_changes_and_cached_results_match_the_file() {
    use rain_core::{
        CellAssignment, CellAssignments, CellFormat, CellRange, CellRef, ColorChoice, EditBatch,
        EditOp, FormatRange, NamedColor, SortColumn, SortDirection, SpreadsheetRevision,
    };
    let tmp = TempDir::new().unwrap();
    let path = "Sorted.sheet";
    fs::write(
        tmp.path().join(path),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n2\tb\t999\n1\ta\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let overview: serde_json::Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev = SpreadsheetRevision::new(overview["rev"].as_u64().unwrap());
    let sorted: serde_json::Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: rev,
            ops: vec![EditOp::Sort {
                sheet: "S".into(),
                range: CellRange::parse_a1("A1:B2").unwrap(),
                columns: vec![SortColumn {
                    column: 1,
                    direction: SortDirection::Asc,
                }],
                heading_row: false,
                restore: None,
            }],
            allow_changed_results: false,
            origin: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sorted_rev = SpreadsheetRevision::new(sorted["rev"].as_u64().unwrap());
    let reverse: EditBatch = serde_json::from_value(sorted["reverse"].clone()).unwrap();
    let later: serde_json::Value = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&EditBatch {
            base_rev: sorted_rev,
            ops: vec![
                EditOp::SetCells {
                    sheet: "S".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1("C1").unwrap(),
                        value: "123".into(),
                        kept: None,
                    }]),
                },
                EditOp::Format {
                    sheet: "S".into(),
                    range: FormatRange::Cells(CellRange::single(CellRef::parse_a1("C1").unwrap())),
                    format: CellFormat {
                        fill: Some(ColorChoice::Named(NamedColor::Blue)),
                        ..CellFormat::default()
                    },
                    restore: None,
                },
            ],
            allow_changed_results: false,
            origin: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(later["rev"].as_u64().is_some(), "{later}");
    let reversed = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(tok)
        .json(&reverse)
        .send()
        .await
        .unwrap();
    assert_eq!(reversed.status(), StatusCode::OK);
    let cells: rain_core::spreadsheet::SpreadsheetCells = client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/read?sheet=S&range=C1:C1"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c1 = cells
        .cells
        .iter()
        .find(|cell| cell.cell == CellRef::parse_a1("C1").unwrap())
        .unwrap();
    assert_eq!(c1.displayed, "123");
    assert_eq!(c1.contents, rain_core::CellValue::Number(123.0));
    let text = fs::read_to_string(tmp.path().join(path)).unwrap();
    assert!(text.contains("123"), "{text}");
    let overview_body: serde_json::Value = client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        overview_body["sheets"][0]["format_rules"][0]["format"]["fill"]["named"], "blue",
        "{overview_body}"
    );
}

#[tokio::test]
async fn daily_notes_rest_preferences_events_and_mcp() {
    use serde_json::Value;
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let mut rx = handle.subscribe_events();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    let prefs: Value = client
        .get(format!("{base}/v1/daily/preferences"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prefs["folder"], "Daily");

    let updated: Value = client
        .put(format!("{base}/v1/daily/preferences"))
        .bearer_auth(tok)
        .json(&json!({ "folder": "Journal" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["folder"], "Journal");
    assert!(tmp.path().join(".rain/daily.json").is_file());

    let bad = client
        .put(format!("{base}/v1/daily/preferences"))
        .bearer_auth(tok)
        .json(&json!({ "folder": "../escape" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Empty POST defaults to today's local date and creates the configured folder.
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let first: Value = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["created"], true);
    assert_eq!(first["page"]["title"], today.as_str());
    assert_eq!(
        first["page"]["path"],
        format!("Journal/{today}.md").as_str()
    );
    assert!(tmp.path().join(format!("Journal/{today}.md")).is_file());

    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, VaultEvent::PageCreated { .. }));
    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev2, VaultEvent::FoldersChanged);

    // Null date also defaults to today and is idempotent on the second call.
    let second: Value = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .json(&json!({ "date": null }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["created"], false);
    assert_eq!(second["page"]["path"], first["page"]["path"]);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), rx.recv())
            .await
            .is_err()
    );

    let invalid = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .json(&json!({ "date": "2026-1-1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    let explicit: Value = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .json(&json!({ "date": "2020-01-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(explicit["created"], true);
    assert_eq!(explicit["page"]["path"], "Journal/2020-01-01.md");
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, VaultEvent::PageCreated { .. }));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), rx.recv())
            .await
            .is_err()
    );

    // MCP open_daily_note returns page + created; a repeat is idempotent.
    let mcp_call = |id: u64, arguments: Value| {
        let client = &client;
        let url = format!("{base}/mcp");
        let tok = tok.to_owned();
        async move {
            let resp: JsonRpcResponse = client
                .post(url)
                .bearer_auth(tok)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": "open_daily_note", "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let result = resp.result.unwrap();
            assert_eq!(result["isError"], false);
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
        }
    };
    let mcp_first = mcp_call(21, json!({ "date": "2027-01-02" })).await;
    assert_eq!(mcp_first["created"], true);
    assert_eq!(mcp_first["page"]["path"], "Journal/2027-01-02.md");
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, VaultEvent::PageCreated { .. }));
    let mcp_second = mcp_call(22, json!({ "date": "2027-01-02" })).await;
    assert_eq!(mcp_second["created"], false);
    assert_eq!(mcp_second["page"]["path"], "Journal/2027-01-02.md");

    // Empty folder preference writes daily notes at the vault root.
    client
        .put(format!("{base}/v1/daily/preferences"))
        .bearer_auth(tok)
        .json(&json!({ "folder": "" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let rooted: Value = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .json(&json!({ "date": "2027-01-03" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rooted["page"]["path"], "2027-01-03.md");

    handle.shutdown().await;
}

#[tokio::test]
async fn trash_rest_routes_validate_conflicts_restore_and_permanent_delete() {
    use rain_core::{RestoreOutcome, TrashItemKind};
    use rain_server::protocol::{DeleteTrashItemResponse, EmptyTrashResponse, TrashListResponse};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    // Create and delete a Page to Trash.
    let created: Page = client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({"path": "Projects/Roadmap.md", "title": "Roadmap", "body": "Milestones"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created.title, "Roadmap");
    let del = client
        .delete(format!("{base}/v1/pages/Projects/Roadmap.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    let listed: TrashListResponse = client
        .get(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let item = listed.items[0].clone();
    assert_eq!(item.kind, TrashItemKind::Page);
    assert_eq!(item.original_path, "Projects/Roadmap.md");
    assert_eq!(item.title, "Roadmap");

    // Restoring onto an existing file returns 409 Conflict with a clear error.
    client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({"path": "Projects/Roadmap.md", "title": "New Roadmap"}))
        .send()
        .await
        .unwrap();
    let conflict = client
        .post(format!("{base}/v1/trash/{}/restore", item.id))
        .bearer_auth(tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body: serde_json::Value = conflict.json().await.unwrap();
    assert!(
        conflict_body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("already exists"),
        "{conflict_body}"
    );

    // rename_on_conflict creates the (restored) copy.
    let restored_resp = client
        .post(format!("{base}/v1/trash/{}/restore", item.id))
        .bearer_auth(tok)
        .json(&json!({"rename_on_conflict": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(restored_resp.status(), StatusCode::OK);
    let restored: RestoreOutcome = restored_resp.json().await.unwrap();
    assert_eq!(restored.kind, TrashItemKind::Page);
    assert_eq!(restored.restored_path, "Projects/Roadmap (restored).md");
    assert_eq!(restored.page.unwrap().title, "Roadmap");
    assert!(tmp.path().join("Projects/Roadmap (restored).md").is_file());

    // Optional request body: restore with an empty POST body works.
    client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({"path": "Second.md", "title": "Second"}))
        .send()
        .await
        .unwrap();
    client
        .delete(format!("{base}/v1/pages/Second.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    let second = client
        .get(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json::<TrashListResponse>()
        .await
        .unwrap()
        .items
        .remove(0);
    let empty_body_restore = client
        .post(format!("{base}/v1/trash/{}/restore", second.id))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(empty_body_restore.status(), StatusCode::OK);
    let restored_second: RestoreOutcome = empty_body_restore.json().await.unwrap();
    assert_eq!(restored_second.restored_path, "Second.md");

    // Invalid Trash ids are rejected with 400.
    let bad = client
        .delete(format!("{base}/v1/trash/.hidden.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Permanently delete one Trash item.
    client
        .post(format!("{base}/v1/pages"))
        .bearer_auth(tok)
        .json(&json!({"path": "Doomed.md", "title": "Doomed"}))
        .send()
        .await
        .unwrap();
    client
        .delete(format!("{base}/v1/pages/Doomed.md"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    let doomed = client
        .get(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json::<TrashListResponse>()
        .await
        .unwrap()
        .items
        .remove(0);
    let deleted: DeleteTrashItemResponse = client
        .delete(format!("{base}/v1/trash/{}", doomed.id))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deleted.deleted, doomed.id);
    let empty_list: TrashListResponse = client
        .get(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(empty_list.items.is_empty());

    // Empty Trash reports the permanent delete count.
    for name in ["A.md", "B.md"] {
        client
            .post(format!("{base}/v1/pages"))
            .bearer_auth(tok)
            .json(&json!({"path": name, "title": name}))
            .send()
            .await
            .unwrap();
        client
            .delete(format!("{base}/v1/pages/{name}"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
    }
    let emptied: EmptyTrashResponse = client
        .delete(format!("{base}/v1/trash"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(emptied.deleted, 2);
    assert!(
        fs::read_dir(tmp.path().join(".rain/trash"))
            .unwrap()
            .filter_map(Result::ok)
            .all(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with('.') || !(name.ends_with(".md") || name.ends_with(".sheet"))
            })
    );
}

#[tokio::test]
async fn tags_rest_mcp_and_filtered_listings() {
    use rain_server::protocol::TagListResponse;
    use serde_json::Value;
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    for (path, body) in [
        (
            "Work/Plan.md",
            "---\ntags: [work, rain/app]\n---\n\n# Plan\n\nShip #work/rain.\n\n- [ ] Review #release\n- [ ] Write docs\n",
        ),
        (
            "Work/Other.md",
            "---\ntag: work\n---\n\n- [ ] Call vendor\n",
        ),
        (
            "Untagged.md",
            "Just a note with a URL https://example.com/#section.\n",
        ),
    ] {
        let resp = client
            .post(format!("{base}/v1/pages"))
            .bearer_auth(tok)
            .json(&json!({ "path": path, "title": path, "body": body }))
            .send()
            .await
            .unwrap();
        assert!(
            resp.status().is_success(),
            "create {path}: {}",
            resp.status()
        );
    }

    let tags: TagListResponse = client
        .get(format!("{base}/v1/tags"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<&str> = tags.tags.iter().map(|t| t.tag.as_str()).collect();
    assert_eq!(names, vec!["work", "rain/app", "release", "work/rain"]);
    assert_eq!(tags.tags[0].count, 2);
    assert_eq!(tags.tags[1].count, 1);

    let pages: PageListResponse = client
        .get(format!("{base}/v1/pages?tag=work"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 2);
    assert_eq!(pages.pages[0].path.as_str(), "Work/Other.md");
    assert_eq!(pages.pages[1].path.as_str(), "Work/Plan.md");

    let nested: PageListResponse = client
        .get(format!("{base}/v1/pages?folder=Work&tag=work/rain"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nested.pages.len(), 1);
    assert_eq!(nested.pages[0].path.as_str(), "Work/Plan.md");

    let todos: TodoListResponse = client
        .get(format!("{base}/v1/todos?filter=all&tag=work"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(todos.todos.len(), 3);

    let mcp_url = format!("{}/mcp", handle.base_url());
    let mcp_call = |id: u64, name: &'static str, arguments: Value| {
        let url = mcp_url.clone();
        let client = &client;
        async move {
            let resp: JsonRpcResponse = client
                .post(url)
                .bearer_auth(tok)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let result = resp.result.unwrap();
            assert_eq!(result["isError"], false, "{result}");
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
        }
    };

    let mcp_tags = mcp_call(1, "list_tags", json!({})).await;
    assert_eq!(mcp_tags["tags"][0]["tag"], "work");
    assert_eq!(mcp_tags["tags"][0]["count"], 2);

    let mcp_pages = mcp_call(2, "list_pages", json!({ "tag": "work" })).await;
    assert_eq!(mcp_pages["pages"].as_array().unwrap().len(), 2);

    let mcp_todos = mcp_call(
        3,
        "list_todos",
        json!({ "filter": "all", "tag": "work/rain" }),
    )
    .await;
    assert_eq!(mcp_todos["todos"].as_array().unwrap().len(), 2);

    handle.shutdown().await;
}

#[tokio::test]
async fn templates_rest_preferences_list_apply_and_events() {
    use serde_json::Value;
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("Templates")).unwrap();
    fs::write(
        tmp.path().join("Templates/Meeting Note.md"),
        "---\nstatus: active\ntags: [meeting]\n---\n\n# {{title}}\n\nOn {{date}} ({{weekday}}).\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let mut rx = handle.subscribe_events();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    let unauthorized = client
        .get(format!("{base}/v1/templates"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let listed: Value = client
        .get(format!("{base}/v1/templates"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["templates"].as_array().unwrap().len(), 1);
    assert_eq!(listed["templates"][0]["name"], "Meeting Note");
    assert_eq!(listed["templates"][0]["path"], "Templates/Meeting Note.md");
    assert_eq!(listed["preferences"]["folder"], "Templates");
    assert!(listed["preferences"]["daily_template"].is_null());

    let updated: Value = client
        .put(format!("{base}/v1/templates/preferences"))
        .bearer_auth(tok)
        .json(&json!({
            "folder": "Templates",
            "daily_template": "Templates/Meeting Note.md",
            "event_template": null
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["daily_template"], "Templates/Meeting Note.md");
    assert!(tmp.path().join(".rain/templates.json").is_file());

    let bad = client
        .put(format!("{base}/v1/templates/preferences"))
        .bearer_auth(tok)
        .json(&json!({ "folder": "../escape" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let applied = client
        .post(format!("{base}/v1/templates/apply"))
        .bearer_auth(tok)
        .json(&json!({
            "template": "Templates/Meeting Note.md",
            "path": "Meetings/Kickoff.md",
            "title": "Kickoff"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(applied.status(), StatusCode::CREATED);
    let page: Page = applied.json().await.unwrap();
    assert_eq!(page.path.as_str(), "Meetings/Kickoff.md");
    assert_eq!(page.title, "Kickoff");
    assert_eq!(
        page.frontmatter.extra.get("status").map(String::as_str),
        Some("active")
    );
    assert!(page.frontmatter.id.is_some());
    let disk = fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    assert!(disk.contains("# Kickoff"), "{disk}");
    assert!(disk.contains("On "), "{disk}");
    assert!(!disk.contains("{{"), "{disk}");
    assert!(!disk.contains("<!--"), "{disk}");

    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, VaultEvent::PageCreated { .. }));
    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev2, VaultEvent::FoldersChanged);

    let again = client
        .post(format!("{base}/v1/templates/apply"))
        .bearer_auth(tok)
        .json(&json!({
            "template": "Templates/Meeting Note.md",
            "path": "Meetings/Kickoff.md"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::CONFLICT);

    let missing = client
        .post(format!("{base}/v1/templates/apply"))
        .bearer_auth(tok)
        .json(&json!({
            "template": "Templates/Nope.md",
            "path": "Meetings/Nope.md"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // The configured daily template is honored by POST /v1/daily.
    let daily: Value = client
        .post(format!("{base}/v1/daily"))
        .bearer_auth(tok)
        .json(&json!({ "date": "2026-12-30" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(daily["created"], true);
    let daily_disk = fs::read_to_string(tmp.path().join("Daily/2026-12-30.md")).unwrap();
    assert!(
        daily_disk.contains("On 2026-12-30 (Wednesday)."),
        "{daily_disk}"
    );
    assert!(daily_disk.contains("status: active"), "{daily_disk}");

    handle.shutdown().await;
}

#[tokio::test]
async fn graph_endpoint_returns_pages_tags_and_unresolved_edges() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    for (path, body) in [
        (
            "Alpha.md",
            "---\ntags: [project]\n---\n\n# Alpha\n\nLinks [[Beta]] and [[Ghost]].\n",
        ),
        (
            "Work/Beta.md",
            "---\ntags: [project/sub]\n---\n\n# Beta\n\nBack to [[Alpha|alias]].\n",
        ),
    ] {
        let resp = client
            .post(format!("{base}/v1/pages"))
            .bearer_auth(tok)
            .json(&json!({ "path": path, "title": path, "body": body }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
    }

    let unauthorized = client.get(format!("{base}/v1/graph")).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let graph: rain_core::VaultGraph = client
        .get(format!("{base}/v1/graph"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(ids.contains(&"Alpha.md"));
    assert!(ids.contains(&"Work/Beta.md"));
    assert!(ids.contains(&"unresolved:ghost"));
    let alpha_node = graph.nodes.iter().find(|n| n.id == "Alpha.md").unwrap();
    assert_eq!(alpha_node.tags, vec!["project"]);
    let beta_node = graph.nodes.iter().find(|n| n.id == "Work/Beta.md").unwrap();
    assert_eq!(beta_node.folder.as_deref(), Some("Work"));
    assert!(
        graph
            .nodes
            .iter()
            .any(|n| n.id == "unresolved:ghost" && n.unresolved)
    );
    assert!(
        graph
            .edges
            .iter()
            .any(|e| { e.source == "Alpha.md" && e.target == "Work/Beta.md" && e.resolved })
    );
    assert!(
        graph
            .edges
            .iter()
            .any(|e| { e.source == "Alpha.md" && e.target == "unresolved:ghost" && !e.resolved })
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn views_crud_and_patch_page_property_broadcast() {
    use rain_core::{SavedView, SavedViewLayout};
    use rain_server::protocol::ViewListResponse;
    use serde_json::Value;

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();

    assert_eq!(
        client
            .get(format!("{base}/v1/views"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let invalid = client
        .put(format!("{base}/v1/views"))
        .bearer_auth(tok)
        .json(&json!({
            "id": "bad",
            "name": "",
            "layout": "table",
            "group_by": "status"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    let view = SavedView {
        id: "projects".into(),
        name: "Projects".into(),
        layout: SavedViewLayout::Board,
        folder: Some("Work".into()),
        tag: None,
        columns: vec!["status".into(), "priority".into()],
        group_by: "status".into(),
        sort_by: Some("title".into()),
        sort_desc: false,
        rollups: std::collections::BTreeMap::new(),
    };
    let saved: SavedView = client
        .put(format!("{base}/v1/views"))
        .bearer_auth(tok)
        .json(&view)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, view);
    assert!(tmp.path().join(".rain/views.json").is_file());

    let listed: ViewListResponse = client
        .get(format!("{base}/v1/views"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.views, vec![view.clone()]);

    let mut updated = view.clone();
    updated.name = "Work Projects".into();
    updated.layout = SavedViewLayout::Table;
    let saved: SavedView = client
        .put(format!("{base}/v1/views"))
        .bearer_auth(tok)
        .json(&updated)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, updated);

    // Seed a page with YAML comments and body, then PATCH one property and verify broadcast.
    let original = "---\n# keep comment\ntitle: Project\nstatus: active\n---\n\n# Project\n\nBody stays verbatim.\n";
    let create = client
        .put(format!("{base}/v1/pages/Project.md"))
        .bearer_auth(tok)
        .json(&json!({ "markdown": original }))
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), StatusCode::OK);

    let mut events = handle.subscribe_events();
    let patched: Page = client
        .patch(format!("{base}/v1/pages/Project.md/property"))
        .bearer_auth(tok)
        .json(&json!({ "key": "priority", "value": "high" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        patched
            .frontmatter
            .extra
            .get("priority")
            .map(String::as_str),
        Some("high")
    );
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    match event {
        VaultEvent::PageUpdated { path, rev } => {
            assert_eq!(path.as_str(), "Project.md");
            assert_eq!(rev, patched.rev);
        }
        other => panic!("expected PageUpdated, got {other:?}"),
    }
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(disk.contains("# keep comment"), "{disk}");
    assert!(disk.contains("priority: high"), "{disk}");
    assert!(
        disk.ends_with("\n# Project\n\nBody stays verbatim.\n"),
        "{disk}"
    );

    let reserved = client
        .patch(format!("{base}/v1/pages/Project.md/property"))
        .bearer_auth(tok)
        .json(&json!({ "key": "title", "value": "Nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reserved.status(), StatusCode::BAD_REQUEST);

    let deleted: Value = client
        .delete(format!("{base}/v1/views/projects"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    let again: Value = client
        .delete(format!("{base}/v1/views/projects"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["deleted"], false);
    let listed: ViewListResponse = client
        .get(format!("{base}/v1/views"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed.views.is_empty());

    handle.shutdown().await;
}

#[tokio::test]
async fn streamable_http_mcp_v2_queries_properties_graph_templates_views_export() {
    use serde_json::Value;

    fn ok_json(result: &Value) -> Value {
        assert_eq!(result["isError"], false, "tool failed: {result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("Projects")).unwrap();
    fs::create_dir_all(tmp.path().join("Templates")).unwrap();
    fs::write(
        tmp.path().join("Projects/Alpha.md"),
        "---\n# keep comment\ntitle: Alpha\nstatus: active\npriority: 1\ntags: [work]\n---\n\n# Alpha\n\nLinks [[Beta]] and [[Ghost]].\n\nHello **bold** <script>alert(1)</script> [bad](javascript:alert(1)).\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("Projects/Beta.md"),
        "---\ntitle: Beta\nstatus: done\npriority: 2\ntags: [work]\n---\n\n# Beta\n\nBack to [[Alpha|alias]].\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("Templates/Meeting Note.md"),
        "---\nstatus: active\ntags: [meeting]\n---\n\n# {{title}}\n\nOn {{date}} ({{weekday}}).\n",
    )
    .unwrap();

    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let tok = handle.local_token().to_owned();

    let call = |name: &'static str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let tok = tok.clone();
        async move {
            let resp: JsonRpcResponse = client
                .post(&mcp_url)
                .bearer_auth(&tok)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            resp.result.unwrap()
        }
    };

    // query_pages: folder/tag/filter/column/sort/limit support.
    let queried = ok_json(
        &call(
            "query_pages",
            json!({
                "folder": "Projects",
                "filters": [{ "key": "status", "op": "eq", "value": "active" }],
                "columns": ["priority"],
                "sort_by": "title"
            }),
        )
        .await,
    );
    assert_eq!(queried["rows"].as_array().unwrap().len(), 1, "{queried}");
    assert_eq!(queried["rows"][0]["path"], "Projects/Alpha.md");
    assert_eq!(queried["rows"][0]["title"], "Alpha");
    assert_eq!(queried["rows"][0]["properties"]["priority"], "1");
    let by_tag = ok_json(
        &call(
            "query_pages",
            json!({ "tag": "work", "sort_by": "priority", "sort_desc": true, "limit": 1 }),
        )
        .await,
    );
    assert_eq!(by_tag["rows"].as_array().unwrap().len(), 1, "{by_tag}");
    assert_eq!(by_tag["rows"][0]["path"], "Projects/Beta.md");

    // set_page_property preserves YAML comments, body and broadcasts PageUpdated.
    let mut events = handle.subscribe_events();
    let patched = ok_json(
        &call(
            "set_page_property",
            json!({ "path": "Projects/Alpha", "key": "priority", "value": "3" }),
        )
        .await,
    );
    assert_eq!(patched["path"], "Projects/Alpha.md");
    assert_eq!(patched["frontmatter"]["extra"]["priority"], "3");
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    match event {
        VaultEvent::PageUpdated { path, rev } => {
            assert_eq!(path.as_str(), "Projects/Alpha.md");
            assert_eq!(rev.value(), patched["rev"].as_u64().unwrap());
        }
        other => panic!("expected PageUpdated, got {other:?}"),
    }
    let disk = fs::read_to_string(tmp.path().join("Projects/Alpha.md")).unwrap();
    assert!(disk.contains("# keep comment"), "{disk}");
    assert!(disk.contains("priority: 3"), "{disk}");
    assert!(disk.contains("Links [[Beta]] and [[Ghost]]."), "{disk}");

    // get_graph returns resolved and unresolved nodes with edges.
    let graph = ok_json(&call("get_graph", json!({})).await);
    let ids: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"Projects/Alpha.md"), "{ids:?}");
    assert!(ids.contains(&"Projects/Beta.md"), "{ids:?}");
    assert!(ids.contains(&"unresolved:ghost"), "{ids:?}");
    assert!(graph["edges"].as_array().unwrap().iter().any(|edge| {
        edge["source"] == "Projects/Alpha.md"
            && edge["target"] == "Projects/Beta.md"
            && edge["resolved"] == true
    }));

    // list_templates + apply_template with events and disk substitution.
    let templates = ok_json(&call("list_templates", json!({})).await);
    assert_eq!(templates["templates"][0]["name"], "Meeting Note");
    assert_eq!(
        templates["templates"][0]["path"],
        "Templates/Meeting Note.md"
    );
    assert_eq!(templates["preferences"]["folder"], "Templates");
    let applied = ok_json(
        &call(
            "apply_template",
            json!({
                "template": "Templates/Meeting Note",
                "path": "Meetings/Kickoff",
                "title": "Kickoff"
            }),
        )
        .await,
    );
    assert_eq!(applied["path"], "Meetings/Kickoff.md");
    assert_eq!(applied["title"], "Kickoff");
    assert_eq!(applied["frontmatter"]["extra"]["status"], "active");
    assert!(applied["frontmatter"]["id"].is_string());
    let ev1 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, VaultEvent::PageCreated { .. }));
    let ev2 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev2, VaultEvent::FoldersChanged);
    let applied_disk = fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    assert!(applied_disk.contains("# Kickoff"), "{applied_disk}");
    assert!(!applied_disk.contains("{{"), "{applied_disk}");
    let duplicate = call(
        "apply_template",
        json!({ "template": "Templates/Meeting Note", "path": "Meetings/Kickoff" }),
    )
    .await;
    assert_eq!(duplicate["isError"], true, "{duplicate}");

    // list_views / upsert_view / delete_view persist .rain/views.json.
    let views = ok_json(&call("list_views", json!({})).await);
    assert!(views["views"].as_array().unwrap().is_empty());
    let saved = ok_json(
        &call(
            "upsert_view",
            json!({
                "id": "projects",
                "name": "Projects",
                "layout": "board",
                "folder": "Projects",
                "columns": ["status", "priority"],
                "group_by": "status",
                "sort_by": "title",
                "sort_desc": false
            }),
        )
        .await,
    );
    assert_eq!(saved["id"], "projects");
    assert_eq!(saved["layout"], "board");
    assert!(tmp.path().join(".rain/views.json").is_file());
    let views = ok_json(&call("list_views", json!({})).await);
    assert_eq!(views["views"].as_array().unwrap().len(), 1);
    assert_eq!(views["views"][0]["name"], "Projects");
    assert_eq!(
        ok_json(&call("delete_view", json!({ "id": "projects" })).await)["deleted"],
        true
    );
    assert_eq!(
        ok_json(&call("delete_view", json!({ "id": "projects" })).await)["deleted"],
        false
    );

    // export_page: inline HTML, HTML file, PDF file, and PDF without output refusal.
    let html = ok_json(
        &call(
            "export_page",
            json!({ "page": "Projects/Alpha", "format": "html", "frontmatter": true }),
        )
        .await,
    );
    let html_text = html["html"].as_str().unwrap();
    assert!(html_text.starts_with("<!DOCTYPE html>"), "{html_text}");
    assert!(html_text.contains("<h1>Alpha</h1>"), "{html_text}");
    assert!(html_text.contains("<strong>bold</strong>"), "{html_text}");
    assert!(
        html_text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{html_text}"
    );
    assert!(!html_text.contains("<script>"), "{html_text}");
    assert!(!html_text.contains("javascript:"), "{html_text}");
    assert!(
        html_text.contains("<th>status</th><td>active</td>"),
        "{html_text}"
    );
    assert_eq!(html["bytes"].as_u64().unwrap() as usize, html_text.len());

    let html_path = tmp.path().join("exports/alpha.html");
    let written = ok_json(
        &call(
            "export_page",
            json!({
                "page": "Projects/Alpha.md",
                "format": "html",
                "output": html_path.to_str().unwrap()
            }),
        )
        .await,
    );
    assert_eq!(written["page"], "Projects/Alpha.md");
    assert_eq!(written["format"], "html");
    assert_eq!(written["output"], html_path.to_str().unwrap());
    let written_html = fs::read_to_string(&html_path).unwrap();
    assert_eq!(
        written["bytes"].as_u64().unwrap() as usize,
        written_html.len()
    );
    assert!(written_html.contains("<h1>Alpha</h1>"));

    let pdf_refused = call(
        "export_page",
        json!({ "page": "Projects/Alpha", "format": "pdf" }),
    )
    .await;
    assert_eq!(pdf_refused["isError"], true, "{pdf_refused}");
    assert!(
        pdf_refused["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("output path is required for pdf export")
    );

    let pdf_path = tmp.path().join("exports/alpha.pdf");
    let written = ok_json(
        &call(
            "export_page",
            json!({
                "page": "Projects/Alpha",
                "format": "pdf",
                "output": pdf_path.to_str().unwrap()
            }),
        )
        .await,
    );
    assert_eq!(written["format"], "pdf");
    let pdf_bytes = fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-1.4"));
    assert!(pdf_bytes.ends_with(b"%%EOF\n"));
    assert!(pdf_bytes.windows(b"Alpha".len()).any(|w| w == b"Alpha"));
    assert_eq!(written["bytes"].as_u64().unwrap() as usize, pdf_bytes.len());

    // Traversal and invalid-input refusals.
    for (name, arguments) in [
        ("query_pages", json!({ "folder": "../escape" })),
        (
            "set_page_property",
            json!({ "path": "../escape", "key": "x", "value": "y" }),
        ),
        (
            "apply_template",
            json!({ "template": "Templates/Meeting Note", "path": "../escape" }),
        ),
        (
            "export_page",
            json!({ "page": "../escape", "format": "html" }),
        ),
        (
            "export_page",
            json!({ "page": "Projects/Alpha", "format": "docx" }),
        ),
        ("upsert_view", json!({ "id": "bad/id", "name": "Bad" })),
        ("delete_view", json!({})),
    ] {
        let result = call(name, arguments).await;
        assert_eq!(result["isError"], true, "{name} should refuse: {result}");
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn streamable_http_mcp_v2_sheet_conditional_formats_and_charts() {
    use serde_json::Value;

    fn ok_json(result: &Value) -> Value {
        assert_eq!(result["isError"], false, "tool failed: {result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let client = Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url());
    let tok = handle.local_token().to_owned();

    let call = |name: &'static str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let tok = tok.clone();
        async move {
            let resp: JsonRpcResponse = client
                .post(&mcp_url)
                .bearer_auth(&tok)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            resp.result.unwrap()
        }
    };

    let created = ok_json(
        &call(
            "create_spreadsheet",
            json!({ "path": "Budget", "sheet": "Budget" }),
        )
        .await,
    );
    let created_rev = created["rev"].as_u64().unwrap();
    let edited = ok_json(
        &call(
            "edit_spreadsheet",
            json!({
                "path": "Budget",
                "base_rev": created_rev,
                "ops": [{
                    "op": "set_cells",
                    "sheet": "Budget",
                    "cells": {
                        "A1": "Month", "B1": "Spend",
                        "A2": "Jan", "B2": 120,
                        "A3": "Feb", "B3": 80
                    }
                }]
            }),
        )
        .await,
    );
    let base_rev = edited["rev"].as_u64().unwrap();

    let mut events = handle.subscribe_events();
    let formatted = ok_json(
        &call(
            "set_sheet_conditional_formats",
            json!({
                "path": "Budget.sheet",
                "sheet": "Budget",
                "base_rev": base_rev,
                "rules": [
                    { "range": "A1:B3", "op": { "Gt": 100 }, "tone": "green" },
                    { "range": "A1:B3", "op": { "Contains": "late" }, "tone": "amber" }
                ]
            }),
        )
        .await,
    );
    assert_eq!(formatted["path"], "Budget.sheet");
    let formatted_rev = formatted["rev"].as_u64().unwrap();
    assert!(formatted_rev > base_rev);
    assert_eq!(
        formatted["reverse"]["ops"][0]["op"],
        "set_conditional_formats"
    );
    let disk = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(disk.contains("@condfmt A1:B3 gt 100 green"), "{disk}");
    assert!(
        disk.contains("@condfmt A1:B3 contains \"late\" amber"),
        "{disk}"
    );
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            VaultEvent::SpreadsheetUpdated { path, rev, .. } => {
                assert_eq!(path.as_str(), "Budget.sheet");
                assert_eq!(rev.value(), formatted_rev);
            }
            other => panic!("expected SpreadsheetUpdated, got {other:?}"),
        }
    }

    // Apply the reverse batch through the REST edit handler to prove undo works.
    let undone: Value = client
        .post(format!(
            "{}/v1/spreadsheets/Budget.sheet/edit",
            handle.base_url()
        ))
        .bearer_auth(&tok)
        .json(&formatted["reverse"])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let undone_rev = undone["rev"].as_u64().unwrap();
    let disk = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(!disk.contains("@condfmt"), "{disk}");

    let charted = ok_json(
        &call(
            "set_sheet_charts",
            json!({
                "path": "Budget",
                "sheet": "Budget",
                "base_rev": undone_rev,
                "charts": [
                    {
                        "id": "spend",
                        "kind": "bar",
                        "range": "A1:B3",
                        "title": "Monthly Spend"
                    },
                    {
                        "id": "split",
                        "kind": "pie",
                        "range": "A1:B3",
                        "title": ""
                    }
                ]
            }),
        )
        .await,
    );
    let chart_rev = charted["rev"].as_u64().unwrap();
    assert_eq!(charted["reverse"]["ops"][0]["op"], "set_charts");
    let disk = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(
        disk.contains("@chart spend bar A1:B3 \"Monthly Spend\""),
        "{disk}"
    );
    assert!(disk.contains("@chart split pie A1:B3 \"\""), "{disk}");

    // Validation refusal: duplicate chart ids leave the Sheet unchanged.
    let duplicate_charts = call(
        "set_sheet_charts",
        json!({
            "path": "Budget",
            "sheet": "Budget",
            "base_rev": chart_rev,
            "charts": [
                { "id": "dup", "kind": "bar", "range": "A1:B2", "title": "One" },
                { "id": "dup", "kind": "pie", "range": "A1:B2", "title": "Two" }
            ]
        }),
    )
    .await;
    assert_eq!(duplicate_charts["isError"], true, "{duplicate_charts}");
    let disk = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(disk.contains("@chart spend bar A1:B3"), "{disk}");

    // Reverse charts through the REST edit handler.
    let undone_charts: Value = client
        .post(format!(
            "{}/v1/spreadsheets/Budget.sheet/edit",
            handle.base_url()
        ))
        .bearer_auth(&tok)
        .json(&charted["reverse"])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(undone_charts["rev"].as_u64().unwrap() > chart_rev);
    let disk = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(!disk.contains("@chart"), "{disk}");

    // Stale base_rev, unknown Sheet and traversal refusals.
    for (name, arguments) in [
        (
            "set_sheet_conditional_formats",
            json!({
                "path": "Budget",
                "sheet": "Budget",
                "base_rev": 0,
                "rules": []
            }),
        ),
        (
            "set_sheet_charts",
            json!({
                "path": "Budget",
                "sheet": "Missing",
                "base_rev": created_rev,
                "charts": []
            }),
        ),
        (
            "set_sheet_conditional_formats",
            json!({
                "path": "../escape",
                "sheet": "Budget",
                "base_rev": 1,
                "rules": []
            }),
        ),
    ] {
        let result = call(name, arguments).await;
        assert_eq!(result["isError"], true, "{name} should refuse: {result}");
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn import_markdown_plan_execute_events_and_refusals() {
    let tmp = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    fs::create_dir_all(source.path().join(".obsidian")).unwrap();
    fs::write(
        source.path().join(".obsidian/config.json"),
        "{\"legacyEditor\":false}",
    )
    .unwrap();
    fs::create_dir_all(source.path().join("assets")).unwrap();
    fs::write(source.path().join("assets/hero.png"), b"\x89PNG-hero").unwrap();
    fs::create_dir_all(source.path().join("Guides")).unwrap();
    fs::write(
        source.path().join("Guides/Welcome.md"),
        "---\ntitle: Welcome\n# kept\ncustom_key: kept\n---\n\n![[hero.png|300]]\n\n> [!NOTE] Callout\n",
    )
    .unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let mut events = handle.subscribe_events();
    let http = Client::new();
    let base = handle.base_url();
    let tok = handle.local_token();
    let body = json!({
        "source_dir": source.path().to_str().unwrap(),
        "options": { "dest_folder": "Imported", "on_conflict": "rename" },
    });

    // Dry-run plan does not touch the vault.
    let resp = http
        .post(format!("{base}/v1/import-markdown/plan"))
        .bearer_auth(tok)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let plan: MarkdownImportPlan = resp.json().await.unwrap();
    assert_eq!(plan.pages.len(), 1);
    assert_eq!(plan.attachments.len(), 1);
    assert_eq!(plan.converted_embeds, 1);
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    assert!(!tmp.path().join("Imported/Guides/Welcome.md").exists());

    // Missing source folder is a 400 and leaves the vault untouched.
    let resp = http
        .post(format!("{base}/v1/import-markdown/plan"))
        .bearer_auth(tok)
        .json(&json!({ "source_dir": tmp.path().join("missing").to_str().unwrap() }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Execute imports the Page and attachment and broadcasts both events.
    let resp = http
        .post(format!("{base}/v1/import-markdown/execute"))
        .bearer_auth(tok)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let result: MarkdownImportResult = resp.json().await.unwrap();
    assert_eq!(result.imported_pages.len(), 1);
    assert_eq!(
        result.imported_pages[0].as_str(),
        "Imported/Guides/Welcome.md"
    );
    assert_eq!(result.imported_attachments.len(), 1);
    assert_eq!(result.converted_embeds, 1);
    let disk = fs::read_to_string(tmp.path().join("Imported/Guides/Welcome.md")).unwrap();
    assert!(disk.contains("custom_key: kept"), "{disk}");
    assert!(disk.contains("# kept"), "{disk}");
    assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
    assert!(disk.contains("> [!note] Callout"), "{disk}");
    assert_eq!(
        fs::read(tmp.path().join("attachments/hero.png")).unwrap(),
        b"\x89PNG-hero"
    );

    let mut saw_rescan = false;
    let mut saw_folders = false;
    for _ in 0..2 {
        match tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            VaultEvent::VaultRescanned => saw_rescan = true,
            VaultEvent::FoldersChanged => saw_folders = true,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(saw_rescan && saw_folders);

    // Conflict skip leaves the existing Page and reports the skip.
    let resp = http
        .post(format!("{base}/v1/import-markdown/execute"))
        .bearer_auth(tok)
        .json(&json!({
            "source_dir": source.path().to_str().unwrap(),
            "options": { "dest_folder": "Imported", "on_conflict": "skip" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let skipped: MarkdownImportResult = resp.json().await.unwrap();
    assert!(skipped.imported_pages.is_empty());
    assert_eq!(skipped.skipped_conflicts, 1);
    assert!(skipped.imported_attachments.is_empty());

    // Rename creates a unique suffixed Page.
    let resp = http
        .post(format!("{base}/v1/import-markdown/execute"))
        .bearer_auth(tok)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let renamed: MarkdownImportResult = resp.json().await.unwrap();
    assert_eq!(renamed.renamed_conflicts, 1);
    assert_eq!(
        renamed.imported_pages[0].as_str(),
        "Imported/Guides/Welcome (2).md"
    );

    handle.shutdown().await;
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}\n{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[tokio::test]
async fn git_endpoints_init_commit_sync_and_rescan_on_pull() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let mut events = handle.subscribe_events();
    let base = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let http = Client::new();

    let status: GitStatus = http
        .get(format!("{base}/v1/git/status"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status.git_available);
    assert!(!status.initialized);

    let initialized: GitStatus = http
        .post(format!("{base}/v1/git/init"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(initialized.initialized);
    assert_eq!(initialized.branch.as_deref(), Some("main"));
    assert!(tmp.path().join(".git").is_dir());
    let ignore = fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
    assert!(ignore.contains(".rain/local.token"), "{ignore}");
    assert!(ignore.contains(".rain/index.db*"), "{ignore}");

    fs::write(tmp.path().join("Git Note.md"), "# Git Note\n").unwrap();
    let committed: GitCommitResult = http
        .post(format!("{base}/v1/git/commit"))
        .bearer_auth(&tok)
        .json(&json!({ "message": "Server snapshot" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(committed.committed);
    let commit = committed.commit.expect("commit");
    assert_eq!(commit.message, "Server snapshot");
    let tracked = run_git(tmp.path(), &["ls-files"]);
    assert!(
        tracked.lines().any(|line| line == "Git Note.md"),
        "{tracked}"
    );
    assert!(
        !tracked.lines().any(|line| line.contains("local.token")),
        "{tracked}"
    );
    assert!(
        !tracked.lines().any(|line| line.contains("index.db")),
        "{tracked}"
    );

    let clean: GitCommitResult = http
        .post(format!("{base}/v1/git/commit"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!clean.committed);
    assert_eq!(clean.summary, "Nothing to commit — working tree clean");

    let remote = TempDir::new().unwrap();
    run_git(remote.path(), &["init", "--bare", "--initial-branch=main"]);
    run_git(
        tmp.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let pushed: GitSyncResult = http
        .post(format!("{base}/v1/git/sync"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!pushed.pulled);
    assert!(pushed.pushed);
    assert_eq!(pushed.status.remote.as_deref(), Some("origin"));

    let other = TempDir::new().unwrap();
    let clone = other.path().join("clone");
    run_git(
        other.path(),
        &[
            "clone",
            "--branch",
            "main",
            remote.path().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    run_git(&clone, &["config", "user.name", "Remote"]);
    run_git(&clone, &["config", "user.email", "remote@example.com"]);
    fs::write(clone.join("Pulled Note.md"), "# Pulled Note\n").unwrap();
    run_git(&clone, &["add", "-A"]);
    run_git(&clone, &["commit", "-m", "Remote sync commit"]);
    run_git(&clone, &["push", "origin", "main"]);

    let synced: GitSyncResult = http
        .post(format!("{base}/v1/git/sync"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(synced.pulled);
    assert!(synced.pushed);
    assert!(
        synced
            .status
            .recent_commits
            .iter()
            .any(|commit| commit.message == "Remote sync commit"),
        "{:?}",
        synced.status.recent_commits
    );
    assert!(tmp.path().join("Pulled Note.md").is_file());

    let mut saw_rescanned = false;
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Ok(VaultEvent::VaultRescanned)) => {
                saw_rescanned = true;
                break;
            }
            Ok(Ok(_)) => {}
            other => panic!("expected VaultRescanned, got {other:?}"),
        }
    }
    assert!(saw_rescanned, "sync pull should broadcast VaultRescanned");

    let pages: PageListResponse = http
        .get(format!("{base}/v1/pages"))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        pages
            .pages
            .iter()
            .any(|page| page.path.as_str() == "Pulled Note.md"),
        "{:?}",
        pages
            .pages
            .iter()
            .map(|page| page.path.as_str())
            .collect::<Vec<_>>()
    );

    handle.shutdown().await;
}
