use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::time::Duration;

use rain_client::{ClientError, RainClient, parse_pairing_uri};
use rain_core::{
    MarkdownImportConflictPolicy, MarkdownImportOptions, PagePath, PageRevision, TodoFilter,
    VaultEvent,
};
use rain_server::{RainServer, ServerConfig};
use tempfile::TempDir;

fn ephemeral_config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("host.example.ts.net".into());
    cfg
}

#[tokio::test]
async fn client_clip_url_with_html_override_and_ssrf_guard() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let err = client
        .clip_url("http://127.0.0.1/secret", None, &[], None)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::BadRequest(_)), "{err}");

    let html = r#"<html><head><title>Client Clip</title></head><body><article><h1>Client Clip</h1><p><em>Hello</em> <a href="javascript:alert(1)">safe</a></p></article></body></html>"#;
    let tags = vec!["Research".to_owned(), "clipped".to_owned()];
    let page = client
        .clip_url("https://example.com/client", None, &tags, Some(html))
        .await
        .unwrap();
    assert_eq!(page.path.as_str(), "Clippings/Client Clip.md");
    let disk = std::fs::read_to_string(tmp.path().join(page.path.as_str())).unwrap();
    assert!(
        disk.contains("source: https://example.com/client"),
        "{disk}"
    );
    assert!(disk.contains("tags: [clipped, research]"), "{disk}");
    assert!(disk.contains("*Hello*"), "{disk}");
    assert!(!disk.contains("javascript:"), "{disk}");

    let custom_path = PagePath::new("Notes/Custom.md").unwrap();
    let custom = client
        .clip_url(
            "https://example.com/custom",
            Some(&custom_path),
            &[],
            Some("<article><h1>Ignored</h1><p>Custom body</p></article>"),
        )
        .await
        .unwrap();
    assert_eq!(custom.path, custom_path);
    assert!(tmp.path().join("Notes/Custom.md").is_file());

    handle.shutdown().await;
}

#[test]
fn parse_pairing_uri_validates_inputs() {
    let parsed =
        parse_pairing_uri("rain://pair?url=http://host.example.ts.net:7426&code=deadbeef").unwrap();
    assert_eq!(parsed.server_url, "http://host.example.ts.net:7426");
    assert_eq!(parsed.code, "deadbeef");

    assert!(parse_pairing_uri("https://pair?url=http://127.0.0.1:1&code=a").is_err());
    assert!(parse_pairing_uri("rain://other?url=http://127.0.0.1:1&code=a").is_err());
    assert!(parse_pairing_uri("rain://pair?url=http://127.0.0.1:1").is_err());
    assert!(parse_pairing_uri("rain://pair?code=abc").is_err());
    assert!(parse_pairing_uri("rain://pair?url=ftp://host:21&code=abc").is_err());
}

#[tokio::test]
async fn client_attachments_upload_list_fetch_and_auth() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let png = b"\x89PNG\r\n\x1a\nclient-png".to_vec();
    let info = client
        .upload_attachment("Client Shot.png", png.clone())
        .await
        .unwrap();
    assert!(info.path.as_str().starts_with("attachments/Client-Shot-"));
    assert_eq!(info.mime_type, "image/png");
    assert!(info.is_image);
    assert_eq!(info.size_bytes, png.len() as u64);

    let pdf = client
        .upload_attachment("report.pdf", b"%PDF-1.7".to_vec())
        .await
        .unwrap();
    assert_eq!(pdf.mime_type, "application/pdf");
    assert!(!pdf.is_image);

    let listed = client.list_attachments().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(|a| a.path == info.path));
    assert!(listed.iter().any(|a| a.path == pdf.path));

    let (bytes, content_type) = client.fetch_attachment(&info.path).await.unwrap();
    assert_eq!(bytes, png);
    assert_eq!(content_type, "image/png");

    let missing = rain_core::AttachmentPath::new("attachments/missing.png").unwrap();
    assert!(matches!(
        client.fetch_attachment(&missing).await.unwrap_err(),
        ClientError::NotFound(_)
    ));

    let bad = RainClient::new(handle.base_url(), "wrong-token");
    assert!(matches!(
        bad.list_attachments().await.unwrap_err(),
        ClientError::Unauthorized(_)
    ));
    assert!(matches!(
        bad.upload_attachment("x.png", vec![1, 2, 3])
            .await
            .unwrap_err(),
        ClientError::Unauthorized(_)
    ));

    handle.shutdown().await;
}
#[tokio::test]
async fn client_crud_spaces_conflict_pairing_and_ws() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let health = client.health().await.unwrap();
    assert_eq!(health.status, "ok");

    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    // Path with spaces and nested folder.
    let guide_path = PagePath::new("notes/Rain Guide.md").unwrap();
    let created = client
        .create_page(&guide_path, Some("Rain Guide"), Some("Alpha [[Inbox]]"))
        .await
        .unwrap();
    assert_eq!(created.rev, PageRevision::new(1));

    // Live WS event arrives.
    let ev = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, VaultEvent::PageCreated { path, .. } if path == guide_path));

    // Read by path with spaces.
    let read = client.read_page("notes/Rain Guide.md").await.unwrap();
    assert_eq!(read.title, "Rain Guide");

    // Append and test typed Conflict error.
    let appended = client
        .append_markdown(&guide_path, "Nebula search keyword", Some(created.rev))
        .await
        .unwrap();
    assert_eq!(appended.rev, PageRevision::new(2));

    let err = client
        .update_page_markdown(&guide_path, "# stale\n", Some(created.rev))
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Conflict { current_rev, .. } if current_rev.value() == 2));

    // Todos, search, backlinks.
    let todo = client.add_todo("Test client", None).await.unwrap();
    assert_eq!(
        client
            .list_todos(TodoFilter::Open, None)
            .await
            .unwrap()
            .len(),
        1
    );
    client
        .toggle_todo(&todo.page.path, todo.block_index, Some(true), None)
        .await
        .unwrap();
    assert_eq!(
        client
            .list_todos(TodoFilter::Done, None)
            .await
            .unwrap()
            .len(),
        1
    );

    let hits = client.search("nebula", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(matches!(
        &hits[0],
        rain_core::SearchHit::Page(hit) if hit.path == guide_path
    ));

    let bl = client.backlinks("inbox.md").await.unwrap();
    assert_eq!(bl.backlinks.len(), 1);

    // Folder lifecycle through typed RainClient.
    let work = rain_core::FolderPath::new("Work").unwrap();
    let studio = rain_core::FolderPath::new("Studio").unwrap();
    let created = client
        .create_folder(&work, Some("briefcase"), Some("blue"))
        .await
        .unwrap();
    assert_eq!(created.path, work);
    assert!(
        client
            .list_folders()
            .await
            .unwrap()
            .iter()
            .any(|f| f.path == work)
    );
    let updated = client
        .update_folder_meta(&work, Some("sparkles"), Some("amber"))
        .await
        .unwrap();
    assert_eq!(updated.icon.as_deref(), Some("sparkles"));
    let renamed = client.rename_folder(&work, &studio, true).await.unwrap();
    assert_eq!(renamed.path, studio);
    client.delete_folder(&studio, false).await.unwrap();
    assert!(
        !client
            .list_folders()
            .await
            .unwrap()
            .iter()
            .any(|f| f.path == studio)
    );

    // Pair claim via rain://pair URI using the loopback address.
    let start = client.pair_start(Some("127.0.0.1")).await.unwrap();
    let (paired, info) = RainClient::pair_claim(&start.uri, "Second Mac")
        .await
        .unwrap();
    assert_eq!(paired.list_pages(None).await.unwrap().len(), 2);

    let devices = client.list_devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    client.revoke_device(&info.device_id).await.unwrap();

    let unauth = paired.list_pages(None).await.unwrap_err();
    assert!(matches!(unauth, ClientError::Unauthorized(_)));

    sub.close().await;
    handle.shutdown().await;
}

const SHEET_SAMPLE: &str = "\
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

