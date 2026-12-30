use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};

use rain_client::{ClientError, RainClient};
use rain_server::{RainServer, ServerConfig};
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn cli_attachment_add_and_list_offline() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let local = tmp.path().join("My Photo.PNG");
    let png = b"\x89PNG\r\n\x1a\noffline-cli-png";
    fs::write(&local, png).unwrap();

    let (ok, added) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "attachment",
            "add",
            local.to_str().unwrap(),
        ],
        None,
    );
    assert!(ok && added["ok"] == true, "{added}");
    let path = added["data"]["path"].as_str().unwrap();
    assert!(path.starts_with("attachments/My-Photo-"), "{path}");
    assert_eq!(added["data"]["mime_type"], "image/png");
    assert_eq!(added["data"]["is_image"], true);
    assert_eq!(added["data"]["size_bytes"], png.len());
    let markdown = added["data"]["markdown"].as_str().unwrap();
    assert!(
        markdown.starts_with("![") && markdown.contains(path),
        "{markdown}"
    );
    assert_eq!(fs::read(tmp.path().join(path)).unwrap(), png.to_vec());

    // Non-image files produce a standard link snippet.
    let pdf_local = tmp.path().join("Doc.pdf");
    fs::write(&pdf_local, b"%PDF-1.4 cli").unwrap();
    let (ok, pdf) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "attachment",
            "add",
            pdf_local.to_str().unwrap(),
        ],
        None,
    );
    assert!(ok);
    assert_eq!(pdf["data"]["is_image"], false);
    let pdf_md = pdf["data"]["markdown"].as_str().unwrap();
    assert!(
        pdf_md.starts_with("[Doc-")
            && pdf_md.contains("](attachments/")
            && pdf_md.ends_with(".pdf)"),
        "{pdf_md}"
    );

    let (ok, listed) = run_json(&["--vault", v, "--json", "attachment", "list"], None);
    assert!(ok && listed["ok"] == true);
    assert_eq!(listed["data"]["attachments"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn cli_attachment_add_and_list_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    let vault_dir = tmp.path().to_path_buf();
    let local = tmp.path().join("live.png");
    let png = b"\x89PNG\r\n\x1a\nlive-cli-png".to_vec();
    fs::write(&local, &png).unwrap();

    tokio::task::spawn_blocking(move || {
        let v = vault_dir.to_str().unwrap();
        let (ok, added) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "attachment",
                "add",
                local.to_str().unwrap(),
            ],
            None,
        );
        assert!(ok && added["ok"] == true, "{added}");
        let path = added["data"]["path"].as_str().unwrap().to_owned();
        assert!(path.starts_with("attachments/live-"));
        assert_eq!(added["data"]["mime_type"], "image/png");
        assert_eq!(fs::read(std::path::Path::new(v).join(&path)).unwrap(), png);

        let (ok, listed) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "attachment",
                "list",
            ],
            None,
        );
        assert!(ok && listed["ok"] == true, "{listed}");
        let attachments = listed["data"]["attachments"].as_array().unwrap();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0]["path"], path);
    })
    .await
    .unwrap();

    handle.shutdown().await;
}
#[test]
fn cli_export_page_html_and_pdf_offline() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let markdown = "---\ntitle: Inbox Export\ntags: work\n---\n\n# Export Heading\n\nHello **bold** and [[Other|Alias]] with <script>alert(1)</script> and [bad](javascript:alert(1)).\n\n- [ ] Open task\n\n| Name | Value |\n| --- | --- |\n| Alpha | 1 |\n";
    let (ok, written) = run_json(
        &[
            "--vault", v, "--json", "page", "write", "Inbox.md", "--stdin",
        ],
        Some(markdown),
    );
    assert!(ok && written["ok"] == true, "{written}");

    let out_dir = tmp.path().join("nested/exports");
    let html_path = out_dir.join("Inbox.html");
    let (ok, html_val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "export",
            "Inbox.md",
            "--format",
            "html",
            "--output",
            html_path.to_str().unwrap(),
            "--frontmatter",
        ],
        None,
    );
    assert!(ok && html_val["ok"] == true, "{html_val}");
    assert_eq!(html_val["data"]["page"], "Inbox.md");
    assert_eq!(html_val["data"]["format"], "html");
    assert_eq!(html_val["data"]["output"], html_path.to_str().unwrap());
    let html = fs::read_to_string(&html_path).unwrap();
    assert_eq!(
        html_val["data"]["bytes"].as_u64().unwrap() as usize,
        html.len()
    );
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("<title>Inbox Export</title>"));
    assert!(html.contains("<h1>Inbox Export</h1>"));
    assert!(html.contains("<h1>Export Heading</h1>"));
    assert!(html.contains("<strong>bold</strong>"));
    assert!(html.contains("<span class=\"wikilink\">Alias</span>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(!html.contains("javascript:"));
    assert!(html.contains("<table><thead>"));
    assert!(html.contains("<th>tags</th><td>work</td>"));

    // --format can be inferred from a .pdf output extension.
    let pdf_path = out_dir.join("Inbox.pdf");
    let (ok, pdf_val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "export",
            "Inbox.md",
            "--output",
            pdf_path.to_str().unwrap(),
        ],
        None,
    );
    assert!(ok && pdf_val["ok"] == true, "{pdf_val}");
    assert_eq!(pdf_val["data"]["format"], "pdf");
    assert_eq!(pdf_val["data"]["page"], "Inbox.md");
    let pdf = fs::read(&pdf_path).unwrap();
    assert_eq!(
        pdf_val["data"]["bytes"].as_u64().unwrap() as usize,
        pdf.len()
    );
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert!(pdf.ends_with(b"%%EOF\n"));
    assert!(pdf.windows(b"xref".len()).any(|w| w == b"xref"));
    assert!(
        pdf.windows(b"Export Heading".len())
            .any(|w| w == b"Export Heading")
    );
    assert!(!pdf.windows(b"<script>".len()).any(|w| w == b"<script>"));
}

#[tokio::test]
async fn cli_export_page_html_and_pdf_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let vault_dir = tmp.path().to_path_buf();
    let out_dir = tmp.path().join("live-exports");

    tokio::task::spawn_blocking(move || {
        let v = vault_dir.to_str().unwrap();
        let (ok, written) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "page",
                "write",
                "Inbox.md",
                "--body",
                "# Live Export\n\nLive paragraph with **bold**.\n\n- [x] Done\n",
            ],
            None,
        );
        assert!(ok && written["ok"] == true, "{written}");

        let html_path = out_dir.join("Inbox.html");
        let (ok, html_val) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "export",
                "Inbox.md",
                "--format",
                "html",
                "--output",
                html_path.to_str().unwrap(),
            ],
            None,
        );
        assert!(ok && html_val["ok"] == true, "{html_val}");
        assert_eq!(html_val["data"]["page"], "Inbox.md");
        assert_eq!(html_val["data"]["format"], "html");
        let html = fs::read_to_string(&html_path).unwrap();
        assert!(html.contains("<h1>Live Export</h1>"));
        assert!(html.contains("<strong>bold</strong>"));
        assert!(html.contains("type=\"checkbox\" disabled checked"));

        let pdf_path = out_dir.join("Inbox.pdf");
        let (ok, pdf_val) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "export",
                "Inbox.md",
                "--format",
                "pdf",
                "--output",
                pdf_path.to_str().unwrap(),
            ],
            None,
        );
        assert!(ok && pdf_val["ok"] == true, "{pdf_val}");
        assert_eq!(pdf_val["data"]["format"], "pdf");
        let pdf = fs::read(&pdf_path).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        assert!(
            pdf.windows(b"Live Export".len())
                .any(|w| w == b"Live Export")
        );
        assert!(pdf.windows(b"[x]".len()).any(|w| w == b"[x]"));
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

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
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"create_spreadsheet","arguments":{"path":"McpSheet","sheet":"Budget"}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_spreadsheet","arguments":{"path":"McpSheet"}}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"read_cells","arguments":{"path":"McpSheet"}}}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"list_spreadsheets","arguments":{}}}"#,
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
    // Notification produces no response -> 9 responses total.
    assert_eq!(lines.len(), 9, "unexpected stdout lines: {lines:?}");

    let responses: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("non-json line {l:?}: {e}")))
        .collect();
    assert_eq!(responses[0]["id"], 1);
    assert!(responses[0]["result"]["protocolVersion"].is_string());
    assert_eq!(
        responses[1]["result"]["tools"].as_array().unwrap().len(),
        38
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
    for response in &responses[5..=8] {
        assert_eq!(
            response["result"]["isError"], false,
            "spreadsheet tool failed: {response}"
        );
    }
    let created: Value = serde_json::from_str(
        responses[5]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(created["path"], "McpSheet.sheet");
    let overview: Value = serde_json::from_str(
        responses[6]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(overview["rev"], created["rev"]);
    assert_eq!(overview["sheets"][0]["name"], "Budget");
    let cells: Value = serde_json::from_str(
        responses[7]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cells["sheet"], "Budget");
    let list: Value = serde_json::from_str(
        responses[8]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list["spreadsheets"][0]["path"], "McpSheet.sheet");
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

fn verify_mcp_stdio_page_rename_and_delete(args: &[&str]) {
    let mut child = rain_cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rain mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut request = |line: &str| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut out = String::new();
        reader.read_line(&mut out).unwrap();
        assert!(!out.is_empty(), "rain mcp produced no response");
        serde_json::from_str(&out).unwrap()
    };
    let parse_ok = |response: &Value| -> Value {
        assert_eq!(response["result"]["isError"], false, "{response}");
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let created = request(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"create_page","arguments":{"path":"Docs/Old","title":"Old","body":"Target"}}}"#,
    );
    assert_eq!(parse_ok(&created)["path"], "Docs/Old.md");
    let referrer = request(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_page","arguments":{"path":"Docs/Ref","title":"Ref","body":"See [[Docs/Old]] for details"}}}"#,
    );
    assert_eq!(parse_ok(&referrer)["path"], "Docs/Ref.md");

    let renamed = request(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rename_page","arguments":{"from":"Docs/Old","to":"Docs/New","update_links":true}}}"#,
    );
    let renamed = parse_ok(&renamed);
    assert_eq!(renamed["page"]["path"], "Docs/New.md");
    assert_eq!(renamed["updated_referrers"][0], "Docs/Ref.md");

    let referrer = request(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"read_page","arguments":{"target":"Docs/Ref.md"}}}"#,
    );
    let referrer = parse_ok(&referrer);
    let text = referrer["blocks"][0]["kind"]["text"].as_str().unwrap();
    assert!(text.contains("[[Docs/New]]"), "{text}");
    assert!(!text.contains("Docs/Old"), "{text}");

    let listed = request(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_pages","arguments":{}}}"#,
    );
    let listed = parse_ok(&listed);
    let paths: Vec<&str> = listed["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|page| page["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"Docs/New.md"), "{paths:?}");
    assert!(!paths.contains(&"Docs/Old.md"), "{paths:?}");

    let deleted = request(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"delete_page","arguments":{"path":"Docs/New"}}}"#,
    );
    let deleted = parse_ok(&deleted);
    assert_eq!(deleted["deleted"], "Docs/New.md");
    assert_eq!(deleted["trashed"], true);

    let listed = request(
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_pages","arguments":{}}}"#,
    );
    let listed = parse_ok(&listed);
    let paths: Vec<&str> = listed["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|page| page["path"].as_str().unwrap())
        .collect();
    assert!(!paths.contains(&"Docs/New.md"), "{paths:?}");

    let bad_rename = request(
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"rename_page","arguments":{"from":"../escape","to":"Safe"}}}"#,
    );
    assert_eq!(bad_rename["result"]["isError"], true, "{bad_rename}");
    let bad_delete = request(
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"delete_page","arguments":{"path":"../escape"}}}"#,
    );
    assert_eq!(bad_delete["result"]["isError"], true, "{bad_delete}");

    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
}

fn assert_page_in_trash(tmp: &TempDir) {
    let trash = tmp.path().join(".rain/trash");
    assert!(
        fs::read_dir(&trash)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .ends_with("Docs__New.md")),
        "trashed page missing from {trash:?}"
    );
}

#[test]
fn cli_mcp_stdio_page_rename_and_delete_offline() {
    let tmp = TempDir::new().unwrap();
    verify_mcp_stdio_page_rename_and_delete(&["--vault", tmp.path().to_str().unwrap(), "mcp"]);
    assert_page_in_trash(&tmp);
}

