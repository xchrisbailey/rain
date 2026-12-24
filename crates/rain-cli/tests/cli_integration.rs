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
        18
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