#[tokio::test]
async fn client_lists_reads_overview_and_cells_without_rewriting() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("Work")).unwrap();
    std::fs::write(tmp.path().join("Work/Budget.sheet"), SHEET_SAMPLE).unwrap();
    let bad_text = "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n";
    std::fs::write(tmp.path().join("Bad.sheet"), bad_text).unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let listed = client.list_spreadsheets().await.unwrap();
    let paths: Vec<&str> = listed.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(paths, vec!["Bad.sheet", "Work/Budget.sheet"]);
    assert_eq!(listed[0].problem.as_ref().unwrap().line, 5);
    assert_eq!(listed[1].sheets, vec!["Budget"]);

    let path = rain_core::SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert!(overview.problem.is_none());
    assert_eq!(overview.sheets[0].name, "Budget");
    assert_eq!(overview.sheets[0].cells, 9);
    assert_eq!(overview.sheets[0].frozen.rows, 1);
    assert_eq!(overview.sheets[0].format_rules.len(), 1);
    assert_eq!(overview.sheets[0].format_rules[0].format.bold, Some(true));
    assert!(overview.sheets[0].kept_cells.is_empty());

    let range = rain_core::CellRange::parse_a1("A2:C3").unwrap();
    let cells = client
        .read_spreadsheet_cells(&path, Some("Budget"), Some(range), None, Some(2))
        .await
        .unwrap();
    assert_eq!(cells.cells.len(), 2);
    assert_eq!(
        cells.next,
        Some(rain_core::CellRef::parse_a1("C2").unwrap())
    );
    let rest = client
        .read_spreadsheet_cells(&path, Some("Budget"), Some(range), cells.next, None)
        .await
        .unwrap();
    assert_eq!(rest.cells.len(), 4);
    assert!(rest.next.is_none());

    let bad = rain_core::SpreadsheetPath::new("Bad.sheet").unwrap();
    let bad_overview = client.read_spreadsheet(&bad).await.unwrap();
    assert_eq!(bad_overview.problem.as_ref().unwrap().line, 5);
    assert_eq!(bad_overview.text.as_deref(), Some(bad_text));
    let bad_cells = client
        .read_spreadsheet_cells(&bad, None, None, None, None)
        .await
        .unwrap();
    assert!(bad_cells.cells.is_empty());
    assert_eq!(bad_cells.text.as_deref(), Some(bad_text));

    let missing = client
        .read_spreadsheet(&rain_core::SpreadsheetPath::new("Missing.sheet").unwrap())
        .await
        .unwrap_err();
    assert!(matches!(missing, ClientError::NotFound(_)));

    assert_eq!(
        std::fs::read(tmp.path().join("Work/Budget.sheet")).unwrap(),
        SHEET_SAMPLE.as_bytes()
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Bad.sheet")).unwrap(),
        bad_text
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_reads_selection_stats_over_whole_sheet_range() {
    let tmp = TempDir::new().unwrap();
    let sample = "\
# rain-spreadsheet 1

@sheet Stats
@rows 1
Label\tAmount
One\t1
Bad\t=1/0
Two\t2
Total\t=SUM(B2,B4)
Text\tnot a number
";
    std::fs::write(tmp.path().join("Stats.sheet"), sample).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = rain_core::SpreadsheetPath::new("Stats.sheet").unwrap();
    let range = rain_core::CellRange::parse_a1("A1:B1048576").unwrap();
    let stats = client
        .spreadsheet_stats(&path, Some("Stats"), range)
        .await
        .unwrap();
    assert_eq!(stats.sheet, "Stats");
    assert!((stats.sum - 6.0).abs() < 1e-9, "sum {}", stats.sum);
    assert_eq!(stats.average, Some(2.0));
    assert_eq!(stats.count, 12);
    assert!(stats.problem.is_none());
    assert!(stats.calculation_problem.is_none());
    handle.shutdown().await;
}

#[tokio::test]
async fn client_lists_and_reads_invalid_utf8_sheet_as_damaged_text() {
    let tmp = TempDir::new().unwrap();
    let damaged: &[u8] = b"# rain-spreadsheet 1\n\n@sheet Broken\n@rows 1\nreadable\n\xff\xfe\n";
    std::fs::write(tmp.path().join("Damaged.sheet"), damaged).unwrap();
    std::fs::write(tmp.path().join("Good.sheet"), SHEET_SAMPLE).unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let listed = client.list_spreadsheets().await.unwrap();
    assert_eq!(listed.len(), 2);
    let damaged_summary = listed
        .iter()
        .find(|s| s.path.as_str() == "Damaged.sheet")
        .expect("damaged sheet listed");
    let problem = damaged_summary.problem.as_ref().expect("problem reported");
    assert_eq!(problem.line, 1);
    assert!(problem.message.contains("UTF-8"), "{}", problem.message);

    let path = rain_core::SpreadsheetPath::new("Damaged.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert!(overview.problem.is_some());
    let text = overview.text.as_deref().unwrap();
    assert!(text.contains("readable"), "{text:?}");
    assert!(text.contains('\u{fffd}'), "{text:?}");

    let cells = client
        .read_spreadsheet_cells(&path, None, None, None, None)
        .await
        .unwrap();
    assert!(cells.cells.is_empty());
    assert!(cells.problem.is_some());
    assert!(cells.text.as_deref().unwrap().contains("readable"));

    assert_eq!(
        std::fs::read(tmp.path().join("Damaged.sheet")).unwrap(),
        damaged
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_reports_engine_panic_as_calculation_problem_and_keeps_serving() {
    let tmp = TempDir::new().unwrap();
    let bad = "\
# rain-spreadsheet 1

@sheet Panic
@rows 1
plain\t42\t=TEXT(LAMBDA(x,x),\"0\")\t=1+1
";
    let good = "\
# rain-spreadsheet 1

@sheet Good
@rows 1
=1+1\t=2+2
";
    std::fs::write(tmp.path().join("Panic.sheet"), bad).unwrap();
    std::fs::write(tmp.path().join("Good.sheet"), good).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let bad_path = rain_core::SpreadsheetPath::new("Panic.sheet").unwrap();
    let bad_cells = client
        .read_spreadsheet_cells(&bad_path, None, None, None, None)
        .await
        .unwrap();
    assert!(bad_cells.problem.is_none());
    assert!(bad_cells.text.is_none());
    let reason = bad_cells
        .calculation_problem
        .as_deref()
        .expect("calculation reason reported");
    assert!(reason.contains("formula engine failed"), "{reason}");
    assert_eq!(bad_cells.cells.len(), 4);
    let a1 = bad_cells
        .cells
        .iter()
        .find(|cell| cell.cell == rain_core::CellRef::parse_a1("A1").unwrap())
        .unwrap();
    assert_eq!(a1.displayed, "plain");
    assert!(!a1.live);
    assert!(!a1.calculated);
    let b1 = bad_cells
        .cells
        .iter()
        .find(|cell| cell.cell == rain_core::CellRef::parse_a1("B1").unwrap())
        .unwrap();
    assert_eq!(b1.displayed, "42");

    // The server still serves health, listing and other spreadsheets.
    assert_eq!(client.health().await.unwrap().status, "ok");
    assert_eq!(client.list_spreadsheets().await.unwrap().len(), 2);
    let good_path = rain_core::SpreadsheetPath::new("Good.sheet").unwrap();
    let good_cells = client
        .read_spreadsheet_cells(&good_path, None, None, None, None)
        .await
        .unwrap();
    assert!(good_cells.problem.is_none());
    assert!(good_cells.calculation_problem.is_none());
    let values: Vec<&str> = good_cells
        .cells
        .iter()
        .map(|cell| cell.displayed.as_str())
        .collect();
    assert_eq!(values, vec!["2", "4"]);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Panic.sheet")).unwrap(),
        bad
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn slow_calculation_times_out_without_blocking_other_requests() {
    let tmp = TempDir::new().unwrap();
    let slow = "\
# rain-spreadsheet 1

@sheet Slow
@rows 1
plain\t42\t\t\t=SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)+SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)+SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)
";
    let good = "\
# rain-spreadsheet 1

@sheet Good
@rows 1
=1+1\t=2+2
";
    std::fs::write(tmp.path().join("Slow.sheet"), slow).unwrap();
    std::fs::write(tmp.path().join("Good.sheet"), good).unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(150);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let slow_client = client.clone();
    let slow_task = tokio::spawn(async move {
        let path = rain_core::SpreadsheetPath::new("Slow.sheet").unwrap();
        let started = std::time::Instant::now();
        let cells = slow_client
            .read_spreadsheet_cells(&path, None, None, None, None)
            .await
            .unwrap();
        (cells, started.elapsed())
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    let started = std::time::Instant::now();
    assert_eq!(client.health().await.unwrap().status, "ok");
    assert_eq!(client.list_spreadsheets().await.unwrap().len(), 2);
    let good_path = rain_core::SpreadsheetPath::new("Good.sheet").unwrap();
    let good_cells = client
        .read_spreadsheet_cells(&good_path, None, None, None, None)
        .await
        .unwrap();
    assert!(good_cells.problem.is_none());
    assert!(good_cells.calculation_problem.is_none());
    let quick_elapsed = started.elapsed();
    assert!(
        quick_elapsed < Duration::from_millis(120),
        "other requests waited {quick_elapsed:?} for the slow Spreadsheet"
    );

    let (slow_cells, slow_elapsed) = tokio::time::timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("slow request finishes with a timeout reply")
        .unwrap();
    assert!(
        slow_elapsed >= Duration::from_millis(100),
        "slow request returned too early: {slow_elapsed:?}"
    );
    assert!(slow_cells.problem.is_none());
    let reason = slow_cells
        .calculation_problem
        .as_deref()
        .expect("timeout reason reported");
    assert!(reason.contains("took too long to calculate"), "{reason}");
    assert_eq!(slow_cells.cells.len(), 3);
    let a1 = slow_cells
        .cells
        .iter()
        .find(|cell| cell.cell == rain_core::CellRef::parse_a1("A1").unwrap())
        .unwrap();
    assert_eq!(a1.displayed, "plain");
    let b1 = slow_cells
        .cells
        .iter()
        .find(|cell| cell.cell == rain_core::CellRef::parse_a1("B1").unwrap())
        .unwrap();
    assert_eq!(b1.displayed, "42");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Slow.sheet")).unwrap(),
        slow
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn server_timezone_config_changes_today_display() {
    let tmp = TempDir::new().unwrap();
    let input = "\
# rain-spreadsheet 1

@sheet Zone
@rows 1
=TODAY()
";
    std::fs::write(tmp.path().join("Zone.sheet"), input).unwrap();
    let read_day = |zone: &'static str| {
        let tmp_path = tmp.path().to_path_buf();
        async move {
            let mut cfg = ServerConfig::new(tmp_path);
            cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
            cfg.spreadsheet_timezone = Some(zone.to_owned());
            let handle = RainServer::start(cfg).await.unwrap();
            let client = RainClient::new(handle.base_url(), handle.local_token());
            let path = rain_core::SpreadsheetPath::new("Zone.sheet").unwrap();
            let cells = client
                .read_spreadsheet_cells(&path, None, None, None, None)
                .await
                .unwrap();
            assert!(cells.problem.is_none());
            let displayed = cells.cells[0].displayed.clone();
            handle.shutdown().await;
            displayed
        }
    };
    let east = read_day("Pacific/Kiritimati").await;
    let west = read_day("Pacific/Pago_Pago").await;
    assert_ne!(east, west);
}

fn sheet_set(sheet: &str, pairs: &[(&str, &str)]) -> rain_core::EditOp {
    rain_core::EditOp::SetCells {
        sheet: sheet.into(),
        cells: rain_core::CellAssignments(
            pairs
                .iter()
                .map(|(a1, value)| rain_core::CellAssignment {
                    cell: rain_core::CellRef::parse_a1(a1).unwrap(),
                    value: (*value).into(),
                    kept: None,
                })
                .collect(),
        ),
    }
}

async fn recv_sheet_update(
    sub: &mut rain_client::EventSubscription,
    path: &rain_core::SpreadsheetPath,
) -> (rain_core::SpreadsheetRevision, Vec<rain_core::ChangedRange>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, sub.recv()).await {
            Ok(Some(rain_core::VaultEvent::SpreadsheetUpdated {
                path: event_path,
                rev,
                changed_ranges,
                ..
            })) if event_path == *path => return (rev, changed_ranges),
            Ok(Some(_)) => continue,
            Ok(None) => panic!("event stream ended"),
            Err(_) => panic!("timed out waiting for SpreadsheetUpdated"),
        }
    }
}

#[tokio::test]
async fn client_creates_edits_two_writers_conflicts_events_and_reverse() {
    use rain_core::{CellRef, EditBatch, SheetCellRef, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let other = client.clone();
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    let path = SpreadsheetPath::new("Budget.sheet").unwrap();
    let created = client.create_spreadsheet(&path, None).await.unwrap();
    assert_eq!(created.path, path);
    assert!(tmp.path().join("Budget.sheet").exists());
    assert!(!tmp.path().join("Budget.sheet.md").exists());
    assert!(tmp.path().join("Budget.sheet").is_file());
    let created_event = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        created_event,
        VaultEvent::SpreadsheetCreated { path: event_path, rev } if event_path == path && rev == created.rev
    ));
    let duplicate = client.create_spreadsheet(&path, None).await.unwrap_err();
    assert!(matches!(duplicate, ClientError::Server { status: 409, .. }));

    let before = std::fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    let first = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![sheet_set("Sheet1", &[("A1", "1"), ("B1", "=A1+1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(first.calculated, "{:?}", first.calculation_problem);
    assert!(first.rev > created.rev);
    let b1 = first
        .changed
        .iter()
        .find(|change| change.sheet == "Sheet1" && change.cell == CellRef::parse_a1("B1").unwrap())
        .expect("B1 reported");
    assert_eq!(b1.displayed, "2");
    assert!(first.changed_results_known);
    let (event_rev, touched_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(event_rev, first.rev);
    assert!(
        touched_ranges
            .iter()
            .any(|range| { range.range.contains(CellRef::parse_a1("B1").unwrap()) })
    );
    let (event_rev, result_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(event_rev, first.rev);
    assert!(
        result_ranges
            .iter()
            .any(|range| { range.range.contains(CellRef::parse_a1("B1").unwrap()) })
    );

    // Reversing batch restores the file exactly.
    let undone = client
        .edit_spreadsheet(&path, &first.reverse)
        .await
        .unwrap();
    assert!(undone.calculated);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        before
    );
    let _ = recv_sheet_update(&mut sub, &path).await;
    let _ = recv_sheet_update(&mut sub, &path).await;

    // Two writers at once: different cells from the same base both succeed.
    let base = undone.rev;
    let left_batch = EditBatch {
        base_rev: base,
        ops: vec![sheet_set("Sheet1", &[("A1", "left")])],
        allow_changed_results: false,
        origin: None,
    };
    let right_batch = EditBatch {
        base_rev: base,
        ops: vec![sheet_set("Sheet1", &[("B1", "right")])],
        allow_changed_results: false,
        origin: None,
    };
    let (left, right) = tokio::join!(
        client.edit_spreadsheet(&path, &left_batch),
        other.edit_spreadsheet(&path, &right_batch)
    );
    assert!(left.is_ok(), "left writer failed: {:?}", left.err());
    assert!(right.is_ok(), "right writer failed: {:?}", right.err());
    let latest = left.unwrap().rev.max(right.unwrap().rev);

    // Same cell: the second writer is refused with the current revision and that cell.
    let one_batch = EditBatch {
        base_rev: latest,
        ops: vec![sheet_set("Sheet1", &[("C1", "one")])],
        allow_changed_results: false,
        origin: None,
    };
    let two_batch = EditBatch {
        base_rev: latest,
        ops: vec![sheet_set("Sheet1", &[("C1", "two")])],
        allow_changed_results: false,
        origin: None,
    };
    let (one, two) = tokio::join!(
        client.edit_spreadsheet(&path, &one_batch),
        other.edit_spreadsheet(&path, &two_batch)
    );
    let successes = [&one, &two].iter().filter(|r| r.is_ok()).count();
    assert_eq!(successes, 1, "exactly one writer of C1 must win");
    let conflict = one.err().or_else(|| two.err()).expect("one conflict");
    match conflict {
        ClientError::SpreadsheetConflict {
            current_rev, cells, ..
        } => {
            assert!(current_rev > latest);
            assert_eq!(
                cells,
                vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("C1").unwrap(),
                }]
            );
        }
        other => panic!("expected SpreadsheetConflict, got {other:?}"),
    }

    // Setting a cell to its current value is still a write and conflicts.
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let same = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Sheet1", &[("D1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let stale = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Sheet1", &[("D1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        stale,
        ClientError::SpreadsheetConflict { current_rev, .. } if current_rev == same.rev
    ));

    sub.close().await;
    handle.shutdown().await;
}

#[tokio::test]
async fn client_reports_outside_sheet_changes_damage_and_deletion() {
    use rain_core::{EditBatch, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Live.sheet").unwrap();
    let created = client.create_spreadsheet(&path, None).await.unwrap();
    // Give FSEvents time to settle after server startup.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    // Rain's own edit must not come back as an outside change.
    let edited = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![sheet_set("Sheet1", &[("A1", "1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let _ = recv_sheet_update(&mut sub, &path).await;
    let _ = recv_sheet_update(&mut sub, &path).await;
    let echo = tokio::time::timeout(Duration::from_millis(500), sub.recv()).await;
    assert!(
        echo.is_err(),
        "self write echoed as outside change: {echo:?}"
    );

    // External replacement gets a new revision and refuses older batches.
    std::fs::write(
        tmp.path().join("Live.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\noutside\n",
    )
    .unwrap();
    let external_event = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match sub.recv().await {
                Some(VaultEvent::SpreadsheetUpdated {
                    path: event_path,
                    rev,
                    ..
                }) if event_path == path => return rev,
                Some(_) => continue,
                None => panic!("event stream ended"),
            }
        }
    })
    .await
    .unwrap();
    assert_ne!(external_event, edited.rev);
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.rev, external_event);
    let stale = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: edited.rev,
                ops: vec![sheet_set("Sheet1", &[("B1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(stale, ClientError::SpreadsheetConflict { .. }));

    // Becoming damaged keeps the text and refuses edits without rewriting it.
    let damaged_text = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nbad\\q\n";
    std::fs::write(tmp.path().join("Live.sheet"), damaged_text).unwrap();
    let damaged_rev = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match sub.recv().await {
                Some(VaultEvent::SpreadsheetUpdated {
                    path: event_path,
                    rev,
                    ..
                }) if event_path == path => return rev,
                Some(_) => continue,
                None => panic!("event stream ended"),
            }
        }
    })
    .await
    .unwrap();
    let damaged = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(damaged.rev, damaged_rev);
    assert_eq!(damaged.problem.as_ref().unwrap().line, 5);
    assert_eq!(damaged.text.as_deref(), Some(damaged_text));
    let refused = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: damaged_rev,
                ops: vec![sheet_set("Sheet1", &[("A1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, ClientError::BadRequest(_)));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Live.sheet")).unwrap(),
        damaged_text
    );

    // External deletion removes the loaded Spreadsheet.
    std::fs::remove_file(tmp.path().join("Live.sheet")).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut saw_delete = false;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetDeleted { path: event_path })) if event_path == path => {
                saw_delete = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    assert!(saw_delete, "expected SpreadsheetDeleted event");
    assert!(matches!(
        client.read_spreadsheet(&path).await.unwrap_err(),
        ClientError::NotFound(_)
    ));

    sub.close().await;
    handle.shutdown().await;
}

#[tokio::test]
async fn client_validates_batch_limits_and_bad_input() {
    use rain_core::{CellAssignment, CellAssignments, EditBatch, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Limits.sheet").unwrap();
    let created = client
        .create_spreadsheet(&path, Some("Data"))
        .await
        .unwrap();
    let before = std::fs::read_to_string(tmp.path().join("Limits.sheet")).unwrap();

    let too_many = rain_core::EditOp::ClearCells {
        sheet: "Data".into(),
        cells: rain_core::ClearTargets(
            (1..=rain_core::MAX_EDIT_CELLS as u32 + 1)
                .map(|row| rain_core::ClearCell {
                    cell: rain_core::CellRef::new(row, 1),
                    kept: None,
                })
                .collect(),
        ),
    };
    let err = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![too_many],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::BadRequest(ref message) if message.contains("maximum")),
        "{err:?}"
    );

    let bad_sheet = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![sheet_set("Missing", &[("A1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(bad_sheet, ClientError::BadRequest(ref message) if message.contains("not found")),
        "{bad_sheet:?}"
    );

    let bad_text = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![rain_core::EditOp::SetCells {
                    sheet: "Data".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: rain_core::CellRef::parse_a1("A1").unwrap(),
                        value: "bad\u{0}bytes".into(),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(bad_text, ClientError::BadRequest(_)),
        "{bad_text:?}"
    );

    // Oversized body returns a clear JSON error before parsing.
    let huge = vec![b' '; rain_core::MAX_EDIT_BODY_BYTES + 1];
    let resp = reqwest::Client::new()
        .post(format!(
            "{}/v1/spreadsheets/Limits.sheet/edit",
            handle.base_url()
        ))
        .bearer_auth(handle.local_token())
        .body(huge)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("maximum"));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Limits.sheet")).unwrap(),
        before
    );

    // Only the spec's POST action route exists for applying a batch.
    let put = reqwest::Client::new()
        .put(format!(
            "{}/v1/spreadsheets/Limits.sheet",
            handle.base_url()
        ))
        .bearer_auth(handle.local_token())
        .json(&EditBatch {
            base_rev: created.rev,
            ops: vec![],
            allow_changed_results: false,
            origin: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);

    handle.shutdown().await;
}

#[tokio::test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
async fn benchmarks_one_cell_edit_with_100_000_formulas() {
    use rain_core::{CellRef, CellValue, EditBatch, Sheet, Spreadsheet, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let rows = 100_000u32;
    let mut sheet = Sheet::new("Bench");
    sheet
        .cells
        .insert(CellRef::new(1, 1), CellValue::Number(1.0));
    for row in 2..=rows {
        sheet.cells.insert(
            CellRef::new(row, 1),
            CellValue::Formula(format!("=A{}+1", row - 1)),
        );
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let path = SpreadsheetPath::new("Bench.sheet").unwrap();
    std::fs::write(tmp.path().join("Bench.sheet"), spreadsheet.to_text()).unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    // Load and calculate the Spreadsheet so the measured edit reuses the loaded engine.
    let warm = client
        .read_spreadsheet_cells(&path, None, None, None, Some(10))
        .await
        .unwrap();
    assert!(
        warm.calculation_problem.is_none(),
        "{:?}",
        warm.calculation_problem
    );
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let batch = EditBatch {
        base_rev: overview.rev,
        ops: vec![sheet_set("Bench", &[("A1", "2")])],
        allow_changed_results: false,
        origin: None,
    };
    let started = std::time::Instant::now();
    let response = client.edit_spreadsheet(&path, &batch).await.unwrap();
    let elapsed = started.elapsed();
    assert!(response.calculated, "{:?}", response.calculation_problem);
    assert_eq!(response.changed_total, rows as usize);
    assert_eq!(
        response.changed_ranges.len(),
        1,
        "{:?}",
        response.changed_ranges
    );
    assert_eq!(response.changed_ranges[0].range.to_string(), "A1:A100000");
    eprintln!("one-cell edit with 100,000 formulas: {elapsed:?}");
    handle.shutdown().await;
}

#[tokio::test]
async fn client_edits_slow_sheet_after_timeout_and_recalculates_repaired_formula() {
    use rain_core::{CellRef, EditBatch, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(25);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let timed_out = client
        .read_spreadsheet_cells(&path, None, None, None, None)
        .await
        .unwrap();
    assert!(
        timed_out
            .calculation_problem
            .as_deref()
            .is_some_and(|reason| reason.contains("took too long")),
        "{:?}",
        timed_out.calculation_problem
    );
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let saved = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Sheet1", &[("A1", "=1+1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(saved.calculated, "{:?}", saved.calculation_problem);
    let a1 = saved
        .changed
        .iter()
        .find(|change| change.cell == CellRef::parse_a1("A1").unwrap())
        .expect("A1 changed");
    assert_eq!(a1.displayed, "2");
    assert!(
        std::fs::read_to_string(tmp.path().join("Slow.sheet"))
            .unwrap()
            .contains("=1+1")
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_edit_on_seeded_sheet_reports_dependent_formula_result() {
    use rain_core::{CellRef, EditBatch, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Seeded.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\t=A1+1\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let path = SpreadsheetPath::new("Seeded.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let response = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Sheet1", &[("A1", "2")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(response.calculated, "{:?}", response.calculation_problem);
    let b1 = response
        .changed
        .iter()
        .find(|change| change.cell == CellRef::parse_a1("B1").unwrap())
        .expect("dependent B1 reported");
    assert_eq!(b1.displayed, "3");
    assert_eq!(response.changed_total, 2);
    assert!(response.changed_results_known);
    let (_, touched_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert!(
        touched_ranges
            .iter()
            .any(|range| { range.range.contains(CellRef::parse_a1("A1").unwrap()) })
    );
    assert!(
        touched_ranges
            .iter()
            .all(|range| { !range.range.contains(CellRef::parse_a1("B1").unwrap()) })
    );
    let (_, result_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert!(
        result_ranges
            .iter()
            .any(|range| { range.range.contains(CellRef::parse_a1("B1").unwrap()) })
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_edit_right_after_start_reports_unknown_results_and_covers_formula_sheet() {
    use rain_core::{CellRef, EditBatch, Sheet, Spreadsheet, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let rows = 60_000u32;
    let mut sheet = Sheet::new("Bench");
    sheet
        .cells
        .insert(CellRef::new(1, 1), rain_core::CellValue::Number(1.0));
    for row in 2..=rows {
        sheet.cells.insert(
            CellRef::new(row, 1),
            rain_core::CellValue::Formula(format!("=A{}+1", row - 1)),
        );
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    std::fs::write(tmp.path().join("Chain.sheet"), spreadsheet.to_text()).unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let path = SpreadsheetPath::new("Chain.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let response = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Bench", &[("A1", "2")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(response.calculated, "{:?}", response.calculation_problem);
    assert!(
        !response.changed_results_known,
        "baseline should be unknown"
    );
    assert!(response.changed_total < rows as usize);
    let (first_rev, first_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(first_rev, response.rev);
    assert!(
        first_ranges
            .iter()
            .any(|range| { range.range.contains(CellRef::new(1, 1)) })
    );
    assert!(
        first_ranges
            .iter()
            .all(|range| { !range.range.contains(CellRef::new(rows, 1)) })
    );
    let (second_rev, second_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(second_rev, response.rev);
    assert!(
        second_ranges.iter().any(|range| {
            range.sheet == "Bench"
                && range.range.contains(CellRef::new(1, 1))
                && range.range.contains(CellRef::new(rows, 1))
        }),
        "fallback event ranges should cover the used formula sheet: {second_ranges:?}"
    );
    assert!(
        response
            .changed_ranges
            .iter()
            .any(|range| range.range.contains(CellRef::new(rows, 1)))
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn events_are_sent_when_the_edit_caller_disconnects_before_calculation() {
    use rain_core::{CellRef, EditBatch, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A300000,B100:B300000)\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(150);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let batch = EditBatch {
        base_rev: overview.rev,
        ops: vec![sheet_set("Sheet1", &[("C1", "x")])],
        allow_changed_results: false,
        origin: None,
    };
    let url = format!("{}/v1/spreadsheets/Slow.sheet/edit", handle.base_url());
    let token = handle.local_token().to_owned();
    let request = tokio::spawn(async move {
        reqwest::Client::new()
            .post(url)
            .bearer_auth(token)
            .json(&batch)
            .send()
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    request.abort();
    let _ = request.await;
    let started = std::time::Instant::now();
    let (first_rev, first_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert!(
        started.elapsed() < Duration::from_millis(120),
        "edited-cells event should not wait for calculation: {:?}",
        started.elapsed()
    );
    assert!(
        first_ranges
            .iter()
            .any(|range| range.range.contains(CellRef::new(1, 3)))
    );
    let (second_rev, second_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(second_rev, first_rev);
    assert!(
        second_ranges.iter().any(|range| {
            range.sheet == "Sheet1"
                && range.range.contains(CellRef::new(1, 1))
                && range.range.contains(CellRef::new(1, 3))
        }),
        "unknown fallback ranges should cover formula sheet: {second_ranges:?}"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn outside_new_sheet_reports_created_and_never_read_delete_reports_deleted() {
    use rain_core::{SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Old.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    tokio::time::sleep(Duration::from_millis(200)).await;

    std::fs::remove_file(tmp.path().join("Old.sheet")).unwrap();
    let old = SpreadsheetPath::new("Old.sheet").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut saw_deleted = false;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetDeleted { path })) if path == old => {
                saw_deleted = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    assert!(
        saw_deleted,
        "deleting a never-read sheet should report deleted"
    );

    std::fs::write(
        tmp.path().join("Fresh.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n2\n",
    )
    .unwrap();
    let fresh = SpreadsheetPath::new("Fresh.sheet").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut created_event = false;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetCreated {
                path: event_path, ..
            })) if event_path == fresh => {
                created_event = true;
                break;
            }
            Ok(Some(VaultEvent::SpreadsheetUpdated { path, .. })) if path == fresh => {
                panic!("new outside sheet must report created, not updated");
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    assert!(created_event, "new outside sheet should report created");
    handle.shutdown().await;
}

#[tokio::test]
async fn timed_out_edit_saves_says_results_unknown_and_covers_formula_sheet() {
    use rain_core::{CellRef, EditBatch, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Busy.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(5);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let path = SpreadsheetPath::new("Busy.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let response = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![sheet_set("Sheet1", &[("C1", "saved")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(!response.calculated);
    assert!(response.calculation_problem.is_some());
    assert!(!response.changed_results_known);
    assert!(response.changed.is_empty());
    assert!(
        response.changed_ranges.iter().any(|range| {
            range.sheet == "Sheet1"
                && range.range.contains(CellRef::new(1, 1))
                && range.range.contains(CellRef::new(1, 3))
        }),
        "{:?}",
        response.changed_ranges
    );
    assert!(
        std::fs::read_to_string(tmp.path().join("Busy.sheet"))
            .unwrap()
            .contains("saved")
    );
    let (first_rev, _) = recv_sheet_update(&mut sub, &path).await;
    let (second_rev, second_ranges) = recv_sheet_update(&mut sub, &path).await;
    assert_eq!(first_rev, response.rev);
    assert_eq!(second_rev, response.rev);
    assert!(second_ranges.iter().any(|range| {
        range.range.contains(CellRef::new(1, 1)) && range.range.contains(CellRef::new(1, 3))
    }));
    handle.shutdown().await;
}

async fn wait_for_event(
    sub: &mut rain_client::EventSubscription,
    mut pred: impl FnMut(&rain_core::VaultEvent) -> bool,
) -> rain_core::VaultEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, sub.recv()).await {
            Ok(Some(ev)) if pred(&ev) => return ev,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("event stream ended"),
            Err(_) => panic!("timed out waiting for event"),
        }
    }
}

async fn collect_events_for(
    sub: &mut rain_client::EventSubscription,
    wait: Duration,
) -> Vec<rain_core::VaultEvent> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, sub.recv()).await {
            Ok(Some(ev)) => out.push(ev),
            Ok(None) => break,
            Err(_) => break,
        }
    }
    out
}

#[tokio::test]
async fn client_renames_and_deletes_spreadsheets_with_events_trash_and_folder_counts() {
    use rain_core::{
        EditBatch, FolderPath, PagePath, SpreadsheetPath, SpreadsheetRevision, VaultEvent,
    };
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    // Page and Spreadsheet with the same stem can sit side by side.
    let page = PagePath::new("Budget.md").unwrap();
    client.create_page(&page, None, Some("page")).await.unwrap();
    let lower = SpreadsheetPath::new("budget.sheet").unwrap();
    let created = client
        .create_spreadsheet(&lower, Some("Sheet1"))
        .await
        .unwrap();
    let renamed_case = SpreadsheetPath::new("Budget.sheet").unwrap();
    let renamed = client
        .rename_spreadsheet(&lower, &renamed_case, Some(created.rev))
        .await
        .unwrap();
    assert_eq!(renamed.path, renamed_case);
    assert_eq!(renamed.rev, created.rev);
    wait_for_event(&mut sub, |ev| {
        matches!(ev, VaultEvent::SpreadsheetRenamed { from, to, .. } if *from == lower && *to == renamed_case)
    })
    .await;
    assert!(client.read_spreadsheet(&renamed_case).await.is_ok());
    assert_eq!(client.read_page(page.as_str()).await.unwrap().path, page);

    // History survives rename: an edit based on the pre-rename revision succeeds.
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![sheet_set("Sheet1", &[("A1", "7")])],
        allow_changed_results: false,
        origin: None,
    };
    let edited = client
        .edit_spreadsheet(&renamed_case, &batch)
        .await
        .unwrap();
    assert_eq!(edited.rev.value(), created.rev.value() + 1);
    let _ = recv_sheet_update(&mut sub, &renamed_case).await;
    let _ = recv_sheet_update(&mut sub, &renamed_case).await;

    // Renaming over another existing Spreadsheet is refused.
    let other = SpreadsheetPath::new("Other.sheet").unwrap();
    client.create_spreadsheet(&other, None).await.unwrap();
    let err = client
        .rename_spreadsheet(&renamed_case, &other, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err:?}");
    assert!(client.read_spreadsheet(&renamed_case).await.is_ok());
    assert!(client.read_spreadsheet(&other).await.is_ok());

    // A stale revision is refused for rename.
    let stale = SpreadsheetRevision::new(created.rev.value());
    let dest = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    let err = client
        .rename_spreadsheet(&renamed_case, &dest, Some(stale))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::SpreadsheetConflict { .. }),
        "{err:?}"
    );
    assert!(tmp.path().join("Budget.sheet").is_file());
    assert!(!tmp.path().join("Work/Budget.sheet").exists());

    // Folder counts and listings include Spreadsheets.
    let work = FolderPath::new("Work").unwrap();
    client
        .create_spreadsheet(&dest, Some("Sheet1"))
        .await
        .unwrap();
    let note = PagePath::new("Work/Note.md").unwrap();
    client.create_page(&note, None, Some("note")).await.unwrap();
    let folders = client.list_folders().await.unwrap();
    let work_summary = folders.iter().find(|f| f.path == work).unwrap();
    assert_eq!(work_summary.page_count, 1);
    assert_eq!(work_summary.spreadsheet_count, 1);
    let (pages, sheets) = client
        .list_pages_and_spreadsheets(Some("Work"))
        .await
        .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(sheets.len(), 1);
    assert_eq!(sheets[0].path, dest);
    assert_eq!(client.vault_info().await.unwrap().spreadsheet_count, 3);

    // Deleting a folder with unmanaged files fails without moving anything.
    std::fs::write(tmp.path().join("Work/attachment.txt"), "keep").unwrap();
    let err = client.delete_folder(&work, false).await.unwrap_err();
    assert!(err.to_string().contains("does not manage"), "{err:?}");
    assert!(tmp.path().join("Work/Budget.sheet").is_file());
    assert!(tmp.path().join("Work/Note.md").is_file());
    std::fs::remove_file(tmp.path().join("Work/attachment.txt")).unwrap();

    // Rename the folder: sheets move with it and keep their revisions.
    let before_rev = client.read_spreadsheet(&dest).await.unwrap().rev;
    let studio = FolderPath::new("Studio").unwrap();
    let renamed_folder = client.rename_folder(&work, &studio, true).await.unwrap();
    assert_eq!(renamed_folder.path, studio);
    assert_eq!(renamed_folder.page_count, 1);
    assert_eq!(renamed_folder.spreadsheet_count, 1);
    let moved_sheet = SpreadsheetPath::new("Studio/Budget.sheet").unwrap();
    let after_rev = client.read_spreadsheet(&moved_sheet).await.unwrap().rev;
    assert_eq!(after_rev, before_rev);
    let moved_batch = EditBatch {
        base_rev: before_rev,
        ops: vec![sheet_set("Sheet1", &[("A2", "still works")])],
        allow_changed_results: false,
        origin: None,
    };
    client
        .edit_spreadsheet(&moved_sheet, &moved_batch)
        .await
        .unwrap();
    let _ = recv_sheet_update(&mut sub, &moved_sheet).await;
    let _ = recv_sheet_update(&mut sub, &moved_sheet).await;

    // Rain's folder rename must not come back from the watcher as outside sheet changes.
    let extra = collect_events_for(&mut sub, Duration::from_millis(500)).await;
    assert!(
        !extra.iter().any(|ev| matches!(
            ev,
            VaultEvent::SpreadsheetDeleted { .. }
                | VaultEvent::SpreadsheetCreated { .. }
                | VaultEvent::SpreadsheetUpdated { .. }
        )),
        "unexpected sheet events after folder rename: {extra:?}"
    );

    // Deleting the Spreadsheet reports an event and moves it to Trash.
    client
        .delete_spreadsheet(&moved_sheet, false)
        .await
        .unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::SpreadsheetDeleted { path } if *path == moved_sheet),
    )
    .await;
    assert!(!tmp.path().join("Studio/Budget.sheet").exists());
    let trash: Vec<_> = std::fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(trash.len(), 1, "trash: {trash:?}");
    assert!(trash[0].ends_with("Studio__Budget.sheet"));

    // Damaged Spreadsheets can be renamed and deleted through the client.
    let damaged = SpreadsheetPath::new("Broken.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Broken.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n",
    )
    .unwrap();
    let damaged_moved = SpreadsheetPath::new("Studio/Broken.sheet").unwrap();
    let renamed_damaged = client
        .rename_spreadsheet(&damaged, &damaged_moved, None)
        .await
        .unwrap();
    assert!(renamed_damaged.problem.is_some());
    client
        .delete_spreadsheet(&damaged_moved, false)
        .await
        .unwrap();
    assert!(!tmp.path().join("Studio/Broken.sheet").exists());

    // Deleting the folder moves remaining Pages and Spreadsheets to Trash.
    let folder_sheet = SpreadsheetPath::new("Studio/Remaining.sheet").unwrap();
    client
        .create_spreadsheet(&folder_sheet, None)
        .await
        .unwrap();
    client.delete_folder(&studio, false).await.unwrap();
    assert!(!tmp.path().join("Studio").exists());
    let trash: Vec<_> = std::fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(trash.len(), 4, "trash: {trash:?}");
    assert!(trash.iter().any(|n| n.ends_with("Studio__Note.md")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Broken.sheet")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Remaining.sheet")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Budget.sheet")));

    handle.shutdown().await;
}

#[tokio::test]
async fn client_calculation_running_during_rename_or_delete_never_revives_old_path() {
    use rain_core::{EditBatch, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let slow = "\
# rain-spreadsheet 1

@sheet Slow
@rows 1
plain\t42\t\t\t=SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)+SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)+SUMPRODUCT(A1:A1000000,B1:B1000000,C1:C1000000,D1:D1000000)
";
    std::fs::write(tmp.path().join("Slow.sheet"), slow).unwrap();
    std::fs::write(tmp.path().join("Delete.sheet"), slow).unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(500);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    let old = SpreadsheetPath::new("Slow.sheet").unwrap();
    let new = SpreadsheetPath::new("Slower.sheet").unwrap();
    let rev = client.read_spreadsheet(&old).await.unwrap().rev;
    let edit_client = client.clone();
    let old_for_task = old.clone();
    let edit_task = tokio::spawn(async move {
        edit_client
            .edit_spreadsheet(
                &old_for_task,
                &EditBatch {
                    base_rev: rev,
                    ops: vec![sheet_set("Slow", &[("F1", "edited")])],
                    allow_changed_results: false,
                    origin: None,
                },
            )
            .await
    });
    let first = wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::SpreadsheetUpdated { path, .. } if *path == old),
    )
    .await;
    assert!(matches!(first, VaultEvent::SpreadsheetUpdated { .. }));

    // Rename while the committed edit is still calculating.
    let renamed = client.rename_spreadsheet(&old, &new, None).await.unwrap();
    assert_eq!(renamed.path, new);
    let edit_result = tokio::time::timeout(Duration::from_secs(4), edit_task)
        .await
        .expect("edit finishes")
        .unwrap();
    assert!(edit_result.is_ok(), "{edit_result:?}");
    let events = collect_events_for(&mut sub, Duration::from_millis(600)).await;
    assert!(
        events.iter().any(|ev| matches!(ev, VaultEvent::SpreadsheetRenamed { from, to, .. } if *from == old && *to == new)),
        "rename event missing: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, VaultEvent::SpreadsheetUpdated { path, .. } if *path == old)),
        "stale calculation event revived old path: {events:?}"
    );
    assert!(!tmp.path().join("Slow.sheet").exists());
    assert!(tmp.path().join("Slower.sheet").is_file());

    // Delete while a committed edit is still calculating.
    let doomed = SpreadsheetPath::new("Delete.sheet").unwrap();
    let rev = client.read_spreadsheet(&doomed).await.unwrap().rev;
    let edit_client = client.clone();
    let doomed_for_task = doomed.clone();
    let edit_task = tokio::spawn(async move {
        edit_client
            .edit_spreadsheet(
                &doomed_for_task,
                &EditBatch {
                    base_rev: rev,
                    ops: vec![sheet_set("Slow", &[("G1", "edited")])],
                    allow_changed_results: false,
                    origin: None,
                },
            )
            .await
    });
    let first = wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::SpreadsheetUpdated { path, .. } if *path == doomed),
    )
    .await;
    assert!(matches!(first, VaultEvent::SpreadsheetUpdated { .. }));
    client.delete_spreadsheet(&doomed, false).await.unwrap();
    let edit_result = tokio::time::timeout(Duration::from_secs(4), edit_task)
        .await
        .expect("edit finishes")
        .unwrap();
    assert!(edit_result.is_ok(), "{edit_result:?}");
    let events = collect_events_for(&mut sub, Duration::from_millis(600)).await;
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, VaultEvent::SpreadsheetDeleted { path } if *path == doomed)),
        "delete event missing: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, VaultEvent::SpreadsheetUpdated { path, .. } if *path == doomed)),
        "stale calculation event revived deleted path: {events:?}"
    );
    assert!(!tmp.path().join("Delete.sheet").exists());
    assert!(client.read_spreadsheet(&doomed).await.is_err());

    handle.shutdown().await;
}

#[tokio::test]
async fn client_reports_outside_sheet_rename_as_deleted_old_and_created_new() {
    use rain_core::{SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Old.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    tokio::time::sleep(Duration::from_millis(250)).await;

    std::fs::rename(tmp.path().join("Old.sheet"), tmp.path().join("New.sheet")).unwrap();
    let old = SpreadsheetPath::new("Old.sheet").unwrap();
    let new = SpreadsheetPath::new("New.sheet").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut saw_deleted = false;
    let mut saw_created = false;
    while tokio::time::Instant::now() < deadline && !(saw_deleted && saw_created) {
        match tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetDeleted { path })) if path == old => {
                saw_deleted = true;
            }
            Ok(Some(VaultEvent::SpreadsheetCreated { path, .. })) if path == new => {
                saw_created = true;
            }
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => panic!("event stream ended"),
        }
    }
    assert!(saw_deleted, "missing deleted event for old path");
    assert!(saw_created, "missing created event for new path");
    let listed = client.list_spreadsheets().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, new);
    handle.shutdown().await;
}
#[tokio::test]
async fn client_links_rename_and_search_spreadsheets_against_server() {
    use rain_core::{PagePath, SearchHit, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let page = PagePath::new("Budget.md").unwrap();
    client
        .create_page(&page, Some("Budget"), Some("Page about 2000"))
        .await
        .unwrap();
    let sheet = SpreadsheetPath::new("Household/Budget.sheet").unwrap();
    client
        .create_spreadsheet(&sheet, Some("Spending"))
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&sheet).await.unwrap();
    let edited = client
        .edit_spreadsheet(
            &sheet,
            &rain_core::EditBatch {
                base_rev: overview.rev,
                allow_changed_results: false,
                ops: vec![sheet_set(
                    "Spending",
                    &[("A1", "Groceries"), ("B1", "1000"), ("C1", "=B1*2")],
                )],
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(edited.calculated, "{:?}", edited.calculation_problem);

    let referrer = PagePath::new("Referrer.md").unwrap();
    client
        .create_page(
            &referrer,
            Some("Referrer"),
            Some(
                "---\nid: ref-1\ncustom: keep-me\n---\nSee [[Budget]] and [[Budget.sheet|this month]].\n\n`[[Budget.sheet]]`\n\n```md\n[[Budget.sheet]]\n```\n",
            ),
        )
        .await
        .unwrap();

    // Backlinks resolve plain links to the Page and .sheet links to the Spreadsheet.
    let page_bl = client.backlinks("Budget").await.unwrap();
    assert_eq!(page_bl.backlinks.len(), 1);
    assert!(
        page_bl.backlinks[0]
            .target_raw
            .eq_ignore_ascii_case("Budget")
    );
    let sheet_bl = client.backlinks("Budget.sheet").await.unwrap();
    assert_eq!(sheet_bl.backlinks.len(), 1);
    assert_eq!(sheet_bl.backlinks[0].target_raw, "Budget.sheet");
    assert_eq!(sheet_bl.backlinks[0].source_path, referrer);

    // Search returns both kinds with distinct shapes and detailed Spreadsheet hits.
    let hits = search_settled(&client, "2000", 10).await;
    let page_hit = hits
        .iter()
        .find(|hit| matches!(hit, SearchHit::Page(h) if h.path == page))
        .expect("page hit");
    let page_json = serde_json::to_value(page_hit).unwrap();
    let mut keys: Vec<&str> = page_json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["path", "score", "snippet", "title"]);
    let sheet_hit = hits
        .iter()
        .find_map(|hit| match hit {
            SearchHit::Spreadsheet(h) if h.path == sheet => Some(h),
            _ => None,
        })
        .expect("spreadsheet hit");
    assert_eq!(sheet_hit.kind, "spreadsheet");
    assert_eq!(sheet_hit.sheet, "Spending");
    assert_eq!(sheet_hit.cell, "C1");
    assert!(sheet_hit.row.contains("Groceries"), "{}", sheet_hit.row);
    assert!(sheet_hit.row.contains("2000"), "{}", sheet_hit.row);
    let hit_json = serde_json::to_value(SearchHit::Spreadsheet(sheet_hit.clone())).unwrap();
    assert_eq!(hit_json["kind"], "spreadsheet");
    assert_eq!(hit_json["path"], "Household/Budget.sheet");

    // Results that change after an edit are searchable by the new displayed value.
    let overview = client.read_spreadsheet(&sheet).await.unwrap();
    let edited = client
        .edit_spreadsheet(
            &sheet,
            &rain_core::EditBatch {
                base_rev: overview.rev,
                allow_changed_results: false,
                ops: vec![sheet_set("Spending", &[("B1", "1500")])],
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(edited.calculated);
    let updated = search_settled(&client, "3000", 10).await;
    assert!(
        updated.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet && h.cell == "C1")
        )
    );
    let old = search_settled(&client, "2000", 10).await;
    assert!(
        !old.iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet))
    );

    // Renaming updates the Spreadsheet's links but leaves Page links, code and frontmatter alone.
    let renamed = SpreadsheetPath::new("Finances.sheet").unwrap();
    client
        .rename_spreadsheet(&sheet, &renamed, None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(tmp.path().join("Referrer.md")).unwrap();
    assert!(text.contains("[[Budget]]"), "{text}");
    assert!(text.contains("[[Finances.sheet|this month]]"), "{text}");
    assert!(text.contains("custom: keep-me"), "{text}");
    assert!(text.contains("`[[Budget.sheet]]`"), "{text}");
    assert!(text.contains("```md\n[[Budget.sheet]]\n```"), "{text}");
    assert_eq!(
        client
            .backlinks("Finances.sheet")
            .await
            .unwrap()
            .backlinks
            .len(),
        1
    );
    assert!(
        !client
            .backlinks("Budget.sheet")
            .await
            .unwrap_err()
            .to_string()
            .is_empty()
    );

    // Outside changes are indexed and searchable.
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let outside = SpreadsheetPath::new("Outside.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Outside.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Notes\n@rows 1\nExternal Marker\n",
    )
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut created = false;
    while tokio::time::Instant::now() < deadline && !created {
        match tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetCreated { path, .. })) if path == outside => {
                created = true;
            }
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => panic!("event stream ended"),
        }
    }
    assert!(created, "outside sheet creation event");
    let outside_hits = search_settled(&client, "External Marker", 10).await;
    assert!(
        outside_hits
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == outside))
    );
    sub.close().await;

    // Deleting the index and restarting finds everything again.
    handle.shutdown().await;
    for suffix in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = std::fs::remove_file(tmp.path().join(".rain").join(suffix));
    }
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let rebuilt = search_settled(&client, "3000", 10).await;
    assert!(rebuilt.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == renamed && h.sheet == "Spending")
    ));
    let page_again = client.read_page("Budget").await.unwrap();
    assert_eq!(page_again.path, page);
    handle.shutdown().await;
}

#[tokio::test]
async fn client_search_finds_failed_calculation_by_stored_contents() {
    use rain_core::{SearchHit, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nQuarterly Report\t=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(25);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let hits = search_settled(&client, "Quarterly", 10).await;
    assert!(hits.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == SpreadsheetPath::new("Slow.sheet").unwrap())
    ));
    let formula = search_settled(&client, "SUMPRODUCT", 10).await;
    assert!(formula.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == SpreadsheetPath::new("Slow.sheet").unwrap())
    ));
    handle.shutdown().await;
}

#[tokio::test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
async fn benchmarks_first_index_of_100_000_cells() {
    use rain_core::{CellRef, CellValue, Sheet, Spreadsheet, SpreadsheetPath, Vault};
    let tmp = TempDir::new().unwrap();
    let rows = 100_000u32;
    let mut sheet = Sheet::new("Bench");
    sheet
        .cells
        .insert(CellRef::new(1, 1), CellValue::Number(1.0));
    for row in 2..=rows {
        sheet.cells.insert(
            CellRef::new(row, 1),
            CellValue::Formula(format!("=A{}+1", row - 1)),
        );
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let path = SpreadsheetPath::new("Bench.sheet").unwrap();
    let file_text = spreadsheet.to_text();
    std::fs::write(tmp.path().join("Bench.sheet"), &file_text).unwrap();

    let started = std::time::Instant::now();
    let vault = Vault::open(tmp.path()).unwrap();
    let elapsed = started.elapsed();
    let hits = vault.search("100000", 10).unwrap();
    let displayed_indexed = hits.iter().any(|hit| {
        matches!(hit, rain_core::SearchHit::Spreadsheet(h) if h.path == path && h.cell == "A100000")
    });
    drop(vault);
    let mut index_bytes = 0u64;
    for suffix in ["index.db", "index.db-wal", "index.db-shm"] {
        if let Ok(meta) = std::fs::metadata(tmp.path().join(".rain").join(suffix)) {
            index_bytes += meta.len();
        }
    }
    eprintln!(
        "first index of 100,000 cells: {elapsed:?}, source {} bytes, index {} bytes, displayed_indexed={displayed_indexed}",
        file_text.len(),
        index_bytes
    );
}

#[tokio::test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
async fn benchmarks_server_start_pages_open_with_large_sheets() {
    use rain_core::{CellRef, CellValue, PagePath, Sheet, Spreadsheet};
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Page.md"), "# Page\n\nhello\n").unwrap();
    for index in 0..3u32 {
        let rows = 100_000u32;
        let mut sheet = Sheet::new("Bench");
        sheet
            .cells
            .insert(CellRef::new(1, 1), CellValue::Number(1.0));
        for row in 2..=rows {
            sheet.cells.insert(
                CellRef::new(row, 1),
                CellValue::Formula(format!("=A{}+1", row - 1)),
            );
        }
        let spreadsheet = Spreadsheet::new(vec![sheet]);
        std::fs::write(
            tmp.path().join(format!("Big{index}.sheet")),
            spreadsheet.to_text(),
        )
        .unwrap();
    }
    let started = std::time::Instant::now();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let start_elapsed = started.elapsed();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let page_started = std::time::Instant::now();
    let page = client
        .read_page(PagePath::new("Page.md").unwrap().as_str())
        .await
        .unwrap();
    let page_elapsed = page_started.elapsed();
    assert_eq!(page.title, "Page");
    eprintln!(
        "server start with three 100,000-cell sheets: {start_elapsed:?}; first Page open: {page_elapsed:?}"
    );
    handle.shutdown().await;
}
async fn expect_sheet_hit(
    client: &RainClient,
    path: &rain_core::SpreadsheetPath,
    query: &str,
    sheet: &str,
    cell: &str,
) {
    let hits = search_settled(client, query, 10).await;
    assert!(
        hits.iter().any(|hit| {
            matches!(
                hit,
                rain_core::SearchHit::Spreadsheet(hit)
                    if hit.path == *path && hit.sheet == sheet && hit.cell == cell
            )
        }),
        "missing {query:?} at {sheet}!{cell}: {hits:?}"
    );
}

async fn expect_no_sheet_hit(
    client: &RainClient,
    path: &rain_core::SpreadsheetPath,
    query: &str,
    sheet: Option<&str>,
) {
    let hits = search_settled(client, query, 10).await;
    assert!(
        !hits.iter().any(|hit| {
            matches!(
                hit,
                rain_core::SearchHit::Spreadsheet(hit)
                    if hit.path == *path && sheet.is_none_or(|name| hit.sheet == name)
            )
        }),
        "unexpected {query:?} hit in {sheet:?}: {hits:?}"
    );
}

async fn expect_only_sheet_cells(
    client: &RainClient,
    path: &rain_core::SpreadsheetPath,
    query: &str,
    expected: &[(&str, &str)],
) {
    let hits = search_settled(client, query, 10).await;
    let mut got: Vec<(String, String)> = hits
        .iter()
        .filter_map(|hit| match hit {
            rain_core::SearchHit::Spreadsheet(hit) if hit.path == *path => {
                Some((hit.sheet.clone(), hit.cell.clone()))
            }
            _ => None,
        })
        .collect();
    got.sort();
    got.dedup();
    let mut want: Vec<(String, String)> = expected
        .iter()
        .map(|(sheet, cell)| ((*sheet).to_owned(), (*cell).to_owned()))
        .collect();
    want.sort();
    assert_eq!(got, want, "unexpected cells for {query:?}: {hits:?}");
}

async fn search_settled(
    client: &RainClient,
    query: &str,
    limit: usize,
) -> Vec<rain_core::SearchHit> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let results = client.search_results(query, limit).await.unwrap();
        if !results.indexing {
            return results.hits;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "search indexing did not settle for query {query:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn structural_edits_update_search_hits_and_undo_restores_them() {
    use rain_core::{EditBatch, EditOp, SpreadsheetPath, SpreadsheetRevision};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Search.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nAlpha\n@rows 3\nBeta\n@rows 5\nGamma\n\n@sheet Archive\n@rows 1\nArchive\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Search.sheet").unwrap();
    let _ = search_settled(&client, "Alpha", 10).await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A1")]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A3")]).await;
    expect_only_sheet_cells(&client, &path, "Gamma", &[("Data", "A5")]).await;
    expect_sheet_hit(&client, &path, "Archive", "Archive", "A1").await;

    let edit = |base_rev: SpreadsheetRevision, ops: Vec<EditOp>| {
        let client = client.clone();
        let path = path.clone();
        async move {
            let batch = EditBatch {
                base_rev,
                ops,
                allow_changed_results: false,
                origin: None,
            };
            match client.edit_spreadsheet(&path, &batch).await {
                Ok(response) => response,
                Err(rain_client::ClientError::ResultChangeRefused { .. }) => {
                    let mut accepted = batch;
                    accepted.allow_changed_results = true;
                    client.edit_spreadsheet(&path, &accepted).await.unwrap()
                }
                Err(error) => panic!("edit failed: {error:?}"),
            }
        }
    };

    // Inserting a row moves each filled cell down and search follows the new addresses.
    let rev = client.read_spreadsheet(&path).await.unwrap().rev;
    let inserted = edit(
        rev,
        vec![EditOp::InsertRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        }],
    )
    .await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A2")]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A4")]).await;
    expect_only_sheet_cells(&client, &path, "Gamma", &[("Data", "A6")]).await;
    let undone = edit(inserted.rev, inserted.reverse.ops).await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A1")]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A3")]).await;
    expect_only_sheet_cells(&client, &path, "Gamma", &[("Data", "A5")]).await;

    // Deleting a row removes its hits and search follows the rows below.
    let deleted = edit(
        undone.rev,
        vec![EditOp::DeleteRows {
            sheet: "Data".into(),
            row: 1,
            count: 1,
            restore: None,
        }],
    )
    .await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A2")]).await;
    expect_only_sheet_cells(&client, &path, "Gamma", &[("Data", "A4")]).await;
    let undone = edit(deleted.rev, deleted.reverse.ops).await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A1")]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A3")]).await;
    expect_only_sheet_cells(&client, &path, "Gamma", &[("Data", "A5")]).await;

    // Renaming a Sheet moves the hits to the new Sheet name and old-name hits disappear.
    let renamed = edit(
        undone.rev,
        vec![EditOp::RenameSheet {
            sheet: "Data".into(),
            name: "Plan".into(),
            restore: None,
        }],
    )
    .await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Plan", "A1")]).await;
    expect_no_sheet_hit(&client, &path, "Data", None).await;
    let undone = edit(renamed.rev, renamed.reverse.ops).await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A1")]).await;
    expect_no_sheet_hit(&client, &path, "Plan", None).await;

    // Deleting a Sheet drops its hits; undo restores them.
    let deleted = edit(
        undone.rev,
        vec![EditOp::DeleteSheet {
            sheet: "Data".into(),
            restore: None,
        }],
    )
    .await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[]).await;
    expect_sheet_hit(&client, &path, "Archive", "Archive", "A1").await;
    let _ = edit(deleted.rev, deleted.reverse.ops).await;
    expect_only_sheet_cells(&client, &path, "Alpha", &[("Data", "A1")]).await;
    expect_only_sheet_cells(&client, &path, "Beta", &[("Data", "A3")]).await;
    expect_sheet_hit(&client, &path, "Archive", "Archive", "A1").await;
    handle.shutdown().await;
}

