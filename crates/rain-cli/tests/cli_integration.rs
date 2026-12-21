use std::fs;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};

use rain_client::{ClientError, RainClient};
use rain_server::{RainServer, ServerConfig};
use serde_json::Value;
use tempfile::TempDir;

fn rain_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rain"))
}

fn run_json(args: &[&str], stdin_data: Option<&str>) -> (bool, Value) {
    let mut cmd = rain_cmd();
    cmd.args(args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("spawn rain");
    if let Some(input) = stdin_data {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("wait rain");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("bad json {stdout:?}: {e}"));
    (output.status.success(), parsed)
}

#[test]
fn cli_offline_fallback_json_crud_todos_search_backlinks() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();

    // vault info
    let (ok, val) = run_json(&["--vault", v, "--json", "vault", "info"], None);
    assert!(ok && val["ok"] == true);
    assert_eq!(val["data"]["page_count"], 0);

    // page create
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "create",
            "notes/Alpha.md",
            "--title",
            "Alpha",
            "--body",
            "Intro with [[Beta]]",
        ],
        None,
    );
    assert!(ok && val["ok"] == true);

    // page create Beta via stdin write
    let (ok, _) = run_json(
        &[
            "--vault", v, "--json", "page", "write", "Beta.md", "--stdin",
        ],
        Some("# Beta\n\nQuantum espresso beans.\n"),
    );
    assert!(ok);

    // page list
    let (ok, val) = run_json(&["--vault", v, "--json", "page", "list"], None);
    assert!(ok && val["data"]["pages"].as_array().unwrap().len() == 2);

    // page read & --blocks
    let (ok, val) = run_json(&["--vault", v, "--json", "page", "read", "Alpha"], None);
    assert!(ok && val["data"]["title"] == "Alpha");
    let out = rain_cmd()
        .args(["--vault", v, "page", "read", "Alpha", "--blocks"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let blocks: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(blocks.is_array());

    // page append --text and --todo
    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "append",
            "notes/Alpha.md",
            "--text",
            "Extra line",
        ],
        None,
    );
    assert!(ok);
    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "append",
            "notes/Alpha.md",
            "--todo",
            "Read spec",
        ],
        None,
    );
    assert!(ok);

    // todo add / list / toggle
    let (ok, added) = run_json(&["--vault", v, "--json", "todo", "add", "Buy coffee"], None);
    assert!(ok);
    let inbox_path = added["data"]["page"]["path"].as_str().unwrap().to_owned();
    let idx = added["data"]["block_index"].as_u64().unwrap().to_string();

    let (ok, open) = run_json(&["--vault", v, "--json", "todo", "list", "--open"], None);
    assert!(ok && open["data"]["todos"].as_array().unwrap().len() == 2);

    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "todo",
            "toggle",
            &inbox_path,
            &idx,
            "--checked",
            "true",
        ],
        None,
    );
    assert!(ok);

    let (ok, done) = run_json(&["--vault", v, "--json", "todo", "list", "--done"], None);
    assert!(ok && done["data"]["todos"].as_array().unwrap().len() == 1);

    // search
    let (ok, hits) = run_json(
        &["--vault", v, "--json", "search", "espresso", "--limit", "5"],
        None,
    );
    assert!(ok && hits["data"]["hits"].as_array().unwrap().len() == 1);

    // backlinks
    let (ok, bl) = run_json(&["--vault", v, "--json", "backlinks", "Beta"], None);
    assert!(ok && bl["data"]["backlinks"].as_array().unwrap().len() == 1);

    // rename --update-links
    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "rename",
            "Beta.md",
            "Gamma.md",
            "--update-links",
        ],
        None,
    );
    assert!(ok);
    let (ok, bl_gamma) = run_json(&["--vault", v, "--json", "backlinks", "Gamma"], None);
    assert!(ok && bl_gamma["data"]["backlinks"].as_array().unwrap().len() == 1);

    // trash delete
    let (ok, _) = run_json(
        &["--vault", v, "--json", "page", "delete", "Gamma.md"],
        None,
    );
    assert!(ok);
    assert_eq!(
        fs::read_dir(tmp.path().join(".rain/trash"))
            .unwrap()
            .count(),
        1
    );

    // permanent delete
    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "delete",
            "notes/Alpha.md",
            "--permanent",
        ],
        None,
    );
    assert!(ok);
    assert_eq!(
        fs::read_dir(tmp.path().join(".rain/trash"))
            .unwrap()
            .count(),
        1
    );

    // missing page returns ok:false with non-zero exit
    let (ok, err) = run_json(&["--vault", v, "--json", "page", "read", "Nope"], None);
    assert!(!ok && err["ok"] == false && err["error"].is_string());
}

