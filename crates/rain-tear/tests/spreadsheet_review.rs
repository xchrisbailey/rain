use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rain_client::{ClientError, RainClient};
use rain_core::{
    CellAssignment, CellAssignments, CellFormat, CellInput, CellRange, CellRef, ColorChoice,
    ColumnWidth, EditBatch, EditOp, FormatRange, FrozenPanes, NamedColor, SortColumn,
    SortDirection, SpreadsheetPath, SpreadsheetRevision,
};
use rain_server::{RainServer, ServerConfig};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = true;
    cfg
}

fn set_cells(sheet: &str, cells: &[(&str, &str)]) -> EditOp {
    EditOp::SetCells {
        sheet: sheet.into(),
        cells: CellAssignments(
            cells
                .iter()
                .map(|(a1, value)| CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: CellInput::Typed((*value).to_owned()),
                    kept: None,
                })
                .collect(),
        ),
    }
}

fn batch(base: SpreadsheetRevision, ops: Vec<EditOp>, origin: Option<&str>) -> EditBatch {
    EditBatch {
        base_rev: base,
        ops,
        allow_changed_results: false,
        origin: origin.map(str::to_owned),
    }
}

#[test]
fn model_concurrent_origins_skip_only_their_own_revisions() {
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join("S.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t2\n",
        )
        .unwrap();
        let handle = RainServer::start(config(&tmp)).await.unwrap();
        let client = RainClient::new(handle.base_url(), handle.local_token());
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        let base = client.read_spreadsheet(&path).await.unwrap().rev;
        let first = client
            .edit_spreadsheet(
                &path,
                &batch(
                    base,
                    vec![set_cells("Data", &[("A1", "10")])],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        // Another window cannot claim the first window's revision or reuse its origin.
        for origin in [Some("window-b"), None] {
            let error = client
                .edit_spreadsheet(
                    &path,
                    &batch(base, vec![set_cells("Data", &[("A1", "99")])], origin),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, ClientError::SpreadsheetConflict { .. }),
                "{error:?}"
            );
        }
        // The same window retrying from its earlier base skips only its own cell revision.
        client
            .edit_spreadsheet(
                &path,
                &batch(
                    base,
                    vec![set_cells("Data", &[("A1", "20")])],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        assert!(first.rev > base);
        let cells = client
            .read_spreadsheet_cells(
                &path,
                Some("Data"),
                Some(CellRange::parse_a1("A1").unwrap()),
                None,
                Some(1),
            )
            .await
            .unwrap();
        assert_eq!(cells.cells[0].displayed, "20");
        handle.shutdown().await;
    });
}

#[test]
fn model_sort_format_width_and_structure_reversals_keep_other_writers_changes() {
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let tmp = TempDir::new().unwrap();
        let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@columns D=90\n@format A1 bold\n@rows 1\n2\tb\t999\n1\ta\n@unknown note\n";
        fs::write(tmp.path().join("S.sheet"), initial).unwrap();
        let handle = RainServer::start(config(&tmp)).await.unwrap();
        let client = RainClient::new(handle.base_url(), handle.local_token());
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        let base = client.read_spreadsheet(&path).await.unwrap().rev;
        let sorted = client
            .edit_spreadsheet(
                &path,
                &batch(
                    base,
                    vec![EditOp::Sort {
                        sheet: "Data".into(),
                        range: CellRange::parse_a1("A1:B2").unwrap(),
                        columns: vec![SortColumn {
                            column: 1,
                            direction: SortDirection::Asc,
                        }],
                        heading_row: false,
                        restore: None,
                    }],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        // Another writer edits outside the sorted range, formats, sets a width and freezes panes.
        let later = SpreadsheetRevision::new(
            client
                .edit_spreadsheet(
                    &path,
                    &batch(
                        sorted.rev,
                        vec![
                            set_cells("Data", &[("C1", "123")]),
                            EditOp::Format {
                                sheet: "Data".into(),
                                range: FormatRange::Cells(CellRange::parse_a1("C1").unwrap()),
                                format: CellFormat {
                                    fill: Some(ColorChoice::Named(NamedColor::Blue)),
                                    ..CellFormat::default()
                                },
                                restore: None,
                            },
                            EditOp::SetColumnWidths {
                                sheet: "Data".into(),
                                widths: vec![ColumnWidth {
                                    column: 5,
                                    width: Some(210),
                                }],
                                restore: None,
                            },
                            EditOp::SetFrozen {
                                sheet: "Data".into(),
                                frozen: FrozenPanes {
                                    rows: 1,
                                    columns: 0,
                                },
                                restore: None,
                            },
                        ],
                        Some("window-b"),
                    ),
                )
                .await
                .unwrap()
                .rev
                .0,
        );
        let _ = later;
        let mut undo_sort = sorted.reverse.clone();
        undo_sort.origin = Some("window-a".into());
        client
            .edit_spreadsheet(&path, &undo_sort)
            .await
            .unwrap();
        let overview = client.read_spreadsheet(&path).await.unwrap();
        let sheet = &overview.sheets[0];
        assert_eq!(sheet.frozen.rows, 1);
        assert_eq!(sheet.column_widths.get(&5), Some(&210));
        assert!(
            sheet
                .format_rules
                .iter()
                .any(|rule| format!("{:?}", rule.format.fill).contains("Blue")),
            "{:?}",
            sheet.format_rules
        );
        let range = client
            .read_spreadsheet_cells(
                &path,
                Some("Data"),
                Some(CellRange::parse_a1("A1:C2").unwrap()),
                None,
                Some(20),
            )
            .await
            .unwrap();
        let cell = |a1: &str| {
            range
                .cells
                .iter()
                .find(|c| c.cell == CellRef::parse_a1(a1).unwrap())
                .unwrap()
                .displayed
                .clone()
        };
        assert_eq!(cell("A1"), "2");
        assert_eq!(cell("B1"), "b");
        assert_eq!(cell("A2"), "1");
        assert_eq!(cell("C1"), "123");

        // Insert row 2, have another writer format/width/freeze/edit, then undo the insert.
        let current = client.read_spreadsheet(&path).await.unwrap().rev;
        let inserted = client
            .edit_spreadsheet(
                &path,
                &batch(
                    current,
                    vec![EditOp::InsertRows {
                        sheet: "Data".into(),
                        row: 2,
                        count: 1,
                        restore: None,
                    }],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        client
            .edit_spreadsheet(
                &path,
                &batch(
                    inserted.rev,
                    vec![
                        set_cells("Data", &[("D1", "kept")]),
                        EditOp::Format {
                            sheet: "Data".into(),
                            range: FormatRange::Cells(CellRange::parse_a1("D1").unwrap()),
                            format: CellFormat {
                                bold: Some(true),
                                ..CellFormat::default()
                            },
                            restore: None,
                        },
                    ],
                    Some("window-b"),
                ),
            )
            .await
            .unwrap();
        let mut undo_insert = inserted.reverse.clone();
        undo_insert.origin = Some("window-a".into());
        client
            .edit_spreadsheet(&path, &undo_insert)
            .await
            .unwrap();
        let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
        assert!(text.contains("kept"), "{text}");
        assert!(text.contains("@unknown note"), "{text}");
        assert!(text.contains("D1"), "{text}");

        // A later change inside the restored area conflicts naming the cell.
        let current = client.read_spreadsheet(&path).await.unwrap().rev;
        let inserted = client
            .edit_spreadsheet(
                &path,
                &batch(
                    current,
                    vec![EditOp::InsertRows {
                        sheet: "Data".into(),
                        row: 2,
                        count: 1,
                        restore: None,
                    }],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        client
            .edit_spreadsheet(
                &path,
                &batch(inserted.rev, vec![set_cells("Data", &[("A2", "later")])], Some("window-b")),
            )
            .await
            .unwrap();
        let mut undo_insert = inserted.reverse.clone();
        undo_insert.origin = Some("window-a".into());
        let error = client
            .edit_spreadsheet(&path, &undo_insert)
            .await
            .unwrap_err();
        match error {
            ClientError::SpreadsheetConflict { cells, .. } => {
                assert!(cells.iter().any(|c| c.cell == CellRef::parse_a1("A2").unwrap()));
            }
            other => panic!("expected conflict naming A2, got {other:?}"),
        }
        handle.shutdown().await;
    });
}

#[test]
fn model_undo_by_one_writer_after_another_writers_change() {
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join("S.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t2\n",
        )
        .unwrap();
        let handle = RainServer::start(config(&tmp)).await.unwrap();
        let client = RainClient::new(handle.base_url(), handle.local_token());
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        let base = client.read_spreadsheet(&path).await.unwrap().rev;
        let a1 = client
            .edit_spreadsheet(
                &path,
                &batch(
                    base,
                    vec![set_cells("Data", &[("A1", "mine-a")])],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        let b1 = client
            .edit_spreadsheet(
                &path,
                &batch(
                    a1.rev,
                    vec![set_cells("Data", &[("B1", "mine-b")])],
                    Some("window-a"),
                ),
            )
            .await
            .unwrap();
        client
            .edit_spreadsheet(
                &path,
                &batch(
                    b1.rev,
                    vec![set_cells("Data", &[("A1", "other")])],
                    Some("window-b"),
                ),
            )
            .await
            .unwrap();
        // Undo B1 still works: the window's own earlier revisions do not block it.
        let mut undo_b1 = b1.reverse.clone();
        undo_b1.origin = Some("window-a".into());
        let undone_b1 = client.edit_spreadsheet(&path, &undo_b1).await.unwrap();
        // Undo A1 is refused naming the cell the other writer changed.
        let mut undo_a1 = a1.reverse.clone();
        undo_a1.origin = Some("window-a".into());
        let error = client.edit_spreadsheet(&path, &undo_a1).await.unwrap_err();
        match error {
            ClientError::SpreadsheetConflict { cells, .. } => {
                assert!(
                    cells
                        .iter()
                        .any(|c| c.cell == CellRef::parse_a1("A1").unwrap())
                );
            }
            other => panic!("expected conflict naming A1, got {other:?}"),
        }
        let _ = undone_b1;
        let range = client
            .read_spreadsheet_cells(
                &path,
                Some("Data"),
                Some(CellRange::parse_a1("A1:B1").unwrap()),
                None,
                Some(5),
            )
            .await
            .unwrap();
        let a = range
            .cells
            .iter()
            .find(|c| c.cell == CellRef::parse_a1("A1").unwrap())
            .unwrap();
        assert_eq!(a.displayed, "other");
        handle.shutdown().await;
    });
}
