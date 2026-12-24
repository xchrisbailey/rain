use rain_app::grid_proof::{self, GridProofState};
use rain_app::ui::grid;
use rune::runtime::ElementInfo;
use rune::{App, Env, Runtime};

const PREFIX: &str = "proof-grid";

fn proof_runtime(
    rows: usize,
    cols: usize,
    frozen_rows: usize,
    frozen_cols: usize,
) -> Runtime<GridProofState> {
    let state = GridProofState::new(rows, cols, frozen_rows, frozen_cols);
    let mut rt = App::new(grid_proof::app_spec())
        .with_state(state)
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
    }
    rt
}

fn find(rt: &Runtime<GridProofState>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn opt(rt: &Runtime<GridProofState>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
}

fn mounted_cells(rt: &Runtime<GridProofState>) -> Vec<(usize, usize)> {
    rt.elements()
        .into_iter()
        .filter_map(|e| {
            if e.role != "gridcell" {
                return None;
            }
            let key = e.key?;
            let rest = key.strip_prefix(&format!("{PREFIX}-cell-"))?;
            let (r, c) = rest.split_once('-')?;
            Some((r.parse().ok()?, c.parse().ok()?))
        })
        .collect()
}

fn assert_close(a: f32, b: f32, what: &str) {
    assert!((a - b).abs() < 0.5, "{what}: {a} vs {b}");
}

fn scroll_to(rt: &mut Runtime<GridProofState>, x: f32, y: f32) {
    rt.update(|_, tx| tx.scroll_to_instant(grid::viewport_key(PREFIX), x, y));
    rt.frame(1.0 / 120.0);
    let (ox, oy) = rt
        .scroll_offset_f64(&grid::viewport_key(PREFIX))
        .expect("viewport scroll offset");
    assert!((ox as f32 - x).abs() < 1.0, "scroll x: {ox} vs {x}");
    assert!((oy as f32 - y).abs() < 1.0, "scroll y: {oy} vs {y}");
}

#[test]
fn large_sheet_mounts_only_nearby_cells_and_shows_headings() {
    for (rows, cols) in [(1_000usize, 100usize), (10_000, 100)] {
        let rt = proof_runtime(rows, cols, 1, 1);
        let mounted = mounted_cells(&rt);
        assert!(!mounted.is_empty(), "no cells mounted for {rows}x{cols}");
        assert!(
            mounted.len() < 5_000,
            "mounted {} cells for {rows}x{cols}; virtualization is not bounding",
            mounted.len()
        );
        assert!(
            rt.elements().len() < 10_000,
            "mounted {} elements for {rows}x{cols}",
            rt.elements().len()
        );
        let max_row = mounted.iter().map(|&(r, _)| r).max().unwrap();
        let max_col = mounted.iter().map(|&(_, c)| c).max().unwrap();
        let min_row = mounted.iter().map(|&(r, _)| r).min().unwrap();
        let min_col = mounted.iter().map(|&(_, c)| c).min().unwrap();
        assert!(
            max_row - min_row < 150 && max_col - min_col < 80,
            "initial window spans rows {min_row}..{max_row}, cols {min_col}..{max_col}"
        );
        assert_eq!(
            find(&rt, &grid::column_header_key(PREFIX, 0))
                .label
                .as_deref(),
            Some("A")
        );
        assert_eq!(
            find(&rt, &grid::column_header_key(PREFIX, 1))
                .label
                .as_deref(),
            Some("B")
        );
        assert_eq!(
            find(&rt, &grid::row_header_key(PREFIX, 0)).label.as_deref(),
            Some("1")
        );
        assert_eq!(
            find(&rt, &grid::row_header_key(PREFIX, 1)).label.as_deref(),
            Some("2")
        );
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows: {:?}",
            rt.overflow_warnings()
        );
    }
}

