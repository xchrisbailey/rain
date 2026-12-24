use std::fs;
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;

use rain_server::{RainServer, ServerConfig};
use serde_json::Value;
use tempfile::TempDir;

fn rain_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rain"))
}

fn run_json(args: &[&str]) -> (bool, Value) {
    let output = rain_cmd()
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run rain");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    let parsed: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("bad json {stdout:?}: {e}"));
    (output.status.success(), parsed)
}

fn sample_sheet() -> &'static str {
    "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nItem\tAmount\nRent\t1450\nNote\t=SUM(B2:B2)\n"
}

fn sheet_with_two() -> &'static str {
    "# rain-spreadsheet 1\n\n@sheet One\n@rows 1\na\tb\n1\t2\n\n@sheet Two\n@rows 1\nx\n"
}

#[test]
fn cli_export_writes_xlsx_and_csv_locally_with_json_report() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("Budget.sheet"), sample_sheet()).unwrap();
    let vault_s = vault.to_str().unwrap();
    let xlsx = tmp.path().join("Budget.xlsx");

    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Budget",
        xlsx.to_str().unwrap(),
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["path"], xlsx.to_str().unwrap());
    assert_eq!(val["data"]["format"], "xlsx");
    assert_eq!(val["data"]["report"]["format"], "xlsx");
    assert_eq!(val["data"]["report"]["recalculate_on_load"], false);
    assert!(val["data"]["rev"].as_u64().is_some());
    let bytes = fs::read(&xlsx).unwrap();
    assert!(bytes.starts_with(b"PK"));
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    let mut xml = String::new();
    archive
        .by_name("xl/worksheets/sheet1.xml")
        .unwrap()
        .read_to_string(&mut xml)
        .unwrap();
    assert!(xml.contains("<v>1450</v>"), "{xml}");
    assert!(
        xml.contains("<v>1450</v></f>") || xml.contains("<f>SUM(B2:B2)</f><v>1450</v>"),
        "{xml}"
    );

    // CSV single sheet needs no --sheet and uses CRLF.
    let csv = tmp.path().join("Budget.csv");
    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Budget",
        csv.to_str().unwrap(),
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(val["data"]["report"]["format"], "csv");
    assert_eq!(val["data"]["report"]["sheet"], "Data");
    let text = fs::read_to_string(&csv).unwrap();
    assert_eq!(text, "Item,Amount\r\nRent,1450\r\nNote,1450\r\n");

    // Human output prints the path and report notes.
    let human = tmp.path().join("Human.xlsx");
    let out = rain_cmd()
        .args([
            "--vault",
            vault_s,
            "sheet",
            "export",
            "Budget",
            human.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Exported Budget to"), "{stdout}");
    assert!(stdout.contains("Notes:"), "{stdout}");
}

#[test]
fn cli_export_refuses_overwrite_and_vault_sheet_or_md_files() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("Budget.sheet"), sample_sheet()).unwrap();
    let vault_s = vault.to_str().unwrap();
    let xlsx = tmp.path().join("Budget.xlsx");
    fs::write(&xlsx, b"keep me").unwrap();

    let (ok, err) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Budget",
        xlsx.to_str().unwrap(),
    ]);
    assert!(!ok && err["ok"] == false);
    assert!(
        err["error"].as_str().unwrap().contains("already exists"),
        "{err}"
    );
    assert_eq!(fs::read(&xlsx).unwrap(), b"keep me");

    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Budget",
        xlsx.to_str().unwrap(),
        "--force",
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert!(fs::read(&xlsx).unwrap().starts_with(b"PK"));

    // Refuse .sheet and .md outputs inside the vault.
    for name in ["Out.sheet", "Out.md"] {
        let target = vault.join(name);
        let (ok, err) = run_json(&[
            "--vault",
            vault_s,
            "--json",
            "sheet",
            "export",
            "Budget",
            target.to_str().unwrap(),
        ]);
        assert!(!ok, "{name} should be refused");
        assert!(err["error"].as_str().unwrap().contains("refusing"), "{err}");
        assert!(!target.exists());
    }

    // A failed write leaves no temporary file behind.
    let dir_as_file = tmp.path().join("taken.xlsx");
    fs::create_dir_all(&dir_as_file).unwrap();
    let (ok, _) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Budget",
        dir_as_file.to_str().unwrap(),
        "--force",
    ]);
    assert!(!ok);
    let leftovers: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".rain-export-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn cli_export_csv_requires_sheet_when_several() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("Two.sheet"), sheet_with_two()).unwrap();
    let vault_s = vault.to_str().unwrap();
    let csv = tmp.path().join("Two.csv");
    let (ok, err) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Two",
        csv.to_str().unwrap(),
    ]);
    assert!(!ok);
    assert!(err["error"].as_str().unwrap().contains("--sheet"), "{err}");
    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Two",
        csv.to_str().unwrap(),
        "--sheet",
        "One",
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(fs::read_to_string(&csv).unwrap(), "a,b\r\n1,2\r\n");
}

