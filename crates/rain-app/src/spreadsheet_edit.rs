//! Spreadsheet editing: the shared cell/formula editor, regional typed input, optimistic
//! edits, save ordering, conflicts and this window's undo history.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use chrono::NaiveDate;
use rain_client::ClientError;
use rain_core::{
    CellAssignment, CellAssignments, CellInput, CellRange, CellRef, CellValue, ChangedRange,
    EditBatch, EditOp, EditSpreadsheetResponse, MAX_COLUMNS, MAX_ROWS, SheetCellRef,
    SpreadsheetPath, SpreadsheetRevision, parse_typed_cell, typed_cell_text,
};
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::spreadsheet::{HEADING_HEIGHT, HEADING_WIDTH, ROW_HEIGHT, SpreadsheetState};
use crate::ui::grid::GridSelection;

/// Element key for the shared cell editor overlay.
pub const SHEET_CELL_EDITOR_KEY: &str = "sheet-cell-editor";
/// Element key for the formula bar input sharing the cell editor text.
pub const SHEET_FORMULA_INPUT_KEY: &str = "sheet-formula-input";
const MAX_UNDO_ENTRIES: usize = 100;

/// Date field order for typed regional dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateOrder {
    Mdy,
    Dmy,
    Ymd,
}

/// Decimal mark for numbers typed on their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecimalMark {
    Dot,
    Comma,
}

/// The fixed regional conventions used when turning typed cell text into Rain's stored form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SheetRegion {
    pub date_order: DateOrder,
    pub decimal: DecimalMark,
}

impl Default for SheetRegion {
    fn default() -> Self {
        Self::fixed(DateOrder::Mdy, DecimalMark::Dot)
    }
}

impl SheetRegion {
    #[must_use]
    pub const fn fixed(date_order: DateOrder, decimal: DecimalMark) -> Self {
        Self {
            date_order,
            decimal,
        }
    }

    /// Derives regional conventions from a locale tag such as `de_DE` or `en_US`.
    #[must_use]
    pub fn from_locale(locale: &str) -> Self {
        let lower = locale.trim().to_ascii_lowercase().replace('-', "_");
        let lang = lower.split(['_', '.', '@']).next().unwrap_or("");
        let country = lower.split('_').nth(1).unwrap_or("");
        let date_order = match (lang, country) {
            ("ja" | "zh" | "ko" | "hu" | "sv" | "lt", _) => DateOrder::Ymd,
            ("en", "us" | "ph") | ("es", "us") => DateOrder::Mdy,
            _ => DateOrder::Dmy,
        };
        let comma = matches!(
            lang,
            "de" | "fr"
                | "es"
                | "it"
                | "pt"
                | "nl"
                | "pl"
                | "ru"
                | "sv"
                | "no"
                | "nb"
                | "da"
                | "fi"
                | "cs"
                | "sk"
                | "hu"
                | "ro"
                | "bg"
                | "hr"
                | "sr"
                | "tr"
                | "uk"
                | "id"
                | "vi"
                | "el"
                | "is"
                | "lv"
                | "et"
                | "sl"
        );
        Self::fixed(
            date_order,
            if comma {
                DecimalMark::Comma
            } else {
                DecimalMark::Dot
            },
        )
    }

    /// Reads the Mac's regional setting once for the running app.
    #[must_use]
    pub fn from_system() -> Self {
        if let Ok(forced) = std::env::var("RAIN_LOCALE")
            && !forced.trim().is_empty()
        {
            return Self::from_locale(&forced);
        }
        #[cfg(target_os = "macos")]
        if let Ok(output) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLocale"])
            .output()
            && output.status.success()
        {
            let raw = String::from_utf8_lossy(&output.stdout);
            let tag = raw.trim().trim_matches('"');
            if !tag.is_empty() {
                return Self::from_locale(tag);
            }
        }
        for key in ["LC_ALL", "LC_TIME", "LANG"] {
            if let Ok(value) = std::env::var(key)
                && !value.trim().is_empty()
            {
                return Self::from_locale(&value);
            }
        }
        Self::default()
    }
}

/// Converts a typed cell string into the literal text sent to the server.
#[must_use]
pub fn normalize_cell_text(raw: &str, region: &SheetRegion) -> String {
    if raw.is_empty() || raw.starts_with('=') || raw.starts_with('\'') {
        return raw.to_owned();
    }
    if let Some(iso) = parse_regional_date(raw, region) {
        return iso;
    }
    if let Some(number) = normalize_regional_number(raw, region) {
        return number;
    }
    raw.to_owned()
}

fn parse_regional_date(raw: &str, region: &SheetRegion) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != raw.len() || trimmed.is_empty() {
        return None;
    }
    if let Some(date) = parse_numeric_date(trimmed, region.date_order) {
        return Some(date);
    }
    parse_named_date(trimmed)
}

fn parse_year(raw: &str) -> Option<i32> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() == 2 {
        let yy: i32 = raw.parse().ok()?;
        Some(if yy <= 68 { 2000 + yy } else { 1900 + yy })
    } else if raw.len() == 4 {
        let yyyy: i32 = raw.parse().ok()?;
        (yyyy >= 1000).then_some(yyyy)
    } else {
        None
    }
}

