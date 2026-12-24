//! Spreadsheet screen state, visible-block fetching, live events and selection summaries.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use rain_client::ClientError;
use rain_core::{
    Alignment, CellRange, CellRef, CellValue, CellValueType, ChangedRange, FrozenPanes,
    MAX_COLUMNS, MAX_ROWS, NamedColor, SheetCell, SheetOverview, SpreadsheetCells,
    SpreadsheetOverview, SpreadsheetParseError, SpreadsheetPath, SpreadsheetRevision,
    SpreadsheetStats, resolve_format,
};
use rune::{Color, Tx};

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::ui::grid::{
    Grid, GridAlign, GridCell, GridCellPos, GridCellStyle, GridDirection, GridMark, GridSelection,
    GridState, viewport_key,
};
use crate::ui::theme::ThemePalette;

/// Stable grid element key used by the Spreadsheet screen.
pub const SHEET_GRID_KEY: &str = "sheet-grid";
/// Fixed row height in points.
pub const ROW_HEIGHT: f32 = 26.0;
/// Column heading row height in points.
pub const HEADING_HEIGHT: f32 = 26.0;
/// Row heading column width in points.
pub const HEADING_WIDTH: f32 = 48.0;
/// Default column width in points.
pub const DEFAULT_COL_WIDTH: f32 = 96.0;
/// Block size for visible-part cell reads.
pub const BLOCK_ROWS: usize = 40;
/// Block size for visible-part cell reads.
pub const BLOCK_COLS: usize = 12;
/// Bounded number of loaded blocks kept for the active Sheet.
pub const MAX_LOADED_BLOCKS: usize = 64;
/// Delay before requesting selection statistics while selection is moving.
pub const STATS_DEBOUNCE: Duration = Duration::from_millis(100);

const MAX_ROWS_USIZE: usize = MAX_ROWS as usize;
const MAX_COLS_USIZE: usize = MAX_COLUMNS as usize;

/// One fixed-size block of a Sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockKey {
    pub row: usize,
    pub col: usize,
}

impl BlockKey {
    pub fn row_range(self) -> std::ops::RangeInclusive<u32> {
        let start = (self.row * BLOCK_ROWS + 1) as u32;
        let end = ((self.row + 1) * BLOCK_ROWS).min(MAX_ROWS_USIZE) as u32;
        start..=end
    }

    pub fn col_range(self) -> std::ops::RangeInclusive<u32> {
        let start = (self.col * BLOCK_COLS + 1) as u32;
        let end = ((self.col + 1) * BLOCK_COLS).min(MAX_COLS_USIZE) as u32;
        start..=end
    }

    pub fn cell_range(self) -> CellRange {
        let rows = self.row_range();
        let cols = self.col_range();
        CellRange {
            start: CellRef::new(*rows.start(), *cols.start()),
            end: CellRef::new(*rows.end(), *cols.end()),
        }
    }

    pub fn contains(self, cell: CellRef) -> bool {
        let rows = self.row_range();
        let cols = self.col_range();
        cell.row >= *rows.start()
            && cell.row <= *rows.end()
            && cell.column >= *cols.start()
            && cell.column <= *cols.end()
    }

    pub fn intersects(self, range: CellRange) -> bool {
        let rows = self.row_range();
        let cols = self.col_range();
        *rows.start() <= range.end.row
            && *rows.end() >= range.start.row
            && *cols.start() <= range.end.column
            && *cols.end() >= range.start.column
    }
}

/// Request for one visible block read.
#[derive(Clone, Debug)]
pub struct BlockRequest {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub fetch_gen: u64,
    pub request_id: u64,
    pub started_rev: u64,
    pub block: BlockKey,
    pub from: Option<CellRef>,
    pub range: CellRange,
}

/// Request for selection sum/average/count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsRequest {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub rev: u64,
    pub range: CellRange,
}

#[derive(Default)]
struct BlockInfo {
    loaded: bool,
    needs_refresh: bool,
    next_from: Option<CellRef>,
    in_flight: Option<(u64, u64)>,
}

/// State owned by the Spreadsheet screen.
pub struct SpreadsheetState {
    pub path: Option<SpreadsheetPath>,
    pub title: String,
    pub rev: Option<SpreadsheetRevision>,
    pub overview: Option<SpreadsheetOverview>,
    pub damaged_problem: Option<SpreadsheetParseError>,
    pub damaged_text: Option<String>,
    pub active_sheet: usize,
    pub cells: HashMap<CellRef, SheetCell>,
    pub selection: GridSelection,
    pub grid: GridState,
    pub col_offsets: Vec<f32>,
    pub stats: Option<SpreadsheetStats>,
    pub loading_overview: bool,
    pub calculation_problem: Option<String>,
    pub missing_notice: Option<String>,
    pub open_error: Option<String>,
    pub epoch: u64,
    pub fetch_gen: u64,
    pub stats_inflight: Option<StatsRequest>,
    pub stats_pending_since: Option<Instant>,
    pub reset_scroll: bool,
    pub focus_pending: bool,
    blocks: HashMap<BlockKey, BlockInfo>,
    lru: VecDeque<BlockKey>,
    next_request: u64,
}

impl Default for SpreadsheetState {
    fn default() -> Self {
        Self {
            path: None,
            title: String::new(),
            rev: None,
            overview: None,
            damaged_problem: None,
            damaged_text: None,
            active_sheet: 0,
            cells: HashMap::new(),
            selection: GridSelection::single(0, 0),
            grid: GridState::new(),
            col_offsets: default_col_offsets(),
            stats: None,
            loading_overview: false,
            calculation_problem: None,
            missing_notice: None,
            open_error: None,
            epoch: 0,
            fetch_gen: 0,
            stats_inflight: None,
            stats_pending_since: None,
            reset_scroll: false,
            focus_pending: false,
            blocks: HashMap::new(),
            lru: VecDeque::new(),
            next_request: 0,
        }
    }
}

