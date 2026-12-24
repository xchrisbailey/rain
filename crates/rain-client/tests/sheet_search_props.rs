use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rain_client::RainClient;
use rain_core::{
    CellAssignment, CellAssignments, CellRef, CellValue, EditBatch, EditOp, SearchHit, Sheet,
    Spreadsheet, SpreadsheetPath, Vault,
};
use rain_server::{RainServer, ServerConfig};
use tempfile::TempDir;

fn sheet_set(sheet: &str, pairs: &[(&str, &str)]) -> EditOp {
    EditOp::SetCells {
        sheet: sheet.into(),
        cells: CellAssignments(
            pairs
                .iter()
                .map(|(a1, value)| CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: (*value).into(),
                    kept: None,
                })
                .collect(),
        ),
    }
}

fn next(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed
}

async fn settle(client: &RainClient) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let result = client
            .search_results("settle_missing_term", 1)
            .await
            .unwrap();
        if !result.indexing {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "indexing never settled"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn edit_batch(
    client: &RainClient,
    path: &SpreadsheetPath,
    base_rev: rain_core::SpreadsheetRevision,
    ops: Vec<EditOp>,
) -> rain_core::EditSpreadsheetResponse {
    let batch = EditBatch {
        base_rev,
        ops,
        allow_changed_results: false,
        own_revs: Vec::new(),
    };
    match client.edit_spreadsheet(path, &batch).await {
        Ok(response) => response,
        Err(rain_client::ClientError::ResultChangeRefused { .. }) => {
            let mut accepted = batch;
            accepted.allow_changed_results = true;
            client.edit_spreadsheet(path, &accepted).await.unwrap()
        }
        Err(error) => panic!("edit failed: {error:?}"),
    }
}

fn normalized_hit(hit: &SearchHit) -> serde_json::Value {
    let mut value = serde_json::to_value(hit).expect("hit serializes");
    value.as_object_mut().expect("hit object").remove("score");
    value
}

fn assert_hits_match(server: &[SearchHit], fresh: &[SearchHit], context: &str) {
    assert_eq!(
        server.iter().map(normalized_hit).collect::<Vec<_>>(),
        fresh.iter().map(normalized_hit).collect::<Vec<_>>(),
        "{context} differed from fresh index"
    );
    for (left, right) in server.iter().zip(fresh) {
        assert!(
            (left.score() - right.score()).abs() < 1e-9,
            "{context} score differed: {} vs {}",
            left.score(),
            right.score()
        );
    }
}

fn spreadsheet_hits(hits: Vec<SearchHit>, path: &SpreadsheetPath) -> Vec<SearchHit> {
    hits.into_iter()
        .filter(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == *path))
        .collect()
}