fn parse_number_part(raw: &str) -> Option<u32> {
    if raw.is_empty() || raw.len() > 2 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn iso_date(year: i32, month: u32, day: u32) -> Option<String> {
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    Some(date.format("%Y-%m-%d").to_string())
}

fn parse_numeric_date(raw: &str, order: DateOrder) -> Option<String> {
    let sep = raw.chars().find(|c| matches!(c, '/' | '.' | '-'))?;
    if !matches!(sep, '/' | '.' | '-') {
        return None;
    }
    let parts: Vec<&str> = raw.split(sep).collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    if !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let (year_raw, month_raw, day_raw) = match order {
        DateOrder::Mdy => (parts[2], parts[0], parts[1]),
        DateOrder::Dmy => (parts[2], parts[1], parts[0]),
        DateOrder::Ymd => (parts[0], parts[1], parts[2]),
    };
    let year = parse_year(year_raw)?;
    let month = parse_number_part(month_raw)?;
    let day = parse_number_part(day_raw)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    iso_date(year, month, day)
}

fn month_number(token: &str) -> Option<u32> {
    let lower = token.trim_matches('.').to_ascii_lowercase();
    let months = [
        ("january", 1),
        ("jan", 1),
        ("february", 2),
        ("feb", 2),
        ("march", 3),
        ("mar", 3),
        ("april", 4),
        ("apr", 4),
        ("may", 5),
        ("june", 6),
        ("jun", 6),
        ("july", 7),
        ("jul", 7),
        ("august", 8),
        ("aug", 8),
        ("september", 9),
        ("sept", 9),
        ("sep", 9),
        ("october", 10),
        ("oct", 10),
        ("november", 11),
        ("nov", 11),
        ("december", 12),
        ("dec", 12),
        ("januar", 1),
        ("januari", 1),
        ("janvier", 1),
        ("janv", 1),
        ("enero", 1),
        ("gennaio", 1),
        ("gen", 1),
        ("janeiro", 1),
        ("februar", 2),
        ("février", 2),
        ("fevrier", 2),
        ("févr", 2),
        ("fevr", 2),
        ("febrero", 2),
        ("febbraio", 2),
        ("fevereiro", 2),
        ("fevereiro", 2),
        ("maart", 3),
        ("mrt", 3),
        ("märz", 3),
        ("maerz", 3),
        ("mars", 3),
        ("marzo", 3),
        ("março", 3),
        ("marco", 3),
        ("avril", 4),
        ("avr", 4),
        ("abril", 4),
        ("aprile", 4),
        ("maio", 5),
        ("mei", 5),
        ("mai", 5),
        ("mayo", 5),
        ("maggio", 5),
        ("mag", 5),
        ("juin", 6),
        ("junho", 6),
        ("giugno", 6),
        ("giu", 6),
        ("juillet", 7),
        ("juil", 7),
        ("julio", 7),
        ("julho", 7),
        ("luglio", 7),
        ("lug", 7),
        ("août", 8),
        ("aout", 8),
        ("agosto", 8),
        ("agos", 8),
        ("augustus", 8),
        ("septembre", 9),
        ("septiembre", 9),
        ("settembre", 9),
        ("setembro", 9),
        ("set", 9),
        ("outubro", 10),
        ("out", 10),
        ("ottobre", 10),
        ("ott", 10),
        ("oktober", 10),
        ("okt", 10),
        ("novembre", 11),
        ("noviembre", 11),
        ("novembro", 11),
        ("november", 11),
        ("nov", 11),
        ("décembre", 12),
        ("decembre", 12),
        ("déc", 12),
        ("diciembre", 12),
        ("dic", 12),
        ("dicembre", 12),
        ("dezembro", 12),
        ("dez", 12),
        ("dezember", 12),
        ("december", 12),
    ];
    months
        .iter()
        .find_map(|(name, num)| (*name == lower).then_some(*num))
}

fn parse_named_date(raw: &str) -> Option<String> {
    let mut month = None;
    let mut numbers: Vec<&str> = Vec::new();
    for token in raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | '-' | '/' | '.')) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(num) = month_number(token) {
            if month.replace(num).is_some() {
                return None;
            }
            continue;
        }
        let digits = token
            .strip_suffix("st")
            .or_else(|| token.strip_suffix("nd"))
            .or_else(|| token.strip_suffix("rd"))
            .or_else(|| token.strip_suffix("th"))
            .unwrap_or(token);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        numbers.push(digits);
    }
    let month = month?;
    if numbers.len() != 2 {
        return None;
    }
    let (day_raw, year_raw) = if numbers[0].len() <= 2 && numbers[1].len() > 2 {
        (numbers[0], numbers[1])
    } else if numbers[0].len() > 2 {
        (numbers[1], numbers[0])
    } else {
        (numbers[0], numbers[1])
    };
    let day = parse_number_part(day_raw)?;
    let year = parse_year(year_raw)?;
    if !(1..=31).contains(&day) {
        return None;
    }
    iso_date(year, month, day)
}

fn normalize_regional_number(raw: &str, region: &SheetRegion) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() {
        return None;
    }
    // Preserve integer leading zeros as text, matching the file format.
    let unsigned = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if unsigned.starts_with('0') && unsigned.len() > 1 && unsigned.as_bytes()[1].is_ascii_digit() {
        return None;
    }
    let candidate = match region.decimal {
        DecimalMark::Comma => normalize_comma_number(trimmed)?,
        DecimalMark::Dot => normalize_dot_number(trimmed)?,
    };
    if candidate == trimmed {
        return Some(candidate);
    }
    match rain_core::parse_typed_cell(&candidate) {
        Some(rain_core::CellValue::Number(_)) => Some(candidate),
        _ => None,
    }
}

fn normalize_dot_number(raw: &str) -> Option<String> {
    if !raw.contains(',') {
        return Some(raw.to_owned());
    }
    if raw.contains('.') {
        // Dot decimal with comma grouping: 1,234,567.25
        let (int_part, frac) = raw.split_once('.')?;
        let cleaned = strip_grouping(int_part, ',')?;
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some(format!("{cleaned}.{frac}"));
    }
    strip_grouping(raw, ',')
}

fn normalize_comma_number(raw: &str) -> Option<String> {
    let sign = if raw.starts_with('-') { "-" } else { "" };
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    if unsigned.is_empty() {
        return None;
    }
    if let Some((int_part, frac)) = unsigned.rsplit_once(',') {
        let int_clean = if int_part.contains('.') {
            strip_grouping(int_part, '.')?
        } else {
            int_part.to_owned()
        };
        if int_clean.is_empty()
            || frac.is_empty()
            || !int_clean.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        return Some(format!("{sign}{int_clean}.{frac}"));
    }
    if unsigned.contains('.') {
        let cleaned = strip_grouping(unsigned, '.')?;
        return Some(format!("{sign}{cleaned}"));
    }
    if !unsigned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("{sign}{unsigned}"))
}

fn strip_grouping(raw: &str, sep: char) -> Option<String> {
    if !raw.contains(sep) {
        return (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
            .then(|| raw.to_owned());
    }
    let parts: Vec<&str> = raw.split(sep).collect();
    if parts.len() < 2 {
        return None;
    }
    if parts
        .iter()
        .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if !(1..=3).contains(&parts[0].len()) {
        return None;
    }
    if parts[1..].iter().any(|p| p.len() != 3) {
        return None;
    }
    Some(parts.concat())
}

/// Which editing gesture owns the focused cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditMode {
    /// A cell is selected; typing replaces it and grid navigation moves selection.
    #[default]
    Select,
    /// Typing on a selected cell replaced it; arrow keys save and move.
    Replace,
    /// Editing existing contents; arrow keys move the caret.
    Edit,
}

/// Where the shared text currently has focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditOrigin {
    #[default]
    Cell,
    FormulaBar,
}

/// Why an optimistic cell is marked in the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    Unsaved,
    Conflict,
}

/// One locally typed cell shown before the server replies.
#[derive(Clone, Debug)]
pub struct OptimisticCell {
    pub owner: u64,
    pub raw: String,
    pub typed: String,
    pub kind: OverlayKind,
}

/// One cell whose save was refused with 409, keeping the typed text beside the newer value.
#[derive(Clone, Debug)]
pub struct CellConflict {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub raw: String,
    pub typed: String,
}

/// One locally queued cell edit.
#[derive(Clone, Debug)]
pub struct PendingCell {
    pub sheet: String,
    pub cell: CellRef,
    pub raw: String,
    pub typed: String,
}

/// What happens after the user confirms replacing a Kept Value.
#[derive(Clone, Debug)]
pub enum KeptAction {
    Replace { text: String },
    Edit,
    Clear { cells: Vec<PendingCell> },
}

/// Warning shown before editing or clearing a Kept Value.
#[derive(Clone, Debug)]
pub struct KeptWarning {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub title: String,
    pub detail: String,
    pub action: KeptAction,
}

/// What a queued batch is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditPurpose {
    User,
    Undo,
    Redo,
}

/// One edit batch waiting to be built and sent.
#[derive(Clone, Debug)]
pub struct PendingEdit {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub purpose: EditPurpose,
    pub cells: Vec<PendingCell>,
    pub batch: Option<EditBatch>,
}

/// Ordered work in the save queue.
#[derive(Clone, Debug)]
pub enum QueueItem {
    Edit(PendingEdit),
    HistoryRequest { path: SpreadsheetPath, redo: bool },
}

/// The request currently on the wire.
#[derive(Clone, Debug)]
pub struct InFlightEdit {
    pub entry: PendingEdit,
    pub batch: EditBatch,
}