/// Stops a broken server from hanging the test. Not a speed limit: indexing is held, so
/// a request that waits for it would never finish.
async fn while_held<T>(what: &str, request: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), request)
        .await
        .unwrap_or_else(|_| panic!("{what} waited for indexing"))
}

async fn wait_until_held(hold: &rain_core::sheet_index::SpreadsheetIndexHold) {
    let hold = hold.clone();
    let held = tokio::task::spawn_blocking(move || hold.wait_until_held(Duration::from_secs(20)))
        .await
        .unwrap();
    assert!(held, "no background indexing was scheduled");
}

#[tokio::test]
async fn client_search_never_waits_for_heavy_indexing_and_reports_indexing() {
    use rain_core::sheet_index::SpreadsheetIndexHold;
    use rain_core::{EditBatch, EditOp, SearchHit, SpreadsheetPath};
    let has_cell = |hits: &[SearchHit], cell: &str| {
        hits.iter().any(|hit| {
            matches!(hit, SearchHit::Spreadsheet(h) if h.path.as_str() == "Heavy.sheet" && h.cell == cell)
        })
    };
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Page.md"), "# Page\n\nhello\n").unwrap();
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Heavy\n@rows 1\n");
    for row in 1..=2_000u32 {
        use std::fmt::Write as _;
        let _ = write!(&mut text, "{row}");
        if row <= 40 {
            text.push_str("\t=SUM(A1:A100)");
        }
        text.push('\n');
    }
    std::fs::write(tmp.path().join("Heavy.sheet"), text).unwrap();

    let hold = SpreadsheetIndexHold::default();
    hold.hold();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_index_hold = Some(hold.clone());
    // A late file event for the files above would want the write lock the hold keeps.
    cfg.enable_watcher = false;
    let handle = while_held("server start", RainServer::start(cfg))
        .await
        .unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    wait_until_held(&hold).await;

    let first = while_held("search", client.search_results("1999", 10))
        .await
        .unwrap();
    assert!(first.indexing, "search did not report pending indexing");
    assert!(first.hits.is_empty(), "{:?}", first.hits);

    // Many concurrent searches must not block opening a Page either.
    let mut search_tasks = Vec::new();
    for _ in 0..40 {
        let searcher = client.clone();
        search_tasks.push(tokio::spawn(async move {
            searcher.search_results("1999", 10).await.unwrap()
        }));
    }
    let page = while_held("Page open", client.read_page("Page.md"))
        .await
        .unwrap();
    assert_eq!(page.title, "Page");
    for task in search_tasks {
        let results = while_held("concurrent search", task).await.unwrap();
        assert!(results.indexing);
    }

    hold.release();
    let hits = search_settled(&client, "1999", 10).await;
    assert!(has_cell(&hits, "A1999"), "{hits:?}");

    // A structural edit replies before its background re-index finishes, and search
    // still follows the moved cell once indexing settles.
    let sheet = SpreadsheetPath::new("Heavy.sheet").unwrap();
    let overview = client.read_spreadsheet(&sheet).await.unwrap();
    hold.hold();
    let batch = EditBatch {
        base_rev: overview.rev,
        ops: vec![EditOp::InsertRows {
            sheet: "Heavy".into(),
            row: 1,
            count: 1,
            restore: None,
        }],
        allow_changed_results: false,
        origin: None,
    };
    let edited = while_held("structural edit", client.edit_spreadsheet(&sheet, &batch))
        .await
        .unwrap();
    assert!(edited.calculated, "{:?}", edited.calculation_problem);
    wait_until_held(&hold).await;
    let right_after = while_held("search after edit", client.search_results("1999", 10))
        .await
        .unwrap();
    assert!(
        right_after.indexing,
        "structural edit did not schedule background indexing"
    );
    assert!(
        has_cell(&right_after.hits, "A1999"),
        "held indexing already changed the results: {:?}",
        right_after.hits
    );

    hold.release();
    let hits = search_settled(&client, "1999", 10).await;
    assert!(has_cell(&hits, "A2000"), "{hits:?}");
    assert!(!has_cell(&hits, "A1999"), "{hits:?}");
    handle.shutdown().await;
}