fn default_col_offsets() -> Vec<f32> {
    let mut offsets = Vec::with_capacity(MAX_COLS_USIZE + 1);
    offsets.push(0.0f32);
    for _ in 0..MAX_COLS_USIZE {
        let next = offsets.last().copied().unwrap_or(0.0) + DEFAULT_COL_WIDTH;
        offsets.push(next);
    }
    offsets
}

impl SpreadsheetState {
    pub fn begin_open(&mut self, path: SpreadsheetPath) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.path = Some(path.clone());
        self.title = path.file_stem().to_owned();
        self.rev = None;
        self.overview = None;
        self.damaged_problem = None;
        self.damaged_text = None;
        self.active_sheet = 0;
        self.cells.clear();
        self.blocks.clear();
        self.lru.clear();
        self.selection = GridSelection::single(0, 0);
        self.col_offsets = default_col_offsets();
        self.stats = None;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.loading_overview = true;
        self.calculation_problem = None;
        self.missing_notice = None;
        self.open_error = None;
        self.reset_scroll = true;
        self.focus_pending = true;
        self.epoch
    }

    /// Active Sheet name, when the overview has loaded.
    #[must_use]
    pub fn active_sheet_name(&self) -> Option<&str> {
        self.active_sheet_overview()
            .map(|sheet| sheet.name.as_str())
    }

    #[must_use]
    pub fn active_sheet_overview(&self) -> Option<&SheetOverview> {
        let overview = self.overview.as_ref()?;
        if overview.problem.is_some() {
            return None;
        }
        overview.sheets.get(self.active_sheet)
    }

    pub fn set_active_sheet(&mut self, index: usize) {
        let Some(overview) = self.overview.as_ref() else {
            return;
        };
        if index >= overview.sheets.len() || index == self.active_sheet {
            return;
        }
        self.active_sheet = index;
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.cells.clear();
        self.blocks.clear();
        self.lru.clear();
        self.selection = GridSelection::single(0, 0);
        self.stats = None;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.calculation_problem = None;
        self.reset_scroll = true;
        self.focus_pending = true;
        self.rebuild_col_offsets();
    }

    fn rebuild_col_offsets(&mut self) {
        let widths = self
            .active_sheet_overview()
            .map(|sheet| sheet.column_widths.clone())
            .unwrap_or_default();
        let mut offsets = Vec::with_capacity(MAX_COLS_USIZE + 1);
        offsets.push(0.0f32);
        for col in 0..MAX_COLS_USIZE {
            let width = widths
                .get(&(col as u32 + 1))
                .map_or(DEFAULT_COL_WIDTH, |w| (*w).max(1) as f32);
            let next = offsets.last().copied().unwrap_or(0.0) + width;
            offsets.push(next);
        }
        self.col_offsets = offsets;
    }

    #[must_use]
    pub fn column_width(&self, col: usize) -> f32 {
        if col + 1 < self.col_offsets.len() {
            self.col_offsets[col + 1] - self.col_offsets[col]
        } else {
            DEFAULT_COL_WIDTH
        }
    }

    #[must_use]
    pub fn loaded_block_count(&self) -> usize {
        self.blocks.len()
    }

    #[must_use]
    pub fn cell(&self, row: usize, col: usize) -> Option<&SheetCell> {
        let cell = CellRef::new(row as u32 + 1, col as u32 + 1);
        self.cells.get(&cell)
    }

    #[must_use]
    pub fn selected_cell_ref(&self) -> CellRef {
        let pos = self.selection.anchor;
        CellRef::new(pos.row as u32 + 1, pos.col as u32 + 1)
    }

    #[must_use]
    pub fn selected_cell(&self) -> Option<&SheetCell> {
        self.cells.get(&self.selected_cell_ref())
    }

    #[must_use]
    pub fn is_kept(&self, cell: CellRef) -> bool {
        self.active_sheet_overview()
            .is_some_and(|sheet| sheet.kept_cells.binary_search(&cell).is_ok())
    }

    #[must_use]
    pub fn format_rules(&self) -> &[rain_core::FormatRule] {
        self.active_sheet_overview()
            .map(|sheet| sheet.format_rules.as_slice())
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn frozen(&self) -> FrozenPanes {
        self.active_sheet_overview()
            .map(|sheet| sheet.frozen)
            .unwrap_or_default()
    }

    #[must_use]
    pub fn used_bounds(&self) -> Option<(usize, usize)> {
        let range = self.active_sheet_overview()?.used_range?;
        Some((
            range.end.row.saturating_sub(1) as usize,
            range.end.column.saturating_sub(1) as usize,
        ))
    }

    #[must_use]
    pub fn selection_range(&self) -> Option<CellRange> {
        let (top, bottom, left, right) = self.selection.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
        CellRange::new(
            CellRef::new(top as u32 + 1, left as u32 + 1),
            CellRef::new(bottom as u32 + 1, right as u32 + 1),
        )
        .ok()
    }

    #[must_use]
    pub fn selection_address(&self) -> String {
        let (top, bottom, left, right) = self.selection.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
        let start = CellRef::new(top as u32 + 1, left as u32 + 1).to_a1();
        let end = CellRef::new(bottom as u32 + 1, right as u32 + 1).to_a1();
        if start == end {
            start
        } else {
            format!("{start}:{end}")
        }
    }

    /// Formula bar contents as typed, including formula and leading apostrophe text.
    #[must_use]
    pub fn formula_contents(&self) -> String {
        let Some(cell) = self.selected_cell() else {
            return String::new();
        };
        contents_as_typed(&cell.contents)
    }

    /// Reason shown beside the formula bar for the selected cell.
    #[must_use]
    pub fn formula_reason(&self) -> Option<String> {
        if let Some(problem) = &self.damaged_problem {
            return Some(problem.to_string());
        }
        let Some(cell) = self.selected_cell() else {
            return self
                .calculation_problem
                .as_ref()
                .map(|reason| format!("Not calculated: {reason}"));
        };
        if let Some(error) = &cell.error {
            return Some(error_explanation(error));
        }
        if self.is_kept(cell.cell) {
            return Some("Kept Value: Rain cannot calculate this formula".to_owned());
        }
        if is_not_calculated(cell) {
            return Some(match &self.calculation_problem {
                Some(reason) => format!("Not calculated: {reason}"),
                None => "Not calculated".to_owned(),
            });
        }
        if let Some(reason) = &self.calculation_problem {
            return Some(format!("Not calculated: {reason}"));
        }
        None
    }

    pub fn cell_mark(&self, cell: &SheetCell) -> Option<GridMark> {
        if cell.error.is_some() || cell.value_type == CellValueType::Error {
            return Some(GridMark::Error);
        }
        if self.is_kept(cell.cell) {
            return Some(GridMark::Kept);
        }
        if is_not_calculated(cell) {
            return Some(GridMark::NotCalculated);
        }
        None
    }

    pub fn grid_cell(&self, row: usize, col: usize, palette: &ThemePalette) -> GridCell {
        let cell_ref = CellRef::new(row as u32 + 1, col as u32 + 1);
        let resolved = resolve_format(self.format_rules(), cell_ref);
        let width = self.column_width(col);
        let mut style = GridCellStyle {
            bold: resolved.bold,
            italic: resolved.italic,
            underline: resolved.underline,
            strike: resolved.strike,
            align: match resolved.align {
                Alignment::Left => GridAlign::Left,
                Alignment::Center => GridAlign::Center,
                Alignment::Right => GridAlign::Right,
                Alignment::Auto => GridAlign::Left,
            },
            color: resolved.text.map(|c| named_text(palette, c)),
            fill: resolved.fill.map(|c| named_fill(palette, c)),
            mark: None,
        };
        let Some(cell) = self.cells.get(&cell_ref) else {
            return GridCell::styled(String::new(), style);
        };
        let mark = self.cell_mark(cell);
        style.mark = mark;
        if style.align == GridAlign::Left
            && matches!(resolved.align, Alignment::Auto)
            && matches!(cell.value_type, CellValueType::Number | CellValueType::Date)
        {
            style.align = GridAlign::Right;
        }
        let mut text =
            if cell.displayed.is_empty() && is_not_calculated(cell) && !self.is_kept(cell_ref) {
                contents_as_typed(&cell.contents)
            } else {
                cell.displayed.clone()
            };
        if cell.value_type == CellValueType::Number
            && !text.is_empty()
            && numeric_too_wide(&text, width, resolved.bold)
        {
            text = "###".to_owned();
        }
        GridCell::styled(text, style)
    }

    pub fn set_selection(&mut self, selection: GridSelection) {
        if selection != self.selection {
            self.selection = selection;
            self.stats = None;
            self.stats_inflight = None;
            self.stats_pending_since = Some(Instant::now());
        }
    }

    pub fn cmd_arrow_target(&self, from: GridCellPos, dir: GridDirection) -> GridCellPos {
        let rows = MAX_ROWS_USIZE;
        let cols = MAX_COLS_USIZE;
        let (dr, dc): (isize, isize) = match dir {
            GridDirection::Up => (-1, 0),
            GridDirection::Down => (1, 0),
            GridDirection::Left => (0, -1),
            GridDirection::Right => (0, 1),
        };
        let step = |pos: GridCellPos| -> Option<GridCellPos> {
            let row = pos.row as isize + dr;
            let col = pos.col as isize + dc;
            if row < 0 || col < 0 || row >= rows as isize || col >= cols as isize {
                None
            } else {
                Some(GridCellPos::new(row as usize, col as usize))
            }
        };
        let filled = |pos: GridCellPos| {
            self.cells
                .contains_key(&CellRef::new(pos.row as u32 + 1, pos.col as u32 + 1))
        };
        let Some(mut pos) = step(from) else {
            return from;
        };
        if filled(pos) {
            while let Some(next) = step(pos) {
                if filled(next) {
                    pos = next;
                } else {
                    break;
                }
            }
            return pos;
        }
        // Look for the next filled cell along the same row/column in loaded data.
        let mut best: Option<GridCellPos> = None;
        for cell in self.cells.keys() {
            let row = cell.row as usize - 1;
            let col = cell.column as usize - 1;
            let candidate = GridCellPos::new(row, col);
            let along = match dir {
                GridDirection::Up => col == from.col && row < from.row,
                GridDirection::Down => col == from.col && row > from.row,
                GridDirection::Left => row == from.row && col < from.col,
                GridDirection::Right => row == from.row && col > from.col,
            };
            if !along {
                continue;
            }
            let closer = match dir {
                GridDirection::Up => best.is_none_or(|b| row > b.row),
                GridDirection::Down => best.is_none_or(|b| row < b.row),
                GridDirection::Left => best.is_none_or(|b| col > b.col),
                GridDirection::Right => best.is_none_or(|b| col < b.col),
            };
            if closer {
                best = Some(candidate);
            }
        }
        if let Some(candidate) = best {
            return candidate;
        }
        let bounds = self.used_bounds();
        let (end_row, end_col) = bounds.unwrap_or((rows - 1, cols - 1));
        match dir {
            GridDirection::Up => GridCellPos::new(0, from.col),
            GridDirection::Down => GridCellPos::new(end_row.max(from.row), from.col),
            GridDirection::Left => GridCellPos::new(from.row, 0),
            GridDirection::Right => GridCellPos::new(from.row, end_col.max(from.col)),
        }
    }

    fn visible_blocks(&self) -> Vec<BlockKey> {
        let Some(sheet) = self.active_sheet_overview() else {
            return Vec::new();
        };
        let (vp_w, vp_h) = self.grid.viewport_size();
        if !(vp_w > 0.0 && vp_h > 0.0) {
            return Vec::new();
        }
        let (scroll_x, scroll_y) = self.grid.scroll_offset();
        let frozen_cols = sheet.frozen.columns as usize;
        let frozen_rows = sheet.frozen.rows as usize;
        let mut row_blocks = HashSet::new();
        let mut col_blocks = HashSet::new();
        for row in 0..frozen_rows.min(MAX_ROWS_USIZE) {
            row_blocks.insert(row / BLOCK_ROWS);
        }
        for col in 0..frozen_cols.min(MAX_COLS_USIZE) {
            col_blocks.insert(col / BLOCK_COLS);
        }
        let frozen_w_data = self.col_offsets.get(frozen_cols).copied().unwrap_or(0.0);
        let left_content = scroll_x + frozen_w_data;
        let right_content = scroll_x + vp_w - HEADING_WIDTH;
        if right_content >= left_content {
            let start = self
                .col_offsets
                .partition_point(|&x| x < left_content)
                .saturating_sub(1)
                .max(frozen_cols)
                .min(MAX_COLS_USIZE - 1);
            let end = self
                .col_offsets
                .partition_point(|&x| x <= right_content)
                .saturating_sub(1)
                .max(start)
                .min(MAX_COLS_USIZE - 1);
            let start = start.saturating_sub(1);
            let end = (end + 1).min(MAX_COLS_USIZE - 1);
            for col in start..=end {
                col_blocks.insert(col / BLOCK_COLS);
            }
        }
        let top_row = frozen_rows + ((scroll_y / ROW_HEIGHT).floor().max(0.0) as usize);
        let bottom_row = if vp_h > HEADING_HEIGHT {
            frozen_rows
                + (((scroll_y + vp_h - HEADING_HEIGHT) / ROW_HEIGHT)
                    .floor()
                    .max(0.0) as usize)
        } else {
            top_row
        };
        let start_row = top_row.saturating_sub(4).max(frozen_rows);
        let end_row = (bottom_row + 4).min(MAX_ROWS_USIZE - 1);
        if start_row <= end_row {
            for row in start_row..=end_row {
                row_blocks.insert(row / BLOCK_ROWS);
            }
        }
        let mut rows: Vec<usize> = row_blocks.into_iter().collect();
        let mut cols: Vec<usize> = col_blocks.into_iter().collect();
        rows.sort_unstable();
        cols.sort_unstable();
        let mut blocks = Vec::new();
        for br in rows {
            for &bc in &cols {
                blocks.push(BlockKey { row: br, col: bc });
            }
        }
        blocks
    }

    fn current_stats_request(&self, range: CellRange) -> Option<StatsRequest> {
        let path = self.path.clone()?;
        let sheet = self.active_sheet_name()?.to_owned();
        let rev = self.rev.map(|r| r.0).unwrap_or(0);
        Some(StatsRequest {
            path,
            sheet,
            epoch: self.epoch,
            rev,
            range,
        })
    }

    fn plan_fetches(&mut self) -> (Vec<BlockRequest>, Option<StatsRequest>) {
        let mut requests = Vec::new();
        let Some(path) = self.path.clone() else {
            return (requests, None);
        };
        if self.overview.is_none()
            || self.damaged_problem.is_some()
            || self.active_sheet_overview().is_none()
        {
            return (requests, None);
        }
        let Some(sheet_name) = self.active_sheet_name().map(str::to_owned) else {
            return (requests, None);
        };
        let started_rev = self.rev.map(|r| r.0).unwrap_or(0);
        for block in self.visible_blocks() {
            let info = self.blocks.entry(block).or_default();
            if let Some((_, generation)) = info.in_flight {
                if generation == self.fetch_gen {
                    continue;
                }
                info.in_flight = None;
            }
            if info.loaded && !info.needs_refresh && info.next_from.is_none() {
                continue;
            }
            let from = if info.needs_refresh && info.loaded {
                None
            } else {
                info.next_from
            };
            self.next_request = self.next_request.wrapping_add(1);
            let request_id = self.next_request;
            info.in_flight = Some((request_id, self.fetch_gen));
            requests.push(BlockRequest {
                path: path.clone(),
                sheet: sheet_name.clone(),
                epoch: self.epoch,
                fetch_gen: self.fetch_gen,
                request_id,
                started_rev,
                block,
                from,
                range: block.cell_range(),
            });
        }
        let mut stats_request = None;
        if let Some(since) = self.stats_pending_since
            && since.elapsed() >= STATS_DEBOUNCE
            && let Some(range) = self.selection_range()
            && let Some(request) = self.current_stats_request(range)
        {
            let already = self
                .stats
                .as_ref()
                .is_some_and(|stats| stats.range == request.range && stats.sheet == request.sheet);
            if already || self.stats_inflight.as_ref() == Some(&request) {
                self.stats_pending_since = None;
            } else {
                self.stats_inflight = Some(request.clone());
                self.stats_pending_since = None;
                stats_request = Some(request);
            }
        }
        (requests, stats_request)
    }

    fn apply_updated_event(&mut self, rev: SpreadsheetRevision, changed_ranges: &[ChangedRange]) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        if self.rev.is_none_or(|current| rev >= current) {
            self.rev = Some(rev);
        }
        let active_sheet = self.active_sheet_name().map(str::to_owned);
        let ranges: Vec<CellRange> = changed_ranges
            .iter()
            .filter(|change| active_sheet.as_deref() == Some(change.sheet.as_str()))
            .map(|change| change.range)
            .collect();
        let mark_all = changed_ranges.is_empty();
        let block_keys: Vec<BlockKey> = self.blocks.keys().copied().collect();
        for key in block_keys {
            let intersects = mark_all || ranges.iter().any(|range| key.intersects(*range));
            if !intersects {
                continue;
            }
            if let Some(info) = self.blocks.get_mut(&key) {
                info.needs_refresh = true;
                info.next_from = None;
                info.in_flight = None;
            }
        }
        self.stats = None;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.missing_notice = None;
    }

    fn mark_reload(&mut self) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        for info in self.blocks.values_mut() {
            info.needs_refresh = true;
            info.in_flight = None;
            info.next_from = None;
        }
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
    }

    fn apply_block(
        &mut self,
        request: &BlockRequest,
        result: Result<SpreadsheetCells, ClientError>,
    ) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        if path != &request.path
            || self.epoch != request.epoch
            || self.fetch_gen != request.fetch_gen
            || self.active_sheet_name() != Some(request.sheet.as_str())
        {
            return false;
        }
        if request.started_rev < self.rev.map(|r| r.0).unwrap_or(0) {
            return false;
        }
        let Some(info) = self.blocks.get(&request.block) else {
            return false;
        };
        if info.in_flight != Some((request.request_id, request.fetch_gen)) {
            return false;
        }
        match result {
            Err(ClientError::NotFound(_)) => {
                self.missing_notice =
                    Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
                if let Some(info) = self.blocks.get_mut(&request.block) {
                    info.in_flight = None;
                    info.loaded = true;
                    info.needs_refresh = false;
                }
                true
            }
            Err(_) => {
                if let Some(info) = self.blocks.get_mut(&request.block) {
                    info.in_flight = None;
                    info.loaded = true;
                    info.needs_refresh = false;
                }
                true
            }
            Ok(cells) => {
                if let Some(problem) = cells.problem {
                    self.damaged_problem = Some(problem);
                    self.damaged_text = cells.text;
                }
                if request.from.is_none() {
                    self.cells.retain(|cell, _| !request.block.contains(*cell));
                }
                self.cells
                    .extend(cells.cells.into_iter().map(|cell| (cell.cell, cell)));
                if let Some(reason) = &cells.calculation_problem {
                    self.calculation_problem = Some(reason.clone());
                } else {
                    self.calculation_problem = None;
                }
                let done = cells.next.is_none();
                if let Some(info) = self.blocks.get_mut(&request.block) {
                    info.in_flight = None;
                    info.next_from = cells.next;
                    info.needs_refresh = !done;
                    info.loaded = done;
                }
                if done {
                    self.lru.retain(|key| *key != request.block);
                    self.lru.push_back(request.block);
                    while self.lru.len() > MAX_LOADED_BLOCKS {
                        let Some(oldest) = self.lru.pop_front() else {
                            break;
                        };
                        let busy = self
                            .blocks
                            .get(&oldest)
                            .is_some_and(|info| info.in_flight.is_some());
                        if busy {
                            self.lru.push_back(oldest);
                            continue;
                        }
                        if let Some(info) = self.blocks.remove(&oldest)
                            && (info.loaded || info.next_from.is_some())
                        {
                            self.cells.retain(|cell, _| !oldest.contains(*cell));
                        }
                    }
                }
                true
            }
        }
    }

    fn apply_stats(
        &mut self,
        request: &StatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    ) -> bool {
        if self.path.as_ref() != Some(&request.path)
            || self.epoch != request.epoch
            || self.active_sheet_name() != Some(request.sheet.as_str())
            || self.rev.map(|r| r.0).unwrap_or(0) != request.rev
            || self.selection_range() != Some(request.range)
            || self.stats_inflight.as_ref() != Some(request)
        {
            return false;
        }
        self.stats_inflight = None;
        if let Ok(stats) = result {
            self.stats = Some(stats);
        }
        true
    }
}