/// Per-Spreadsheet undo and redo batches from this window only.
#[derive(Clone, Debug, Default)]
pub struct SheetHistory {
    pub undo: Vec<EditBatch>,
    pub redo: Vec<EditBatch>,
}

/// Editing state for the active Spreadsheet screen plus queued saves and per-path history.
pub struct SheetEditState {
    pub buffer: TextEdit,
    pub formula_buffer: TextEdit,
    pub mode: EditMode,
    pub origin: EditOrigin,
    pub edit_cell: Option<CellRef>,
    pub edit_sheet: Option<String>,
    pub original_raw: String,
    pub original_value: Option<CellValue>,
    pub overlays: HashMap<SpreadsheetPath, HashMap<String, HashMap<CellRef, OptimisticCell>>>,
    pub conflicts: Vec<CellConflict>,
    pub kept_warning: Option<KeptWarning>,
    pub notice: Option<String>,
    pub failure: Option<String>,
    pub failed_path: Option<SpreadsheetPath>,
    pub base_revs: HashMap<SpreadsheetPath, SpreadsheetRevision>,
    pub queue: VecDeque<QueueItem>,
    pub in_flight: Option<InFlightEdit>,
    pub failed_edit: Option<PendingEdit>,
    pub next_id: u64,
    pub histories: HashMap<SpreadsheetPath, SheetHistory>,
    pub pending_reveal: Option<(SpreadsheetPath, Vec<SheetCellRef>)>,
}

impl Default for SheetEditState {
    fn default() -> Self {
        Self {
            buffer: TextEdit::new(""),
            formula_buffer: TextEdit::new(""),
            mode: EditMode::Select,
            origin: EditOrigin::Cell,
            edit_cell: None,
            edit_sheet: None,
            original_raw: String::new(),
            original_value: None,
            overlays: HashMap::new(),
            conflicts: Vec::new(),
            kept_warning: None,
            notice: None,
            failure: None,
            failed_path: None,
            base_revs: HashMap::new(),
            queue: VecDeque::new(),
            in_flight: None,
            failed_edit: None,
            next_id: 0,
            histories: HashMap::new(),
            pending_reveal: None,
        }
    }
}

impl SheetEditState {
    pub fn reset_editor(&mut self) {
        self.mode = EditMode::Select;
        self.origin = EditOrigin::Cell;
        self.buffer = TextEdit::new("");
        self.formula_buffer = TextEdit::new("");
        self.edit_cell = None;
        self.edit_sheet = None;
        self.original_raw.clear();
        self.original_value = None;
    }

    pub fn set_both_buffers(&mut self, text: &str, select_all: bool) {
        self.buffer.replace_text(text.to_owned());
        self.formula_buffer.replace_text(text.to_owned());
        if select_all {
            let len = text.len();
            self.buffer.set_selection(0, len);
            self.formula_buffer.set_selection(0, len);
        }
    }

    pub fn begin_open(&mut self, _path: &SpreadsheetPath) {
        self.reset_editor();
        self.notice = None;
    }

    pub fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    #[must_use]
    pub fn overlay(
        &self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
    ) -> Option<&OptimisticCell> {
        self.overlays
            .get(path)
            .and_then(|sheets| sheets.get(sheet))
            .and_then(|cells| cells.get(&cell))
    }

    fn overlay_mut(
        &mut self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
    ) -> &mut OptimisticCell {
        self.overlays
            .entry(path.clone())
            .or_default()
            .entry(sheet.to_owned())
            .or_default()
            .entry(cell)
            .or_insert(OptimisticCell {
                owner: 0,
                raw: String::new(),
                typed: String::new(),
                kind: OverlayKind::Unsaved,
            })
    }

    fn remove_overlay_owned(
        &mut self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
        owner: u64,
    ) {
        if let Some(sheets) = self.overlays.get_mut(path)
            && let Some(cells) = sheets.get_mut(sheet)
        {
            if cells.get(&cell).is_some_and(|o| o.owner == owner) {
                cells.remove(&cell);
            }
            if cells.is_empty() {
                sheets.remove(sheet);
            }
        }
        if self.overlays.get(path).is_some_and(HashMap::is_empty) {
            self.overlays.remove(path);
        }
    }

    #[must_use]
    pub fn has_pending_for(&self, path: &SpreadsheetPath) -> bool {
        if self
            .in_flight
            .as_ref()
            .is_some_and(|i| &i.entry.path == path)
        {
            return true;
        }
        if self.failed_edit.as_ref().is_some_and(|e| &e.path == path) {
            return true;
        }
        self.queue.iter().any(|item| match item {
            QueueItem::Edit(entry) => &entry.path == path,
            QueueItem::HistoryRequest { path: p, .. } => p == path,
        })
    }

    pub fn rename_path(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        if let Some(history) = self.histories.remove(from) {
            self.histories.insert(to.clone(), history);
        }
        if let Some(rev) = self.base_revs.remove(from) {
            self.base_revs.insert(to.clone(), rev);
        }
        if let Some(overlays) = self.overlays.remove(from) {
            self.overlays.insert(to.clone(), overlays);
        }
        for conflict in &mut self.conflicts {
            if &conflict.path == from {
                conflict.path = to.clone();
            }
        }
        if let Some(warning) = &mut self.kept_warning
            && &warning.path == from
        {
            warning.path = to.clone();
        }
        for item in &mut self.queue {
            match item {
                QueueItem::Edit(entry) => {
                    if &entry.path == from {
                        entry.path = to.clone();
                    }
                }
                QueueItem::HistoryRequest { path, .. } => {
                    if &*path == from {
                        *path = to.clone();
                    }
                }
            }
        }
        if let Some(failed) = &mut self.failed_edit
            && &failed.path == from
        {
            failed.path = to.clone();
        }
        if let Some(flight) = &mut self.in_flight
            && &flight.entry.path == from
        {
            flight.entry.path = to.clone();
        }
        if let Some(path) = &self.pending_reveal.as_ref().map(|(p, _)| p)
            && *path == from
            && let Some((_, cells)) = self.pending_reveal.take()
        {
            self.pending_reveal = Some((to.clone(), cells));
        }
        if self.failed_path.as_ref() == Some(from) {
            self.failed_path = Some(to.clone());
        }
    }

    pub fn observe_rev_idle(&mut self, path: &SpreadsheetPath, rev: SpreadsheetRevision) {
        if self.has_pending_for(path) {
            return;
        }
        self.base_revs.insert(path.clone(), rev);
    }

    fn restore_select_buffer(&mut self) {
        let raw = self.original_raw.clone();
        self.set_both_buffers(&raw, true);
    }
}

