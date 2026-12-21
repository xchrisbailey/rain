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