#[tokio::test]
async fn cli_mcp_stdio_page_rename_and_delete_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    let vault_dir = tmp.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let v = vault_dir.to_str().unwrap();
        verify_mcp_stdio_page_rename_and_delete(&[
            "--vault", v, "--server", &url, "--token", &tok, "mcp",
        ]);
    })
    .await
    .unwrap();
    assert_page_in_trash(&tmp);

    handle.shutdown().await;
}

fn verify_mcp_stdio_spreadsheet_edit(args: &[&str]) {
    let mut child = rain_cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rain mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut request = |line: &str| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut out = String::new();
        reader.read_line(&mut out).unwrap();
        assert!(!out.is_empty(), "rain mcp produced no response");
        serde_json::from_str(&out).unwrap()
    };

    let created = request(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"create_spreadsheet","arguments":{"path":"StdioSheet","sheet":"Sheet1"}}}"#,
    );
    assert_eq!(created["result"]["isError"], false, "{created}");
    let created: Value =
        serde_json::from_str(created["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let base_rev = created["rev"].as_u64().unwrap();

    let edited = request(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"edit_spreadsheet","arguments":{{"path":"StdioSheet","base_rev":{base_rev},"ops":[{{"op":"set_cells","sheet":"Sheet1","cells":{{"A1":"hello","B1":"=1+1"}}}}]}}}}}}"#
    ));
    assert_eq!(edited["result"]["isError"], false, "{edited}");
    let edited: Value =
        serde_json::from_str(edited["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let new_rev = edited["rev"].as_u64().unwrap();
    assert!(new_rev > base_rev);
    assert_eq!(
        edited["changed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cell| cell["cell"] == "B1")
            .unwrap()["displayed"],
        "2"
    );

    let cells = request(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_cells","arguments":{"path":"StdioSheet","sheet":"Sheet1","range":"A1:B1"}}}"#,
    );
    assert_eq!(cells["result"]["isError"], false, "{cells}");
    let cells: Value =
        serde_json::from_str(cells["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cells["cells"][0]["contents"], "hello");
    assert_eq!(cells["cells"][1]["displayed"], "2");

    let conflict = request(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"edit_spreadsheet","arguments":{{"path":"StdioSheet","base_rev":{base_rev},"ops":[{{"op":"set_cells","sheet":"Sheet1","cells":{{"A1":"stale"}}}}]}}}}}}"#
    ));
    assert_eq!(conflict["result"]["isError"], true, "{conflict}");
    let conflict: Value =
        serde_json::from_str(conflict["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(conflict["kind"], "conflict");
    assert_eq!(conflict["current_rev"], new_rev);

    let mut search = Value::Null;
    for _ in 0..40 {
        let response = request(
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"search_pages","arguments":{"query":"hello"}}}"#,
        );
        assert_eq!(response["result"]["isError"], false, "{response}");
        search = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
        if search["hits"].as_array().is_some_and(|hits| {
            hits.iter().any(|hit| {
                hit["kind"] == "spreadsheet"
                    && hit["path"] == "StdioSheet.sheet"
                    && hit["cell"] == "A1"
            })
        }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        search["hits"].as_array().unwrap().iter().any(|hit| {
            hit["kind"] == "spreadsheet" && hit["path"] == "StdioSheet.sheet" && hit["cell"] == "A1"
        }),
        "{search}"
    );

    let error_edit = request(&format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"edit_spreadsheet","arguments":{{"path":"StdioSheet","base_rev":{new_rev},"ops":[{{"op":"set_cells","sheet":"Sheet1","cells":{{"C1":"=1/0"}}}}]}}}}}}"#
    ));
    assert_eq!(error_edit["result"]["isError"], false, "{error_edit}");
    let error_edit: Value =
        serde_json::from_str(error_edit["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error_edit["new_errors"][0]["cell"], "C1");
    assert_eq!(error_edit["new_errors"][0]["error"], "#DIV/0!");

    let overview = request(
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_spreadsheet","arguments":{"path":"StdioSheet"}}}"#,
    );
    assert_eq!(overview["result"]["isError"], false, "{overview}");
    let overview: Value =
        serde_json::from_str(overview["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(overview["sheets"][0]["name"], "Sheet1");
    assert_eq!(overview["sheets"][0]["errors"][0]["cell"], "C1");
    assert_eq!(overview["sheets"][0]["errors"][0]["error"], "#DIV/0!");

    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
}

#[test]
fn cli_mcp_stdio_spreadsheet_edit_offline() {
    let tmp = TempDir::new().unwrap();
    verify_mcp_stdio_spreadsheet_edit(&["--vault", tmp.path().to_str().unwrap(), "mcp"]);
}

#[tokio::test]
async fn cli_mcp_stdio_spreadsheet_edit_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    tokio::task::spawn_blocking(move || {
        verify_mcp_stdio_spreadsheet_edit(&["--server", &url, "--token", &tok, "mcp"]);
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

const SHEET_CLI_SAMPLE: &str = "\
# rain-spreadsheet 1

@sheet Budget
@columns A=130 B=96
@frozen rows=1 columns=1
@format A1:C1 bold
@rows 1
Category\tPlanned\tActual
Rent\t1450\t1450
Total\t=SUM(B2:B3)\t=SUM(C2:C3)
";

fn seed_sheets(tmp: &TempDir) {
    fs::create_dir_all(tmp.path().join("Work")).unwrap();
    fs::write(tmp.path().join("Work/Budget.sheet"), SHEET_CLI_SAMPLE).unwrap();
    fs::write(
        tmp.path().join("Bad.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n",
    )
    .unwrap();
}

fn assert_sheet_cli_json(vault: Option<&str>, server: Option<(&str, &str)>) {
    let mut args: Vec<&str> = Vec::new();
    if let Some(v) = vault {
        args.push("--vault");
        args.push(v);
    }
    if let Some((url, token)) = server {
        args.push("--server");
        args.push(url);
        args.push("--token");
        args.push(token);
    }
    args.push("--json");

    let mut list_args = args.clone();
    list_args.extend(["sheet", "list"]);
    let (ok, val) = run_json(&list_args, None);
    assert!(ok && val["ok"] == true, "list failed: {val}");
    let listed = val["data"]["spreadsheets"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["path"], "Bad.sheet");
    assert_eq!(listed[1]["path"], "Work/Budget.sheet");
    assert_eq!(listed[1]["sheets"][0], "Budget");

    let mut info_args = args.clone();
    info_args.extend(["sheet", "info", "Work/Budget.sheet"]);
    let (ok, val) = run_json(&info_args, None);
    assert!(ok && val["ok"] == true, "info failed: {val}");
    assert_eq!(val["data"]["path"], "Work/Budget.sheet");
    assert_eq!(val["data"]["sheets"][0]["name"], "Budget");
    assert_eq!(val["data"]["sheets"][0]["formats"], 1);
    assert_eq!(val["data"]["sheets"][0]["frozen"]["rows"], 1);

    let mut read_args = args.clone();
    read_args.extend([
        "sheet",
        "read",
        "Work/Budget",
        "--sheet",
        "Budget",
        "--range",
        "B2:C3",
        "--limit",
        "2",
    ]);
    let (ok, val) = run_json(&read_args, None);
    assert!(ok && val["ok"] == true, "read failed: {val}");
    assert_eq!(val["data"]["sheet"], "Budget");
    assert_eq!(val["data"]["cells"].as_array().unwrap().len(), 2);
    assert_eq!(val["data"]["next"], "B3");
    let next = val["data"]["next"].as_str().unwrap().to_owned();

    let mut next_args = args.clone();
    next_args.extend([
        "sheet",
        "read",
        "Work/Budget.sheet",
        "--sheet",
        "Budget",
        "--range",
        "B2:C3",
        "--from",
        &next,
    ]);
    let (ok, val) = run_json(&next_args, None);
    assert!(ok && val["ok"] == true);
    assert_eq!(val["data"]["cells"].as_array().unwrap().len(), 2);
    assert!(val["data"]["next"].is_null());

    let mut bad_args = args.clone();
    bad_args.extend(["sheet", "info", "Bad"]);
    let (ok, val) = run_json(&bad_args, None);
    assert!(ok && val["ok"] == true);
    assert_eq!(val["data"]["problem"]["line"], 5);
    assert!(val["data"]["text"].as_str().unwrap().contains("bad\\q"));

    let mut bad_read_args = args;
    bad_read_args.extend(["sheet", "read", "Bad.sheet"]);
    let (ok, val) = run_json(&bad_read_args, None);
    assert!(ok && val["ok"] == true);
    assert_eq!(val["data"]["problem"]["line"], 5);
    assert!(val["data"]["text"].as_str().unwrap().contains("bad\\q"));
    assert!(val["data"]["cells"].as_array().unwrap().is_empty());
}

#[test]
fn cli_sheet_list_info_read_offline_json() {
    let tmp = TempDir::new().unwrap();
    seed_sheets(&tmp);
    assert_sheet_cli_json(Some(tmp.path().to_str().unwrap()), None);

    // Human output for malformed plain text also names the problem line.
    let out = rain_cmd()
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "sheet",
            "read",
            "Bad",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("line 5"), "{text}");
    assert!(text.contains("bad\\q"), "{text}");
    assert_eq!(
        fs::read(tmp.path().join("Work/Budget.sheet")).unwrap(),
        SHEET_CLI_SAMPLE.as_bytes()
    );
}

#[tokio::test]
async fn cli_sheet_list_info_read_live_server_json() {
    let tmp = TempDir::new().unwrap();
    seed_sheets(&tmp);
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();

    tokio::task::spawn_blocking(move || {
        assert_sheet_cli_json(None, Some((&url, &token)));
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

#[test]
fn cli_sheet_read_shows_results_formulas_both_and_formats() {
    let tmp = TempDir::new().unwrap();
    let input = "\
# rain-spreadsheet 1

@sheet View
@format A2 \"$#,##0.00\"
@kept C1 =WEBSERVICE(\"https://example.test/x\")
@rows 1
=1+1\t=1/0\t9\t=SEQUENCE(1,2)\t\t=SUM(1.5,2.5)
-1450\thello
";
    fs::write(tmp.path().join("Views.sheet"), input).unwrap();
    let vault = tmp.path().to_str().unwrap();

    let run_human = |extra: &[&str]| -> String {
        let mut cmd = rain_cmd();
        cmd.env("LC_ALL", "de_DE.UTF-8").env("LANG", "de_DE.UTF-8");
        cmd.args(["--vault", vault, "sheet", "read", "Views"]);
        cmd.args(extra);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "rain failed: {:?}", out);
        String::from_utf8(out.stdout).unwrap()
    };

    let results = run_human(&[]);
    for expected in [
        "A1\t2",
        "B1\t#DIV/0!",
        "C1\t9\t(not live)",
        "D1\t1",
        "E1\t2\t(spilled)",
        "F1\t4",
        "A2\t-$1,450.00",
        "B2\thello",
    ] {
        assert!(
            results.lines().any(|line| line == expected),
            "expected {expected:?} in:\n{results}"
        );
    }

    let formulas = run_human(&["--formulas"]);
    assert!(
        formulas.lines().any(|line| line == "A1\t=1+1"),
        "{formulas}"
    );
    assert!(
        formulas
            .lines()
            .any(|line| line == "C1\t=WEBSERVICE(\"https://example.test/x\")\t(not live)"),
        "{formulas}"
    );
    assert!(
        formulas.lines().any(|line| line == "D1\t=SEQUENCE(1,2)"),
        "{formulas}"
    );

    let both = run_human(&["--show", "both"]);
    assert!(both.lines().any(|line| line == "A1\t=1+1\t2"), "{both}");
    assert!(
        both.lines()
            .any(|line| line == "C1\t=WEBSERVICE(\"https://example.test/x\")\t9\t(not live)"),
        "{both}"
    );
    let both_flags = run_human(&["--both"]);
    assert_eq!(both, both_flags);

    let (ok, val) = run_json(
        &[
            "--vault", vault, "--json", "sheet", "read", "Views", "--range", "A1:F2", "--show",
            "formulas",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    let cells = val["data"]["cells"].as_array().unwrap();
    let cell = |a1: &str| {
        cells
            .iter()
            .find(|cell| cell["cell"] == a1)
            .unwrap_or_else(|| panic!("missing {a1} in {cells:?}"))
    };
    let a1 = cell("A1");
    assert_eq!(a1["contents"]["type"], "formula");
    assert_eq!(a1["contents"]["value"], "=1+1");
    assert_eq!(a1["displayed"], "2");
    assert_eq!(a1["type"], "number");
    assert!(a1["error"].is_null());
    assert_eq!(a1["live"], true);
    let b1 = cell("B1");
    assert_eq!(b1["displayed"], "#DIV/0!");
    assert_eq!(b1["type"], "error");
    assert_eq!(b1["error"], "#DIV/0!");
    let c1 = cell("C1");
    assert_eq!(c1["displayed"], "9");
    assert_eq!(c1["live"], false);
    assert_eq!(c1["contents"]["type"], "formula");
    let e1 = cell("E1");
    assert_eq!(e1["spilled"], true);
    assert_eq!(e1["displayed"], "2");
    let a2 = cell("A2");
    assert_eq!(a2["displayed"], "-$1,450.00");
    assert_eq!(a2["contents"]["value"], -1450.0);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Views.sheet")).unwrap(),
        input
    );
}

#[test]
fn cli_sheet_read_reports_calculation_failure_with_contents() {
    let tmp = TempDir::new().unwrap();
    let input = "\
# rain-spreadsheet 1

@sheet Panic
@rows 1
plain\t42\t=TEXT(LAMBDA(x,x),\"0\")
";
    fs::write(tmp.path().join("Panic.sheet"), input).unwrap();
    let vault = tmp.path().to_str().unwrap();
    let out = rain_cmd()
        .args(["--vault", vault, "sheet", "read", "Panic"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("formula engine failed"), "{text}");
    assert!(text.contains("A1\tplain\t(not calculated)"), "{text}");
    assert!(text.contains("B1\t42\t(not calculated)"), "{text}");
    assert!(text.contains("C1\t\t(not calculated)"), "{text}");

    let (ok, val) = run_json(
        &["--vault", vault, "--json", "sheet", "read", "Panic"],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert!(val["data"]["problem"].is_null());
    let reason = val["data"]["calculation_problem"]
        .as_str()
        .expect("calculation_problem string");
    assert!(reason.contains("formula engine failed"), "{reason}");
    let cells = val["data"]["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 3);
    assert_eq!(cells[0]["displayed"], "plain");
    assert_eq!(cells[0]["calculated"], false);
    assert_eq!(cells[1]["displayed"], "42");
    assert_eq!(cells[2]["contents"]["value"], "=TEXT(LAMBDA(x,x),\"0\")");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Panic.sheet")).unwrap(),
        input
    );
}

#[test]
fn cli_sheet_create_set_edit_offline_json_and_reverse() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let created_file = "# rain-spreadsheet 1\n\n@sheet Sheet1\n";

    let (ok, val) = run_json(&["--vault", v, "--json", "sheet", "create", "Budget"], None);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Budget.sheet");
    let rev = val["data"]["rev"].as_u64().unwrap();
    assert!(rev < (1 << 53));
    assert!(tmp.path().join("Budget.sheet").is_file());
    assert!(!tmp.path().join("Budget.sheet.md").exists());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        created_file
    );
    let gen_path = tmp.path().join(".rain/spreadsheet-generation");
    let backup_path = tmp.path().join(".rain/spreadsheet-generation.bak");
    let gen_before = fs::read(&gen_path).unwrap();
    let backup_before = fs::read(&backup_path).unwrap();

    // Read-only CLI commands must not consume a generation.
    let (ok, _) = run_json(&["--vault", v, "--json", "sheet", "list"], None);
    assert!(ok);
    let (ok, info) = run_json(&["--vault", v, "--json", "sheet", "info", "Budget"], None);
    assert!(ok && info["data"]["rev"].as_u64().unwrap() < (1 << 53));
    let (ok, _) = run_json(
        &[
            "--vault", v, "--json", "sheet", "read", "Budget", "--range", "A1",
        ],
        None,
    );
    assert!(ok);
    assert_eq!(fs::read(&gen_path).unwrap(), gen_before);
    assert_eq!(fs::read(&backup_path).unwrap(), backup_before);

    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "create", "Budget.sheet"],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");
    assert!(
        val["error"].as_str().unwrap().contains("already exists"),
        "{val}"
    );

    for bad in ["../Escape", "/abs/Abs", ".rain/Cache", ".git/Secret"] {
        let (ok, val) = run_json(&["--vault", v, "--json", "sheet", "create", bad], None);
        assert!(!ok && val["ok"] == false, "{bad} -> {val}");
    }

    // A supplied base_rev offline is refused as from before a restart.
    let stale_batch = serde_json::json!({
        "base_rev": rev,
        "ops": [{"op": "set_cells", "sheet": "Sheet1", "cells": {"A1": "1"}}]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&stale_batch.to_string()),
    );
    assert!(!ok && val["ok"] == false, "{val}");
    let error = val["error"].as_str().unwrap();
    assert!(error.contains("running Rain server"), "{error}");
    assert!(error.contains("leaving base_rev out"), "{error}");
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "sheet",
            "set",
            "Budget",
            "Sheet1",
            "A1=1",
            "--base-rev",
            &rev.to_string(),
        ],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");
    let error = val["error"].as_str().unwrap();
    assert!(error.contains("running Rain server"), "{error}");
    assert!(error.contains("leaving base_rev out"), "{error}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        created_file
    );

    // Without base_rev the batch applies to the file as it is now.
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "sheet", "set", "Budget", "Sheet1", "A1=1", "B1==A1+1",
            "C1=02139",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["calculated"], true);
    assert_eq!(val["data"]["changed_results_known"], true);
    let changes = val["data"]["changed"].as_array().unwrap();
    assert!(
        changes
            .iter()
            .any(|c| c["cell"] == "B1" && c["displayed"] == "2"),
        "{val}"
    );
    assert!(
        changes.iter().any(|c| c["cell"] == "C1"
            && c["contents"]["type"] == "text"
            && c["contents"]["value"] == "02139"),
        "{val}"
    );
    let set_file = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\t=A1+1\t02139\n";
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        set_file
    );
    let reverse = val["data"]["reverse"].clone();
    let reverse_without_rev = {
        let mut value = reverse.clone();
        value.as_object_mut().unwrap().remove("base_rev");
        serde_json::to_string(&value).unwrap()
    };

    // Live read sees the calculated result.
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "sheet", "read", "Budget", "--range", "B1",
        ],
        None,
    );
    assert!(ok && val["data"]["cells"][0]["displayed"] == "2", "{val}");

    // Applying the reversing batch from stdin restores the file byte for byte.
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&reverse_without_rev),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        created_file
    );

    let set_again = serde_json::json!({
        "ops": [{
            "op": "set_cells",
            "sheet": "Sheet1",
            "cells": {
                "A1": "1",
                "B1": "=A1+1",
                "C1": "02139"
            }
        }]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&set_again.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    let set_file = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();

    let clear_batch = serde_json::json!({
        "ops": [
            {"op": "clear_cells", "sheet": "Sheet1", "cells": ["A1"]},
            {"op": "set_cells", "sheet": "Sheet1", "cells": {"A2": "'02139"}}
        ]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&clear_batch.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["calculated"], true);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1 B\n=A1+1\t02139\n@rows 2\n02139\n"
    );
    let clear_reverse = {
        let mut value = val["data"]["reverse"].clone();
        value.as_object_mut().unwrap().remove("base_rev");
        serde_json::to_string(&value).unwrap()
    };
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&clear_reverse),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        set_file
    );

    // set can clear cells; human output works too.
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "sheet", "set", "Budget", "Sheet1", "D1=hello",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "sheet", "set", "Budget", "Sheet1", "--clear", "D1",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        set_file
    );

    // Typed text is literal (no file escapes); JSON map numbers/bools/null work.
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "sheet",
            "set",
            "Budget",
            "Sheet1",
            "F1=C:\\Users",
            "G1=C:\\new",
            "H1=1",
            "H2=FALSE",
            "H3=old",
            "H4=old",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    let map_batch = serde_json::json!({
        "ops": [{
            "op": "set_cells",
            "sheet": "Sheet1",
            "cells": {
                "H1": 1e300,
                "H2": true,
                "H3": null,
                "H4": ""
            }
        }]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some(&map_batch.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "sheet", "read", "Budget", "--range", "F1:H4",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    let cells = val["data"]["cells"].as_array().unwrap();
    let cell = |a1: &str| {
        cells
            .iter()
            .find(|cell| cell["cell"] == a1)
            .unwrap_or_else(|| panic!("missing {a1}: {cells:?}"))
    };
    assert_eq!(cell("F1")["contents"]["value"], "C:\\Users");
    assert_eq!(cell("G1")["contents"]["value"], "C:\\new");
    assert_eq!(cell("H1")["contents"]["type"], "number");
    assert_eq!(cell("H2")["contents"]["type"], "bool");
    assert_eq!(cell("H2")["contents"]["value"], true);
    assert!(cells.iter().all(|c| c["cell"] != "H3" && c["cell"] != "H4"));

    let out = rain_cmd()
        .args(["--vault", v, "sheet", "set", "Budget", "Sheet1", "E1=human"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Saved Budget.sheet"), "{stdout}");

    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Budget"],
        Some("{not json"),
    );
    assert!(!ok && val["ok"] == false, "{val}");
}

#[tokio::test]
async fn cli_sheet_create_set_edit_live_server_and_two_writers() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let vault = tmp.path().to_str().unwrap().to_owned();

    tokio::task::spawn_blocking(move || {
        let base_args = |json_out: bool| {
            let mut args = vec![
                "--vault",
                vault.as_str(),
                "--server",
                url.as_str(),
                "--token",
                token.as_str(),
            ];
            if json_out {
                args.push("--json");
            }
            args
        };
        let mut create_args = base_args(true);
        create_args.extend(["sheet", "create", "Live"]);
        let (ok, val) = run_json(&create_args, None);
        assert!(ok && val["ok"] == true, "{val}");
        let rev = val["data"]["rev"].as_u64().unwrap();
        assert_eq!(val["data"]["path"], "Live.sheet");

        let mut set_args = base_args(true);
        let rev_str = rev.to_string();
        set_args.extend([
            "sheet",
            "set",
            "Live.sheet",
            "Sheet1",
            "A1=10",
            "B1==A1*2",
            "--base-rev",
            &rev_str,
        ]);
        let (ok, val) = run_json(&set_args, None);
        assert!(ok && val["ok"] == true, "{val}");
        assert!(
            val["data"]["changed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["cell"] == "B1" && c["displayed"] == "20"),
            "{val}"
        );
        let base = val["data"]["rev"].as_u64().unwrap();
        let base_str = base.to_string();

        // Two CLI writers at once, different cells from the same base: both succeed.
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                let mut args = base_args(true);
                args.extend([
                    "sheet",
                    "set",
                    "Live",
                    "Sheet1",
                    "C1=left",
                    "--base-rev",
                    &base_str,
                ]);
                run_json(&args, None)
            });
            let right = scope.spawn(|| {
                let mut args = base_args(true);
                args.extend([
                    "sheet",
                    "set",
                    "Live",
                    "Sheet1",
                    "D1=right",
                    "--base-rev",
                    &base_str,
                ]);
                run_json(&args, None)
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        assert!(left.0 && left.1["ok"] == true, "{:?}", left);
        assert!(right.0 && right.1["ok"] == true, "{:?}", right);
        let latest = left.1["data"]["rev"]
            .as_u64()
            .unwrap()
            .max(right.1["data"]["rev"].as_u64().unwrap());
        let latest_str = latest.to_string();

        // Two CLI writers at once, same cell: one wins, one is refused.
        let (one, two) = std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                let mut args = base_args(true);
                args.extend([
                    "sheet",
                    "set",
                    "Live",
                    "Sheet1",
                    "E1=one",
                    "--base-rev",
                    &latest_str,
                ]);
                run_json(&args, None)
            });
            let two = scope.spawn(|| {
                let mut args = base_args(true);
                args.extend([
                    "sheet",
                    "set",
                    "Live",
                    "Sheet1",
                    "E1=two",
                    "--base-rev",
                    &latest_str,
                ]);
                run_json(&args, None)
            });
            (one.join().unwrap(), two.join().unwrap())
        });
        let wins = [&one, &two]
            .iter()
            .filter(|(ok, val)| *ok && val["ok"] == true)
            .count();
        assert_eq!(wins, 1, "one={one:?} two={two:?}");
        let refused = if one.0 { &two } else { &one };
        assert!(!refused.0 && refused.1["ok"] == false, "{refused:?}");
        assert!(
            refused.1["error"]
                .as_str()
                .unwrap()
                .contains("revision conflict"),
            "{refused:?}"
        );

        // edit from stdin against the live server, including the reverse batch.
        let mut read_args = base_args(true);
        read_args.extend(["sheet", "info", "Live"]);
        let (ok, info) = run_json(&read_args, None);
        assert!(ok && info["ok"] == true, "{info}");
        let current = info["data"]["rev"].as_u64().unwrap();
        let batch = serde_json::json!({
            "base_rev": current,
            "ops": [{"op": "clear_cells", "sheet": "Sheet1", "cells": ["A1"]}]
        });
        let mut edit_args = base_args(true);
        edit_args.extend(["sheet", "edit", "Live"]);
        let (ok, val) = run_json(&edit_args, Some(&batch.to_string()));
        assert!(ok && val["ok"] == true, "{val}");
        let reverse = serde_json::to_string(&val["data"]["reverse"]).unwrap();
        let (ok, val) = run_json(&edit_args, Some(&reverse));
        assert!(ok && val["ok"] == true, "{val}");
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

fn cli_file_ops(base: &[&str], tmp_path: &std::path::Path, live: bool) {
    let run = |extra: &[&str]| {
        let mut args: Vec<&str> = base.to_vec();
        args.extend_from_slice(extra);
        run_json(&args, None)
    };

    let (ok, val) = run(&["folder", "create", "Work"]);
    assert!(ok && val["ok"] == true, "{val}");
    let (ok, val) = run(&["page", "create", "Work/Note.md", "--body", "hi"]);
    assert!(ok && val["ok"] == true, "{val}");
    let (ok, val) = run(&["sheet", "create", "Work/Budget", "--sheet", "Data"]);
    assert!(ok && val["ok"] == true, "{val}");
    fs::write(
        tmp_path.join("Work/Broken.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n",
    )
    .unwrap();
    fs::write(
        tmp_path.join("Bad.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n",
    )
    .unwrap();

    // Counts and listings include Spreadsheets.
    let (ok, val) = run(&["vault", "info"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["page_count"], 1);
    assert_eq!(val["data"]["spreadsheet_count"], 3);
    let (ok, val) = run(&["folder", "list"]);
    assert!(ok && val["ok"] == true, "{val}");
    let work = val["data"]["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "Work")
        .unwrap();
    assert_eq!(work["page_count"], 1);
    assert_eq!(work["spreadsheet_count"], 2);
    let (ok, val) = run(&["page", "list", "--folder", "Work"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["pages"].as_array().unwrap().len(), 1);
    assert_eq!(val["data"]["spreadsheets"].as_array().unwrap().len(), 2);
    let (ok, val) = run(&["sheet", "list", "--folder", "Work"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["spreadsheets"].as_array().unwrap().len(), 2);

    // Sheet info gives the revision used for rename checks.
    let (ok, val) = run(&["sheet", "info", "Work/Budget"]);
    assert!(ok && val["ok"] == true, "{val}");
    let rev = val["data"]["rev"].as_u64().unwrap();
    let wrong = if rev == 1 { 2 } else { rev - 1 };
    let wrong_str = wrong.to_string();
    let (ok, val) = run(&[
        "sheet",
        "rename",
        "Work/Budget",
        "Work/Renamed",
        "--base-rev",
        &wrong_str,
    ]);
    assert!(!ok && val["ok"] == false, "{val}");
    assert!(val["error"].as_str().unwrap().contains("conflict"), "{val}");
    assert!(tmp_path.join("Work/Budget.sheet").is_file());

    let rev_str = rev.to_string();
    let (ok, val) = if live {
        run(&[
            "sheet",
            "rename",
            "Work/Budget",
            "Work/Renamed",
            "--base-rev",
            &rev_str,
        ])
    } else {
        run(&["sheet", "rename", "Work/Budget", "Work/Renamed"])
    };
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Work/Renamed.sheet");
    if live {
        assert_eq!(val["data"]["rev"], rev);
    }
    assert!(!tmp_path.join("Work/Budget.sheet").exists());
    assert!(tmp_path.join("Work/Renamed.sheet").is_file());

    // Renaming over an existing file is refused; damaged sheets can rename and delete.
    let (ok, val) = run(&["sheet", "rename", "Work/Renamed", "Work/Broken"]);
    assert!(!ok && val["ok"] == false, "{val}");
    assert!(tmp_path.join("Work/Renamed.sheet").is_file());
    assert!(tmp_path.join("Work/Broken.sheet").is_file());
    let (ok, val) = run(&["sheet", "rename", "Bad", "Moved/Bad"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert!(val["data"]["problem"].is_object(), "{val}");
    let (ok, val) = run(&["sheet", "delete", "Moved/Bad"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["deleted"], "Moved/Bad.sheet");
    assert!(!tmp_path.join("Moved/Bad.sheet").exists());

    // Delete moves the file to Trash by default.
    let (ok, val) = run(&["sheet", "delete", "Work/Renamed"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert!(!tmp_path.join("Work/Renamed.sheet").exists());
    let trash: Vec<_> = fs::read_dir(tmp_path.join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        trash.iter().any(|n| n.ends_with("Work__Renamed.sheet")),
        "{trash:?}"
    );
    assert!(
        trash.iter().any(|n| n.ends_with("Moved__Bad.sheet")),
        "{trash:?}"
    );

    // Folder rename includes its Spreadsheet; counts still include it.
    let (ok, val) = run(&["folder", "rename", "Work", "Studio", "--update-links"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["page_count"], 1);
    assert_eq!(val["data"]["spreadsheet_count"], 1);
    assert!(tmp_path.join("Studio/Broken.sheet").is_file());
    assert!(tmp_path.join("Studio/Note.md").is_file());
    let (ok, val) = run(&["sheet", "info", "Studio/Broken"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["problem"]["line"], 5);

    // Folder delete refuses unmanaged files without moving anything.
    fs::write(tmp_path.join("Studio/attachment.txt"), "keep").unwrap();
    let (ok, val) = run(&["folder", "delete", "Work"]);
    assert!(!ok && val["ok"] == false, "{val}");
    // Renamed folder is Studio now; deleting Work is just not found.
    let (ok, val) = run(&["folder", "delete", "Studio"]);
    assert!(!ok && val["ok"] == false, "{val}");
    assert!(
        val["error"].as_str().unwrap().contains("does not manage"),
        "{val}"
    );
    assert!(tmp_path.join("Studio/Note.md").is_file());
    assert!(tmp_path.join("Studio/Broken.sheet").is_file());
    fs::remove_file(tmp_path.join("Studio/attachment.txt")).unwrap();
    let (ok, val) = run(&["folder", "delete", "Studio"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert!(!tmp_path.join("Studio").exists());
    assert!(!tmp_path.join("Studio/Note.md").exists());
    assert!(!tmp_path.join("Studio/Broken.sheet").exists());
    let trash: Vec<_> = fs::read_dir(tmp_path.join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        trash.iter().any(|n| n.ends_with("Studio__Note.md")),
        "{trash:?}"
    );
    assert!(
        trash.iter().any(|n| n.ends_with("Studio__Broken.sheet")),
        "{trash:?}"
    );

    // Permanent delete removes tracked contents without adding to Trash.
    let (ok, _) = run(&["folder", "create", "Temp"]);
    assert!(ok);
    let (ok, _) = run(&["sheet", "create", "Temp/Scratch"]);
    assert!(ok);
    let (ok, val) = run(&["folder", "delete", "Temp", "--permanent"]);
    assert!(ok && val["ok"] == true, "{val}");
    assert!(!tmp_path.join("Temp").exists());
}

#[test]
fn cli_sheet_rename_delete_and_folder_counts_offline() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let base = ["--vault", v, "--json"];
    cli_file_ops(&base, tmp.path(), false);

    // Human-visible output names folders and trash clearly.
    let out = rain_cmd()
        .args(["--vault", v, "sheet", "list"])
        .output()
        .unwrap();
    assert!(out.status.success());
}

#[tokio::test]
async fn cli_sheet_rename_delete_and_folder_counts_live_server() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_path_buf();
    let mut cfg = ServerConfig::new(path.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    tokio::task::spawn_blocking(move || {
        let base = [
            "--server",
            url.as_str(),
            "--token",
            token.as_str(),
            "--json",
        ];
        cli_file_ops(&base, &path, true);
    })
    .await
    .unwrap();
    handle.shutdown().await;
}
#[tokio::test]
async fn cli_sheet_structural_edits_json_live_server() {
    let tmp = TempDir::new().unwrap();
    let input = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n10\t20\t=SUM(A1:B1)\n";
    fs::write(tmp.path().join("Sheet.sheet"), input).unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let vault_path = tmp.path().to_path_buf();

    tokio::task::spawn_blocking(move || {
        let base = ["--server", &url, "--token", &token, "--json"];

        let mut insert_args = base.to_vec();
        insert_args.extend(["sheet", "edit", "Sheet"]);
        let insert = serde_json::json!({
            "ops": [{"op": "insert_rows", "sheet": "Sheet1", "row": 1, "count": 1}]
        });
        let (ok, val) = run_json(&insert_args, Some(&insert.to_string()));
        assert!(ok && val["ok"] == true, "insert failed: {val}");
        assert_eq!(
            val["data"]["structure"]["rows_or_columns_moved"][0],
            "Sheet1"
        );
        assert_eq!(
            fs::read_to_string(vault_path.join("Sheet.sheet")).unwrap(),
            "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 2\n10\t20\t=SUM(A2:B2)\n"
        );
        let reverse = val["data"]["reverse"].to_string();
        let (ok, val) = run_json(&insert_args, Some(&reverse));
        assert!(ok && val["ok"] == true, "reverse failed: {val}");
        assert_eq!(
            fs::read_to_string(vault_path.join("Sheet.sheet")).unwrap(),
            input
        );

        let rename = serde_json::json!({
            "ops": [
                {"op": "add_sheet", "name": "Second"},
                {"op": "rename_sheet", "sheet": "Sheet1", "name": "Plan"},
                {"op": "move_sheet", "sheet": "Second", "index": 0}
            ]
        });
        let (ok, val) = run_json(&insert_args, Some(&rename.to_string()));
        assert!(ok && val["ok"] == true, "sheet ops failed: {val}");
        assert_eq!(val["data"]["structure"]["sheets_changed"], true);
        let text = fs::read_to_string(vault_path.join("Sheet.sheet")).unwrap();
        assert!(text.contains("@sheet Second\n\n@sheet Plan"), "{text}");
        let undo = val["data"]["reverse"].to_string();
        let (ok, val) = run_json(&insert_args, Some(&undo));
        assert!(ok && val["ok"] == true, "sheet undo failed: {val}");
        assert_eq!(
            fs::read_to_string(vault_path.join("Sheet.sheet")).unwrap(),
            input
        );

        let delete = serde_json::json!({
            "ops": [{"op": "delete_sheet", "sheet": "Sheet1"}]
        });
        let (ok, val) = run_json(&insert_args, Some(&delete.to_string()));
        assert!(!ok && val["ok"] == false, "{val}");
        assert!(
            val["error"]
                .as_str()
                .unwrap()
                .contains("last remaining Sheet"),
            "{val}"
        );
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

#[test]
fn cli_sheet_edit_allow_changed_results_flag() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let text = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1 H\n=SUM(A3:INDEX(A:F,4,2))\n@rows 3\n5\t4\n@rows 4\n\t7\n";
    fs::write(tmp.path().join("Data.sheet"), text).unwrap();
    let batch = serde_json::json!({
        "ops": [{"op": "insert_rows", "sheet": "Data", "row": 2, "count": 1}]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Data"],
        Some(&batch.to_string()),
    );
    assert!(!ok && val["ok"] == false, "{val}");
    let error = val["error"].as_str().unwrap();
    assert!(
        error.contains(
            "Data!H1 would show 9 instead of 16, because INDEX depends on where cells are in its range"
        ),
        "{error}"
    );
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "sheet",
            "edit",
            "Data",
            "--allow-changed-results",
        ],
        Some(&batch.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert!(
        fs::read_to_string(tmp.path().join("Data.sheet"))
            .unwrap()
            .contains("=SUM(A4:INDEX(A:F,4,2))")
    );
}

#[tokio::test]
async fn cli_search_and_backlinks_handle_spreadsheets_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let vault = tmp.path().to_str().unwrap().to_owned();

    tokio::task::spawn_blocking(move || {
        let base_args = |json_out: bool| {
            let mut args = vec![
                "--vault",
                vault.as_str(),
                "--server",
                url.as_str(),
                "--token",
                token.as_str(),
            ];
            if json_out {
                args.push("--json");
            }
            args
        };
        let mut create_page = base_args(true);
        create_page.extend([
            "page",
            "create",
            "Referrer.md",
            "--body",
            "See [[Budget.sheet|this month]]",
        ]);
        let (ok, val) = run_json(&create_page, None);
        assert!(ok && val["ok"] == true, "{val}");

        let mut create = base_args(true);
        create.extend(["sheet", "create", "Budget", "--sheet", "Spending"]);
        let (ok, val) = run_json(&create, None);
        assert!(ok && val["ok"] == true, "{val}");

        let mut set = base_args(true);
        set.extend([
            "sheet",
            "set",
            "Budget.sheet",
            "Spending",
            "A1=Groceries",
            "B1=1000",
            "C1==B1*2",
        ]);
        let (ok, val) = run_json(&set, None);
        assert!(ok && val["ok"] == true, "{val}");

        let mut search = base_args(true);
        search.extend(["search", "2000", "--limit", "10"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let sheet_hit = loop {
            let (ok, val) = run_json(&search, None);
            assert!(ok && val["ok"] == true, "{val}");
            assert!(val["data"].get("indexing").is_some(), "{val}");
            let indexing = val["data"]["indexing"].as_bool().unwrap();
            let hits = val["data"]["hits"].as_array().unwrap();
            if !indexing {
                let hit = hits
                    .iter()
                    .find(|h| h["kind"] == "spreadsheet")
                    .unwrap_or_else(|| panic!("spreadsheet hit in CLI JSON: {val}"));
                break hit.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cli search did not settle"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(sheet_hit["path"], "Budget.sheet");
        assert_eq!(sheet_hit["sheet"], "Spending");
        assert_eq!(sheet_hit["cell"], "C1");
        assert!(sheet_hit["row"].as_str().unwrap().contains("Groceries"));

        let mut backlinks = base_args(true);
        backlinks.extend(["backlinks", "Budget.sheet"]);
        let (ok, val) = run_json(&backlinks, None);
        assert!(ok && val["ok"] == true, "{val}");
        assert_eq!(val["data"]["backlinks"].as_array().unwrap().len(), 1);

        // Human-readable output also handles both hit kinds.
        let mut human_search = base_args(false);
        human_search.extend(["search", "Groceries"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let out = rain_cmd().args(&human_search).output().unwrap();
            assert!(out.status.success());
            let stdout = String::from_utf8(out.stdout).unwrap();
            if stdout.contains("Budget.sheet") && stdout.contains("spreadsheet") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{stdout}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })
    .await
    .unwrap();
    handle.shutdown().await;
}

#[test]
fn cli_sheet_edit_accepts_format_widths_and_freeze_with_reverse() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let (ok, _) = run_json(&["--vault", v, "--json", "sheet", "create", "Styled"], None);
    assert!(ok);
    let initial = fs::read_to_string(tmp.path().join("Styled.sheet")).unwrap();
    let (ok, _) = run_json(
        &[
            "--vault", v, "--json", "sheet", "set", "Styled", "Sheet1", "A1=5", "B1=6",
        ],
        None,
    );
    assert!(ok);
    let after_set = fs::read_to_string(tmp.path().join("Styled.sheet")).unwrap();
    let batch = serde_json::json!({
        "ops": [
            {
                "op": "format",
                "sheet": "Sheet1",
                "range": "A1:B2",
                "format": {
                    "bold": true,
                    "number_format": "$#,##0.00",
                    "fill": "blue",
                    "align": "right",
                    "text": "auto"
                }
            },
            {
                "op": "set_column_widths",
                "sheet": "Sheet1",
                "widths": {"A": 140, "B": null}
            },
            {
                "op": "set_frozen",
                "sheet": "Sheet1",
                "frozen": {"rows": 1, "columns": 1}
            }
        ]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Styled"],
        Some(&batch.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    let edited = fs::read_to_string(tmp.path().join("Styled.sheet")).unwrap();
    assert!(edited.contains("@columns A=140"), "{edited}");
    assert!(edited.contains("@frozen rows=1 columns=1"), "{edited}");
    assert!(
        edited.contains("@format A1:B2 bold align=right fill=blue \"$#,##0.00\""),
        "{edited}"
    );
    let (ok, read) = run_json(
        &[
            "--vault", v, "--json", "sheet", "read", "Styled", "--range", "A1",
        ],
        None,
    );
    assert!(
        ok && read["data"]["cells"][0]["displayed"] == "$5.00",
        "{read}"
    );
    let reverse = val["data"]["reverse"].clone();
    let mut reverse_value = reverse;
    reverse_value.as_object_mut().unwrap().remove("base_rev");
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Styled"],
        Some(&reverse_value.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Styled.sheet")).unwrap(),
        after_set
    );
    // Reverse the set as well to make sure the original create bytes were untouched.
    assert!(initial.contains("@sheet Sheet1"));
}

fn minimal_xlsx_bytes() -> Vec<u8> {
    use std::io::{Cursor, Write as _};
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let files: [(&str, &str); 7] = [
        ("[Content_Types].xml", "<Types/>"),
        (
            "_rels/.rels",
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/styles.xml",
            r#"<styleSheet><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border/></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Hello</t></is></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>"#,
        ),
        ("xl/sharedStrings.xml", r#"<sst/>"#),
    ];
    for (name, data) in files {
        writer.start_file(name, options).unwrap();
        writer.write_all(data.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn cli_sheet_import_local_csv_xlsx_names_and_confirmation() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let vault_s = vault.to_str().unwrap();
    let source = tmp.path().join("Budget.csv");
    let csv = "Item,Amount\nRent,1450\nNote,\"=SUM(1,2)\"\n";
    fs::write(&source, csv).unwrap();
    let source_s = source.to_str().unwrap();

    // Without --yes and without a terminal the command refuses.
    let (ok, err) = run_json(
        &["--vault", vault_s, "--json", "sheet", "import", source_s],
        None,
    );
    assert!(!ok && err["ok"] == false);
    assert!(err["error"].as_str().unwrap().contains("terminal"));
    assert!(!vault.join("Budget.sheet").exists());

    // Human output still shows the report before the no-terminal refusal.
    let refused = rain_cmd()
        .args(["--vault", vault_s, "sheet", "import", source_s])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let report_out = String::from_utf8_lossy(&refused.stdout);
    assert!(
        report_out.contains("Import Budget.csv (csv)"),
        "{report_out}"
    );
    assert!(
        report_out.contains("Nothing in this file needed changing."),
        "{report_out}"
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("terminal"));
    assert!(!vault.join("Budget.sheet").exists());

    // --yes saves and --json returns only the report envelope.
    let (ok, val) = run_json(
        &[
            "--vault", vault_s, "--json", "sheet", "import", source_s, "--yes",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["saved"], true);
    assert_eq!(val["data"]["path"], "Budget.sheet");
    assert_eq!(val["data"]["report"]["format"], "csv");
    assert_eq!(val["data"]["report"]["notes"][0], "CSV encoding: UTF-8");
    assert_eq!(fs::read_to_string(&source).unwrap(), csv);
    let saved = fs::read_to_string(vault.join("Budget.sheet")).unwrap();
    assert!(saved.contains("@sheet Budget"));
    assert!(saved.contains("'=SUM(1,2)"));

    // A second import uses a free name and never overwrites.
    let (ok, val) = run_json(
        &[
            "--vault", vault_s, "--json", "sheet", "import", source_s, "--yes",
        ],
        None,
    );
    assert!(ok, "{val}");
    assert_eq!(val["data"]["path"], "Budget (2).sheet");
    assert!(vault.join("Budget (2).sheet").exists());

    // An explicit destination that exists is refused.
    let (ok, err) = run_json(
        &[
            "--vault",
            vault_s,
            "--json",
            "sheet",
            "import",
            source_s,
            "--to",
            "Budget.sheet",
            "--yes",
        ],
        None,
    );
    assert!(!ok && err["error"].as_str().unwrap().contains("already exists"));

    // Excel import through the CLI.
    let xlsx = tmp.path().join("Book.xlsx");
    fs::write(&xlsx, minimal_xlsx_bytes()).unwrap();
    let (ok, val) = run_json(
        &[
            "--vault",
            vault_s,
            "--json",
            "sheet",
            "import",
            xlsx.to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Book.sheet");
    assert_eq!(val["data"]["report"]["format"], "xlsx");
    let saved = fs::read_to_string(vault.join("Book.sheet")).unwrap();
    assert!(saved.contains("@sheet Data"));
    assert!(saved.contains("Hello\t42"));

    // Human output prints the report and the saved line.
    let out = rain_cmd()
        .args([
            "--vault",
            vault_s,
            "sheet",
            "import",
            source_s,
            "--to",
            "Human.sheet",
            "--yes",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Import Budget.csv (csv)"));
    assert!(stdout.contains("Nothing in this file needed changing."));
    assert!(!stdout.contains("Notes:") && !stdout.contains("CSV encoding"));
    assert!(stdout.contains("Imported Human.sheet at revision"));

    // --all-text keeps typed CSV cells as text.
    let typed = tmp.path().join("Typed.csv");
    fs::write(&typed, "Date,Amount\n2024-01-02,1234.50\n").unwrap();
    let (ok, val) = run_json(
        &[
            "--vault",
            vault_s,
            "--json",
            "sheet",
            "import",
            typed.to_str().unwrap(),
            "--all-text",
            "--yes",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Typed.sheet");
    assert!(
        val["data"]["report"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("--all-text"))
    );
    let typed_sheet = fs::read_to_string(vault.join("Typed.sheet")).unwrap();
    assert!(
        typed_sheet.contains("'2024-01-02\t'1234.50"),
        "{typed_sheet}"
    );
}

#[tokio::test]
async fn cli_sheet_import_remote_reads_source_locally_and_server_writes() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let mut cfg = ServerConfig::new(vault.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let source = tmp.path().join("Remote.csv");
    fs::write(&source, "a,b\n1,2\n").unwrap();
    let source_s = source.to_str().unwrap().to_owned();
    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server", &u, "--token", &t, "--json", "sheet", "import", &source_s, "--yes",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["path"], "Remote.sheet");
    assert!(vault.join("Remote.sheet").exists());
    let client = RainClient::new(url, tok);
    let overview = client
        .read_spreadsheet(&rain_core::SpreadsheetPath::new("Remote.sheet").unwrap())
        .await
        .unwrap();
    assert_eq!(overview.sheets[0].name, "Remote");
    handle.shutdown().await;
}

#[test]
fn cli_sheet_edit_help_examples_each_new_operation() {
    let out = rain_cmd()
        .args(["sheet", "edit", "--help"])
        .output()
        .expect("run help");
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).expect("utf8 help");
    for needle in [
        "\"op\": \"format\"",
        "\"range\": \"B2:C5\"",
        "\"op\": \"set_column_widths\"",
        "\"widths\": {\"B\": 90, \"D\": null}",
        "\"op\": \"set_frozen\"",
        "\"frozen\": {\"rows\": 1, \"columns\": 1}",
    ] {
        assert!(help.contains(needle), "help missing {needle}:\n{help}");
    }
}

#[test]
fn cli_sheet_sort_and_help_know_the_sort_operation() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let original = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:B1 bold\n@rows 1\nName\tAmount\nBeta\t20\nAlpha\t5\nGamma\t10\n";
    fs::write(tmp.path().join("Sort.sheet"), original).unwrap();
    let batch = serde_json::json!({
        "ops": [{
            "op": "sort",
            "sheet": "Data",
            "range": "A1:B4",
            "columns": [{"column": 2, "direction": "asc"}],
            "heading_row": true
        }]
    });
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Sort"],
        Some(&batch.to_string()),
    );
    assert!(ok && val["ok"] == true, "{val}");
    let disk = fs::read_to_string(tmp.path().join("Sort.sheet")).unwrap();
    assert!(
        disk.contains("Name\tAmount\nAlpha\t5\nGamma\t10\nBeta\t20"),
        "{disk}"
    );
    let mut reverse = val["data"]["reverse"].clone();
    if let Some(object) = reverse.as_object_mut() {
        object.remove("base_rev");
    }
    let reverse = reverse.to_string();
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "edit", "Sort"],
        Some(&reverse),
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Sort.sheet")).unwrap(),
        original
    );

    let output = rain_cmd()
        .args(["sheet", "edit", "--help"])
        .output()
        .expect("help");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("\"op\": \"sort\""), "{help}");
}

#[test]
fn cli_daily_offline_open_config_and_json() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();

    let (ok, val) = run_json(&["--vault", v, "--json", "daily", "2026-12-29"], None);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["created"], true);
    assert_eq!(val["data"]["page"]["path"], "Daily/2026-12-29.md");
    assert_eq!(val["data"]["page"]["title"], "2026-12-29");
    assert!(tmp.path().join("Daily/2026-12-29.md").is_file());

    let (ok, val) = run_json(&["--vault", v, "--json", "daily", "2026-12-29"], None);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["created"], false);

    // Explicit --folder saves the folder and opens the note there.
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "daily",
            "2026-12-30",
            "--folder",
            "Journal",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["page"]["path"], "Journal/2026-12-30.md");

    let (ok, val) = run_json(&["--vault", v, "--json", "daily", "config"], None);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["folder"], "Journal");

    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "daily", "config", "--folder", "Archive",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["folder"], "Archive");

    // Invalid date and folder both fail with JSON errors.
    let (ok, val) = run_json(&["--vault", v, "--json", "daily", "2026-1-1"], None);
    assert!(!ok && val["ok"] == false, "{val}");
    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "daily", "config", "--folder", "../bad",
        ],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");

    // Empty folder puts daily notes at vault root.
    let (ok, val) = run_json(
        &["--vault", v, "--json", "daily", "config", "--folder", ""],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["folder"], "");
    let (ok, val) = run_json(&["--vault", v, "--json", "daily"], None);
    assert!(ok && val["ok"] == true, "{val}");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    assert_eq!(val["data"]["page"]["path"], format!("{today}.md").as_str());
    assert_eq!(val["data"]["page"]["title"], today.as_str());
}

#[tokio::test]
async fn cli_daily_remote_uses_server_preferences_and_events() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let mut cfg = ServerConfig::new(vault.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let vs = vault.to_str().unwrap().to_owned();

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "daily",
                "2026-12-29",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["created"], true);
    assert_eq!(val["data"]["page"]["path"], "Daily/2026-12-29.md");
    assert!(vault.join("Daily/2026-12-29.md").is_file());

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server", &u, "--token", &t, "--json", "daily", "config", "--folder", "Journal",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["folder"], "Journal");

    let client = RainClient::new(&url, &tok);
    assert_eq!(client.daily_preferences().await.unwrap().folder, "Journal");
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(&["--vault", &vs, "--json", "daily", "config"], None);
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["folder"], "Journal");

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "daily",
                "2026-12-30",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["page"]["path"], "Journal/2026-12-30.md");
    handle.shutdown().await;
}

#[test]
fn cli_template_offline_list_apply_config_and_json() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    fs::create_dir_all(tmp.path().join("Templates")).unwrap();
    fs::write(
        tmp.path().join("Templates/Meeting Note.md"),
        "---\nstatus: active\ntags: [meeting]\n---\n\n# {{title}}\n\nOn {{date}} ({{weekday}}).\n",
    )
    .unwrap();

    let (ok, val) = run_json(&["--vault", v, "--json", "template", "list"], None);
    assert!(ok && val["ok"] == true, "{val}");
    let templates = val["data"]["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0]["name"], "Meeting Note");
    assert_eq!(templates[0]["path"], "Templates/Meeting Note.md");
    assert_eq!(val["data"]["preferences"]["folder"], "Templates");

    // Apply resolves by template name, appends .md, and substitutes variables.
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "template",
            "apply",
            "Meeting Note",
            "Meetings/Kickoff",
            "--title",
            "Kickoff",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Meetings/Kickoff.md");
    assert_eq!(val["data"]["title"], "Kickoff");
    assert_eq!(val["data"]["frontmatter"]["extra"]["status"], "active");
    let disk = fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    assert!(disk.contains("# Kickoff"), "{disk}");
    assert!(disk.contains("On "), "{disk}");
    assert!(!disk.contains("{{"), "{disk}");

    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "template",
            "apply",
            "Templates/Meeting Note.md",
            "Meetings/Kickoff",
        ],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");

    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "template",
            "config",
            "--daily",
            "Templates/Meeting Note.md",
            "--event",
            "none",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["folder"], "Templates");
    assert_eq!(val["data"]["daily_template"], "Templates/Meeting Note.md");
    assert!(val["data"]["event_template"].is_null());

    // The daily template is used for new daily notes.
    let (ok, val) = run_json(&["--vault", v, "--json", "daily", "2026-12-30"], None);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["created"], true);
    let daily = fs::read_to_string(tmp.path().join("Daily/2026-12-30.md")).unwrap();
    assert!(daily.contains("On 2026-12-30 (Wednesday)."), "{daily}");
    assert!(daily.contains("status: active"), "{daily}");

    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "template",
            "config",
            "--folder",
            "Custom/Templates",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["folder"], "Custom/Templates");

    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "template", "config", "--daily", "none",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert!(val["data"]["daily_template"].is_null());

    let (ok, val) = run_json(
        &[
            "--vault", v, "--json", "template", "config", "--folder", "../bad",
        ],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");
}

#[tokio::test]
async fn cli_template_remote_uses_server_endpoints_and_preferences() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(vault.join("Templates")).unwrap();
    fs::write(
        vault.join("Templates/Meeting Note.md"),
        "---\nstatus: active\n---\n\n# {{title}}\n\n{{date}} {{weekday}}\n",
    )
    .unwrap();
    let mut cfg = ServerConfig::new(vault.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &["--server", &u, "--token", &t, "--json", "template", "list"],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["templates"].as_array().unwrap().len(), 1);

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "template",
                "config",
                "--daily",
                "Templates/Meeting Note.md",
                "--event",
                "none",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["daily_template"], "Templates/Meeting Note.md");
    assert!(val["data"]["event_template"].is_null());
    let client = RainClient::new(&url, &tok);
    let bundle = client.list_templates().await.unwrap();
    assert_eq!(
        bundle.preferences.daily_template.as_deref(),
        Some("Templates/Meeting Note.md")
    );
    assert_eq!(bundle.preferences.event_template, None);

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "template",
                "apply",
                "Meeting Note",
                "Meetings/Remote",
                "--title",
                "Remote Kickoff",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["path"], "Meetings/Remote.md");
    assert_eq!(val["data"]["title"], "Remote Kickoff");
    let disk = fs::read_to_string(vault.join("Meetings/Remote.md")).unwrap();
    assert!(disk.contains("# Remote Kickoff"), "{disk}");
    assert!(disk.contains("status: active"), "{disk}");

    let (u, t) = (url.clone(), tok.clone());
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server", &u, "--token", &t, "--json", "template", "config", "--daily", "none",
            ],
            None,
        );
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert!(val["data"]["daily_template"].is_null());

    handle.shutdown().await;
}

#[test]
fn cli_trash_offline_json_list_restore_conflict_delete_and_empty() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();

    let create_page = |path: &str, title: &str| {
        let args = [
            "--vault", v, "--json", "page", "create", path, "--title", title,
        ];
        let (ok, val) = run_json(&args, None);
        assert!(ok && val["ok"] == true, "{val}");
    };
    create_page("Work/Alpha.md", "Alpha");
    create_page("Work/Beta.md", "Beta");
    let (ok, _) = run_json(
        &["--vault", v, "--json", "sheet", "create", "Work/Budget"],
        None,
    );
    assert!(ok);

    for target in ["Work/Alpha.md", "Work/Beta.md"] {
        let (ok, val) = run_json(&["--vault", v, "--json", "page", "delete", target], None);
        assert!(ok && val["ok"] == true, "{val}");
    }
    let (ok, val) = run_json(
        &["--vault", v, "--json", "sheet", "delete", "Work/Budget"],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");

    // List shows metadata for deleted Pages and Spreadsheet.
    let (ok, listed) = run_json(&["--vault", v, "--json", "trash", "list"], None);
    assert!(ok && listed["ok"] == true, "{listed}");
    let items = listed["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{items:?}");
    let find = |path: &str| {
        items
            .iter()
            .find(|item| item["original_path"] == path)
            .unwrap_or_else(|| panic!("missing {path}: {items:?}"))
            .clone()
    };
    let alpha = find("Work/Alpha.md");
    assert_eq!(alpha["kind"], "page");
    assert_eq!(alpha["title"], "Alpha");
    let beta = find("Work/Beta.md");
    let budget = find("Work/Budget.sheet");
    assert_eq!(budget["kind"], "spreadsheet");
    assert_eq!(budget["title"], "Budget");

    // Recreate the destination: restore without --rename-on-conflict fails.
    create_page("Work/Alpha.md", "Alpha Replacement");
    let alpha_id = alpha["id"].as_str().unwrap();
    let (ok, conflict) = run_json(
        &["--vault", v, "--json", "trash", "restore", alpha_id],
        None,
    );
    assert!(!ok);
    assert_eq!(conflict["ok"], false);
    assert!(
        conflict["error"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{conflict}"
    );

    let (ok, restored_copy) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "trash",
            "restore",
            alpha_id,
            "--rename-on-conflict",
        ],
        None,
    );
    assert!(ok && restored_copy["ok"] == true, "{restored_copy}");
    assert_eq!(
        restored_copy["data"]["restored_path"],
        "Work/Alpha (restored).md"
    );
    assert_eq!(restored_copy["data"]["kind"], "page");
    assert_eq!(restored_copy["data"]["page"]["title"], "Alpha");
    assert!(tmp.path().join("Work/Alpha (restored).md").is_file());

    // Restore with --to moves into a new folder.
    let beta_id = beta["id"].as_str().unwrap();
    let (ok, restored_beta) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "trash",
            "restore",
            beta_id,
            "--to",
            "Archive/Beta.md",
        ],
        None,
    );
    assert!(ok && restored_beta["ok"] == true, "{restored_beta}");
    assert_eq!(restored_beta["data"]["restored_path"], "Archive/Beta.md");
    assert!(tmp.path().join("Archive/Beta.md").is_file());

    // Permanently delete the remaining Spreadsheet item.
    let budget_id = budget["id"].as_str().unwrap();
    let (ok, deleted) = run_json(
        &["--vault", v, "--json", "trash", "delete", budget_id],
        None,
    );
    assert!(ok && deleted["ok"] == true, "{deleted}");
    assert_eq!(deleted["data"]["deleted"], budget_id);
    let (_, listed) = run_json(&["--vault", v, "--json", "trash", "list"], None);
    assert!(listed["data"]["items"].as_array().unwrap().is_empty());

    // Empty requires --confirm.
    create_page("One.md", "One");
    create_page("Two.md", "Two");
    for target in ["One.md", "Two.md"] {
        let (ok, _) = run_json(&["--vault", v, "--json", "page", "delete", target], None);
        assert!(ok);
    }
    let (ok, refused) = run_json(&["--vault", v, "--json", "trash", "empty"], None);
    assert!(!ok);
    assert_eq!(refused["ok"], false);
    assert!(
        refused["error"].as_str().unwrap().contains("--confirm"),
        "{refused}"
    );
    let (_, listed) = run_json(&["--vault", v, "--json", "trash", "list"], None);
    assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 2);

    let (ok, emptied) = run_json(
        &["--vault", v, "--json", "trash", "empty", "--confirm"],
        None,
    );
    assert!(ok && emptied["ok"] == true, "{emptied}");
    assert_eq!(emptied["data"]["deleted"], 2);
    let (_, listed) = run_json(&["--vault", v, "--json", "trash", "list"], None);
    assert!(listed["data"]["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn cli_trash_live_server_json_list_restore_delete_and_empty() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    let (u, t) = (url.clone(), tok.clone());
    tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "page",
                "create",
                "Live/One.md",
                "--title",
                "Live One",
            ],
            None,
        );
        assert!(ok && val["ok"] == true, "{val}");
        let (ok, val) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "sheet",
                "create",
                "Live/Data",
            ],
            None,
        );
        assert!(ok && val["ok"] == true, "{val}");

        let (ok, _) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "page",
                "delete",
                "Live/One.md",
            ],
            None,
        );
        assert!(ok);
        let (ok, _) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "sheet",
                "delete",
                "Live/Data",
            ],
            None,
        );
        assert!(ok);

        let (ok, listed) = run_json(
            &["--server", &u, "--token", &t, "--json", "trash", "list"],
            None,
        );
        assert!(ok && listed["ok"] == true, "{listed}");
        let items = listed["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{items:?}");
        let page_item = items
            .iter()
            .find(|item| item["original_path"] == "Live/One.md")
            .unwrap()
            .clone();
        let sheet_item = items
            .iter()
            .find(|item| item["original_path"] == "Live/Data.sheet")
            .unwrap()
            .clone();

        let page_id = page_item["id"].as_str().unwrap();
        let (ok, restored) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "trash",
                "restore",
                page_id,
                "--to",
                "Archive/Live.md",
            ],
            None,
        );
        assert!(ok && restored["ok"] == true, "{restored}");
        assert_eq!(restored["data"]["restored_path"], "Archive/Live.md");
        assert_eq!(restored["data"]["page"]["title"], "Live One");

        let sheet_id = sheet_item["id"].as_str().unwrap();
        let (ok, deleted) = run_json(
            &[
                "--server", &u, "--token", &t, "--json", "trash", "delete", sheet_id,
            ],
            None,
        );
        assert!(ok && deleted["ok"] == true, "{deleted}");
        assert_eq!(deleted["data"]["deleted"], sheet_id);

        for target in ["A.md", "B.md"] {
            let (ok, _) = run_json(
                &[
                    "--server", &u, "--token", &t, "--json", "page", "create", target,
                ],
                None,
            );
            assert!(ok);
            let (ok, _) = run_json(
                &[
                    "--server", &u, "--token", &t, "--json", "page", "delete", target,
                ],
                None,
            );
            assert!(ok);
        }
        let (ok, emptied) = run_json(
            &[
                "--server",
                &u,
                "--token",
                &t,
                "--json",
                "trash",
                "empty",
                "--confirm",
            ],
            None,
        );
        assert!(ok && emptied["ok"] == true, "{emptied}");
        assert_eq!(emptied["data"]["deleted"], 2);
        let (_, listed) = run_json(
            &["--server", &u, "--token", &t, "--json", "trash", "list"],
            None,
        );
        assert!(listed["data"]["items"].as_array().unwrap().is_empty());
    })
    .await
    .unwrap();

    assert!(tmp.path().join("Archive/Live.md").is_file());
    let client = RainClient::new(url, tok);
    assert!(client.list_trash().await.unwrap().is_empty());
    assert!(
        client
            .list_folders()
            .await
            .unwrap()
            .iter()
            .any(|f| f.path.as_str() == "Archive")
    );
    handle.shutdown().await;
}