pub fn named_fill(palette: &ThemePalette, color: NamedColor) -> Color {
    palette.spreadsheet_fill(color)
}

pub fn named_text(palette: &ThemePalette, color: NamedColor) -> Color {
    palette.spreadsheet_text(color)
}

/// Controls whether a numeric display fits its column, using a conservative digit width.
pub fn numeric_too_wide(text: &str, width: f32, bold: bool) -> bool {
    let digit = if bold { 7.9 } else { 7.45 };
    let mut total = 12.0f32;
    for ch in text.chars() {
        total += match ch {
            '.' | ',' | '\'' => digit * 0.45,
            ' ' => digit * 0.55,
            _ => digit,
        };
    }
    total > width
}

pub fn is_not_calculated(cell: &SheetCell) -> bool {
    matches!(cell.contents, CellValue::Formula(_)) && !cell.live && !cell.calculated
}

pub fn contents_as_typed(value: &CellValue) -> String {
    match value {
        CellValue::Formula(formula) => formula.clone(),
        CellValue::Text(text) => {
            let needs_quote = text.starts_with('\'')
                || text.starts_with('=')
                || text == "TRUE"
                || text == "FALSE"
                || text.parse::<f64>().is_ok()
                || looks_like_iso_date(text);
            if needs_quote {
                format!("'{text}")
            } else {
                text.clone()
            }
        }
        CellValue::Number(number) => {
            if *number == 0.0 {
                "0".to_owned()
            } else {
                format!("{number}")
            }
        }
        CellValue::Bool(true) => "TRUE".to_owned(),
        CellValue::Bool(false) => "FALSE".to_owned(),
        CellValue::Date(date) => date.to_iso(),
    }
}