#[tokio::test]
async fn client_quick_edits_combine_and_failed_results_clear_old_values() {
    use rain_core::{EditBatch, SearchHit, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t=A1+1\n");
    for row in 2..=300u32 {
        use std::fmt::Write as _;
        let _ = writeln!(&mut text, "\t=A1+{row}");
    }
    std::fs::write(tmp.path().join("Grid.sheet"), text).unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(500);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Grid.sheet").unwrap();
    let _ = search_settled(&client, "301", 10).await;

    let overview = client.read_spreadsheet(&path).await.unwrap();
    let first = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                allow_changed_results: false,
                ops: vec![sheet_set("Data", &[("A1", "100")])],
                origin: None,
            },
        )
        .await
        .unwrap();
    let second = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: first.rev,
                allow_changed_results: false,
                ops: vec![sheet_set("Data", &[("Z9", "5")])],
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(second.calculated);
    let hits = search_settled(&client, "400", 10).await;
    assert!(
        hits.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "B300")
        ),
        "new combined result missing: {hits:?}"
    );
    let old = search_settled(&client, "301", 10).await;
    assert!(
        !old.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "B300")
        ),
        "old result still indexed: {old:?}"
    );
    assert!(
        search_settled(&client, "5", 10).await.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "Z9")
        )
    );
    handle.shutdown().await;

    // A failed calculation must clear older displayed results rather than leave them current.
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Fail.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n100\t=A1+1\t1\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(25);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Fail.sheet").unwrap();
    let initial = search_settled(&client, "101", 10).await;
    assert!(
        initial.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "B1")
        )
    );
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let timed_out = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                allow_changed_results: false,
                ops: vec![sheet_set(
                    "Data",
                    &[
                        ("A1", "200"),
                        ("C1", "=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)"),
                    ],
                )],
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(!timed_out.calculated);
    let stale = search_settled(&client, "101", 10).await;
    assert!(
        !stale.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "B1")
        ),
        "stale result stayed searchable: {stale:?}"
    );
    let formula = search_settled(&client, "SUMPRODUCT", 10).await;
    assert!(
        formula.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "C1")
        )
    );
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let repaired = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                allow_changed_results: false,
                ops: vec![sheet_set("Data", &[("C1", "=1")])],
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(repaired.calculated);
    let repaired_hits = search_settled(&client, "201", 10).await;
    assert!(
        repaired_hits.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path && h.cell == "B1")
        ),
        "owed ranges were not retried: {repaired_hits:?}"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_reads_data_edges_for_long_columns_gaps_and_empty_columns() {
    use rain_core::{CellRef, EdgeDirection, SpreadsheetPath};
    use std::fmt::Write as _;
    let tmp = TempDir::new().unwrap();
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n");
    for row in 1..=9000u32 {
        let filled = row <= 100 || row == 500 || (1000..=2000).contains(&row) || row == 9000;
        if filled {
            let _ = writeln!(text, "{row}");
        } else {
            text.push('\n');
        }
    }
    text.push_str("\n@sheet Empty\n@rows 1\nA1\nA2\n");
    std::fs::write(tmp.path().join("Edges.sheet"), text).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Edges.sheet").unwrap();
    let edge = |from: &'static str, dir: EdgeDirection| {
        let client = client.clone();
        let path = path.clone();
        async move {
            let from = CellRef::parse_a1(from).unwrap();
            client
                .spreadsheet_edge(&path, Some("S"), from, dir)
                .await
                .unwrap()
                .target
                .to_a1()
        }
    };
    assert_eq!(edge("A1", EdgeDirection::Down).await, "A100");
    assert_eq!(edge("A101", EdgeDirection::Down).await, "A500");
    assert_eq!(edge("A500", EdgeDirection::Down).await, "A1000");
    assert_eq!(edge("A1000", EdgeDirection::Down).await, "A2000");
    assert_eq!(edge("A2001", EdgeDirection::Down).await, "A9000");
    assert_eq!(edge("A9000", EdgeDirection::Down).await, "A1048576");
    assert_eq!(edge("A9000", EdgeDirection::Up).await, "A2000");
    assert_eq!(edge("A2001", EdgeDirection::Up).await, "A1000");
    assert_eq!(edge("A999", EdgeDirection::Up).await, "A500");
    assert_eq!(edge("A500", EdgeDirection::Up).await, "A100");
    assert_eq!(edge("A1", EdgeDirection::Up).await, "A1");
    let empty = CellRef::parse_a1("B1").unwrap();
    let down = client
        .spreadsheet_edge(&path, Some("Empty"), empty, EdgeDirection::Down)
        .await
        .unwrap();
    assert_eq!(down.target.to_a1(), "B1048576");
    let right = client
        .spreadsheet_edge(&path, Some("Empty"), empty, EdgeDirection::Right)
        .await
        .unwrap();
    assert_eq!(right.target.to_a1(), "XFD1");
    handle.shutdown().await;
}