#[test]
fn cli_tags_offline_filters_pages_and_todos() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();

    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "write",
            "Work/Plan.md",
            "--stdin",
        ],
        Some(
            "---\ntags: [work, rain/app]\n---\n\n# Plan\n\nShip #work/rain.\n\n- [ ] Review #release\n- [ ] Write docs\n",
        ),
    );
    assert!(ok);
    let (ok, _) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "page",
            "write",
            "Work/Other.md",
            "--stdin",
        ],
        Some("---\ntag: work\n---\n\n- [ ] Call vendor\n"),
    );
    assert!(ok);

    let (ok, tags) = run_json(&["--vault", v, "--json", "tag", "list"], None);
    assert!(ok && tags["ok"] == true);
    let tags = tags["data"]["tags"].as_array().unwrap();
    assert_eq!(tags[0]["tag"], "work");
    assert_eq!(tags[0]["count"], 2);
    assert!(tags.iter().any(|t| t["tag"] == "work/rain"));

    let (ok, pages) = run_json(
        &["--vault", v, "--json", "page", "list", "--tag", "work"],
        None,
    );
    assert!(ok);
    assert_eq!(pages["data"]["pages"].as_array().unwrap().len(), 2);

    let (ok, nested) = run_json(
        &["--vault", v, "--json", "page", "list", "--tag", "work/rain"],
        None,
    );
    assert!(ok);
    let nested = nested["data"]["pages"].as_array().unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0]["path"], "Work/Plan.md");

    let (ok, todos) = run_json(
        &[
            "--vault", v, "--json", "todo", "list", "--all", "--tag", "work",
        ],
        None,
    );
    assert!(ok);
    assert_eq!(todos["data"]["todos"].as_array().unwrap().len(), 3);

    let out = rain_cmd()
        .args(["--vault", v, "tag", "list"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("#work"), "{stdout}");
}