fn looks_like_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

pub fn error_explanation(error: &str) -> String {
    let code = error.trim();
    let reason = match code {
        "#DIV/0!" => "divides by zero or an empty cell",
        "#REF!" => "points at a cell that no longer exists",
        "#NAME?" => "unknown function or name",
        "#VALUE!" => "needs a number but found text",
        "#CIRC!" => "this formula depends on itself",
        "#ERROR!" => "this formula is not finished",
        "#N/A" => "value not available",
        "#NUM!" => "number is not valid",
        _ => "calculation error",
    };
    format!("{code}: {reason}")
}

/// Spreadsheet screen actions, background fetching and event handling on the app.
impl RainApp {
    /// Opens a Spreadsheet in the Spreadsheet screen.
    pub fn open_spreadsheet(&mut self, path: SpreadsheetPath) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Spreadsheet;
        self.status_notice = None;
        let epoch = self.spreadsheet.begin_open(path.clone());
        self.spawn_spreadsheet_overview(path, epoch);
    }

    fn spawn_spreadsheet_overview(&self, path: SpreadsheetPath, epoch: u64) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.read_spreadsheet(&path).await;
            let _ = tx.send(AppMsg::SpreadsheetOverview {
                path,
                epoch,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Triggers a background refresh of the sidebar Spreadsheet summaries.
    pub fn refresh_spreadsheets(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(list) = client.list_spreadsheets().await {
                let _ = tx.send(AppMsg::SpreadsheetsLoaded(list));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    pub(crate) fn apply_spreadsheet_overview(
        &mut self,
        path: SpreadsheetPath,
        epoch: u64,
        result: Result<SpreadsheetOverview, ClientError>,
    ) -> bool {
        if self.spreadsheet.path.as_ref() != Some(&path) || self.spreadsheet.epoch != epoch {
            return false;
        }
        self.spreadsheet.loading_overview = false;
        match result {
            Ok(overview) => {
                if let Some(problem) = overview.problem.clone() {
                    self.spreadsheet.damaged_problem = Some(problem);
                    self.spreadsheet.damaged_text = overview.text.clone();
                    self.spreadsheet.overview = Some(overview);
                    self.spreadsheet.missing_notice = None;
                    self.spreadsheet.open_error = None;
                    return true;
                }
                if let Some(current) = self.spreadsheet.rev
                    && overview.rev < current
                {
                    return false;
                }
                let previous_sheet = self.spreadsheet.active_sheet_name().map(str::to_owned);
                let new_rev = overview.rev;
                let sheet_missing = previous_sheet
                    .as_deref()
                    .is_some_and(|name| !overview.sheets.iter().any(|sheet| sheet.name == name));
                self.spreadsheet.overview = Some(overview);
                if previous_sheet.is_none() || sheet_missing {
                    self.spreadsheet.active_sheet = 0;
                    self.spreadsheet.cells.clear();
                    self.spreadsheet.blocks.clear();
                    self.spreadsheet.lru.clear();
                    self.spreadsheet.selection = GridSelection::single(0, 0);
                    self.spreadsheet.reset_scroll = true;
                    self.spreadsheet.focus_pending = true;
                }
                self.spreadsheet.rebuild_col_offsets();
                self.spreadsheet.damaged_problem = None;
                self.spreadsheet.damaged_text = None;
                if self
                    .spreadsheet
                    .rev
                    .is_none_or(|current| new_rev >= current)
                {
                    self.spreadsheet.rev = Some(new_rev);
                }
                self.spreadsheet.missing_notice = None;
                self.spreadsheet.open_error = None;
                self.spreadsheet.stats = None;
                self.spreadsheet.stats_inflight = None;
                self.spreadsheet.stats_pending_since = Some(Instant::now());
                true
            }
            Err(ClientError::NotFound(_)) => {
                self.spreadsheet.missing_notice =
                    Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
                true
            }
            Err(error) => {
                self.spreadsheet.open_error = Some(format!("Could not open Spreadsheet: {error}"));
                true
            }
        }
    }

    pub(crate) fn apply_spreadsheet_block(
        &mut self,
        request: BlockRequest,
        result: Result<SpreadsheetCells, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_block(&request, result)
    }

    pub(crate) fn apply_spreadsheet_stats(
        &mut self,
        request: StatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_stats(&request, result)
    }

    pub(crate) fn handle_spreadsheet_updated(
        &mut self,
        path: SpreadsheetPath,
        rev: SpreadsheetRevision,
        changed_ranges: Vec<ChangedRange>,
    ) {
        let is_open = self.spreadsheet.path.as_ref() == Some(&path);
        if !is_open {
            return;
        }
        self.spreadsheet.apply_updated_event(rev, &changed_ranges);
        let epoch = self.spreadsheet.epoch;
        self.spawn_spreadsheet_overview(path, epoch);
    }

    pub(crate) fn handle_spreadsheet_deleted(&mut self, path: &SpreadsheetPath) {
        if self.spreadsheet.path.as_ref() == Some(path) {
            self.spreadsheet.missing_notice =
                Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
        }
    }

    pub(crate) fn handle_spreadsheet_renamed(
        &mut self,
        from: &SpreadsheetPath,
        to: &SpreadsheetPath,
    ) {
        if self.spreadsheet.path.as_ref() == Some(from) {
            self.spreadsheet.missing_notice =
                Some(format!("This Spreadsheet was renamed to {to}."));
        }
    }

    pub(crate) fn handle_spreadsheet_rescan(&mut self) {
        self.refresh_spreadsheets();
        if self.active_view != ActiveView::Spreadsheet || self.spreadsheet.path.is_none() {
            return;
        }
        self.spreadsheet.mark_reload();
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let epoch = self.spreadsheet.epoch;
        self.spawn_spreadsheet_overview(path, epoch);
    }

    pub(crate) fn handle_spreadsheet_reconnect(&mut self) {
        if self.active_view != ActiveView::Spreadsheet || self.spreadsheet.path.is_none() {
            return;
        }
        self.refresh_spreadsheets();
        self.spreadsheet.mark_reload();
        if let Some(path) = self.spreadsheet.path.clone() {
            let epoch = self.spreadsheet.epoch;
            self.spawn_spreadsheet_overview(path, epoch);
        }
    }

    /// Runs each frame on the UI thread to schedule visible block and stats reads.
    pub(crate) fn tick_spreadsheet(&mut self, tx: &mut Tx) -> bool {
        if self.active_view != ActiveView::Spreadsheet {
            return false;
        }
        let mut changed = false;
        if self.spreadsheet.reset_scroll && self.spreadsheet.path.is_some() {
            tx.scroll_to_instant(viewport_key(SHEET_GRID_KEY), 0.0, 0.0);
            self.spreadsheet.reset_scroll = false;
            changed = true;
        }
        if self.spreadsheet.focus_pending && self.spreadsheet.active_sheet_overview().is_some() {
            tx.focus_when_shown(SHEET_GRID_KEY, false);
            self.spreadsheet.focus_pending = false;
            changed = true;
        }
        let (blocks, stats) = self.spreadsheet.plan_fetches();
        for request in blocks {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let result = client
                    .read_spreadsheet_cells(
                        &req.path,
                        Some(&req.sheet),
                        Some(req.range),
                        req.from,
                        None,
                    )
                    .await;
                let _ = tx.send(AppMsg::SpreadsheetBlock {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        if let Some(request) = stats {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let result = client
                    .spreadsheet_stats(&req.path, Some(&req.sheet), req.range)
                    .await;
                let _ = tx.send(AppMsg::SpreadsheetStats {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        changed
    }

    /// Builds the Spreadsheet grid element for the current state.
    pub(crate) fn build_spreadsheet_grid(&self, palette: &ThemePalette) -> rune::El {
        let frozen = self.spreadsheet.frozen();
        let palette_copy = *palette;
        Grid::new(SHEET_GRID_KEY, MAX_ROWS_USIZE, MAX_COLS_USIZE, palette_copy)
            .heading_width(HEADING_WIDTH)
            .heading_height(HEADING_HEIGHT)
            .row_height(ROW_HEIGHT)
            .frozen_rows(frozen.rows as usize)
            .frozen_cols(frozen.columns as usize)
            .col_width(|app: &RainApp, col| app.spreadsheet.column_width(col).max(1.0))
            .cell(move |app: &RainApp, row, col| app.spreadsheet.grid_cell(row, col, &palette_copy))
            .selection(|app: &RainApp| app.spreadsheet.selection)
            .on_selection(|app: &mut RainApp, selection| {
                app.spreadsheet.set_selection(selection);
            })
            .used_bounds(|app: &RainApp| app.spreadsheet.used_bounds())
            .data_edge(|app: &RainApp, from, dir| app.spreadsheet.cmd_arrow_target(from, dir))
            .build(&self.spreadsheet.grid, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::grid::GridSelectionKind;
    use rain_core::{CellFormat, FormatRule, FrozenPanes, SheetOverview};

    fn test_path(name: &str) -> SpreadsheetPath {
        SpreadsheetPath::new(name).expect("path")
    }

    fn test_overview() -> SpreadsheetOverview {
        SpreadsheetOverview {
            path: test_path("Test.sheet"),
            rev: SpreadsheetRevision::new(5),
            sheets: vec![
                SheetOverview {
                    name: "Budget".to_owned(),
                    cells: 4,
                    used_range: Some(CellRange::parse_a1("A1:G5").unwrap()),
                    frozen: FrozenPanes {
                        rows: 1,
                        columns: 1,
                    },
                    column_widths: [(7, 50)].into_iter().collect(),
                    formats: 1,
                    format_rules: vec![FormatRule {
                        target: rain_core::FormatRange::Cells(
                            CellRange::parse_a1("A1:C1").unwrap(),
                        ),
                        format: CellFormat {
                            bold: Some(true),
                            ..CellFormat::default()
                        },
                    }],
                    kept_values: 1,
                    kept_cells: vec![CellRef::parse_a1("E2").unwrap()],
                },
                SheetOverview {
                    name: "Summary".to_owned(),
                    cells: 0,
                    used_range: None,
                    frozen: FrozenPanes::default(),
                    column_widths: Default::default(),
                    formats: 0,
                    format_rules: Vec::new(),
                    kept_values: 0,
                    kept_cells: Vec::new(),
                },
            ],
            problem: None,
            text: None,
        }
    }

    fn state_with_overview() -> SpreadsheetState {
        let mut state = SpreadsheetState::default();
        state.begin_open(test_path("Test.sheet"));
        let overview = test_overview();
        state.overview = Some(overview);
        state.rev = Some(SpreadsheetRevision::new(5));
        state.rebuild_col_offsets();
        state
    }

    fn sheet_cell(
        a1: &str,
        contents: CellValue,
        displayed: &str,
        value_type: CellValueType,
    ) -> SheetCell {
        SheetCell {
            cell: CellRef::parse_a1(a1).unwrap(),
            contents,
            displayed: displayed.to_owned(),
            value_type,
            error: None,
            live: true,
            calculated: true,
            spilled: false,
        }
    }

    fn block_request(state: &SpreadsheetState, block: BlockKey, id: u64) -> BlockRequest {
        BlockRequest {
            path: state.path.clone().unwrap(),
            sheet: state.active_sheet_name().unwrap().to_owned(),
            epoch: state.epoch,
            fetch_gen: state.fetch_gen,
            request_id: id,
            started_rev: state.rev.unwrap().0,
            block,
            from: None,
            range: block.cell_range(),
        }
    }

    #[test]
    fn stale_or_moved_block_replies_are_dropped() {
        let mut state = state_with_overview();
        let block = BlockKey { row: 0, col: 0 };
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((1, state.fetch_gen)),
            },
        );
        let request = block_request(&state, block, 1);
        let reply = SpreadsheetCells {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range: request.range,
            cells: vec![sheet_cell(
                "A1",
                CellValue::Text("Rent".into()),
                "Rent",
                CellValueType::Text,
            )],
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&request, Ok(reply.clone())));
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));

        // A reply for an old revision or an old fetch generation is ignored.
        state.apply_updated_event(SpreadsheetRevision::new(6), &[]);
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
        let stale_rev = BlockRequest {
            started_rev: 5,
            ..request.clone()
        };
        assert!(!state.apply_block(&stale_rev, Ok(reply.clone())));

        // Switching Sheet invalidates replies addressed to the old Sheet.
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((2, state.fetch_gen)),
            },
        );
        let before_switch = block_request(&state, block, 2);
        state.set_active_sheet(1);
        assert!(!state.apply_block(&before_switch, Ok(reply.clone())));

        // Wrong path is also dropped.
        let mut wrong = state_with_overview();
        let req = block_request(&wrong, block, 3);
        wrong.path = Some(test_path("Other.sheet"));
        assert!(!wrong.apply_block(&req, Ok(reply)));
    }

    #[test]
    fn loaded_blocks_are_bounded_and_refetch_keeps_cells_visible() {
        let mut state = state_with_overview();
        let first = BlockKey { row: 0, col: 0 };
        state.blocks.insert(
            first,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((1, state.fetch_gen)),
            },
        );
        let request = block_request(&state, first, 1);
        let reply = SpreadsheetCells {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range: request.range,
            cells: vec![sheet_cell(
                "A1",
                CellValue::Text("Rent".into()),
                "Rent",
                CellValueType::Text,
            )],
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&request, Ok(reply.clone())));
        state.apply_updated_event(
            SpreadsheetRevision::new(6),
            &[ChangedRange {
                sheet: "Budget".to_owned(),
                range: CellRange::parse_a1("A1").unwrap(),
            }],
        );
        // Old cell stays shown while the block waits for its refreshed reply.
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
        assert!(state.blocks[&first].needs_refresh);

        // Applying many loaded blocks evicts the oldest ones.
        for index in 0..MAX_LOADED_BLOCKS + 4 {
            let block = BlockKey {
                row: 10 + index,
                col: 0,
            };
            let id = 100 + index as u64;
            state.blocks.insert(
                block,
                BlockInfo {
                    loaded: false,
                    needs_refresh: false,
                    next_from: None,
                    in_flight: Some((id, state.fetch_gen)),
                },
            );
            let req = block_request(&state, block, id);
            let cell_ref = block.cell_range().start;
            let reply = SpreadsheetCells {
                path: req.path.clone(),
                sheet: "Budget".to_owned(),
                range: req.range,
                cells: vec![SheetCell {
                    cell: cell_ref,
                    contents: CellValue::Number(1.0),
                    displayed: "1".to_owned(),
                    value_type: CellValueType::Number,
                    error: None,
                    live: true,
                    calculated: true,
                    spilled: false,
                }],
                next: None,
                problem: None,
                text: None,
                calculation_problem: None,
            };
            assert!(state.apply_block(&req, Ok(reply)));
        }
        assert!(state.loaded_block_count() <= MAX_LOADED_BLOCKS);
    }

    #[test]
    fn cell_marks_text_quotes_and_selection_bounds() {
        let mut state = state_with_overview();
        state.cells.insert(
            CellRef::parse_a1("E2").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("E2").unwrap(),
                contents: CellValue::Formula("=WEBSERVICE(\"x\")".into()),
                displayed: "42".into(),
                value_type: CellValueType::Number,
                error: None,
                live: false,
                calculated: false,
                spilled: false,
            },
        );
        state.cells.insert(
            CellRef::parse_a1("F2").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("F2").unwrap(),
                contents: CellValue::Formula("=1/0".into()),
                displayed: "#DIV/0!".into(),
                value_type: CellValueType::Error,
                error: Some("#DIV/0!".into()),
                live: true,
                calculated: true,
                spilled: false,
            },
        );
        state.cells.insert(
            CellRef::parse_a1("B4").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("B4").unwrap(),
                contents: CellValue::Formula("=SUM(B2:B3)".into()),
                displayed: String::new(),
                value_type: CellValueType::Empty,
                error: None,
                live: false,
                calculated: false,
                spilled: false,
            },
        );
        let palette = ThemePalette::atelier_light();
        let kept = state.grid_cell(1, 4, &palette);
        assert_eq!(kept.style.mark, Some(GridMark::Kept));
        assert_eq!(kept.text, "42");
        let error = state.grid_cell(1, 5, &palette);
        assert_eq!(error.style.mark, Some(GridMark::Error));
        let pending = state.grid_cell(3, 1, &palette);
        assert_eq!(pending.style.mark, Some(GridMark::NotCalculated));
        assert_eq!(pending.text, "=SUM(B2:B3)");
        let missing = state.grid_cell(7, 7, &palette);
        assert!(missing.text.is_empty());
        assert_eq!(missing.style.mark, None);

        assert_eq!(contents_as_typed(&CellValue::Text("0123".into())), "'0123");
        assert_eq!(contents_as_typed(&CellValue::Text("Rent".into())), "Rent");
        assert_eq!(
            contents_as_typed(&CellValue::Formula("=SUM(A1:A2)".into())),
            "=SUM(A1:A2)"
        );
        assert!(numeric_too_wide("123456789", 40.0, false));
        assert!(!numeric_too_wide("12", 96.0, false));
        assert!(error_explanation("#DIV/0!").contains("divides by zero"));

        let column = GridSelection {
            anchor: GridCellPos::new(0, 2),
            focus: GridCellPos::new(0, 2),
            kind: GridSelectionKind::Columns,
        };
        assert_eq!(
            column.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE),
            (0, MAX_ROWS_USIZE - 1, 2, 2)
        );
        assert!(column.contains(MAX_ROWS_USIZE - 1, 2, MAX_ROWS_USIZE, MAX_COLS_USIZE));
        assert!(!column.contains(0, 3, MAX_ROWS_USIZE, MAX_COLS_USIZE));
    }
}