#[tokio::test]
async fn client_structural_edits_events_structure_conflicts_and_reverse() {
    use rain_core::{CellRef, EditBatch, EditOp, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Structure.sheet").unwrap();
    let created = client.create_spreadsheet(&path, None).await.unwrap();
    let initial = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![
                    sheet_set(
                        "Sheet1",
                        &[
                            ("A1", "10"),
                            ("A2", "20"),
                            ("B1", "=SUM(A1:A2)"),
                            ("C1", "=Other!A1"),
                        ],
                    ),
                    EditOp::AddSheet {
                        name: "Other".into(),
                        index: None,
                        restore: None,
                    },
                    sheet_set("Other", &[("A1", "=Sheet1!B1")]),
                ],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let before_insert = std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap();
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let inserted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: initial.rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "Sheet1".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(inserted.calculated, "{:?}", inserted.calculation_problem);
    let structure = inserted.structure.as_ref().expect("structure in reply");
    assert_eq!(structure.rows_or_columns_moved, vec!["Sheet1"]);
    assert!(!structure.sheets_changed);
    assert!(
        inserted.changed_ranges.iter().any(|range| {
            range.sheet == "Sheet1"
                && range.range.contains(CellRef::parse_a1("B2").unwrap())
                && range.range.contains(CellRef::parse_a1("A3").unwrap())
        }),
        "{:?}",
        inserted.changed_ranges
    );
    let cells = client
        .read_spreadsheet_cells(
            &path,
            Some("Other"),
            Some(rain_core::CellRange::parse_a1("A1").unwrap()),
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(cells.cells[0].contents.to_string(), "=Sheet1!B2");
    assert_eq!(cells.cells[0].displayed, "30");
    // Both events carry the structural change.
    for _ in 0..2 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, sub.recv()).await {
                Ok(Some(VaultEvent::SpreadsheetUpdated {
                    path: event_path,
                    rev,
                    structure: Some(event_structure),
                    changed_ranges,
                })) if event_path == path && rev == inserted.rev => {
                    assert_eq!(event_structure.rows_or_columns_moved, vec!["Sheet1"]);
                    assert!(
                        changed_ranges
                            .iter()
                            .any(|range| range.range.contains(CellRef::parse_a1("B2").unwrap()))
                    );
                    break;
                }
                Ok(Some(_)) => continue,
                Ok(None) => panic!("event stream ended"),
                Err(_) => panic!("timed out waiting for structural event"),
            }
        }
    }
    // A stale batch from before rows moved is refused with a reason.
    let stale = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: initial.rev,
                ops: vec![sheet_set("Sheet1", &[("C1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    match stale {
        ClientError::SpreadsheetConflict {
            current_rev,
            reason,
            ..
        } => {
            assert_eq!(current_rev, inserted.rev);
            assert!(reason.contains("rows or columns moved"), "{reason}");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    // Reversing restores the exact earlier bytes.
    let undone = client
        .edit_spreadsheet(&path, &inserted.reverse)
        .await
        .unwrap();
    assert!(undone.calculated, "{:?}", undone.calculation_problem);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap(),
        before_insert
    );
    // Rename a Sheet to a name needing quotes, then reverse exactly.
    let mut sub2 = client.subscribe_events().unwrap();
    assert!(sub2.wait_connected(Duration::from_secs(3)).await);
    let renamed = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: undone.rev,
                ops: vec![EditOp::RenameSheet {
                    sheet: "Other".into(),
                    name: "It's Other".into(),
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(renamed.structure.as_ref().unwrap().sheets_changed);
    let after_rename = std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap();
    assert!(after_rename.contains("@sheet It's Other"));
    assert!(after_rename.contains("='It''s Other'!A1"));
    let reverted = client
        .edit_spreadsheet(&path, &renamed.reverse)
        .await
        .unwrap();
    assert!(reverted.calculated);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap(),
        before_insert
    );
    // Deleting a Sheet turns references to it into #REF!, and undo restores text.
    let renamed_again = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: reverted.rev,
                ops: vec![sheet_set("Other", &[("A2", "='Sheet1'!B1+1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let file_before_delete = std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap();
    let deleted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: renamed_again.rev,
                ops: vec![EditOp::DeleteSheet {
                    sheet: "Sheet1".into(),
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(deleted.calculated);
    assert!(deleted.structure.as_ref().unwrap().sheets_changed);
    let deleted_file = std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap();
    assert!(deleted_file.contains("=#REF!"));
    let undeleted = client
        .edit_spreadsheet(&path, &deleted.reverse)
        .await
        .unwrap();
    assert!(undeleted.calculated);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Structure.sheet")).unwrap(),
        file_before_delete
    );
    sub.close().await;
    sub2.close().await;
    handle.shutdown().await;
}

#[tokio::test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
async fn benchmarks_structural_edits_through_server() {
    use rain_core::{CellRef, CellValue, EditBatch, EditOp, Sheet, Spreadsheet, SpreadsheetPath};
    // Delete 1,000,000 rows on a small file.
    let tmp = TempDir::new().unwrap();
    let mut sheet = Sheet::new("Million");
    sheet
        .cells
        .insert(CellRef::new(5, 1), CellValue::Number(10.0));
    sheet.cells.insert(
        CellRef::new(1_048_576, 2),
        CellValue::Formula("=A5+1".into()),
    );
    let path = SpreadsheetPath::new("Million.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Million.sheet"),
        Spreadsheet::new(vec![sheet]).to_text(),
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let started = std::time::Instant::now();
    let deleted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::DeleteRows {
                    sheet: "Million".into(),
                    row: 1,
                    count: 1_000_000,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let delete_elapsed = started.elapsed();
    assert!(deleted.calculated, "{:?}", deleted.calculation_problem);
    eprintln!("server delete 1,000,000 rows: {delete_elapsed:?}");
    handle.shutdown().await;

    // Insert and then delete one row above 100,000 formulas.
    let tmp = TempDir::new().unwrap();
    let rows = 100_001u32;
    let mut sheet = Sheet::new("Bench");
    sheet
        .cells
        .insert(CellRef::new(1, 1), CellValue::Number(1.0));
    for row in 2..=rows {
        sheet.cells.insert(
            CellRef::new(row, 1),
            CellValue::Formula(format!("=A{}+1", row - 1)),
        );
    }
    let path = SpreadsheetPath::new("Bench.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Bench.sheet"),
        Spreadsheet::new(vec![sheet]).to_text(),
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let _ = search_settled(&client, "index-flush", 10).await;
    let warm = client
        .read_spreadsheet_cells(&path, None, None, None, Some(10))
        .await
        .unwrap();
    assert!(
        warm.calculation_problem.is_none(),
        "{:?}",
        warm.calculation_problem
    );
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let started = std::time::Instant::now();
    let inserted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "Bench".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let insert_elapsed = started.elapsed();
    assert!(inserted.calculated, "{:?}", inserted.calculation_problem);
    eprintln!("server insert one row above 100,000 formulas: {insert_elapsed:?}");
    let _ = search_settled(&client, "index-flush", 10).await;
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let started = std::time::Instant::now();
    let deleted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::DeleteRows {
                    sheet: "Bench".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let delete_elapsed = started.elapsed();
    assert!(deleted.calculated, "{:?}", deleted.calculation_problem);
    eprintln!("server delete one row above 100,000 formulas: {delete_elapsed:?}");
    handle.shutdown().await;
}

#[tokio::test]
async fn client_undoes_deleting_50_000_rows_and_reports_not_compared_for_slow_sheet() {
    use rain_core::{EditBatch, EditOp, SpreadsheetPath};
    use std::fmt::Write as _;
    let tmp = TempDir::new().unwrap();
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n");
    for row in 1..=50_000 {
        let _ = writeln!(text, "{row}\tvalue-{row}\t=1+{row}");
    }
    std::fs::write(tmp.path().join("Large.sheet"), &text).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Large.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let deleted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::DeleteRows {
                    sheet: "Sheet1".into(),
                    row: 1,
                    count: 50_000,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(deleted.calculated, "{:?}", deleted.calculation_problem);
    assert!(deleted.results_compared, "{:?}", deleted.comparison_problem);
    let after_delete = std::fs::read_to_string(tmp.path().join("Large.sheet")).unwrap();
    let reversed = client
        .edit_spreadsheet(&path, &deleted.reverse)
        .await
        .unwrap();
    assert!(reversed.calculated, "{:?}", reversed.calculation_problem);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Large.sheet")).unwrap(),
        text
    );
    let redo = client
        .edit_spreadsheet(&path, &reversed.reverse)
        .await
        .unwrap();
    assert!(redo.calculated, "{:?}", redo.calculation_problem);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Large.sheet")).unwrap(),
        after_delete
    );
    let undone_again = client.edit_spreadsheet(&path, &redo.reverse).await.unwrap();
    assert!(
        undone_again.calculated,
        "{:?}",
        undone_again.calculation_problem
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Large.sheet")).unwrap(),
        text
    );
    handle.shutdown().await;

    // A slow Spreadsheet still saves a structural edit; results are not compared.
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(25);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let inserted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "Sheet1".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(!inserted.results_compared);
    assert!(
        inserted
            .comparison_problem
            .as_deref()
            .is_some_and(|reason| reason.contains("not compared")),
        "{:?}",
        inserted.comparison_problem
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Slow.sheet")).unwrap(),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 2\n=SUMPRODUCT(A101:A900001,B101:B900001)+SUMPRODUCT(A101:A900001,B101:B900001)+SUMPRODUCT(A101:A900001,B101:B900001)+SUMPRODUCT(A101:A900001,B101:B900001)\n"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn slow_structural_check_does_not_block_page_reads() {
    use rain_core::{EditBatch, EditOp, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("Note.md"), "# Note\n\nhello\n").unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(25);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let editor = client.clone();
    let path_for_edit = path.clone();
    let edit_task = tokio::spawn(async move {
        editor
            .edit_spreadsheet(
                &path_for_edit,
                &EditBatch {
                    base_rev: overview.rev,
                    ops: vec![EditOp::InsertRows {
                        sheet: "Sheet1".into(),
                        row: 1,
                        count: 1,
                        restore: None,
                    }],
                    allow_changed_results: false,
                    origin: None,
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = std::time::Instant::now();
    let page = tokio::time::timeout(Duration::from_millis(200), client.read_page("Note.md"))
        .await
        .expect("page read blocked by slow Spreadsheet check")
        .unwrap();
    assert_eq!(page.title, "Note");
    assert!(started.elapsed() < Duration::from_millis(200));
    let response = tokio::time::timeout(Duration::from_secs(3), edit_task)
        .await
        .expect("edit timed out")
        .unwrap()
        .unwrap();
    assert!(!response.results_compared);
    handle.shutdown().await;
}

#[tokio::test]
async fn result_check_refusal_names_cells_returns_changes_and_allow_flag_accepts() {
    use rain_core::{EditBatch, EditOp, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let text = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1 H\n=SUM(A3:INDEX(A:F,4,2))\n@rows 3\n5\t4\n@rows 4\n\t7\n";
    std::fs::write(tmp.path().join("Data.sheet"), text).unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Data.sheet").unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    let batch = EditBatch {
        base_rev: overview.rev,
        ops: vec![EditOp::InsertRows {
            sheet: "Data".into(),
            row: 2,
            count: 1,
            restore: None,
        }],
        allow_changed_results: false,
        origin: None,
    };
    let refused = client.edit_spreadsheet(&path, &batch).await.unwrap_err();
    match refused {
        ClientError::ResultChangeRefused {
            message,
            changes,
            total,
        } => {
            assert_eq!(total, 1, "{message}");
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].sheet, "Data");
            assert_eq!(changes[0].cell, rain_core::CellRef::parse_a1("H1").unwrap());
            assert_eq!(changes[0].old, "16");
            assert_eq!(changes[0].new, "9");
            assert!(
                changes[0].reason.contains("INDEX"),
                "{:?}",
                changes[0].reason
            );
            assert!(
                message.contains(
                    "Data!H1 would show 9 instead of 16, because INDEX depends on where cells are in its range"
                ),
                "{message}"
            );
        }
        other => panic!("expected result refusal, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Data.sheet")).unwrap(),
        text
    );

    let accepted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: batch.ops.clone(),
                allow_changed_results: true,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(accepted.calculated, "{:?}", accepted.calculation_problem);
    let file = std::fs::read_to_string(tmp.path().join("Data.sheet")).unwrap();
    assert!(file.contains("=SUM(A4:INDEX(A:F,4,2))"), "{file}");
    let cell = client
        .read_spreadsheet_cells(
            &path,
            Some("Data"),
            Some(rain_core::CellRange::parse_a1("H1").unwrap()),
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(cell.cells[0].displayed, "9");
    assert!(accepted.reverse.allow_changed_results);
    let undone = client
        .edit_spreadsheet(&path, &accepted.reverse)
        .await
        .unwrap();
    assert!(undone.calculated, "{:?}", undone.calculation_problem);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Data.sheet")).unwrap(),
        rain_core::Spreadsheet::parse(text).unwrap().to_text()
    );
    assert!(undone.reverse.allow_changed_results);
    let cell = client
        .read_spreadsheet_cells(
            &path,
            Some("Data"),
            Some(rain_core::CellRange::parse_a1("H1").unwrap()),
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(cell.cells[0].displayed, "16");
    let redone = client
        .edit_spreadsheet(&path, &undone.reverse)
        .await
        .unwrap();
    assert!(redone.calculated, "{:?}", redone.calculation_problem);
    let file = std::fs::read_to_string(tmp.path().join("Data.sheet")).unwrap();
    assert!(file.contains("=SUM(A4:INDEX(A:F,4,2))"), "{file}");
    assert!(redone.reverse.allow_changed_results);

    // allow_changed_results never skips the reference check.
    std::fs::write(
        tmp.path().join("Broken.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=INVALID(A1\n",
    )
    .unwrap();
    let broken = SpreadsheetPath::new("Broken.sheet").unwrap();
    let overview = client.read_spreadsheet(&broken).await.unwrap();
    let err = client
        .edit_spreadsheet(
            &broken,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "S".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: true,
                origin: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::BadRequest(_)), "{err:?}");
    assert!(err.to_string().contains("cannot be parsed"), "{err}");
    handle.shutdown().await;
}

#[tokio::test]
async fn outside_sheet_change_after_premature_list_still_emits_and_indexes() {
    use rain_core::{SearchHit, SpreadsheetPath, VaultEvent};
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Live.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S1\n@rows 1\nseed\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);
    let path = SpreadsheetPath::new("Live.sheet").unwrap();
    let before = client.list_spreadsheets().await.unwrap()[0].rev;
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Write externally and list before the watcher's debounce window expires.
    std::fs::write(
        tmp.path().join("Live.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S1\n@rows 1\npremature\n",
    )
    .unwrap();
    let listed = client.list_spreadsheets().await.unwrap()[0].rev;
    assert_ne!(listed, before);

    let mut saw_update = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), sub.recv()).await {
            Ok(Some(VaultEvent::SpreadsheetUpdated { path: p, rev, .. }))
                if p == path && rev == listed =>
            {
                saw_update = true;
                break;
            }
            _ => continue,
        }
    }
    assert!(
        saw_update,
        "outside update event was lost after a premature list"
    );
    let hits = search_settled(&client, "premature", 10).await;
    assert!(
        hits.iter().any(|hit| matches!(
            hit,
            SearchHit::Spreadsheet(h)
                if h.path == path && h.sheet == "S1" && h.cell == "A1"
        )),
        "outside cell was not indexed: {hits:?}"
    );
    handle.shutdown().await;
}

const SLOW_SHEET: &str =
    "# rain-spreadsheet 1\n\n@sheet S1\n@rows 1\n\t\t=SUMPRODUCT(A101:A900001,B101:B900001)\n";

#[tokio::test]
async fn superseded_concurrent_edit_is_still_indexed() {
    use rain_core::{
        CellAssignment, CellAssignments, CellInput, CellRef, EditBatch, EditOp, SearchHit,
        SpreadsheetPath, SpreadsheetRevision,
    };
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Slow.sheet"), SLOW_SHEET).unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(60);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    let _ = search_settled(&client, "nothing", 1).await;
    let rev = client.list_spreadsheets().await.unwrap()[0].rev;
    let batch = |sheet: &str, cell: &str, input: CellInput| EditBatch {
        base_rev: SpreadsheetRevision::new(rev.value()),
        ops: vec![EditOp::SetCells {
            sheet: sheet.to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1(cell).unwrap(),
                value: input,
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    let first_batch = batch("S1", "A1", CellInput::from("superseded"));
    let second_batch = batch("S1", "B1", CellInput::Number(2.0));
    let first = client.edit_spreadsheet(&path, &first_batch);
    let client2 = client.clone();
    let path2 = path.clone();
    let second = async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        client2.edit_spreadsheet(&path2, &second_batch).await
    };
    let (first, second) = tokio::join!(first, second);
    first.unwrap();
    second.unwrap();
    let hits = search_settled(&client, "superseded", 10).await;
    assert!(
        hits.iter().any(|hit| matches!(
            hit,
            SearchHit::Spreadsheet(h) if h.path == path && h.sheet == "S1" && h.cell == "A1"
        )),
        "superseded edit cell missing from search: {hits:?}"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn edit_committed_before_rename_is_indexed_at_new_path() {
    use rain_core::{
        CellAssignment, CellAssignments, CellInput, CellRef, EditBatch, EditOp, SearchHit,
        SpreadsheetPath,
    };
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Slow.sheet"), SLOW_SHEET).unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.spreadsheet_calculation_timeout = Duration::from_millis(80);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let from = SpreadsheetPath::new("Slow.sheet").unwrap();
    let to = SpreadsheetPath::new("Moved.sheet").unwrap();
    let _ = search_settled(&client, "nothing", 1).await;
    let rev = client.list_spreadsheets().await.unwrap()[0].rev;
    let batch = EditBatch {
        base_rev: rev,
        ops: vec![EditOp::SetCells {
            sheet: "S1".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("D1").unwrap(),
                value: CellInput::from("movedtoken"),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    let editor = client.clone();
    let edit_path = from.clone();
    let task = tokio::spawn(async move { editor.edit_spreadsheet(&edit_path, &batch).await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if std::fs::read_to_string(tmp.path().join("Slow.sheet"))
            .map(|raw| raw.contains("movedtoken"))
            .unwrap_or(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "edit never committed"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let renamed = client.rename_spreadsheet(&from, &to, None).await.unwrap();
    assert_eq!(renamed.path, to);
    task.await.unwrap().unwrap();
    let hits = search_settled(&client, "movedtoken", 10).await;
    assert!(
        hits.iter().any(|hit| matches!(
            hit,
            SearchHit::Spreadsheet(h) if h.path == to && h.sheet == "S1" && h.cell == "D1"
        )),
        "renamed spreadsheet missing committed edit from search: {hits:?}"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn undo_structural_edit_conflicts_with_later_cell_change() {
    use rain_core::{
        CellAssignment, CellAssignments, CellInput, CellRef, EditBatch, EditOp, SpreadsheetPath,
    };
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Reverse.sheet").unwrap();
    let created = client.create_spreadsheet(&path, Some("S1")).await.unwrap();
    let initial = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "S1".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1("A2").unwrap(),
                        value: CellInput::from("second"),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let inserted = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: initial.rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "S1".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let later = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: inserted.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "S1".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1("A1").unwrap(),
                        value: CellInput::from("later"),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let err = client
        .edit_spreadsheet(&path, &inserted.reverse)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::SpreadsheetConflict { .. }),
        "undo of inserted row should conflict with later cell edit, got {err:?}"
    );
    let cells = client
        .read_spreadsheet_cells(
            &path,
            Some("S1"),
            Some(rain_core::CellRange::parse_a1("A1:A3").unwrap()),
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(cells.cells[0].contents.to_string(), "later");
    assert_eq!(cells.cells[1].contents.to_string(), "second");
    assert!(later.rev > inserted.rev);

    let added = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: later.rev,
                ops: vec![EditOp::AddSheet {
                    name: "S2".into(),
                    index: None,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let edited_s2 = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: added.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "S2".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1("A1").unwrap(),
                        value: CellInput::from("later-sheet"),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let err = client
        .edit_spreadsheet(&path, &added.reverse)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::SpreadsheetConflict { .. }),
        "undo of added sheet should conflict with later edit, got {err:?}"
    );
    let s2 = client
        .read_spreadsheet_cells(
            &path,
            Some("S2"),
            Some(rain_core::CellRange::parse_a1("A1").unwrap()),
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(s2.cells[0].contents.to_string(), "later-sheet");
    assert!(edited_s2.rev > added.rev);
    handle.shutdown().await;
}

#[tokio::test]
async fn server_restart_reindexes_sheet_when_index_is_stale() {
    use rain_core::{EditBatch, SearchHit, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Stale.sheet").unwrap();
    let created = client.create_spreadsheet(&path, Some("S1")).await.unwrap();
    let edit = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![rain_core::EditOp::SetCells {
                    sheet: "S1".into(),
                    cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                        cell: rain_core::CellRef::parse_a1("A1").unwrap(),
                        value: rain_core::CellInput::from("alpha"),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let _ = edit;
    let hits = search_settled(&client, "alpha", 10).await;
    assert!(hits.iter().any(|hit| matches!(
        hit,
        SearchHit::Spreadsheet(h) if h.path == path && h.cell == "A1"
    )));
    handle.shutdown().await;

    // Simulate a write whose index update never reached disk before shutdown.
    std::fs::write(
        tmp.path().join("Stale.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S1\n@rows 1\nbeta\n",
    )
    .unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let hits = search_settled(&client, "beta", 10).await;
    assert!(
        hits.iter().any(|hit| matches!(
            hit,
            SearchHit::Spreadsheet(h) if h.path == path && h.sheet == "S1" && h.cell == "A1"
        )),
        "stale index was not rebuilt on restart: {hits:?}"
    );
    let old = search_settled(&client, "alpha", 10).await;
    assert!(
        !old.iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == path)),
        "old rows survived restart reindex: {old:?}"
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn client_imported_and_dropped_spreadsheets_are_indexed_for_search() {
    use rain_core::{SearchHit, SpreadsheetPath};
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Page.md"), "# Page\n\nhello\n").unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let imported = SpreadsheetPath::new("Imported.sheet").unwrap();
    client
        .import_spreadsheet(
            &imported,
            "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nItem\nWidgetxyz\n",
        )
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let results = client.search_results("Widgetxyz", 10).await.unwrap();
        let found = results.hits.iter().any(|hit| {
            matches!(hit, SearchHit::Spreadsheet(hit) if hit.path == imported && hit.cell == "A2")
        });
        if found && !results.indexing {
            break;
        }
        assert!(
            results.indexing,
            "imported Spreadsheet cells missing while indexing is false: {:?}",
            results.hits
        );
        assert!(
            std::time::Instant::now() < deadline,
            "imported cells never indexed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let settled = search_settled(&client, "Widgetxyz", 10).await;
    assert!(settled.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(hit) if hit.path == imported && hit.cell == "A2")
    ));

    // A file dropped into the vault folder becomes searchable soon after.
    std::fs::write(
        tmp.path().join("Dropped.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nDroppedcell\n",
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let results = client.search_results("Droppedcell", 10).await.unwrap();
        let found = results.hits.iter().any(|hit| {
            matches!(hit, SearchHit::Spreadsheet(hit) if hit.path.as_str() == "Dropped.sheet")
        });
        if found && !results.indexing {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dropped Spreadsheet was never indexed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let settled = search_settled(&client, "Droppedcell", 10).await;
    assert!(settled.iter().any(|hit| {
        matches!(hit, SearchHit::Spreadsheet(hit) if hit.path.as_str() == "Dropped.sheet")
    }));
    handle.shutdown().await;
}

#[tokio::test]
async fn client_remote_import_accepts_text_over_the_edit_body_limit() {
    use rain_core::SpreadsheetPath;
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    // Escaped backslashes make the JSON request body more than 64 MiB while the
    // imported text itself stays well inside its 200 MB limit.
    let cell = "\\\\".repeat(10_000);
    let rows = 1_700u32;
    let mut text = String::with_capacity(13 + 16 + 9 + (cell.len() + 1) * rows as usize);
    text.push_str("# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n");
    for _ in 0..rows {
        text.push_str(&cell);
        text.push('\n');
    }
    assert!(text.len() < rain_core::MAX_IMPORT_TEXT_BYTES);
    let path = SpreadsheetPath::new("Big.sheet").unwrap();
    let created = client.import_spreadsheet(&path, &text).await.unwrap();
    assert_eq!(created.path, path);
    assert!(tmp.path().join("Big.sheet").is_file());
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.sheets[0].name, "Data");
    handle.shutdown().await;
}

#[tokio::test]
async fn client_daily_notes_preferences_open_idempotent_and_events() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let mut rx = handle.subscribe_events();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    assert_eq!(client.daily_preferences().await.unwrap().folder, "Daily");
    assert!(client.update_daily_preferences("../bad").await.is_err());
    let updated = client.update_daily_preferences("Journal").await.unwrap();
    assert_eq!(updated.folder, "Journal");
    assert_eq!(client.daily_preferences().await.unwrap().folder, "Journal");

    let opened = client
        .open_or_create_daily_note(Some("2026-12-29"))
        .await
        .unwrap();
    assert!(opened.created);
    assert_eq!(opened.page.path.as_str(), "Journal/2026-12-29.md");
    assert_eq!(opened.page.title, "2026-12-29");

    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, VaultEvent::PageCreated { .. }));
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, VaultEvent::FoldersChanged);

    let again = client
        .open_or_create_daily_note(Some("2026-12-29"))
        .await
        .unwrap();
    assert!(!again.created);
    assert_eq!(again.page.path, opened.page.path);

    assert!(
        client
            .open_or_create_daily_note(Some("2026-1-1"))
            .await
            .is_err()
    );

    client.update_daily_preferences("").await.unwrap();
    let rooted = client
        .open_or_create_daily_note(Some("2026-12-30"))
        .await
        .unwrap();
    assert!(rooted.created);
    assert_eq!(rooted.page.path.as_str(), "2026-12-30.md");

    handle.shutdown().await;
}

#[tokio::test]
async fn client_templates_preferences_apply_and_events() {
    use rain_core::TemplatePreferences;
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("Templates")).unwrap();
    std::fs::write(
        tmp.path().join("Templates/Meeting Note.md"),
        "---\nstatus: active\ntags: [meeting]\n---\n\n# {{title}}\n\nOn {{date}} ({{weekday}}).\n",
    )
    .unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let bundle = client.list_templates().await.unwrap();
    assert_eq!(bundle.templates.len(), 1);
    assert_eq!(bundle.templates[0].name, "Meeting Note");
    assert_eq!(
        bundle.templates[0].path.as_str(),
        "Templates/Meeting Note.md"
    );
    assert_eq!(bundle.preferences, TemplatePreferences::default());

    let prefs = TemplatePreferences {
        folder: "Templates".into(),
        daily_template: Some("Templates/Meeting Note.md".into()),
        event_template: None,
    };
    let saved = client.update_template_preferences(&prefs).await.unwrap();
    assert_eq!(saved, prefs);
    assert!(matches!(
        client
            .update_template_preferences(&TemplatePreferences {
                folder: "../bad".into(),
                ..TemplatePreferences::default()
            })
            .await
            .unwrap_err(),
        ClientError::BadRequest(_)
    ));

    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    let dest = PagePath::new("Meetings/Kickoff.md").unwrap();
    let template = PagePath::new("Templates/Meeting Note.md").unwrap();
    let page = client
        .create_page_from_template(&dest, &template, Some("Kickoff"))
        .await
        .unwrap();
    assert_eq!(page.path, dest);
    assert_eq!(page.title, "Kickoff");
    assert_eq!(
        page.frontmatter.extra.get("status").map(String::as_str),
        Some("active")
    );
    assert!(page.frontmatter.created.is_some());
    let disk = std::fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    assert!(disk.contains("# Kickoff"), "{disk}");
    assert!(disk.contains("On "), "{disk}");
    assert!(!disk.contains("{{"), "{disk}");

    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if *path == dest),
    )
    .await;
    wait_for_event(&mut sub, |ev| *ev == VaultEvent::FoldersChanged).await;

    assert!(
        client
            .create_page_from_template(&dest, &template, None)
            .await
            .is_err()
    );
    let missing = PagePath::new("Templates/Nope.md").unwrap();
    assert!(matches!(
        client
            .create_page_from_template(&PagePath::new("Meetings/Nope.md").unwrap(), &missing, None)
            .await
            .unwrap_err(),
        ClientError::NotFound(_)
    ));

    let daily = client
        .open_or_create_daily_note(Some("2026-12-30"))
        .await
        .unwrap();
    assert!(daily.created);
    let daily_disk = std::fs::read_to_string(tmp.path().join("Daily/2026-12-30.md")).unwrap();
    assert!(
        daily_disk.contains("On 2026-12-30 (Wednesday)."),
        "{daily_disk}"
    );
    assert!(daily_disk.contains("status: active"), "{daily_disk}");

    handle.shutdown().await;
}

#[tokio::test]
async fn client_trash_list_restore_conflict_delete_empty_and_events() {
    use rain_core::{PagePath, SpreadsheetPath, TrashItemKind, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut sub = client.subscribe_events().unwrap();
    assert!(sub.wait_connected(Duration::from_secs(3)).await);

    let note = PagePath::new("Work/Note.md").unwrap();
    let _note_page = client
        .create_page(&note, Some("Precious Note"), Some("original body"))
        .await
        .unwrap();
    let budget = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    let sheet = client
        .create_spreadsheet(&budget, Some("Sheet1"))
        .await
        .unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if *path == note),
    )
    .await;
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::SpreadsheetCreated { path, .. } if *path == budget),
    )
    .await;

    // Deleting to Trash broadcasts both the delete and TrashChanged.
    client.delete_page(&note, false).await.unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageDeleted { path } if *path == note),
    )
    .await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    client.delete_spreadsheet(&budget, false).await.unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::SpreadsheetDeleted { path } if *path == budget),
    )
    .await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;

    let items = client.list_trash().await.unwrap();
    assert_eq!(items.len(), 2);
    let page_item = items
        .iter()
        .find(|item| item.original_path == "Work/Note.md")
        .unwrap()
        .clone();
    assert_eq!(page_item.kind, TrashItemKind::Page);
    assert_eq!(page_item.title, "Precious Note");
    let sheet_item = items
        .iter()
        .find(|item| item.original_path == "Work/Budget.sheet")
        .unwrap()
        .clone();
    assert_eq!(sheet_item.kind, TrashItemKind::Spreadsheet);
    assert_eq!(sheet_item.title, "Budget");

    // Recreate the page path: restore conflicts with 409 until rename_on_conflict is set.
    let replacement = client
        .create_page(&note, Some("Replacement"), Some("new body"))
        .await
        .unwrap();
    assert_eq!(replacement.rev.value(), 1);
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if *path == note),
    )
    .await;
    let err = client
        .restore_trash_item(&page_item.id, None, false)
        .await
        .unwrap_err();
    match err {
        ClientError::Server { status, message } => {
            assert_eq!(status, 409);
            assert!(message.contains("already exists"), "{message}");
        }
        other => panic!("expected 409 Server error, got {other:?}"),
    }
    assert_eq!(client.list_trash().await.unwrap().len(), 2);

    let restored = client
        .restore_trash_item(&page_item.id, None, true)
        .await
        .unwrap();
    assert_eq!(restored.kind, TrashItemKind::Page);
    assert_eq!(restored.restored_path, "Work/Note (restored).md");
    let restored_page = restored.page.unwrap();
    assert_eq!(restored_page.title, "Precious Note");
    assert_eq!(restored_page.rev, PageRevision::new(1));
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if path.as_str() == "Work/Note (restored).md")).await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    assert_eq!(client.list_trash().await.unwrap().len(), 1);
    assert!(
        client
            .list_pages(None)
            .await
            .unwrap()
            .iter()
            .any(|p| p.path.as_str() == "Work/Note (restored).md")
    );

    // Restoring a Spreadsheet into a new folder broadcasts SpreadsheetCreated + FoldersChanged + TrashChanged.
    let restored_sheet = client
        .restore_trash_item(&sheet_item.id, Some("Archive/Budget.sheet"), false)
        .await
        .unwrap();
    assert_eq!(restored_sheet.kind, TrashItemKind::Spreadsheet);
    assert_eq!(restored_sheet.restored_path, "Archive/Budget.sheet");
    let summary = restored_sheet.spreadsheet.unwrap();
    assert_eq!(summary.path.as_str(), "Archive/Budget.sheet");
    assert_eq!(summary.sheets, vec!["Sheet1".to_owned()]);
    assert_ne!(summary.rev, sheet.rev);
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::SpreadsheetCreated { path, .. } if path.as_str() == "Archive/Budget.sheet")).await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::FoldersChanged)).await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    assert!(client.list_trash().await.unwrap().is_empty());
    assert!(
        client
            .list_folders()
            .await
            .unwrap()
            .iter()
            .any(|folder| folder.path.as_str() == "Archive")
    );
    let archived = client.list_spreadsheets_in(Some("Archive")).await.unwrap();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].path.as_str(), "Archive/Budget.sheet");

    // Permanent single delete and empty trash both broadcast TrashChanged.
    let doomed = PagePath::new("Doomed.md").unwrap();
    client
        .create_page(&doomed, Some("Doomed"), None)
        .await
        .unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if *path == doomed),
    )
    .await;
    client.delete_page(&doomed, false).await.unwrap();
    wait_for_event(
        &mut sub,
        |ev| matches!(ev, VaultEvent::PageDeleted { path } if *path == doomed),
    )
    .await;
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    let mut trashed = client.list_trash().await.unwrap();
    let doomed_item = trashed.remove(0);
    client.delete_trash_item(&doomed_item.id).await.unwrap();
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    assert!(client.list_trash().await.unwrap().is_empty());

    for name in ["One.md", "Two.md"] {
        let p = PagePath::new(name).unwrap();
        client.create_page(&p, None, Some("bye")).await.unwrap();
        wait_for_event(
            &mut sub,
            |ev| matches!(ev, VaultEvent::PageCreated { path, .. } if *path == p),
        )
        .await;
        client.delete_page(&p, false).await.unwrap();
        wait_for_event(
            &mut sub,
            |ev| matches!(ev, VaultEvent::PageDeleted { path } if *path == p),
        )
        .await;
        wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    }
    assert_eq!(client.list_trash().await.unwrap().len(), 2);
    assert_eq!(client.empty_trash().await.unwrap(), 2);
    wait_for_event(&mut sub, |ev| matches!(ev, VaultEvent::TrashChanged)).await;
    assert!(client.list_trash().await.unwrap().is_empty());

    handle.shutdown().await;
}

#[tokio::test]
async fn client_lists_tags_and_filters_pages_and_todos() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let plan = PagePath::new("Work/Plan.md").unwrap();
    client
        .create_page(
            &plan,
            Some("Plan"),
            Some(
                "---\ntags: [work, rain/app]\n---\n\nShip #work/rain.\n\n- [ ] Review #release\n- [ ] Write docs\n",
            ),
        )
        .await
        .unwrap();
    let other = PagePath::new("Work/Other.md").unwrap();
    client
        .create_page(
            &other,
            Some("Other"),
            Some("---\ntag: work\n---\n\n- [ ] Call vendor\n"),
        )
        .await
        .unwrap();
    client
        .create_page(
            &PagePath::new("Untagged.md").unwrap(),
            Some("Untagged"),
            Some("URL https://example.com/#section\n"),
        )
        .await
        .unwrap();

    let tags = client.list_tags().await.unwrap();
    let names: Vec<&str> = tags.iter().map(|t| t.tag.as_str()).collect();
    assert_eq!(names, vec!["work", "rain/app", "release", "work/rain"]);
    assert_eq!(tags[0].count, 2);

    let work_pages = client.list_pages_by_tag(None, Some("work")).await.unwrap();
    assert_eq!(work_pages.len(), 2);
    assert!(work_pages.iter().any(|p| p.path == plan));
    assert!(work_pages.iter().any(|p| p.path == other));

    let nested = client
        .list_pages_by_tag(Some("Work"), Some("work/rain"))
        .await
        .unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].path, plan);

    let work_todos = client
        .list_todos_by_tag(TodoFilter::All, None, Some("work"))
        .await
        .unwrap();
    assert_eq!(work_todos.len(), 3);
    let nested_todos = client
        .list_todos_by_tag(TodoFilter::All, None, Some("work/rain"))
        .await
        .unwrap();
    assert_eq!(nested_todos.len(), 2);
    assert!(nested_todos.iter().all(|t| t.page_path == plan));

    handle.shutdown().await;
}