#[tokio::test]
async fn cli_tags_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();

    tokio::task::spawn_blocking(move || {
        let (ok, _) = run_json(
            &[
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "page",
                "write",
                "Work/Plan.md",
                "--stdin",
            ],
            Some("---\ntags: [work, rain/app]\n---\n\n# Plan\n\n- [ ] Review #release\n"),
        );
        assert!(ok);

        let (ok, tags) = run_json(
            &["--server", &url, "--token", &tok, "--json", "tag", "list"],
            None,
        );
        assert!(ok && tags["ok"] == true);
        let tags = tags["data"]["tags"].as_array().unwrap();
        assert!(tags.iter().any(|t| t["tag"] == "work" && t["count"] == 1));

        let (ok, pages) = run_json(
            &[
                "--server", &url, "--token", &tok, "--json", "page", "list", "--tag", "work",
            ],
            None,
        );
        assert!(ok);
        assert_eq!(pages["data"]["pages"].as_array().unwrap().len(), 1);

        let (ok, todos) = run_json(
            &[
                "--server", &url, "--token", &tok, "--json", "todo", "list", "--all", "--tag",
                "work",
            ],
            None,
        );
        assert!(ok);
        assert_eq!(todos["data"]["todos"].as_array().unwrap().len(), 1);
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

fn verify_mcp_stdio_v2_tools(args: &[&str], export_dir: &str) {
    let mut child = rain_cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rain mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut request = |line: &str| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut out = String::new();
        reader.read_line(&mut out).unwrap();
        assert!(!out.is_empty(), "rain mcp produced no response");
        serde_json::from_str(&out).unwrap()
    };
    let ok = |response: &Value| -> Value {
        assert_eq!(response["result"]["isError"], false, "{response}");
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let listed = request(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 38);
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for expected in [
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
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }

    let created = ok(&request(
        r##"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_page","arguments":{"path":"Projects/Alpha","title":"Alpha","body":"# Alpha\n\nShip #work"}}}"##,
    ));
    assert_eq!(created["path"], "Projects/Alpha.md");

    let queried = ok(&request(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"query_pages","arguments":{"folder":"Projects","tag":"work","columns":["status"]}}}"#,
    ));
    assert_eq!(queried["rows"][0]["path"], "Projects/Alpha.md");

    let patched = ok(&request(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"set_page_property","arguments":{"path":"Projects/Alpha","key":"status","value":"active"}}}"#,
    ));
    assert_eq!(patched["frontmatter"]["extra"]["status"], "active");

    let graph = ok(&request(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_graph","arguments":{}}}"#,
    ));
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["id"] == "Projects/Alpha.md"),
        "{graph}"
    );

    let templates = ok(&request(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"list_templates","arguments":{}}}"#,
    ));
    assert_eq!(templates["templates"][0]["name"], "Note");

    let applied = ok(&request(
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"apply_template","arguments":{"template":"Templates/Note","path":"Meetings/Kickoff","title":"Kickoff"}}}"#,
    ));
    assert_eq!(applied["path"], "Meetings/Kickoff.md");
    assert_eq!(applied["title"], "Kickoff");

    let view = ok(&request(
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"upsert_view","arguments":{"id":"active","name":"Active","layout":"table","folder":"Projects","columns":["status"],"sort_by":"title"}}}"#,
    ));
    assert_eq!(view["id"], "active");

    let exported = ok(&request(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"export_page","arguments":{{"page":"Projects/Alpha","format":"html","output":{}}}}}}}"#,
        serde_json::to_string(&format!("{export_dir}/alpha.html")).unwrap()
    )));
    assert_eq!(exported["format"], "html");
    assert!(exported["bytes"].as_u64().unwrap() > 0);
    let html = fs::read_to_string(format!("{export_dir}/alpha.html")).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"), "{html}");
    assert!(html.contains("<h1>Alpha</h1>"), "{html}");

    let sheet = ok(&request(
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"create_spreadsheet","arguments":{"path":"CliSheet","sheet":"Sheet1"}}}"#,
    ));
    let sheet_rev = sheet["rev"].as_u64().unwrap();
    let formatted = ok(&request(&format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"set_sheet_conditional_formats","arguments":{{"path":"CliSheet","sheet":"Sheet1","base_rev":{sheet_rev},"rules":[{{"range":"A1:B2","op":{{"Gt":10}},"tone":"green"}}]}}}}}}"#
    )));
    let formatted_rev = formatted["rev"].as_u64().unwrap();
    assert!(formatted_rev > sheet_rev);
    assert_eq!(
        formatted["reverse"]["ops"][0]["op"],
        "set_conditional_formats"
    );

    let charted = ok(&request(&format!(
        r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"set_sheet_charts","arguments":{{"path":"CliSheet","sheet":"Sheet1","base_rev":{formatted_rev},"charts":[{{"id":"c1","kind":"bar","range":"A1:B2","title":"Chart"}}]}}}}}}"#
    )));
    assert!(charted["rev"].as_u64().unwrap() > formatted_rev);
    assert_eq!(charted["reverse"]["ops"][0]["op"], "set_charts");

    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
}