#[tokio::test]
async fn search_index_matches_fresh_index_after_random_edit_series() {
    let tmp = TempDir::new().unwrap();
    let mut sheet = Sheet::new("Data");
    sheet
        .cells
        .insert(CellRef::new(1, 1), CellValue::Number(0.0));
    sheet
        .cells
        .insert(CellRef::new(1, 4), CellValue::Number(0.0));
    for row in 1..=30u32 {
        sheet.cells.insert(
            CellRef::new(row, 2),
            CellValue::Formula(format!("=A1*100+{row}")),
        );
        sheet.cells.insert(
            CellRef::new(row, 3),
            CellValue::Formula(format!("=D1*10+{row}")),
        );
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    fs::write(tmp.path().join("Grid.sheet"), spreadsheet.to_text()).unwrap();
    let path = SpreadsheetPath::new("Grid.sheet").unwrap();

    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = RainServer::start(cfg).await.unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let mut rev = client.read_spreadsheet(&path).await.unwrap().rev;

    let mut historical: BTreeSet<String> = BTreeSet::new();
    historical.insert("A1".to_owned());
    historical.insert("D1".to_owned());
    settle(&client).await;
    let initial = client
        .read_spreadsheet_cells(&path, Some("Data"), None, None, Some(2000))
        .await
        .unwrap();
    for cell in &initial.cells {
        if !cell.displayed.trim().is_empty() {
            historical.insert(cell.displayed.trim().to_owned());
        }
    }

    let mut seed = 0x5eed_1234u32;
    let mut shadow: Vec<String> = vec!["Data".to_owned()];
    historical.insert("Data".to_owned());
    for iteration in 0..8u32 {
        let structural = match iteration {
            0 => Some(EditOp::InsertRows {
                sheet: "Data".into(),
                row: 2,
                count: 1,
                restore: None,
            }),
            1 => Some(EditOp::DeleteRows {
                sheet: "Data".into(),
                row: 2,
                count: 1,
                restore: None,
            }),
            2 => Some(EditOp::InsertColumns {
                sheet: "Data".into(),
                column: 2,
                count: 1,
                restore: None,
            }),
            3 => Some(EditOp::DeleteColumns {
                sheet: "Data".into(),
                column: 2,
                count: 1,
                restore: None,
            }),
            4 => {
                let name = "Added".to_owned();
                shadow.push(name.clone());
                historical.insert(name.clone());
                Some(EditOp::AddSheet {
                    name,
                    index: None,
                    restore: None,
                })
            }
            5 => {
                let old = shadow.remove(0);
                let new = format!("Renamed {iteration}");
                shadow.push(new.clone());
                historical.insert(old.clone());
                historical.insert(new.clone());
                Some(EditOp::RenameSheet {
                    sheet: old,
                    name: new,
                    restore: None,
                })
            }
            6 => {
                let from = 0;
                let to = 1 % shadow.len();
                let name = shadow.remove(from);
                shadow.insert(to, name.clone());
                Some(EditOp::MoveSheet {
                    sheet: name,
                    index: to as u32,
                })
            }
            7 => {
                let name = shadow.pop().expect("more than one Sheet");
                historical.insert(name.clone());
                Some(EditOp::DeleteSheet {
                    sheet: name,
                    restore: None,
                })
            }
            _ => None,
        };
        if let Some(op) = structural {
            let response = edit_batch(&client, &path, rev, vec![op]).await;
            assert!(response.calculated, "{:?}", response.calculation_problem);
            rev = response.rev;
        }

        let edit_count = 1 + next(&mut seed) % 4;
        for _ in 0..edit_count {
            let value = 1000 + next(&mut seed) % 9000;
            let cell = if next(&mut seed).is_multiple_of(2) {
                "A1"
            } else {
                "D1"
            };
            let sheet = shadow[next(&mut seed) as usize % shadow.len()].clone();
            let text = value.to_string();
            historical.insert(text.clone());
            let response = edit_batch(
                &client,
                &path,
                rev,
                vec![sheet_set(&sheet, &[(cell, text.as_str())])],
            )
            .await;
            assert!(response.calculated, "{:?}", response.calculation_problem);
            rev = response.rev;
        }
        settle(&client).await;

        let mut queries = historical.clone();
        for sheet in &shadow {
            let cells = client
                .read_spreadsheet_cells(&path, Some(sheet), None, None, Some(2000))
                .await
                .unwrap();
            for cell in &cells.cells {
                let displayed = cell.displayed.trim();
                if !displayed.is_empty() {
                    queries.insert(displayed.to_owned());
                    historical.insert(displayed.to_owned());
                }
            }
        }

        let fresh_tmp = TempDir::new().unwrap();
        fs::copy(
            tmp.path().join("Grid.sheet"),
            fresh_tmp.path().join("Grid.sheet"),
        )
        .unwrap();
        let fresh = Vault::open(fresh_tmp.path()).unwrap();
        for query in queries {
            let server_results = client.search_results(&query, 100).await.unwrap();
            assert!(
                !server_results.indexing,
                "not settled after iteration {iteration}"
            );
            let server_hits = spreadsheet_hits(server_results.hits, &path);
            let fresh_hits = spreadsheet_hits(fresh.search(&query, 100).unwrap(), &path);
            assert_hits_match(
                &server_hits,
                &fresh_hits,
                &format!("iteration {iteration} query {query:?}"),
            );
        }
    }
    handle.shutdown().await;
}