#[tokio::test]
async fn client_query_pages_round_trip() {
    use rain_core::{FilterOp, PageQuery, PropertyFilter};

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let alpha = PagePath::new("Work/Alpha.md").unwrap();
    let beta = PagePath::new("Work/Beta.md").unwrap();
    let other = PagePath::new("Other/Gamma.md").unwrap();
    client
        .update_page_markdown(
            &alpha,
            "---\ntitle: Alpha\ntags: [project]\nstatus: active\ndue: 2026-02-01\n---\n\n# Alpha\n",
            None,
        )
        .await
        .unwrap();
    client
        .update_page_markdown(
            &beta,
            "---\ntitle: Beta\ntags: [project]\nstatus: archived\n---\n\n# Beta\n",
            None,
        )
        .await
        .unwrap();
    client
        .update_page_markdown(
            &other,
            "---\ntitle: Gamma\ntags: [project]\nstatus: active\n---\n\n# Gamma\n",
            None,
        )
        .await
        .unwrap();

    let query = PageQuery {
        folder: Some("Work".into()),
        tag: Some("project".into()),
        filters: vec![PropertyFilter {
            key: "status".into(),
            op: FilterOp::Eq,
            value: "active".into(),
        }],
        columns: vec!["status".into(), "due".into()],
        sort_by: Some("title".into()),
        sort_desc: false,
        limit: Some(10),
        rollups: std::collections::BTreeMap::new(),
    };
    let rows = client.query_pages(&query).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, alpha);
    assert_eq!(rows[0].title, "Alpha");
    assert_eq!(rows[0].folder.as_deref(), Some("Work"));
    assert_eq!(
        rows[0].properties.get("status").map(String::as_str),
        Some("active")
    );
    assert_eq!(
        rows[0].properties.get("due").map(String::as_str),
        Some("2026-02-01")
    );

    let all = client
        .query_pages(&PageQuery {
            tag: Some("project".into()),
            sort_by: Some("title".into()),
            limit: Some(2),
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|row| row.title.as_str()).collect::<Vec<_>>(),
        vec!["Alpha", "Beta"]
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn client_get_graph_round_trip() {
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let alpha = PagePath::new("Alpha.md").unwrap();
    client
        .create_page(
            &alpha,
            Some("Alpha"),
            Some("---\ntags: [project]\n---\n\n# Alpha\n\n[[Beta]] and [[Missing]].\n"),
        )
        .await
        .unwrap();
    let beta = PagePath::new("Work/Beta.md").unwrap();
    client
        .create_page(&beta, Some("Beta"), Some("# Beta\n\n[[Alpha]]\n"))
        .await
        .unwrap();

    let graph = client.get_graph().await.unwrap();
    let alpha_node = graph.nodes.iter().find(|n| n.id == "Alpha.md").unwrap();
    assert_eq!(alpha_node.path, Some(alpha));
    assert_eq!(alpha_node.tags, vec!["project"]);
    assert_eq!(alpha_node.degree, 3);
    let beta_node = graph.nodes.iter().find(|n| n.id == "Work/Beta.md").unwrap();
    assert_eq!(beta_node.folder.as_deref(), Some("Work"));
    assert_eq!(beta_node.degree, 2);
    let missing = graph
        .nodes
        .iter()
        .find(|n| n.id == "unresolved:missing")
        .unwrap();
    assert!(missing.unresolved);
    assert_eq!(missing.title, "Missing");
    assert_eq!(missing.degree, 1);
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
            .any(|e| { e.source == "Alpha.md" && e.target == "unresolved:missing" && !e.resolved })
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn client_saved_views_and_page_property_round_trip() {
    use rain_core::{SavedView, SavedViewLayout};

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    assert!(client.list_views().await.unwrap().is_empty());
    let view = SavedView {
        id: "projects".into(),
        name: "Projects".into(),
        layout: SavedViewLayout::Board,
        folder: Some("Work".into()),
        tag: None,
        columns: vec!["priority".into()],
        group_by: "status".into(),
        sort_by: Some("title".into()),
        sort_desc: true,
        rollups: std::collections::BTreeMap::new(),
    };
    let saved = client.upsert_view(&view).await.unwrap();
    assert_eq!(saved, view);
    assert_eq!(client.list_views().await.unwrap(), vec![view.clone()]);
    let query = view.to_page_query();
    assert_eq!(query.columns, vec!["priority", "status"]);
    assert_eq!(query.limit, Some(rain_core::MAX_QUERY_LIMIT));

    let path = PagePath::new("Work/Rain.md").unwrap();
    let original = "---\n# keep comment\ntitle: Rain\nstatus: active\n---\n\n# Rain\n\nBody.\n";
    client
        .update_page_markdown(&path, original, None)
        .await
        .unwrap();
    let page = client
        .set_page_property(&path, "priority", Some("high"))
        .await
        .unwrap();
    assert_eq!(
        page.frontmatter.extra.get("priority").map(String::as_str),
        Some("high")
    );
    let page = client
        .set_page_property(&path, "status", Some("done"))
        .await
        .unwrap();
    assert_eq!(
        page.frontmatter.extra.get("status").map(String::as_str),
        Some("done")
    );
    let disk = std::fs::read_to_string(tmp.path().join("Work/Rain.md")).unwrap();
    assert!(disk.contains("# keep comment"), "{disk}");
    assert!(disk.contains("priority: high"), "{disk}");
    assert!(disk.ends_with("\n# Rain\n\nBody.\n"), "{disk}");

    let page = client
        .set_page_property(&path, "priority", None)
        .await
        .unwrap();
    assert!(!page.frontmatter.extra.contains_key("priority"));
    let err = client
        .set_page_property(&path, "id", Some("nope"))
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::BadRequest(_)));

    assert!(client.delete_view("projects").await.unwrap());
    assert!(!client.delete_view("projects").await.unwrap());
    assert!(client.list_views().await.unwrap().is_empty());

    handle.shutdown().await;
}