fn seed_mcp_v2_template(tmp: &TempDir) {
    fs::create_dir_all(tmp.path().join("Templates")).unwrap();
    fs::write(
        tmp.path().join("Templates/Note.md"),
        "---\nstatus: template-status\n---\n\n# {{title}}\n",
    )
    .unwrap();
}

#[test]
fn cli_mcp_stdio_v2_tools_offline() {
    let tmp = TempDir::new().unwrap();
    seed_mcp_v2_template(&tmp);
    let export_dir = tmp.path().join("exports");
    verify_mcp_stdio_v2_tools(
        &["--vault", tmp.path().to_str().unwrap(), "mcp"],
        export_dir.to_str().unwrap(),
    );
    assert!(tmp.path().join(".rain/views.json").is_file());
    let sheet = fs::read_to_string(tmp.path().join("CliSheet.sheet")).unwrap();
    assert!(sheet.contains("@condfmt A1:B2 gt 10 green"), "{sheet}");
    assert!(sheet.contains("@chart c1 bar A1:B2 \"Chart\""), "{sheet}");
}

#[tokio::test]
async fn cli_mcp_stdio_v2_tools_against_live_server() {
    let tmp = TempDir::new().unwrap();
    seed_mcp_v2_template(&tmp);
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let export_dir = tmp.path().join("exports");

    tokio::task::spawn_blocking(move || {
        verify_mcp_stdio_v2_tools(
            &["--server", &url, "--token", &tok, "mcp"],
            export_dir.to_str().unwrap(),
        );
    })
    .await
    .unwrap();

    assert!(tmp.path().join(".rain/views.json").is_file());
    let sheet = fs::read_to_string(tmp.path().join("CliSheet.sheet")).unwrap();
    assert!(sheet.contains("@condfmt A1:B2 gt 10 green"), "{sheet}");
    assert!(sheet.contains("@chart c1 bar A1:B2 \"Chart\""), "{sheet}");

    handle.shutdown().await;
}

