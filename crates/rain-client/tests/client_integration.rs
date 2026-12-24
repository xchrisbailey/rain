use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rain_client::{ClientError, RainClient, parse_pairing_uri};
use rain_core::{PagePath, PageRevision, TodoFilter, VaultEvent};
use rain_server::{RainServer, ServerConfig};
use tempfile::TempDir;

fn ephemeral_config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("host.example.ts.net".into());
    cfg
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
    assert_eq!(hits[0].path, guide_path);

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