#[tokio::test]
async fn client_conditional_formats_edit_undo_and_redo_round_trip() {
    use rain_core::{
        CellRange, CondFormatOp, CondFormatTone, ConditionalFormatRule, EditBatch, EditOp,
        SpreadsheetPath,
    };

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let path = SpreadsheetPath::new("Rules.sheet").unwrap();
    let created = client
        .create_spreadsheet(&path, Some("Data"))
        .await
        .unwrap();

    let rules = vec![
        ConditionalFormatRule {
            range: CellRange::parse_a1("B2:B10").unwrap(),
            op: CondFormatOp::Gt(1000.0),
            tone: CondFormatTone::Green,
        },
        ConditionalFormatRule {
            range: CellRange::parse_a1("B2:B10").unwrap(),
            op: CondFormatOp::Lt(0.0),
            tone: CondFormatTone::Red,
        },
        ConditionalFormatRule {
            range: CellRange::parse_a1("C2:C10").unwrap(),
            op: CondFormatOp::Contains("urgent".to_owned()),
            tone: CondFormatTone::Blue,
        },
    ];
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![EditOp::SetConditionalFormats {
            sheet: "Data".to_owned(),
            rules: rules.clone(),
        }],
        allow_changed_results: false,
        origin: None,
    };
    let response = client.edit_spreadsheet(&path, &batch).await.unwrap();
    assert!(response.calculated);
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.sheets[0].conditional_formats, rules);
    let disk = std::fs::read_to_string(tmp.path().join("Rules.sheet")).unwrap();
    assert!(disk.contains("@condfmt B2:B10 gt 1000 green"), "{disk}");
    assert!(disk.contains("@condfmt B2:B10 lt 0 red"), "{disk}");
    assert!(
        disk.contains("@condfmt C2:C10 contains \"urgent\" blue"),
        "{disk}"
    );

    // Undo restores the earlier (empty) rule list.
    let undone = client
        .edit_spreadsheet(&path, &response.reverse)
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert!(overview.sheets[0].conditional_formats.is_empty());
    let disk = std::fs::read_to_string(tmp.path().join("Rules.sheet")).unwrap();
    assert!(!disk.contains("@condfmt"), "{disk}");

    // Redo restores them through the reverse of the undo.
    client
        .edit_spreadsheet(&path, &undone.reverse)
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.sheets[0].conditional_formats, rules);

    handle.shutdown().await;
}

