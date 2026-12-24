//! Seeded two-writer histories against the real server and file store.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rain_core::{
    CellAssignment, CellAssignments, CellFormat, CellInput, CellRange, CellRef, CellValue,
    ClearCell, ClearTargets, ColorChoice, ColumnWidth, EditBatch, EditOp, FormatRange, NamedColor,
    SortColumn, SortDirection, SpreadsheetCells, SpreadsheetOverview, SpreadsheetRevision,
};
use rain_server::{RainServer, ServerConfig};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn below(&mut self, bound: u32) -> u32 {
        u32::try_from(self.next() % u64::from(bound)).expect("range fits u32")
    }

    fn pick(&mut self, bound: u32) -> u32 {
        self.below(bound) + 1
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn parse_seed(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .unwrap_or_else(|error| panic!("invalid hex seed {raw:?}: {error}"))
    } else {
        trimmed
            .parse::<u64>()
            .unwrap_or_else(|error| panic!("invalid seed {raw:?}: {error}"))
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .map(|raw| parse_seed(&raw))
}

fn config(tmp: &TempDir) -> ServerConfig {
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.enable_watcher = false;
    cfg.seed_if_empty = false;
    cfg
}

#[derive(Clone)]
enum MarkerKind {
    Number(u64),
    Format(String),
}

#[derive(Clone)]
struct Marker {
    raw: String,
    kind: MarkerKind,
}

#[derive(Clone)]
enum MarkerLocation {
    Cell(CellRef),
    Format(FormatRange),
}

struct PresentMarker {
    raw: String,
    location: Option<MarkerLocation>,
}

fn batch(rev: u64, ops: Vec<EditOp>, origin: &str) -> EditBatch {
    EditBatch {
        base_rev: SpreadsheetRevision::new(rev),
        ops,
        allow_changed_results: false,
        origin: Some(origin.to_owned()),
    }
}

fn cell_assignment(cell: CellRef, value: CellInput) -> CellAssignments {
    CellAssignments(vec![CellAssignment {
        cell,
        value,
        kept: None,
    }])
}

async fn send_edit(
    client: &Client,
    base: &str,
    token: &str,
    path: &str,
    batch: &EditBatch,
) -> (StatusCode, Value) {
    let response = client
        .post(format!("{base}/v1/spreadsheets/{path}/edit"))
        .bearer_auth(token)
        .json(batch)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, body)
}