#[test]
fn frozen_rows_columns_and_corner_hold_while_scrolled_both_ways() {
    let rows = 1_000;
    let cols = 100;
    let mut rt = proof_runtime(rows, cols, 2, 2);
    let viewport = find(&rt, &grid::viewport_key(PREFIX)).rect;
    let corner_key = grid::corner_key(PREFIX);
    let corner0 = find(&rt, &corner_key).rect;
    let colhead0_key = grid::column_header_key(PREFIX, 0);
    let colhead1_key = grid::column_header_key(PREFIX, 1);
    let rowhead0_key = grid::row_header_key(PREFIX, 0);
    let rowhead1_key = grid::row_header_key(PREFIX, 1);
    let frozen_a = grid::cell_key(PREFIX, 0, 0);
    let frozen_b = grid::cell_key(PREFIX, 1, 1);
    let colhead0 = find(&rt, &colhead0_key).rect;
    let colhead1 = find(&rt, &colhead1_key).rect;
    let rowhead0 = find(&rt, &rowhead0_key).rect;
    let rowhead1 = find(&rt, &rowhead1_key).rect;
    let frozen_a0 = find(&rt, &frozen_a).rect;
    let frozen_b0 = find(&rt, &frozen_b).rect;
    let frozen_col1 = grid::cell_key(PREFIX, 0, 1);
    let frozen_col1_0 = find(&rt, &frozen_col1).rect;

    assert_close(corner0[0], viewport[0], "corner x");
    assert_close(corner0[1], viewport[1], "corner y");
    assert_close(colhead0[1], viewport[1], "column heading y");
    assert_close(rowhead0[0], viewport[0], "row heading x");
    assert_close(colhead1[0], colhead1[0], "sanity");

    let body = |cells: &[(usize, usize)]| -> Vec<(usize, usize)> {
        cells
            .iter()
            .copied()
            .filter(|&(r, c)| r >= 2 && c >= 2)
            .collect()
    };
    let before = body(&mounted_cells(&rt));
    let max_row_before = before.iter().map(|&(r, _)| r).max().unwrap();
    let max_col_before = before.iter().map(|&(_, c)| c).max().unwrap();

    // Scroll far down and sideways in one jump, then again diagonally.
    scroll_to(&mut rt, 2_600.0, 3_100.0);
    scroll_to(&mut rt, 7_100.0, 6_400.0);

    let all_after = mounted_cells(&rt);
    assert!(
        all_after.len() < 5_000,
        "mounted {} cells after scrolling",
        all_after.len()
    );
    let after = body(&all_after);
    let max_row_after = after.iter().map(|&(r, _)| r).max().unwrap();
    let min_row_after = after.iter().map(|&(r, _)| r).min().unwrap();
    let max_col_after = after.iter().map(|&(_, c)| c).max().unwrap();
    let min_col_after = after.iter().map(|&(_, c)| c).min().unwrap();
    assert!(
        max_row_after > max_row_before + 100,
        "rows did not advance: {max_row_before} -> {max_row_after}"
    );
    assert!(
        min_row_after > 50,
        "old rows still mounted: {min_row_after}"
    );
    assert!(
        max_col_after > max_col_before + 20,
        "columns did not advance: {max_col_before} -> {max_col_after}"
    );
    assert!(
        min_col_after > 10,
        "old columns still mounted: {min_col_after}"
    );

    // The corner, headings and frozen cells stay on the same screen rects.
    assert_close(
        find(&rt, &corner_key).rect[0],
        corner0[0],
        "corner x after scroll",
    );
    assert_close(
        find(&rt, &corner_key).rect[1],
        corner0[1],
        "corner y after scroll",
    );
    assert_close(
        find(&rt, &colhead0_key).rect[1],
        colhead0[1],
        "column heading 0 y",
    );
    assert_close(
        find(&rt, &colhead1_key).rect[1],
        colhead1[1],
        "column heading 1 y",
    );
    assert_close(
        find(&rt, &colhead0_key).rect[0],
        colhead0[0],
        "frozen column heading 0 x",
    );
    assert_close(
        find(&rt, &colhead1_key).rect[0],
        colhead1[0],
        "frozen column heading 1 x",
    );
    assert_close(
        find(&rt, &rowhead0_key).rect[0],
        rowhead0[0],
        "row heading 0 x",
    );
    assert_close(
        find(&rt, &rowhead1_key).rect[0],
        rowhead1[0],
        "row heading 1 x",
    );
    assert_close(
        find(&rt, &rowhead0_key).rect[1],
        rowhead0[1],
        "frozen row 0 heading y",
    );
    assert_close(
        find(&rt, &rowhead1_key).rect[1],
        rowhead1[1],
        "frozen row 1 heading y",
    );
    assert_close(find(&rt, &frozen_a).rect[0], frozen_a0[0], "frozen A1 x");
    assert_close(find(&rt, &frozen_a).rect[1], frozen_a0[1], "frozen A1 y");
    assert_close(find(&rt, &frozen_b).rect[0], frozen_b0[0], "frozen B2 x");
    assert_close(find(&rt, &frozen_b).rect[1], frozen_b0[1], "frozen B2 y");
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows: {:?}",
        rt.overflow_warnings()
    );

    // A far heading is now present and labelled with its column letter and row number.
    let far_col = max_col_after;
    let far_header = find(&rt, &grid::column_header_key(PREFIX, far_col));
    assert!(!far_header.label.as_deref().unwrap_or("").is_empty());
    let far_row = max_row_after;
    assert_eq!(
        find(&rt, &grid::row_header_key(PREFIX, far_row))
            .label
            .as_deref(),
        Some((far_row + 1).to_string().as_str())
    );
    // Frozen body columns keep the same x positions too.
    let body_col0 = all_after
        .iter()
        .find(|&&(r, c)| r >= 2 && c == 0)
        .expect("frozen body col 0 cell");
    let body_col1 = all_after
        .iter()
        .find(|&&(r, c)| r >= 2 && c == 1)
        .expect("frozen body col 1 cell");
    assert_close(
        find(&rt, &grid::cell_key(PREFIX, body_col0.0, body_col0.1)).rect[0],
        frozen_a0[0],
        "frozen body col 0 x",
    );
    assert_close(
        find(&rt, &grid::cell_key(PREFIX, body_col1.0, body_col1.1)).rect[0],
        frozen_col1_0[0],
        "frozen body col 1 x",
    );
    assert!(
        opt(
            &rt,
            &grid::cell_key(PREFIX, max_row_before + 1, max_col_before + 1)
        )
        .is_none()
    );
}

#[test]
fn extreme_frozen_counts_are_clamped_to_the_viewport() {
    let rt = proof_runtime(
        rain_core::MAX_ROWS as usize,
        rain_core::MAX_COLUMNS as usize,
        100_000,
        16_000,
    );
    let rows = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "row")
        .count();
    assert!(rows < 120, "mounted {rows} rows with extreme frozen counts");
    assert!(
        rt.elements().len() < 6_000,
        "mounted {} elements",
        rt.elements().len()
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows: {:?}",
        rt.overflow_warnings()
    );
}