/// Pixel rectangle for the absolutely positioned cell editor overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SpreadsheetState {
    /// Rebinds the shared editor buffer to the selected cell when not editing.
    pub fn sync_edit_to_selection(&mut self) {
        if self.edit.mode != EditMode::Select {
            return;
        }
        let Some(path) = self.path.clone() else {
            self.edit.reset_editor();
            return;
        };
        let Some(sheet) = self.active_sheet_name().map(str::to_owned) else {
            self.edit.reset_editor();
            return;
        };
        let cell = CellRef::new(
            self.selection.anchor.row.saturating_add(1) as u32,
            self.selection.anchor.col.saturating_add(1) as u32,
        );
        let (raw, value) = if let Some(overlay) = self.edit.overlay(&path, &sheet, cell) {
            let value = parse_typed_cell(&overlay.typed);
            (overlay.raw.clone(), value)
        } else if let Some(cell_data) = self.cells.get(&cell) {
            (
                typed_cell_text(&cell_data.contents),
                Some(cell_data.contents.clone()),
            )
        } else {
            (String::new(), None)
        };
        self.edit.set_both_buffers(&raw, true);
        self.edit.mode = EditMode::Select;
        self.edit.origin = EditOrigin::Cell;
        self.edit.edit_cell = Some(cell);
        self.edit.edit_sheet = Some(sheet);
        self.edit.original_value = value;
        self.edit.original_raw = raw;
    }

    #[must_use]
    pub fn active_overlay(&self, cell: CellRef) -> Option<&OptimisticCell> {
        let path = self.path.as_ref()?;
        let sheet = self.active_sheet_name()?;
        self.edit.overlay(path, sheet, cell)
    }

    #[must_use]
    pub fn editor_rect(&self) -> Option<EditorRect> {
        if self.edit.mode == EditMode::Select && self.path.is_none() {
            return None;
        }
        let row = self.selection.anchor.row;
        let col = self.selection.anchor.col;
        let frozen = self.frozen();
        let frozen_rows = frozen.rows as usize;
        let frozen_cols = frozen.columns as usize;
        let (sx, sy) = self.grid.scroll_offset();
        let col_left = self.col_offsets.get(col).copied().unwrap_or(0.0);
        let x = if col < frozen_cols {
            HEADING_WIDTH + col_left
        } else {
            (HEADING_WIDTH + col_left - sx).max(HEADING_WIDTH)
        };
        let y = if row < frozen_rows {
            HEADING_HEIGHT + row as f32 * ROW_HEIGHT
        } else {
            (HEADING_HEIGHT + row as f32 * ROW_HEIGHT - sy).max(HEADING_HEIGHT)
        };
        let chars = self.edit.buffer.text.chars().count() as f32;
        let cell_width = self.column_width(col);
        let wanted = (chars * 8.0 + 30.0).max(cell_width + 2.0).max(110.0);
        let (vp_w, _) = self.grid.viewport_size();
        let max_width = (vp_w - x - 4.0).max(cell_width);
        Some(EditorRect {
            x,
            y,
            width: wanted.min(max_width),
            height: ROW_HEIGHT,
        })
    }

    #[must_use]
    pub fn editor_a11y_label(&self) -> String {
        let cell = self
            .edit
            .edit_cell
            .unwrap_or_else(|| self.selected_cell_ref());
        let address = cell.to_a1();
        let text = self.edit.buffer.text.clone();
        let shown = if text.is_empty() {
            "empty".to_owned()
        } else {
            text
        };
        format!("{address}, {shown}")
    }

    #[must_use]
    pub fn formula_a11y_label(&self) -> String {
        let cell = self
            .edit
            .edit_cell
            .unwrap_or_else(|| self.selected_cell_ref());
        let address = cell.to_a1();
        let text = if self.edit.buffer.text.is_empty() {
            "empty".to_owned()
        } else {
            self.edit.buffer.text.clone()
        };
        format!("Formula bar, {address}: {text}")
    }

    #[must_use]
    pub fn active_conflicts(&self) -> Vec<&CellConflict> {
        let Some(path) = self.path.as_ref() else {
            return Vec::new();
        };
        self.edit
            .conflicts
            .iter()
            .filter(|c| &c.path == path)
            .collect()
    }

    #[must_use]
    pub fn conflict_newer_text(&self, conflict: &CellConflict) -> String {
        if self.active_sheet_name() != Some(conflict.sheet.as_str()) {
            return "another Sheet".to_owned();
        }
        self.cells
            .get(&conflict.cell)
            .map(|cell| cell.displayed.clone())
            .unwrap_or_else(|| "empty".to_owned())
    }
}

impl RainApp {
    /// Whether Spreadsheet typing, saves, conflicts or warnings still need attention before closing.
    #[must_use]
    pub fn has_unsaved_sheet_edits(&self) -> bool {
        self.spreadsheet.edit.kept_warning.is_some()
            || self.spreadsheet.edit.mode != EditMode::Select
            || !self.spreadsheet.edit.overlays.is_empty()
            || !self.spreadsheet.edit.queue.is_empty()
            || self.spreadsheet.edit.in_flight.is_some()
            || self.spreadsheet.edit.failed_edit.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
    }

    /// Saves every queued Spreadsheet edit synchronously for close/quit hooks.
    pub fn flush_all_sheet_edits_blocking(&mut self) -> Result<(), String> {
        if self.spreadsheet.edit.kept_warning.is_some() {
            return Err("Resolve the Kept Value warning first.".to_owned());
        }
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
            self.spreadsheet.sync_edit_to_selection();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(entry) = self.spreadsheet.edit.failed_edit.take() {
                self.spreadsheet.edit.failure = None;
                self.spreadsheet.edit.failed_path = None;
                self.spreadsheet
                    .edit
                    .queue
                    .push_front(QueueItem::Edit(entry));
            }
            self.pump_sheet_edits();
            if !self.spreadsheet.edit.conflicts.is_empty() {
                return Err("Resolve the Spreadsheet conflict first.".to_owned());
            }
            if self.spreadsheet.edit.in_flight.is_none()
                && self.spreadsheet.edit.queue.is_empty()
                && self.spreadsheet.edit.failed_edit.is_none()
                && self.spreadsheet.edit.overlays.is_empty()
            {
                return Ok(());
            }
            if self.spreadsheet.edit.failed_edit.is_some() {
                return Err(self
                    .spreadsheet
                    .edit
                    .failure
                    .clone()
                    .unwrap_or_else(|| "Could not save Spreadsheet edits.".to_owned()));
            }
            if std::time::Instant::now() >= deadline {
                return Err("Saving Spreadsheet edits timed out.".to_owned());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.drain_messages();
        }
    }
}

fn command_letter(ev: &KeyEvent) -> Option<char> {
    match &ev.key {
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        Key::Text(t) if ev.mods.cmd && t.chars().count() == 1 => {
            t.chars().next().map(|c| c.to_ascii_lowercase())
        }
        _ => None,
    }
}

fn filter_conflicted_ops(ops: &[EditOp], conflicted: &HashSet<SheetCellRef>) -> Vec<EditOp> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            EditOp::SetCells { sheet, cells } => {
                let kept: Vec<CellAssignment> = cells
                    .0
                    .iter()
                    .filter(|a| {
                        !conflicted.contains(&SheetCellRef {
                            sheet: sheet.clone(),
                            cell: a.cell,
                        })
                    })
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    out.push(EditOp::SetCells {
                        sheet: sheet.clone(),
                        cells: CellAssignments(kept),
                    });
                }
            }
            EditOp::ClearCells { sheet, cells } => {
                let kept: Vec<rain_core::ClearCell> = cells
                    .0
                    .iter()
                    .filter(|t| {
                        !conflicted.contains(&SheetCellRef {
                            sheet: sheet.clone(),
                            cell: t.cell,
                        })
                    })
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    out.push(EditOp::ClearCells {
                        sheet: sheet.clone(),
                        cells: rain_core::ClearTargets(kept),
                    });
                }
            }
            other => out.push(other.clone()),
        }
    }
    out
}