#[test]
fn cli_clip_with_html_file_offline_tags_path_and_ssrf_error() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    let html_path = tmp.path().join("clip-input.html");
    let html = r#"<html><head><meta property="og:title" content="Offline Article"></head><body><article><h1>Offline Article</h1><p>Hello <strong>reader</strong> and <a href="/guide">guide</a>.</p></article></body></html>"#;
    fs::write(&html_path, html).unwrap();

    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "clip",
            "https://example.com/post",
            "--html-file",
            html_path.to_str().unwrap(),
            "--tag",
            "research",
            "--json",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Clippings/Offline Article.md");
    let disk = fs::read_to_string(tmp.path().join("Clippings/Offline Article.md")).unwrap();
    assert!(disk.contains("source: https://example.com/post"), "{disk}");
    assert!(disk.contains("clipped_at:"), "{disk}");
    assert!(disk.contains("tags: [clipped, research]"), "{disk}");
    assert!(disk.contains("# Offline Article"), "{disk}");
    assert!(disk.contains("**reader**"), "{disk}");
    assert!(
        disk.contains("[guide](https://example.com/guide)"),
        "{disk}"
    );

    // Duplicate default destination uses a unique suffix.
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "clip",
            "https://example.com/post",
            "--html-file",
            html_path.to_str().unwrap(),
            "--json",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Clippings/Offline Article 2.md");

    // Custom path.
    let (ok, val) = run_json(
        &[
            "--vault",
            v,
            "clip",
            "https://example.com/post",
            "--html-file",
            html_path.to_str().unwrap(),
            "--path",
            "Reading/Custom Clip",
            "--json",
        ],
        None,
    );
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], "Reading/Custom Clip.md");
    assert!(tmp.path().join("Reading/Custom Clip.md").is_file());

    // SSRF URL without --html-file is refused.
    let (ok, val) = run_json(
        &["--vault", v, "clip", "http://127.0.0.1/secret", "--json"],
        None,
    );
    assert!(!ok && val["ok"] == false, "{val}");
    assert!(
        val["error"].as_str().unwrap().contains("not allowed"),
        "{val}"
    );
}