async fn read_overview(
    client: &Client,
    base: &str,
    token: &str,
    path: &str,
) -> SpreadsheetOverview {
    client
        .get(format!("{base}/v1/spreadsheets/{path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn read_cells(
    client: &Client,
    base: &str,
    token: &str,
    path: &str,
    range: &str,
) -> SpreadsheetCells {
    client
        .get(format!(
            "{base}/v1/spreadsheets/{path}/read?sheet=Data&range={range}"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn snapshot_markers(
    client: &Client,
    base: &str,
    token: &str,
    file: &std::path::Path,
    path: &str,
    markers: &[Marker],
) -> Vec<PresentMarker> {
    let raw = fs::read_to_string(file).unwrap();
    let present: Vec<&Marker> = markers
        .iter()
        .filter(|marker| raw.contains(&marker.raw))
        .collect();
    if present.is_empty() {
        return Vec::new();
    }
    let needs_cells = present
        .iter()
        .any(|marker| matches!(marker.kind, MarkerKind::Number(_)));
    let needs_formats = present
        .iter()
        .any(|marker| matches!(marker.kind, MarkerKind::Format(_)));
    let cells = if needs_cells {
        Some(read_cells(client, base, token, path, "A1:ZZ80").await)
    } else {
        None
    };
    let overview = if needs_formats {
        Some(read_overview(client, base, token, path).await)
    } else {
        None
    };
    present
        .into_iter()
        .map(|marker| {
            let location = match &marker.kind {
                MarkerKind::Number(number) => {
                    let wanted = number.to_string().parse::<f64>().unwrap();
                    cells.as_ref().and_then(|cells| {
                        cells.cells.iter().find_map(|cell| {
                            matches!(cell.contents, CellValue::Number(value) if value == wanted)
                                .then_some(MarkerLocation::Cell(cell.cell))
                        })
                    })
                }
                MarkerKind::Format(format) => overview.as_ref().and_then(|overview| {
                    overview
                        .sheets
                        .iter()
                        .find(|sheet| sheet.name == "Data")
                        .and_then(|sheet| {
                            sheet
                                .format_rules
                                .iter()
                                .find(|rule| {
                                    rule.format.number_format.as_deref() == Some(format.as_str())
                                })
                                .map(|rule| MarkerLocation::Format(rule.target.clone()))
                        })
                }),
            };
            PresentMarker {
                raw: marker.raw.clone(),
                location,
            }
        })
        .collect()
}

type AxisRanges = Vec<(u32, u32)>;

fn deleted_ranges(batch: &EditBatch) -> (AxisRanges, AxisRanges) {
    let mut rows = Vec::new();
    let mut columns = Vec::new();
    for op in &batch.ops {
        match op {
            EditOp::DeleteRows {
                sheet, row, count, ..
            } if sheet == "Data" => rows.push((*row, row.saturating_add(*count).saturating_sub(1))),
            EditOp::DeleteColumns {
                sheet,
                column,
                count,
                ..
            } if sheet == "Data" => {
                columns.push((*column, column.saturating_add(*count).saturating_sub(1)));
            }
            _ => {}
        }
    }
    (rows, columns)
}

fn coverage_removed(rows: &[(u32, u32)], columns: &[(u32, u32)], target: &FormatRange) -> bool {
    let covers = |ranges: &[(u32, u32)], value: u32| {
        ranges
            .iter()
            .any(|(start, end)| value >= *start && value <= *end)
    };
    match target {
        FormatRange::Cells(range) => {
            let rows_gone = (range.start.row..=range.end.row).all(|row| covers(rows, row));
            let columns_gone =
                (range.start.column..=range.end.column).all(|column| covers(columns, column));
            rows_gone || columns_gone
        }
        FormatRange::Columns { from, to } => (*from..=*to).all(|column| covers(columns, column)),
        FormatRange::Rows { from, to } => (*from..=*to).all(|row| covers(rows, row)),
    }
}

fn location_removed(location: &MarkerLocation, batch: &EditBatch) -> bool {
    let (rows, columns) = deleted_ranges(batch);
    match location {
        MarkerLocation::Cell(cell) => {
            rows.iter()
                .any(|(start, end)| cell.row >= *start && cell.row <= *end)
                || columns
                    .iter()
                    .any(|(start, end)| cell.column >= *start && cell.column <= *end)
        }
        MarkerLocation::Format(target) => coverage_removed(&rows, &columns, target),
    }
}

fn check_markers_kept(
    seed: u64,
    history: usize,
    step: &str,
    before: &[PresentMarker],
    after_raw: &str,
    sent: &EditBatch,
    log: &[String],
) {
    for marker in before {
        if after_raw.contains(&marker.raw) {
            continue;
        }
        if marker
            .location
            .as_ref()
            .is_some_and(|location| location_removed(location, sent))
        {
            continue;
        }
        panic!(
            "seed={seed} history={history} step={step}: writer B's marker {} disappeared after a successful reverse; log={log:?}",
            marker.raw
        );
    }
}

fn initial_sheet() -> String {
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n");
    for row in 1..=6 {
        text.push_str(&format!("{row}\to{row}\t=A{row}&\"x\"\n"));
    }
    text
}

struct History<'a> {
    client: &'a Client,
    base: &'a str,
    token: &'a str,
    tmp: &'a TempDir,
    seed: u64,
    history: usize,
    path: String,
    origin_a: String,
    origin_b: String,
    markers: Vec<Marker>,
    next_marker: u64,
    rows: u32,
    columns: u32,
    rev: u64,
    undo_stack: Vec<EditBatch>,
    redo_stack: Vec<EditBatch>,
    log: Vec<String>,
}

impl History<'_> {
    fn update_structure_counts(&mut self, ops: &[EditOp]) {
        for op in ops {
            match op {
                EditOp::InsertRows { count, .. } => self.rows += count,
                EditOp::DeleteRows { count, .. } => self.rows -= count,
                EditOp::InsertColumns { count, .. } => self.columns += count,
                EditOp::DeleteColumns { count, .. } => self.columns -= count,
                _ => {}
            }
        }
    }

    async fn apply_a(&mut self, step: &str, op: EditOp) {
        let batch = batch(self.rev, vec![op], &self.origin_a);
        let (status, reply) =
            send_edit(self.client, self.base, self.token, &self.path, &batch).await;
        self.log.push(format!("{step}: A normal -> {status}"));
        assert_eq!(
            status,
            StatusCode::OK,
            "seed={} history={}: writer A normal op failed: {:?}; reply={reply}",
            self.seed,
            self.history,
            self.log
        );
        self.rev = reply["rev"].as_u64().expect("rev");
        self.update_structure_counts(&batch.ops);
        let reverse: EditBatch =
            serde_json::from_value(reply["reverse"].clone()).expect("reverse batch");
        self.undo_stack.push(reverse);
        self.redo_stack.clear();
    }

    async fn apply_b(&mut self, rng: &mut Rng, count: usize) {
        for index in 0..count {
            let step = format!("b{index}");
            let op = match rng.below(4) {
                0 => {
                    let id = self.next_marker;
                    self.next_marker += 1;
                    let number = 810_000_000_000u64 + id;
                    let raw = number.to_string();
                    self.markers.push(Marker {
                        raw: raw.clone(),
                        kind: MarkerKind::Number(number),
                    });
                    let cell = CellRef::new(rng.pick(self.rows), self.columns + 1 + rng.below(3));
                    self.log.push(format!("{step}: B set {cell}={raw}"));
                    EditOp::SetCells {
                        sheet: "Data".into(),
                        cells: cell_assignment(cell, CellInput::Typed(raw)),
                    }
                }
                1 => {
                    let id = self.next_marker;
                    self.next_marker += 1;
                    let format = format!("0.00\"Bfmt{id}\"");
                    self.markers.push(Marker {
                        raw: format.clone(),
                        kind: MarkerKind::Format(format.clone()),
                    });
                    let cell = CellRef::new(rng.pick(self.rows), self.columns + 1 + rng.below(3));
                    self.log.push(format!("{step}: B format {cell}={format}"));
                    EditOp::Format {
                        sheet: "Data".into(),
                        range: FormatRange::Cells(CellRange::single(cell)),
                        format: CellFormat {
                            number_format: Some(format),
                            ..CellFormat::default()
                        },
                        restore: None,
                    }
                }
                2 => {
                    let row = rng.pick(self.rows + 1);
                    self.log.push(format!("{step}: B insert row {row}"));
                    EditOp::InsertRows {
                        sheet: "Data".into(),
                        row,
                        count: 1,
                        restore: None,
                    }
                }
                _ => {
                    let column = rng.pick(self.columns.max(4));
                    let width = 80 + rng.below(80);
                    self.log
                        .push(format!("{step}: B width column {column}={width}"));
                    EditOp::SetColumnWidths {
                        sheet: "Data".into(),
                        widths: vec![ColumnWidth {
                            column,
                            width: Some(width),
                        }],
                        restore: None,
                    }
                }
            };
            let batch = batch(self.rev, vec![op], &self.origin_b);
            let (status, reply) =
                send_edit(self.client, self.base, self.token, &self.path, &batch).await;
            self.log.push(format!("{step}: B -> {status}"));
            assert_eq!(
                status,
                StatusCode::OK,
                "seed={} history={}: writer B failed: {:?}; reply={reply}",
                self.seed,
                self.history,
                self.log
            );
            self.rev = reply["rev"].as_u64().expect("rev");
            self.update_structure_counts(&batch.ops);
        }
    }

    async fn reverse_step(&mut self, step: &str, redo: bool, has_b: bool) {
        let mut batch = if redo {
            self.redo_stack.pop().expect("redo batch")
        } else {
            self.undo_stack.pop().expect("undo batch")
        };
        batch.origin = Some(self.origin_a.clone());
        let markers_before = if has_b {
            snapshot_markers(
                self.client,
                self.base,
                self.token,
                &self.tmp.path().join(&self.path),
                &self.path,
                &self.markers,
            )
            .await
        } else {
            Vec::new()
        };
        let (status, reply) =
            send_edit(self.client, self.base, self.token, &self.path, &batch).await;
        self.log.push(format!(
            "{step}: A {} -> {status}",
            if redo { "redo" } else { "undo" }
        ));
        assert!(
            status == StatusCode::OK || status == StatusCode::CONFLICT,
            "seed={} history={}: {} answered {status}, expected 200 or 409: {:?}; reply={reply}",
            self.seed,
            self.history,
            if redo { "redo" } else { "undo" },
            self.log
        );
        if status == StatusCode::CONFLICT {
            return;
        }
        self.rev = reply["rev"].as_u64().expect("rev");
        self.update_structure_counts(&batch.ops);
        let reverse: EditBatch =
            serde_json::from_value(reply["reverse"].clone()).expect("reverse batch");
        if redo {
            self.undo_stack.push(reverse);
        } else {
            self.redo_stack.push(reverse);
        }
        if has_b {
            let after = fs::read_to_string(self.tmp.path().join(&self.path)).unwrap();
            check_markers_kept(
                self.seed,
                self.history,
                step,
                &markers_before,
                &after,
                &batch,
                &self.log,
            );
        }
    }

    async fn new_op(&mut self, rng: &mut Rng, step: &str) {
        let op = match rng.below(8) {
            0 => {
                let rows = self.rows;
                self.log.push(format!("{step}: A sort A1:C{rows}"));
                EditOp::Sort {
                    sheet: "Data".into(),
                    range: CellRange::parse_a1(&format!("A1:C{rows}")).expect("sort range"),
                    columns: vec![SortColumn {
                        column: 1,
                        direction: if rng.below(2) == 0 {
                            SortDirection::Asc
                        } else {
                            SortDirection::Desc
                        },
                    }],
                    heading_row: false,
                    restore: None,
                }
            }
            1 | 2 => {
                if rng.below(2) == 0 {
                    let row = rng.pick(self.rows + 1);
                    self.rows += 1;
                    self.log.push(format!("{step}: A insert row {row}"));
                    EditOp::InsertRows {
                        sheet: "Data".into(),
                        row,
                        count: 1,
                        restore: None,
                    }
                } else if self.rows > 2 {
                    let row = rng.pick(self.rows);
                    self.log.push(format!("{step}: A delete row {row}"));
                    EditOp::DeleteRows {
                        sheet: "Data".into(),
                        row,
                        count: 1,
                        restore: None,
                    }
                } else {
                    let row = rng.pick(self.rows + 1);
                    self.log.push(format!("{step}: A insert row {row}"));
                    EditOp::InsertRows {
                        sheet: "Data".into(),
                        row,
                        count: 1,
                        restore: None,
                    }
                }
            }
            3 | 4 => {
                if rng.below(2) == 0 {
                    let column = rng.pick(self.columns + 1);
                    self.log.push(format!("{step}: A insert column {column}"));
                    EditOp::InsertColumns {
                        sheet: "Data".into(),
                        column,
                        count: 1,
                        restore: None,
                    }
                } else if self.columns > 2 {
                    let column = rng.pick(self.columns);
                    self.log.push(format!("{step}: A delete column {column}"));
                    EditOp::DeleteColumns {
                        sheet: "Data".into(),
                        column,
                        count: 1,
                        restore: None,
                    }
                } else {
                    let column = rng.pick(self.columns + 1);
                    self.log.push(format!("{step}: A insert column {column}"));
                    EditOp::InsertColumns {
                        sheet: "Data".into(),
                        column,
                        count: 1,
                        restore: None,
                    }
                }
            }
            5 => {
                let cell = CellRef::new(rng.pick(self.rows), rng.pick(self.columns));
                let value = format!("a{}", self.next_marker);
                self.next_marker += 1;
                self.log.push(format!("{step}: A set {cell}={value}"));
                EditOp::SetCells {
                    sheet: "Data".into(),
                    cells: cell_assignment(cell, CellInput::Typed(value)),
                }
            }
            6 => {
                let cell = CellRef::new(rng.pick(self.rows), rng.pick(self.columns));
                let color = if rng.below(2) == 0 {
                    NamedColor::Blue
                } else {
                    NamedColor::Rose
                };
                self.log.push(format!("{step}: A format {cell} fill"));
                EditOp::Format {
                    sheet: "Data".into(),
                    range: FormatRange::Cells(CellRange::single(cell)),
                    format: CellFormat {
                        fill: Some(ColorChoice::Named(color)),
                        ..CellFormat::default()
                    },
                    restore: None,
                }
            }
            _ => {
                let cell = CellRef::new(rng.pick(self.rows), rng.pick(self.columns));
                self.log.push(format!("{step}: A clear {cell}"));
                EditOp::ClearCells {
                    sheet: "Data".into(),
                    cells: ClearTargets(vec![ClearCell { cell, kept: None }]),
                }
            }
        };
        self.apply_a(step, op).await;
    }
}

async fn run_history(
    client: &Client,
    base: &str,
    token: &str,
    tmp: &TempDir,
    base_seed: u64,
    history: usize,
) {
    let mut mix = base_seed ^ splitmix64(&mut (history as u64).wrapping_add(0x1234_5678));
    let seed = splitmix64(&mut mix);
    let mut rng = Rng(seed);
    let path = format!("History-{history}-{seed}.sheet");
    let initial = initial_sheet();
    fs::write(tmp.path().join(&path), &initial).unwrap();
    let overview = read_overview(client, base, token, &path).await;
    let rev = overview.rev.value();
    let has_b = !history.is_multiple_of(5);
    let mut history_state = History {
        client,
        base,
        token,
        tmp,
        seed,
        history,
        path: path.clone(),
        origin_a: format!("writer-a-{seed}"),
        origin_b: format!("writer-b-{seed}"),
        markers: Vec::new(),
        next_marker: 0,
        rows: 6,
        columns: 3,
        rev,
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
        log: Vec::new(),
    };
    let steps = 10 + rng.below(6);
    for step_index in 0..steps {
        let step = format!("step {step_index}");
        if has_b {
            let b_count = 1 + usize::from(rng.below(2) == 0);
            history_state.apply_b(&mut rng, b_count).await;
        }
        let action = rng.below(10);
        if action < 3 && !history_state.undo_stack.is_empty() {
            history_state.reverse_step(&step, false, has_b).await;
        } else if action < 4 && !history_state.redo_stack.is_empty() {
            history_state.reverse_step(&step, true, has_b).await;
        } else {
            history_state.new_op(&mut rng, &step).await;
        }
    }
    // Undo everything left.
    while !history_state.undo_stack.is_empty() {
        history_state.reverse_step("final undo", false, has_b).await;
    }
    if !has_b {
        let final_bytes = fs::read(tmp.path().join(&path)).unwrap();
        assert_eq!(
            final_bytes,
            initial.as_bytes(),
            "seed={seed} history={history}: undoing everything without writer B did not restore the exact bytes: {:?}",
            history_state.log
        );
    }
    // Reading the live file and a fresh copy must agree.
    let bytes = fs::read(tmp.path().join(&path)).unwrap();
    let copy_path = format!("Copy-{history}-{seed}.sheet");
    fs::write(tmp.path().join(&copy_path), bytes).unwrap();
    let live = read_cells(client, base, token, &path, "A1:L40").await;
    let copy = read_cells(client, base, token, &copy_path, "A1:L40").await;
    let signature = |cells: &SpreadsheetCells| {
        let mut map = BTreeMap::new();
        for cell in &cells.cells {
            map.insert(
                cell.cell,
                (
                    cell.contents.clone(),
                    cell.displayed.clone(),
                    cell.error.clone(),
                ),
            );
        }
        map
    };
    assert_eq!(
        signature(&live),
        signature(&copy),
        "seed={seed} history={history}: live read differs from a copy of the file"
    );
    assert!(
        live.problem.is_none(),
        "seed={seed} history={history}: {:?}",
        live.problem
    );
}

#[tokio::test]
async fn two_writers_preserve_each_others_values_and_formats_through_reversals() {
    let seed = env_u64("RAIN_TWO_WRITER_SEED").unwrap_or(0x91c4_f2a8_b7de_6530);
    let count = std::env::var("RAIN_TWO_WRITER_HISTORIES")
        .ok()
        .or_else(|| std::env::var("RAIN_TWO_WRITER_RUNS").ok())
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            raw.parse::<usize>().unwrap_or_else(|error| {
                panic!("invalid RAIN_TWO_WRITER_HISTORIES {raw:?}: {error}")
            })
        })
        .unwrap_or(40)
        .max(1);
    let tmp = TempDir::new().unwrap();
    let handle = RainServer::start(config(&tmp)).await.unwrap();
    let client = Client::new();
    let base = handle.base_url().to_owned();
    let token = handle.local_token().to_owned();
    let mut mix = seed;
    for history in 0..count {
        let history_seed = splitmix64(&mut mix);
        run_history(&client, &base, &token, &tmp, history_seed, history).await;
    }
    handle.shutdown().await;
    println!("two-writer histories ok: seed={seed} histories={count}");
}