fn build_user_batch(base_rev: SpreadsheetRevision, cells: &[PendingCell]) -> Option<EditBatch> {
    if cells.is_empty() {
        return None;
    }
    let mut by_sheet: BTreeMap<String, Vec<CellAssignment>> = BTreeMap::new();
    for cell in cells {
        by_sheet
            .entry(cell.sheet.clone())
            .or_default()
            .push(CellAssignment {
                cell: cell.cell,
                value: CellInput::Typed(cell.typed.clone()),
                kept: None,
            });
    }
    let ops = by_sheet
        .into_iter()
        .map(|(sheet, cells)| EditOp::SetCells {
            sheet,
            cells: CellAssignments(cells),
        })
        .collect();
    Some(EditBatch {
        base_rev,
        ops,
        allow_changed_results: false,
    })
}

impl RainApp {
    #[must_use]
    pub fn sheet_can_edit(&self) -> bool {
        if self.spreadsheet.path.is_none() {
            return false;
        }
        if self.spreadsheet.damaged_problem.is_some() {
            return false;
        }
        if self.spreadsheet.missing_notice.is_some() {
            return false;
        }
        let Some(overview) = self.spreadsheet.overview.as_ref() else {
            return false;
        };
        if overview.problem.is_some() {
            return false;
        }
        self.spreadsheet.active_sheet_name().is_some()
    }

    fn restore_select_buffer(&mut self) {
        self.spreadsheet.edit.restore_select_buffer();
    }

    fn set_edit_notice(&mut self, text: impl Into<String>) {
        self.spreadsheet.edit.notice = Some(text.into());
    }