#[tokio::test]
async fn client_sheet_charts_round_trip_through_overview_and_reverse() {
    use rain_core::{CellRange, ChartKind, EditBatch, EditOp, SheetChart, SpreadsheetPath};

    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let path = SpreadsheetPath::new("Charts.sheet").unwrap();
    let created = client
        .create_spreadsheet(&path, Some("Data"))
        .await
        .unwrap();

    let chart = SheetChart {
        id: "c1".to_owned(),
        kind: ChartKind::Bar,
        range: CellRange::parse_a1("A1:B4").unwrap(),
        title: "Monthly Spend".to_owned(),
    };
    let response = client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![EditOp::SetCharts {
                    sheet: "Data".to_owned(),
                    charts: vec![chart.clone()],
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    assert!(response.calculated, "{:?}", response.calculation_problem);
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.sheets.len(), 1);
    assert_eq!(overview.sheets[0].charts, vec![chart.clone()]);
    let disk = std::fs::read_to_string(tmp.path().join("Charts.sheet")).unwrap();
    assert!(
        disk.contains("@chart c1 bar A1:B4 \"Monthly Spend\""),
        "{disk}"
    );

    // Undo through the reversing batch removes the chart and its directive.
    let undone = client
        .edit_spreadsheet(&path, &response.reverse)
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert!(overview.sheets[0].charts.is_empty());
    let disk = std::fs::read_to_string(tmp.path().join("Charts.sheet")).unwrap();
    assert!(!disk.contains("@chart"), "{disk}");

    // Redo through the reverse of the undo restores it.
    client
        .edit_spreadsheet(&path, &undone.reverse)
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert_eq!(overview.sheets[0].charts, vec![chart]);

    // Explicitly clearing charts is also accepted and saved.
    client
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::SetCharts {
                    sheet: "Data".to_owned(),
                    charts: Vec::new(),
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .await
        .unwrap();
    let overview = client.read_spreadsheet(&path).await.unwrap();
    assert!(overview.sheets[0].charts.is_empty());

    handle.shutdown().await;
}

#[tokio::test]
async fn client_markdown_import_plan_execute_and_conflicts() {
    let tmp = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    std::fs::create_dir_all(source.path().join(".obsidian")).unwrap();
    std::fs::write(source.path().join(".obsidian/app.json"), "{}").unwrap();
    std::fs::create_dir_all(source.path().join("assets")).unwrap();
    std::fs::write(source.path().join("assets/hero.png"), b"hero-bytes").unwrap();
    std::fs::create_dir_all(source.path().join("Guides")).unwrap();
    std::fs::write(
        source.path().join("Guides/Welcome.md"),
        "---
title: Welcome
# comment
custom_key: kept
---

![[hero.png|300]]

> [!WARNING] Careful
",
    )
    .unwrap();

    let handle = RainServer::start(ephemeral_config(&tmp)).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let source_str = source.path().to_str().unwrap();
    let options = MarkdownImportOptions {
        dest_folder: Some("Imported".to_owned()),
        on_conflict: MarkdownImportConflictPolicy::Rename,
    };

    let plan = client
        .plan_markdown_import(source_str, &options)
        .await
        .unwrap();
    assert_eq!(plan.pages.len(), 1);
    assert_eq!(
        plan.pages[0].dest_path.as_str(),
        "Imported/Guides/Welcome.md"
    );
    assert_eq!(plan.attachments.len(), 1);
    assert_eq!(plan.converted_embeds, 1);
    assert!(!tmp.path().join("Imported/Guides/Welcome.md").exists());

    let result = client
        .execute_markdown_import(source_str, &options)
        .await
        .unwrap();
    assert_eq!(result.imported_pages.len(), 1);
    assert_eq!(result.imported_attachments.len(), 1);
    assert_eq!(result.converted_embeds, 1);
    let page = client
        .read_page("Imported/Guides/Welcome.md")
        .await
        .unwrap();
    assert_eq!(
        page.frontmatter.extra.get("custom_key").map(String::as_str),
        Some("kept")
    );
    let disk = std::fs::read_to_string(tmp.path().join("Imported/Guides/Welcome.md")).unwrap();
    assert!(disk.contains("# comment"), "{disk}");
    assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
    assert!(disk.contains("> [!warning] Careful"), "{disk}");
    let attachments = client.list_attachments().await.unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].path.as_str(), "attachments/hero.png");
    assert_eq!(attachments[0].size_bytes, "hero-bytes".len() as u64);

    // Skip conflict keeps existing Page; Rename creates a new one.
    let skip = MarkdownImportOptions {
        dest_folder: Some("Imported".to_owned()),
        on_conflict: MarkdownImportConflictPolicy::Skip,
    };
    let skipped = client
        .execute_markdown_import(source_str, &skip)
        .await
        .unwrap();
    assert!(skipped.imported_pages.is_empty());
    assert_eq!(skipped.skipped_conflicts, 1);
    let renamed = client
        .execute_markdown_import(source_str, &options)
        .await
        .unwrap();
    assert_eq!(renamed.renamed_conflicts, 1);
    assert_eq!(
        renamed.imported_pages[0].as_str(),
        "Imported/Guides/Welcome (2).md"
    );

    // Missing source returns a client BadRequest error.
    let err = client
        .plan_markdown_import(
            tmp.path().join("missing-source").to_str().unwrap(),
            &options,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::BadRequest(_)), "{err}");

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
async fn client_git_status_init_commit_and_sync() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = ephemeral_config(&tmp);
    cfg.enable_watcher = false;
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());

    let status = client.git_status().await.unwrap();
    assert!(status.git_available);
    assert!(!status.initialized);

    let initialized = client.git_init().await.unwrap();
    assert!(initialized.initialized);
    assert_eq!(initialized.branch.as_deref(), Some("main"));

    fs::write(tmp.path().join("Client Note.md"), "# Client Note\n").unwrap();
    let committed = client.git_commit(Some("Client snapshot")).await.unwrap();
    assert!(committed.committed);
    assert_eq!(
        committed.commit.as_ref().map(|c| c.message.as_str()),
        Some("Client snapshot")
    );
    let clean = client.git_commit(None).await.unwrap();
    assert!(!clean.committed);
    assert_eq!(clean.summary, "Nothing to commit — working tree clean");

    let status = client.git_status().await.unwrap();
    assert_eq!(status.recent_commits[0].message, "Client snapshot");
    assert_eq!(status.modified_count, 0);
    assert_eq!(status.untracked_count, 0);

    let remote = TempDir::new().unwrap();
    run_git(remote.path(), &["init", "--bare", "--initial-branch=main"]);
    run_git(
        tmp.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let pushed = client.git_sync().await.unwrap();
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
    fs::write(clone.join("Pulled.md"), "# Pulled\n").unwrap();
    run_git(&clone, &["add", "-A"]);
    run_git(&clone, &["commit", "-m", "Remote client pull"]);
    run_git(&clone, &["push", "origin", "main"]);

    let synced = client.git_sync().await.unwrap();
    assert!(synced.pulled);
    assert!(synced.pushed);
    assert!(tmp.path().join("Pulled.md").is_file());
    assert!(
        synced
            .status
            .recent_commits
            .iter()
            .any(|commit| commit.message == "Remote client pull")
    );
    let pages = client.list_pages(None).await.unwrap();
    assert!(
        pages.iter().any(|page| page.path.as_str() == "Pulled.md"),
        "{:?}",
        pages
            .iter()
            .map(|page| page.path.as_str())
            .collect::<Vec<_>>()
    );

    handle.shutdown().await;
}