#[tokio::test]
async fn cli_live_server_crud_pairing_and_devices() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    // Run subprocess commands on spawn_blocking so Tokio worker stays responsive.
    let (u, t) = (url.clone(), tok.clone());
    let pair_uri = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "page",
                "create",
                "Live.md",
                "--title",
                "Live",
                "--body",
                "hello server",
            ],
            None,
        );
        assert!(ok && val["ok"] == true);

        let (ok, pair_val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "pair",
                "--host",
                "127.0.0.1",
            ],
            None,
        );
        assert!(ok && pair_val["ok"] == true);
        let uri = pair_val["data"]["uri"].as_str().unwrap().to_owned();
        assert!(uri.starts_with("rain://pair?url=http://127.0.0.1:"));

        // Human-mode pair outputs QR block glyphs.
        let qr_out = rain_cmd()
            .args(["--server", &u, "--token", &t, "pair", "--host", "127.0.0.1"])
            .output()
            .unwrap();
        assert!(qr_out.status.success());
        let txt = String::from_utf8(qr_out.stdout).unwrap();
        assert!(txt.contains("rain://pair?"));
        assert!(txt.contains('█') || txt.contains('▀') || txt.contains('▄'));

        uri
    })
    .await
    .unwrap();

    // Claim pairing code using RainClient.
    let (paired, info) = RainClient::pair_claim(&pair_uri, "CLI Test Mac")
        .await
        .unwrap();
    assert_eq!(paired.list_pages(None).await.unwrap().len(), 1);

    // List and revoke via CLI.
    let (u, t, id) = (url.clone(), tok.clone(), info.device_id.clone());
    tokio::task::spawn_blocking(move || {
        let (ok, list) = run_json(
            &["--server", &u, "--token", &t, "--json", "devices", "list"],
            None,
        );
        assert!(ok);
        let devs = list["data"]["devices"].as_array().unwrap();
        assert!(devs.iter().any(|d| d["id"] == id && d["revoked"] == false));

        let (ok, _) = run_json(
            &[
                "--server", &u, "--token", &t, "--json", "devices", "revoke", &id,
            ],
            None,
        );
        assert!(ok);
    })
    .await
    .unwrap();

    // Revoked device token fails immediately.
    let err = paired.list_pages(None).await.unwrap_err();
    assert!(matches!(err, ClientError::Unauthorized(_)));

    handle.shutdown().await;
}

fn verify_mcp_stdio_session(args: &[&str]) {
    let payload = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_page","arguments":{"path":"Mcp.md","title":"MCP Page","body":"created via stdio mcp"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"rain://page/Mcp.md"}}"#,
    ]
    .join("\n")
        + "\n";

    let mut child = rain_cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rain mcp");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    // Notification produces no response -> 5 responses total.
    assert_eq!(lines.len(), 5, "unexpected stdout lines: {lines:?}");

    let responses: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("non-json line {l:?}: {e}")))
        .collect();
    assert_eq!(responses[0]["id"], 1);
    assert!(responses[0]["result"]["protocolVersion"].is_string());
    assert_eq!(
        responses[1]["result"]["tools"].as_array().unwrap().len(),
        15
    );
    assert_eq!(responses[2]["result"]["isError"], false);
    assert_eq!(
        responses[3]["result"]["resources"][0]["uri"],
        "rain://page/Mcp.md"
    );
    assert!(
        responses[4]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("created via stdio mcp")
    );
}

#[test]
fn cli_mcp_stdio_offline() {
    let tmp = TempDir::new().unwrap();
    verify_mcp_stdio_session(&["--vault", tmp.path().to_str().unwrap(), "mcp"]);
}

#[tokio::test]
async fn cli_mcp_stdio_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    tokio::task::spawn_blocking(move || {
        verify_mcp_stdio_session(&["--server", &url, "--token", &tok, "mcp"]);
    })
    .await
    .unwrap();

    handle.shutdown().await;
}