    fn start_replace_with_text(&mut self, text: String) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.restore_select_buffer();
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Replace { text },
            });
            self.restore_select_buffer();
            return;
        }
        self.spreadsheet
            .edit
            .buffer
            .replace_text_recorded(text.clone());
        self.spreadsheet
            .edit
            .formula_buffer
            .replace_text(text.clone());
        let len = text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.mode = EditMode::Replace;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        self.spreadsheet.edit.notice = None;
    }

    pub fn handle_sheet_editor_changed(&mut self) {
        self.handle_sheet_editor_changed_from(EditOrigin::Cell);
    }

    pub fn handle_sheet_editor_changed_from(&mut self, origin: EditOrigin) {
        let new_raw = match origin {
            EditOrigin::Cell => self.spreadsheet.edit.buffer.text.clone(),
            EditOrigin::FormulaBar => self.spreadsheet.edit.formula_buffer.text.clone(),
        };
        match origin {
            EditOrigin::Cell => {
                if self.spreadsheet.edit.formula_buffer.text != new_raw {
                    self.spreadsheet
                        .edit
                        .formula_buffer
                        .replace_text(new_raw.clone());
                }
            }
            EditOrigin::FormulaBar => {
                if self.spreadsheet.edit.buffer.text != new_raw {
                    self.spreadsheet.edit.buffer.replace_text(new_raw.clone());
                }
            }
        }
        if !self.sheet_can_edit() {
            self.restore_select_buffer();
            return;
        }
        if self.spreadsheet.edit.mode != EditMode::Select {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            self.restore_select_buffer();
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            self.restore_select_buffer();
            return;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.restore_select_buffer();
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Replace { text: new_raw },
            });
            self.restore_select_buffer();
            return;
        }
        self.spreadsheet.edit.mode = EditMode::Replace;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        let len = self.spreadsheet.edit.buffer.text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.notice = None;
    }

    pub fn handle_sheet_editor_focus(&mut self, focused: bool, origin: EditOrigin, tx: &mut Tx) {
        match (focused, origin) {
            (true, EditOrigin::FormulaBar) => {
                if !self.sheet_can_edit() {
                    return;
                }
                let Some(path) = self.spreadsheet.path.clone() else {
                    return;
                };
                let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
                    return;
                };
                let cell = self
                    .spreadsheet
                    .edit
                    .edit_cell
                    .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
                if self.spreadsheet.edit.mode == EditMode::Select {
                    if self
                        .spreadsheet
                        .cells
                        .get(&cell)
                        .is_some_and(|cell| cell.spilled)
                        && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                    {
                        self.set_edit_notice(format!(
                            "{} is a spilled result; edit the formula that spills it.",
                            cell.to_a1()
                        ));
                        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
                        return;
                    }
                    if self.spreadsheet.is_kept(cell)
                        && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                    {
                        self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                            path,
                            sheet,
                            cell,
                            title: format!("{} holds a Kept Value", cell.to_a1()),
                            detail: "Editing replaces the Kept Value and its saved formula."
                                .to_owned(),
                            action: KeptAction::Edit,
                        });
                        self.restore_select_buffer();
                        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
                        return;
                    }
                    self.spreadsheet.edit.mode = EditMode::Edit;
                    let len = self.spreadsheet.edit.formula_buffer.text.len();
                    self.spreadsheet.edit.formula_buffer.set_caret(len);
                    self.spreadsheet.edit.buffer.set_caret(len);
                } else if self.spreadsheet.edit.mode == EditMode::Replace {
                    self.spreadsheet.edit.mode = EditMode::Edit;
                    let len = self.spreadsheet.edit.formula_buffer.text.len();
                    self.spreadsheet.edit.formula_buffer.set_caret(len);
                    self.spreadsheet.edit.buffer.set_caret(len);
                }
                self.spreadsheet.edit.origin = EditOrigin::FormulaBar;
                self.spreadsheet.edit.notice = None;
            }
            (false, EditOrigin::FormulaBar)
                if self.spreadsheet.edit.mode != EditMode::Select
                    && self.spreadsheet.edit.origin == EditOrigin::FormulaBar =>
            {
                self.commit_sheet_edit_no_sync();
                self.spreadsheet.sync_edit_to_selection();
                tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
            }
            _ => {}
        }
    }

    pub fn begin_sheet_edit_current(&mut self) -> bool {
        if !self.sheet_can_edit() {
            return false;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return false;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return false;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Edit,
            });
            return false;
        }
        self.spreadsheet.edit.mode = EditMode::Edit;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        let len = self.spreadsheet.edit.buffer.text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.notice = None;
        true
    }

    pub fn on_sheet_selection(&mut self, selection: GridSelection, tx: &mut Tx) {
        if selection != self.spreadsheet.selection {
            if self.spreadsheet.edit.mode != EditMode::Select {
                self.commit_sheet_edit_no_sync();
            }
            self.spreadsheet.set_selection(selection);
            self.spreadsheet.sync_edit_to_selection();
        }
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
    }

    pub fn handle_sheet_cell_double_press(&mut self) {
        if self.spreadsheet.selection.kind != crate::ui::grid::GridSelectionKind::Cells {
            return;
        }
        self.begin_sheet_edit_current();
        self.spreadsheet.edit.notice = None;
    }

    /// Commits the current edit into the save queue without syncing the buffer back.
    pub fn commit_sheet_edit_no_sync(&mut self) -> bool {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return false;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            self.spreadsheet.edit.mode = EditMode::Select;
            return false;
        };
        let raw = self.spreadsheet.edit.buffer.text.clone();
        let normalized = normalize_cell_text(&raw, &self.sheet_region);
        let new_value = if normalized.is_empty() {
            None
        } else {
            parse_typed_cell(&normalized)
        };
        if new_value == self.spreadsheet.edit.original_value {
            self.spreadsheet.edit.mode = EditMode::Select;
            return false;
        }
        let Some(sheet) = self
            .spreadsheet
            .edit
            .edit_sheet
            .clone()
            .or_else(|| self.spreadsheet.active_sheet_name().map(str::to_owned))
        else {
            self.spreadsheet.edit.mode = EditMode::Select;
            return false;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        let id = self.spreadsheet.edit.next_id();
        let cell_draft = PendingCell {
            sheet: sheet.clone(),
            cell,
            raw: raw.clone(),
            typed: normalized.clone(),
        };
        let overlay = self.spreadsheet.edit.overlay_mut(&path, &sheet, cell);
        overlay.owner = id;
        overlay.raw = raw;
        overlay.typed = normalized;
        overlay.kind = OverlayKind::Unsaved;
        self.spreadsheet
            .edit
            .conflicts
            .retain(|c| !(c.path == path && c.sheet == sheet && c.cell == cell));
        self.spreadsheet.edit.mode = EditMode::Select;
        self.spreadsheet.edit.notice = None;
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id,
                path: path.clone(),
                purpose: EditPurpose::User,
                cells: vec![cell_draft],
                batch: None,
            }));
        self.pump_sheet_edits();
        true
    }

    pub fn commit_sheet_edit_current(&mut self, tx: &mut Tx) {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        self.commit_sheet_edit_no_sync();
        self.spreadsheet.sync_edit_to_selection();
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
    }

    pub fn commit_sheet_edit_and_move(&mut self, dr: isize, dc: isize, tx: &mut Tx) {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        let anchor = self.spreadsheet.selection.anchor;
        self.commit_sheet_edit_no_sync();
        let row = (anchor.row as isize + dr).clamp(0, MAX_ROWS as isize - 1) as usize;
        let col = (anchor.col as isize + dc).clamp(0, MAX_COLUMNS as isize - 1) as usize;
        let next = GridSelection::single(row, col);
        self.spreadsheet.set_selection(next);
        self.spreadsheet.sync_edit_to_selection();
        self.reveal_sheet_selection(tx);
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
    }

    pub fn cancel_sheet_edit(&mut self, tx: &mut Tx) {
        self.spreadsheet.edit.kept_warning = None;
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        self.spreadsheet.edit.mode = EditMode::Select;
        self.spreadsheet.sync_edit_to_selection();
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
    }

    pub fn clear_sheet_selection(&mut self) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let (top, bottom, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        let rows = bottom.saturating_sub(top).saturating_add(1);
        let cols = right.saturating_sub(left).saturating_add(1);
        if rows.saturating_mul(cols) > rain_core::MAX_EDIT_CELLS {
            self.set_edit_notice("Selection is too large to clear at once.");
            return;
        }
        let mut cells = Vec::new();
        let mut has_kept = false;
        for row in top..=bottom {
            for col in left..=right {
                let cell = CellRef::new(row as u32 + 1, col as u32 + 1);
                if self
                    .spreadsheet
                    .cells
                    .get(&cell)
                    .is_some_and(|cell| cell.spilled)
                {
                    continue;
                }
                if self.spreadsheet.is_kept(cell)
                    && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                {
                    has_kept = true;
                }
                cells.push(PendingCell {
                    sheet: sheet.clone(),
                    cell,
                    raw: String::new(),
                    typed: String::new(),
                });
            }
        }
        if cells.is_empty() {
            return;
        }
        if has_kept {
            let cell = cells
                .iter()
                .find(|c| self.spreadsheet.is_kept(c.cell))
                .map(|c| c.cell)
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: "The selection includes a Kept Value".to_owned(),
                detail: "Clearing removes Kept Values and their saved formulas.".to_owned(),
                action: KeptAction::Clear { cells },
            });
            return;
        }
        self.enqueue_clear_cells(path, cells);
    }

    fn enqueue_clear_cells(&mut self, path: SpreadsheetPath, cells: Vec<PendingCell>) {
        let id = self.spreadsheet.edit.next_id();
        for cell in &cells {
            let overlay = self
                .spreadsheet
                .edit
                .overlay_mut(&path, &cell.sheet, cell.cell);
            overlay.owner = id;
            overlay.raw.clear();
            overlay.typed.clear();
            overlay.kind = OverlayKind::Unsaved;
            self.spreadsheet
                .edit
                .conflicts
                .retain(|c| !(c.path == path && c.sheet == cell.sheet && c.cell == cell.cell));
        }
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id,
                path,
                purpose: EditPurpose::User,
                cells,
                batch: None,
            }));
        self.spreadsheet.sync_edit_to_selection();
        self.pump_sheet_edits();
    }

    pub fn confirm_sheet_kept_warning(&mut self, tx: &mut Tx) {
        let Some(warning) = self.spreadsheet.edit.kept_warning.take() else {
            return;
        };
        match warning.action {
            KeptAction::Edit => {
                self.spreadsheet.edit.mode = EditMode::Edit;
                self.spreadsheet.edit.origin = EditOrigin::Cell;
                let len = self.spreadsheet.edit.buffer.text.len();
                self.spreadsheet.edit.buffer.set_caret(len);
                self.spreadsheet.edit.formula_buffer.set_caret(len);
                tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
            }
            KeptAction::Replace { text } => {
                self.spreadsheet.edit.set_both_buffers(&text, false);
                let len = text.len();
                self.spreadsheet.edit.buffer.set_caret(len);
                self.spreadsheet.edit.formula_buffer.set_caret(len);
                self.spreadsheet.edit.mode = EditMode::Replace;
                self.spreadsheet.edit.origin = EditOrigin::Cell;
                tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
            }
            KeptAction::Clear { cells } => {
                self.spreadsheet.edit.mode = EditMode::Select;
                self.enqueue_clear_cells(warning.path, cells);
                tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
            }
        }
    }

    pub fn cancel_sheet_kept_warning(&mut self, tx: &mut Tx) {
        if self.spreadsheet.edit.kept_warning.take().is_some() {
            self.restore_select_buffer();
            tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
        }
    }

    pub fn handle_sheet_key_preview(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.active_view != ActiveView::Spreadsheet {
            return false;
        }
        if self.spreadsheet.edit.kept_warning.is_some() {
            if ev.key == Key::Escape {
                self.cancel_sheet_kept_warning(tx);
            }
            return true;
        }
        let mode = self.spreadsheet.edit.mode;
        if mode == EditMode::Select {
            match &ev.key {
                Key::Enter | Key::Function(2) => {
                    self.begin_sheet_edit_current();
                    return true;
                }
                Key::Backspace | Key::Delete => {
                    self.clear_sheet_selection();
                    return true;
                }
                Key::Text(text) if !ev.mods.cmd => {
                    let text = text.clone();
                    self.start_replace_with_text(text);
                    return true;
                }
                _ => {}
            }
            if let Some(c) = command_letter(ev)
                && c == 'z'
            {
                self.request_sheet_history(ev.mods.shift);
                return true;
            }
            return false;
        }
        match &ev.key {
            Key::Enter => {
                let dr = if ev.mods.shift { -1 } else { 1 };
                self.commit_sheet_edit_and_move(dr, 0, tx);
                true
            }
            Key::Tab => {
                let dc = if ev.mods.shift { -1 } else { 1 };
                self.commit_sheet_edit_and_move(0, dc, tx);
                true
            }
            Key::Escape => {
                self.cancel_sheet_edit(tx);
                true
            }
            Key::Left | Key::Right | Key::Up | Key::Down if mode == EditMode::Replace => {
                let (dr, dc) = match ev.key {
                    Key::Left => (0, -1),
                    Key::Right => (0, 1),
                    Key::Up => (-1, 0),
                    Key::Down => (1, 0),
                    _ => (0, 0),
                };
                self.commit_sheet_edit_and_move(dr, dc, tx);
                true
            }
            _ => false,
        }
    }

    pub fn request_sheet_history(&mut self, redo: bool) {
        if self.spreadsheet.edit.mode != EditMode::Select {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::HistoryRequest { path, redo });
        self.pump_sheet_edits();
    }

    fn sheet_base_rev(&self, path: &SpreadsheetPath) -> Option<SpreadsheetRevision> {
        self.spreadsheet
            .edit
            .base_revs
            .get(path)
            .copied()
            .or_else(|| {
                (self.spreadsheet.path.as_ref() == Some(path))
                    .then_some(self.spreadsheet.rev)
                    .flatten()
            })
    }

    fn spawn_sheet_edit(&mut self, entry: PendingEdit, batch: EditBatch) {
        let id = entry.id;
        let path = entry.path.clone();
        self.spreadsheet.edit.in_flight = Some(InFlightEdit {
            entry,
            batch: batch.clone(),
        });
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.edit_spreadsheet(&path, &batch).await;
            let _ = tx.send(AppMsg::SpreadsheetEditReply { path, id, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Sends queued edits in order; only one batch is in flight and history waits for its stack.
    pub fn pump_sheet_edits(&mut self) {
        loop {
            if self.spreadsheet.edit.in_flight.is_some()
                || self.spreadsheet.edit.failed_edit.is_some()
            {
                return;
            }
            let Some(item) = self.spreadsheet.edit.queue.pop_front() else {
                return;
            };
            let entry = match item {
                QueueItem::HistoryRequest { path, redo } => {
                    let batch =
                        self.spreadsheet
                            .edit
                            .histories
                            .get_mut(&path)
                            .and_then(|history| {
                                if redo {
                                    history.redo.pop()
                                } else {
                                    history.undo.pop()
                                }
                            });
                    let Some(batch) = batch else {
                        continue;
                    };
                    let id = self.spreadsheet.edit.next_id();
                    PendingEdit {
                        id,
                        path,
                        purpose: if redo {
                            EditPurpose::Redo
                        } else {
                            EditPurpose::Undo
                        },
                        cells: Vec::new(),
                        batch: Some(batch),
                    }
                }
                QueueItem::Edit(entry) => entry,
            };
            let batch = match entry.batch.clone() {
                Some(batch) => batch,
                None => {
                    let Some(base_rev) = self.sheet_base_rev(&entry.path) else {
                        self.spreadsheet
                            .edit
                            .queue
                            .push_front(QueueItem::Edit(entry));
                        return;
                    };
                    let Some(batch) = build_user_batch(base_rev, &entry.cells) else {
                        continue;
                    };
                    batch
                }
            };
            self.spawn_sheet_edit(entry, batch);
            return;
        }
    }

    pub(crate) fn apply_sheet_edit_reply(
        &mut self,
        path: SpreadsheetPath,
        id: u64,
        result: Result<EditSpreadsheetResponse, ClientError>,
    ) {
        let Some(in_flight) = self.spreadsheet.edit.in_flight.take() else {
            return;
        };
        if in_flight.entry.id != id || in_flight.entry.path != path {
            self.spreadsheet.edit.in_flight = Some(in_flight);
            return;
        }
        let mut entry = in_flight.entry;
        let sent_batch = in_flight.batch;
        let reply_purpose = entry.purpose;
        match result {
            Ok(response) => {
                self.spreadsheet
                    .edit
                    .base_revs
                    .insert(path.clone(), response.rev);
                match entry.purpose {
                    EditPurpose::User => {
                        for cell in &entry.cells {
                            self.spreadsheet.edit.remove_overlay_owned(
                                &path,
                                &cell.sheet,
                                cell.cell,
                                entry.id,
                            );
                        }
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.undo.push(response.reverse.clone());
                        if history.undo.len() > MAX_UNDO_ENTRIES {
                            history.undo.remove(0);
                        }
                        history.redo.clear();
                    }
                    EditPurpose::Undo => {
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.redo.push(response.reverse.clone());
                    }
                    EditPurpose::Redo => {
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.undo.push(response.reverse.clone());
                        if history.undo.len() > MAX_UNDO_ENTRIES {
                            history.undo.remove(0);
                        }
                    }
                }
                let touched: std::collections::HashSet<SheetCellRef> =
                    sent_batch.touched_cells().into_iter().collect();
                if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
                    for entry in history.undo.iter_mut().chain(history.redo.iter_mut()) {
                        let entry_cells = entry.touched_cells();
                        if !entry_cells.is_empty()
                            && entry_cells.iter().all(|cell| touched.contains(cell))
                        {
                            entry.base_rev = response.rev;
                        }
                    }
                }
                if self.spreadsheet.path.as_ref() == Some(&path) {
                    self.spreadsheet.apply_sheet_edit_response(&response);
                    if matches!(entry.purpose, EditPurpose::Undo | EditPurpose::Redo) {
                        let touched = sent_batch.touched_cells();
                        if !touched.is_empty() {
                            self.spreadsheet.edit.pending_reveal = Some((path.clone(), touched));
                        }
                    }
                }
                self.spreadsheet.edit.failure = None;
                self.spreadsheet.edit.failed_path = None;
            }
            Err(ClientError::SpreadsheetConflict {
                current_rev, cells, ..
            }) => {
                self.spreadsheet
                    .edit
                    .base_revs
                    .insert(path.clone(), current_rev);
                if self.spreadsheet.path.as_ref() == Some(&path)
                    && self.spreadsheet.rev.is_none_or(|rev| rev.0 < current_rev.0)
                {
                    self.spreadsheet.rev = Some(current_rev);
                }
                let conflicted: HashSet<SheetCellRef> = cells.iter().cloned().collect();
                let mut ranges = Vec::new();
                match entry.purpose {
                    EditPurpose::User => {
                        let mut conflicted_cells = Vec::new();
                        let mut remaining = Vec::new();
                        let cells_to_split = std::mem::take(&mut entry.cells);
                        for cell in cells_to_split {
                            let key = SheetCellRef {
                                sheet: cell.sheet.clone(),
                                cell: cell.cell,
                            };
                            if conflicted.is_empty() || conflicted.contains(&key) {
                                conflicted_cells.push(cell);
                            } else {
                                remaining.push(cell);
                            }
                        }
                        for cell in conflicted_cells {
                            let conflict_id = self.spreadsheet.edit.next_id();
                            let overlay =
                                self.spreadsheet
                                    .edit
                                    .overlay_mut(&path, &cell.sheet, cell.cell);
                            overlay.owner = conflict_id;
                            overlay.raw = cell.raw.clone();
                            overlay.typed = cell.typed.clone();
                            overlay.kind = OverlayKind::Conflict;
                            self.spreadsheet.edit.conflicts.push(CellConflict {
                                id: conflict_id,
                                path: path.clone(),
                                sheet: cell.sheet.clone(),
                                cell: cell.cell,
                                raw: cell.raw,
                                typed: cell.typed,
                            });
                            ranges.push(ChangedRange {
                                sheet: cell.sheet,
                                range: CellRange {
                                    start: cell.cell,
                                    end: cell.cell,
                                },
                            });
                        }
                        if !remaining.is_empty() {
                            let mut retry = entry;
                            retry.cells = remaining;
                            self.spreadsheet
                                .edit
                                .queue
                                .push_front(QueueItem::Edit(retry));
                        }
                    }
                    EditPurpose::Undo | EditPurpose::Redo => {
                        let names: Vec<String> = cells
                            .iter()
                            .map(|c| format!("{}!{}", c.sheet, c.cell.to_a1()))
                            .collect();
                        let label = if names.is_empty() {
                            "A cell".to_owned()
                        } else {
                            names.join(", ")
                        };
                        self.spreadsheet.edit.notice =
                            Some(format!("{label} changed by someone else; left alone."));
                        let filtered = filter_conflicted_ops(&sent_batch.ops, &conflicted);
                        if filtered.is_empty() {
                            // Nothing could be undone; leave the changed cell alone and move on.
                        } else {
                            let mut retry = entry;
                            retry.batch = Some(EditBatch {
                                base_rev: current_rev,
                                ops: filtered,
                                allow_changed_results: sent_batch.allow_changed_results,
                            });
                            self.spreadsheet
                                .edit
                                .queue
                                .push_front(QueueItem::Edit(retry));
                        }
                        for c in &cells {
                            ranges.push(ChangedRange {
                                sheet: c.sheet.clone(),
                                range: CellRange {
                                    start: c.cell,
                                    end: c.cell,
                                },
                            });
                        }
                    }
                }
                if self.spreadsheet.path.as_ref() == Some(&path) && !ranges.is_empty() {
                    self.spreadsheet
                        .apply_sheet_edit_refresh(current_rev, &ranges);
                }
                if reply_purpose == EditPurpose::User
                    && self.spreadsheet.path.as_ref() == Some(&path)
                    && self.spreadsheet.edit.mode == EditMode::Select
                    && self.spreadsheet.edit.queue.is_empty()
                    && self.spreadsheet.edit.failed_edit.is_none()
                    && let Some(conflict) = self
                        .spreadsheet
                        .edit
                        .conflicts
                        .iter()
                        .find(|c| {
                            c.path == path
                                && cells
                                    .iter()
                                    .any(|cell| cell.sheet == c.sheet && cell.cell == c.cell)
                        })
                        .cloned()
                {
                    if let Some(index) = self.spreadsheet.overview.as_ref().and_then(|overview| {
                        overview
                            .sheets
                            .iter()
                            .position(|sheet| sheet.name == conflict.sheet)
                    }) && index != self.spreadsheet.active_sheet
                    {
                        self.spreadsheet.set_active_sheet(index);
                    }
                    let row = conflict.cell.row.saturating_sub(1) as usize;
                    let col = conflict.cell.column.saturating_sub(1) as usize;
                    self.spreadsheet
                        .set_selection(GridSelection::single(row, col));
                    self.spreadsheet.sync_edit_to_selection();
                }
            }
            Err(error) => {
                self.spreadsheet.edit.failure = Some(format!("Could not save: {error}"));
                self.spreadsheet.edit.failed_path = Some(path.clone());
                self.spreadsheet.edit.failed_edit = Some(entry);
                let refocus = if self.spreadsheet.path.as_ref() == Some(&path)
                    && self.spreadsheet.edit.mode == EditMode::Select
                    && self.spreadsheet.edit.queue.is_empty()
                {
                    self.spreadsheet
                        .edit
                        .failed_edit
                        .as_ref()
                        .and_then(|failed| {
                            if failed.purpose == EditPurpose::User {
                                failed
                                    .cells
                                    .first()
                                    .map(|cell| (cell.sheet.clone(), cell.cell))
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };
                if let Some((sheet, cell)) = refocus {
                    if let Some(index) =
                        self.spreadsheet.overview.as_ref().and_then(|overview| {
                            overview.sheets.iter().position(|s| s.name == sheet)
                        })
                        && index != self.spreadsheet.active_sheet
                    {
                        self.spreadsheet.set_active_sheet(index);
                    }
                    let row = cell.row.saturating_sub(1) as usize;
                    let col = cell.column.saturating_sub(1) as usize;
                    self.spreadsheet
                        .set_selection(GridSelection::single(row, col));
                    self.spreadsheet.sync_edit_to_selection();
                }
            }
        }
        self.pump_sheet_edits();
    }

    pub fn retry_failed_sheet_save(&mut self, tx: &mut Tx) {
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
        let Some(entry) = self.spreadsheet.edit.failed_edit.take() else {
            return;
        };
        self.spreadsheet.edit.failure = None;
        self.spreadsheet.edit.failed_path = None;
        self.spreadsheet
            .edit
            .queue
            .push_front(QueueItem::Edit(entry));
        self.pump_sheet_edits();
    }

    pub fn resolve_sheet_conflict_keep(&mut self, id: u64, tx: &mut Tx) {
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
        let Some(pos) = self
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .position(|c| c.id == id)
        else {
            return;
        };
        let conflict = self.spreadsheet.edit.conflicts.remove(pos);
        let path = conflict.path.clone();
        let entry_id = self.spreadsheet.edit.next_id();
        let overlay = self
            .spreadsheet
            .edit
            .overlay_mut(&path, &conflict.sheet, conflict.cell);
        overlay.owner = entry_id;
        overlay.raw = conflict.raw.clone();
        overlay.typed = conflict.typed.clone();
        overlay.kind = OverlayKind::Unsaved;
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id: entry_id,
                path,
                purpose: EditPurpose::User,
                cells: vec![PendingCell {
                    sheet: conflict.sheet,
                    cell: conflict.cell,
                    raw: conflict.raw,
                    typed: conflict.typed,
                }],
                batch: None,
            }));
        self.spreadsheet.sync_edit_to_selection();
        self.pump_sheet_edits();
    }

    pub fn resolve_sheet_conflict_theirs(&mut self, id: u64, tx: &mut Tx) {
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
        let Some(pos) = self
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .position(|c| c.id == id)
        else {
            return;
        };
        let conflict = self.spreadsheet.edit.conflicts.remove(pos);
        self.spreadsheet.edit.remove_overlay_owned(
            &conflict.path,
            &conflict.sheet,
            conflict.cell,
            conflict.id,
        );
        self.spreadsheet.sync_edit_to_selection();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regional_dates_become_iso_and_need_a_year() {
        let us = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        let eu = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
        assert_eq!(normalize_cell_text("12/24/26", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("12/24/2026", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("24.12.2026", &eu), "2026-12-24");
        assert_eq!(normalize_cell_text("2026-12-24", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("Dec 24, 2026", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("24 December 2026", &eu), "2026-12-24");
        assert_eq!(normalize_cell_text("1/2", &us), "1/2");
        assert_eq!(normalize_cell_text("3-4", &us), "3-4");
        assert_eq!(normalize_cell_text("2/30/2026", &us), "2/30/2026");
        assert_eq!(normalize_cell_text("13/24/2026", &us), "13/24/2026");
        assert_eq!(normalize_cell_text("'12/24/26", &us), "'12/24/26");
        assert_eq!(normalize_cell_text("=1/2", &us), "=1/2");
    }

    #[test]
    fn regional_decimal_commas_normalize_but_formulas_stay_english() {
        let eu = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
        let us = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        assert_eq!(normalize_cell_text("12,5", &eu), "12.5");
        assert_eq!(normalize_cell_text("1.234,56", &eu), "1234.56");
        assert_eq!(normalize_cell_text("-0,25", &eu), "-0.25");
        assert_eq!(normalize_cell_text("=1,5+2,25", &eu), "=1,5+2,25");
        assert_eq!(normalize_cell_text("1,234", &us), "1234");
        assert_eq!(normalize_cell_text("12,5", &us), "12,5");
        assert_eq!(normalize_cell_text("12,5", &eu), "12.5");
        assert_eq!(normalize_cell_text("'12,5", &eu), "'12,5");
    }
}