#[tokio::test]
async fn cli_export_remote_writes_file_locally() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("Remote.sheet"), sample_sheet()).unwrap();
    fs::write(
        vault.join("RemoteCsv.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n+1 555 0100\t-\t'=1+1\t@cmd\t-abc\n",
    )
    .unwrap();
    let mut cfg = ServerConfig::new(vault.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let out = tmp.path().join("out").join("Remote.xlsx");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    let out_s = out.to_str().unwrap().to_owned();
    let (u, t) = (url.clone(), token.clone());
    let out_arg = out_s.clone();
    let val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(&[
            "--server", &u, "--token", &t, "--json", "sheet", "export", "Remote", &out_arg,
        ]);
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(val["data"]["path"], out_s);
    assert_eq!(val["data"]["format"], "xlsx");
    assert!(fs::read(&out).unwrap().starts_with(b"PK"));
    // The vault still only holds the source .sheet file.
    let entries: Vec<_> = fs::read_dir(&vault)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".rain")
        .collect();
    assert_eq!(entries, vec!["Remote.sheet", "RemoteCsv.sheet"]);
    let csv_out = tmp.path().join("out").join("Remote.csv");
    let csv_arg = csv_out.to_str().unwrap().to_owned();
    let (u, t) = (url.clone(), token.clone());
    let csv_val = tokio::task::spawn_blocking(move || {
        let (ok, val) = run_json(&[
            "--server",
            &u,
            "--token",
            &t,
            "--json",
            "sheet",
            "export",
            "RemoteCsv",
            &csv_arg,
            "--escape-formulas",
        ]);
        assert!(ok, "{val}");
        val
    })
    .await
    .unwrap();
    assert_eq!(csv_val["data"]["report"]["formula_like_text_cells"], 3);
    assert_eq!(
        fs::read_to_string(&csv_out).unwrap(),
        "+1 555 0100,-,'=1+1,'@cmd,'-abc\r\n"
    );
    handle.shutdown().await;
}

fn wait_for_exit(
    mut child: std::process::Child,
    timeout: std::time::Duration,
) -> std::process::Output {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(pipe) = child.stdout.as_mut() {
                pipe.read_to_end(&mut stdout).expect("read stdout");
            }
            if let Some(pipe) = child.stderr.as_mut() {
                pipe.read_to_end(&mut stderr).expect("read stderr");
            }
            return std::process::Output {
                status,
                stdout,
                stderr,
            };
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("CLI process did not exit after SIGINT");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn send_sigint(pid: u32) {
    let status = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -INT failed");
}

fn slow_sheet() -> String {
    let mut sheet = String::from("# rain-spreadsheet 1\n\n@sheet Big\n@rows 1\nA\tB\tC\tD\tE\n");
    for row in 2..=20_001u32 {
        sheet.push_str(&format!(
            "{row}\t{}\t{}\t{}\t=SUM(A{row}:D{row})\n",
            row * 2,
            row * 3,
            row * 4
        ));
    }
    sheet
}

fn assert_no_export_temps(dir: &std::path::Path) {
    let leftovers: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".rain-export-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn cli_export_csv_exact_by_default_and_apostrophe_with_flag() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(
        vault.join("Csv.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n+1 555 0100\t-\t'=1+1\t@cmd\t-abc\n",
    )
    .unwrap();
    let vault_s = vault.to_str().unwrap();
    let csv = tmp.path().join("Csv.csv");
    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Csv",
        csv.to_str().unwrap(),
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(&csv).unwrap(),
        "+1 555 0100,-,=1+1,@cmd,-abc\r\n"
    );
    assert_eq!(val["data"]["report"]["formula_like_text_cells"], 3);
    assert!(
        val["data"]["report"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("3 text cells"))
    );

    let escaped = tmp.path().join("Csv-escaped.csv");
    let (ok, val) = run_json(&[
        "--vault",
        vault_s,
        "--json",
        "sheet",
        "export",
        "Csv",
        escaped.to_str().unwrap(),
        "--escape-formulas",
    ]);
    assert!(ok && val["ok"] == true, "{val}");
    assert_eq!(
        fs::read_to_string(&escaped).unwrap(),
        "+1 555 0100,-,'=1+1,'@cmd,'-abc\r\n"
    );
    assert_eq!(val["data"]["report"]["formula_like_text_cells"], 3);
}

#[test]
fn cli_export_ctrl_c_local_exits_130_cleans_temp_and_keeps_old_target() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let out = tmp.path().join("out");
    fs::create_dir_all(&vault).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(vault.join("Big.sheet"), slow_sheet()).unwrap();
    let target = out.join("Big.xlsx");
    fs::write(&target, b"old target").unwrap();
    let vault_s = vault.to_str().unwrap().to_owned();
    let target_s = target.to_str().unwrap().to_owned();
    let child = rain_cmd()
        .args([
            "--vault", &vault_s, "--json", "sheet", "export", "Big", &target_s, "--force",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(800));
    send_sigint(child.id());
    let output = wait_for_exit(child, std::time::Duration::from_secs(10));
    assert_eq!(
        output.status.code(),
        Some(130),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("interrupted"), "{stdout}");
    assert_eq!(fs::read(&target).unwrap(), b"old target");
    assert_no_export_temps(&out);
}

#[tokio::test]
async fn cli_export_ctrl_c_remote_exits_130_cleans_temp_and_keeps_old_target() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    let out = tmp.path().join("out");
    fs::create_dir_all(&vault).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(vault.join("Big.sheet"), slow_sheet()).unwrap();
    let mut cfg = ServerConfig::new(vault.clone());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    let handle = RainServer::start(cfg).await.unwrap();
    let url = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let target = out.join("Big.xlsx");
    fs::write(&target, b"old target").unwrap();
    let target_s = target.to_str().unwrap().to_owned();
    let (u, t) = (url.clone(), token.clone());
    let out_dir = out.clone();
    let output = tokio::task::spawn_blocking(move || {
        let child = rain_cmd()
            .args([
                "--server", &u, "--token", &t, "--json", "sheet", "export", "Big", &target_s,
                "--force",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(800));
        send_sigint(child.id());
        let output = wait_for_exit(child, std::time::Duration::from_secs(10));
        assert_eq!(
            output.status.code(),
            Some(130),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("interrupted"), "{stdout}");
        assert_eq!(fs::read(&target_s).unwrap(), b"old target");
        assert_no_export_temps(&out_dir);
        output
    })
    .await
    .unwrap();
    let _ = output;
    handle.shutdown().await;
}