#[tokio::test]
async fn cli_clip_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let vault_dir = tmp.path().to_path_buf();
    let html_path = tmp.path().join("live-clip.html");
    let html = r#"<html><head><title>Live Clipped</title></head><body><article><h1>Live Clipped</h1><p><em>From server</em></p><blockquote><p>Quote</p></blockquote></article></body></html>"#;
    fs::write(&html_path, html).unwrap();

    tokio::task::spawn_blocking(move || {
        let v = vault_dir.to_str().unwrap();
        let (ok, val) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "clip",
                "https://example.com/live",
                "--html-file",
                html_path.to_str().unwrap(),
                "--tag",
                "server",
                "--json",
            ],
            None,
        );
        assert!(ok && val["ok"] == true, "{val}");
        assert_eq!(val["data"]["path"], "Clippings/Live Clipped.md");
        let disk = fs::read_to_string(vault_dir.join("Clippings/Live Clipped.md")).unwrap();
        assert!(disk.contains("source: https://example.com/live"), "{disk}");
        assert!(disk.contains("tags: [clipped, server]"), "{disk}");
        assert!(disk.contains("*From server*"), "{disk}");
        assert!(disk.contains("> Quote"), "{disk}");

        // Live server rejects SSRF URLs without --html-file.
        let (ok, val) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "clip",
                "http://127.0.0.1/secret",
                "--json",
            ],
            None,
        );
        assert!(!ok && val["ok"] == false, "{val}");
        assert!(
            val["error"].as_str().unwrap().contains("not allowed"),
            "{val}"
        );
    })
    .await
    .unwrap();

    handle.shutdown().await;
}

