fn main() -> std::io::Result<()> {
    tear_host::serve_tests(vec![
        Box::new(rain_tear::vault_concurrent_sync::VaultConcurrentSyncTest),
        Box::new(rain_tear::pairing_auth::PairingAuthTest),
        Box::new(rain_tear::folder_concurrent_sync::FolderConcurrentSyncTest),
        Box::new(rain_tear::spreadsheet_concurrent_edit::SpreadsheetConcurrentEditTest),
    ])
}