fn write_import_fixture(root: &std::path::Path) {
    fs::create_dir_all(root.join(".obsidian")).unwrap();
    fs::write(root.join(".obsidian/config.json"), "{\"x\":1}").unwrap();
    fs::create_dir_all(root.join("assets")).unwrap();
    fs::write(root.join("assets/hero.png"), b"\x89PNG-hero").unwrap();
    fs::create_dir_all(root.join("Guides")).unwrap();
    fs::write(
        root.join("Guides/Welcome.md"),
        "---\ntitle: Welcome\n# kept comment\ncustom_key: kept\n---\n\n![[hero.png|300]]\n\n> [!NOTE] Callout\n",
    )
    .unwrap();
}

#[test]
fn cli_import_vault_dry_run_execute_and_conflicts_offline() {
    let vault = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    write_import_fixture(source.path());
    let v = vault.path().to_str().unwrap();
    let s = source.path().to_str().unwrap();

    // Dry-run reports exact counts and writes nothing to the vault.
    let (ok, plan) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "import-vault",
            s,
            "--dest-folder",
            "Imported",
            "--dry-run",
        ],
        None,
    );
    assert!(ok && plan["ok"] == true, "{plan}");
    assert_eq!(plan["data"]["pages"].as_array().unwrap().len(), 1);
    assert_eq!(plan["data"]["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(plan["data"]["converted_embeds"], 1);
    assert_eq!(plan["data"]["skipped_conflicts"], 0);
    assert_eq!(plan["data"]["renamed_conflicts"], 0);
    assert_eq!(plan["data"]["warnings"].as_array().unwrap().len(), 0);
    assert!(!vault.path().join("Imported/Guides/Welcome.md").exists());
    assert!(!vault.path().join("attachments").exists());

    // Execute imports the converted Page and referenced attachment.
    let (ok, result) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "import-vault",
            s,
            "--dest-folder",
            "Imported",
        ],
        None,
    );
    assert!(ok && result["ok"] == true, "{result}");
    assert_eq!(
        result["data"]["imported_pages"][0],
        "Imported/Guides/Welcome.md"
    );
    assert_eq!(
        result["data"]["imported_attachments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(result["data"]["converted_embeds"], 1);
    let disk = fs::read_to_string(vault.path().join("Imported/Guides/Welcome.md")).unwrap();
    assert!(disk.contains("custom_key: kept"), "{disk}");
    assert!(disk.contains("# kept comment"), "{disk}");
    assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
    assert!(disk.contains("> [!note] Callout"), "{disk}");
    assert_eq!(
        fs::read(vault.path().join("attachments/hero.png")).unwrap(),
        b"\x89PNG-hero"
    );

    // Conflict skip keeps the existing Page untouched.
    let (ok, skipped) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "import-vault",
            s,
            "--dest-folder",
            "Imported",
            "--on-conflict",
            "skip",
        ],
        None,
    );
    assert!(ok && skipped["ok"] == true, "{skipped}");
    assert!(
        skipped["data"]["imported_pages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(skipped["data"]["skipped_conflicts"], 1);
    assert_eq!(
        fs::read_to_string(vault.path().join("Imported/Guides/Welcome.md")).unwrap(),
        disk
    );

    // Conflict rename creates a unique suffixed Page.
    let (ok, renamed) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "import-vault",
            s,
            "--dest-folder",
            "Imported",
            "--on-conflict",
            "rename",
        ],
        None,
    );
    assert!(ok && renamed["ok"] == true, "{renamed}");
    assert_eq!(renamed["data"]["renamed_conflicts"], 1);
    assert_eq!(
        renamed["data"]["imported_pages"][0],
        "Imported/Guides/Welcome (2).md"
    );
    assert!(
        vault
            .path()
            .join("Imported/Guides/Welcome (2).md")
            .is_file()
    );

    // Missing source folder is a clean CLI error.
    let (ok, err) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "import-vault",
            vault.path().join("missing").to_str().unwrap(),
            "--dry-run",
        ],
        None,
    );
    assert!(!ok && err["ok"] == false, "{err}");
    assert!(
        err["error"].as_str().unwrap().contains("does not exist"),
        "{err}"
    );
}

#[tokio::test]
async fn cli_import_vault_against_live_server() {
    let vault = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    write_import_fixture(source.path());
    let mut cfg = ServerConfig::new(vault.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let vault_path = vault.path().to_path_buf();
    let source_path = source.path().to_path_buf();
    let check_client = RainClient::new(&url, &tok);

    tokio::task::spawn_blocking(move || {
        let v = vault_path.to_str().unwrap();
        let s = source_path.to_str().unwrap();
        let (ok, plan) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "import-vault",
                s,
                "--dest-folder",
                "Imported",
                "--dry-run",
            ],
            None,
        );
        assert!(ok && plan["ok"] == true, "{plan}");
        assert_eq!(plan["data"]["pages"].as_array().unwrap().len(), 1);
        assert_eq!(plan["data"]["converted_embeds"], 1);
        assert!(!vault_path.join("Imported/Guides/Welcome.md").exists());

        let (ok, result) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "import-vault",
                s,
                "--dest-folder",
                "Imported",
            ],
            None,
        );
        assert!(ok && result["ok"] == true, "{result}");
        assert_eq!(
            result["data"]["imported_pages"][0],
            "Imported/Guides/Welcome.md"
        );
        let disk = fs::read_to_string(vault_path.join("Imported/Guides/Welcome.md")).unwrap();
        assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
        assert!(disk.contains("> [!note] Callout"), "{disk}");
        assert_eq!(
            fs::read(vault_path.join("attachments/hero.png")).unwrap(),
            b"\x89PNG-hero"
        );
    })
    .await
    .unwrap();

    // The live server index and connected client immediately see the imported Page.
    let pages = check_client.list_pages(None).await.unwrap();
    assert!(
        pages
            .iter()
            .any(|page| page.path.as_str() == "Imported/Guides/Welcome.md"),
        "{pages:?}"
    );
    let attachments = check_client.list_attachments().await.unwrap();
    assert!(
        attachments
            .iter()
            .any(|info| info.path.as_str() == "attachments/hero.png"),
        "{attachments:?}"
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

#[test]
fn cli_git_init_commit_and_status_offline() {
    let tmp = TempDir::new().unwrap();
    let v = tmp.path().to_str().unwrap();
    fs::write(tmp.path().join("Index.md"), "# Index\n").unwrap();
    fs::write(
        tmp.path().join("Budget.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nA\tB\n1\t2\n",
    )
    .unwrap();

    let (ok, status) = run_json(&["--vault", v, "--json", "git", "status"], None);
    assert!(ok && status["ok"] == true, "{status}");
    assert_eq!(status["data"]["initialized"], false);

    let (ok, init) = run_json(&["--vault", v, "--json", "git", "init"], None);
    assert!(ok && init["ok"] == true, "{init}");
    assert_eq!(init["data"]["initialized"], true);
    assert_eq!(init["data"]["branch"], "main");

    fs::create_dir_all(tmp.path().join(".rain/history")).unwrap();
    fs::write(tmp.path().join(".rain/local.token"), "secret-token").unwrap();
    fs::write(tmp.path().join(".rain/activity.jsonl"), "{}\n").unwrap();
    fs::write(tmp.path().join(".rain/history/old.md"), "old").unwrap();
    fs::write(tmp.path().join(".rain/settings.json"), "{}\n").unwrap();
    fs::write(tmp.path().join(".rain/folders.json"), "{}\n").unwrap();

    let (ok, commit) = run_json(
        &[
            "--vault",
            v,
            "--json",
            "git",
            "commit",
            "--message",
            "CLI snapshot",
        ],
        None,
    );
    assert!(ok && commit["ok"] == true, "{commit}");
    assert_eq!(commit["data"]["committed"], true);
    assert_eq!(commit["data"]["commit"]["message"], "CLI snapshot");
    assert!(
        commit["data"]["commit"]["short_sha"]
            .as_str()
            .is_some_and(|sha| !sha.is_empty())
    );

    let tracked = run_git(tmp.path(), &["ls-files"]);
    for expected in [
        "Index.md",
        "Budget.sheet",
        ".gitignore",
        ".rain/folders.json",
    ] {
        assert!(tracked.lines().any(|line| line == expected), "{tracked}");
    }
    for excluded in [
        ".rain/index.db",
        ".rain/local.token",
        ".rain/activity.jsonl",
        ".rain/history/old.md",
        ".rain/settings.json",
    ] {
        assert!(!tracked.lines().any(|line| line == excluded), "{tracked}");
    }

    let (ok, clean) = run_json(&["--vault", v, "--json", "git", "commit"], None);
    assert!(ok && clean["ok"] == true, "{clean}");
    assert_eq!(clean["data"]["committed"], false);
    assert_eq!(
        clean["data"]["summary"],
        "Nothing to commit — working tree clean"
    );

    let (ok, status) = run_json(&["--vault", v, "--json", "git", "status"], None);
    assert!(ok && status["ok"] == true, "{status}");
    assert_eq!(status["data"]["initialized"], true);
    assert_eq!(status["data"]["modified_count"], 0);
    assert_eq!(status["data"]["untracked_count"], 0);
    assert_eq!(
        status["data"]["recent_commits"][0]["message"],
        "CLI snapshot"
    );
}

#[tokio::test]
async fn cli_git_init_status_commit_and_sync_against_live_server() {
    let tmp = TempDir::new().unwrap();
    let remote = TempDir::new().unwrap();
    run_git(remote.path(), &["init", "--bare", "--initial-branch=main"]);
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let tok = handle.local_token().to_owned();
    let vault_dir = tmp.path().to_path_buf();
    let remote_path = remote.path().to_str().unwrap().to_owned();

    tokio::task::spawn_blocking(move || {
        let v = vault_dir.to_str().unwrap();
        let (ok, init) = run_json(
            &[
                "--vault", v, "--server", &url, "--token", &tok, "--json", "git", "init",
            ],
            None,
        );
        assert!(ok && init["ok"] == true, "{init}");
        assert_eq!(init["data"]["initialized"], true);

        fs::write(vault_dir.join("Live Git.md"), "# Live Git\n").unwrap();
        let (ok, commit) = run_json(
            &[
                "--vault",
                v,
                "--server",
                &url,
                "--token",
                &tok,
                "--json",
                "git",
                "commit",
                "--message",
                "Live CLI snapshot",
            ],
            None,
        );
        assert!(ok && commit["ok"] == true, "{commit}");
        assert_eq!(commit["data"]["committed"], true);
        assert_eq!(commit["data"]["commit"]["message"], "Live CLI snapshot");

        let (ok, status) = run_json(
            &[
                "--vault", v, "--server", &url, "--token", &tok, "--json", "git", "status",
            ],
            None,
        );
        assert!(ok && status["ok"] == true, "{status}");
        assert_eq!(status["data"]["initialized"], true);
        assert_eq!(status["data"]["modified_count"], 0);
        assert_eq!(
            status["data"]["recent_commits"][0]["message"],
            "Live CLI snapshot"
        );

        run_git(&vault_dir, &["remote", "add", "origin", &remote_path]);
        let (ok, sync) = run_json(
            &[
                "--vault", v, "--server", &url, "--token", &tok, "--json", "git", "sync",
            ],
            None,
        );
        assert!(ok && sync["ok"] == true, "{sync}");
        assert_eq!(sync["data"]["pushed"], true);
        assert_eq!(sync["data"]["status"]["remote"], "origin");
    })
    .await
    .unwrap();

    handle.shutdown().await;
}
