//! Fill series detection and applying filler ranges as reversible edits.

use std::collections::BTreeMap;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime};

use super::clipboard::{
    CellEditRestore, CellRestoreEntry, MAX_CLIPBOARD_CELLS, SheetCellRestore, clear_format,
    clip_formats, rect_format, validate_fill_spills,
};
use super::edit::EditError;
use super::formula::{ReferenceEdit, rewrite_formula};
use super::{
    CellRange, CellRef, CellValue, FormatRule, FormatsRestore, MAX_COLUMNS, MAX_ROWS, Spreadsheet,
    SpreadsheetDate,
};

const MONTHS_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS_FULL: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const WEEKDAYS_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextStyle {
    Capitalized,
    Upper,
    Lower,
}

fn style_of(name: &str) -> TextStyle {
    if name.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
        TextStyle::Upper
    } else if name.chars().all(|c| !c.is_alphabetic() || c.is_lowercase()) {
        TextStyle::Lower
    } else {
        TextStyle::Capitalized
    }
}

fn apply_style(name: &str, style: TextStyle) -> String {
    match style {
        TextStyle::Upper => name.to_uppercase(),
        TextStyle::Lower => name.to_lowercase(),
        TextStyle::Capitalized => name.to_owned(),
    }
}

#[derive(Clone, Debug)]
enum MonthDay {
    Same(u32),
    EndOfMonth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameKind {
    Month,
    Weekday,
}

#[derive(Clone, Debug)]
enum Series {
    Numbers {
        first: f64,
        step: f64,
    },
    DateDay {
        first: NaiveDate,
        time: Option<NaiveTime>,
        step: i64,
    },
    DateMonth {
        first_index: i64,
        day: MonthDay,
        time: Option<NaiveTime>,
        step: i64,
    },
    DateYear {
        first_year: i32,
        month: u32,
        day: u32,
        time: Option<NaiveTime>,
        step: i64,
    },
    TextNumber {
        prefix: String,
        first: i64,
        step: i64,
        width: usize,
        pad: bool,
    },
    Names {
        kind: NameKind,
        first: usize,
        step: i64,
        style: TextStyle,
        short: bool,
    },
}

fn is_month_end(date: NaiveDate) -> bool {
    let next = date + Duration::days(1);
    next.month() != date.month()
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(ny, nm, 1).expect("valid month");
    (first_next - Duration::days(1)).day()
}

fn month_index(date: NaiveDate) -> i64 {
    i64::from(date.year()) * 12 + i64::from(date.month() - 1)
}

fn month_from_index(index: i64) -> (i32, u32) {
    let year = index.div_euclid(12) as i32;
    let month = (index.rem_euclid(12) + 1) as u32;
    (year, month)
}

fn parse_name(token: &str, kind: NameKind, short: bool) -> Option<usize> {
    let lower = token.to_ascii_lowercase();
    let list = match (kind, short) {
        (NameKind::Month, false) => &MONTHS_FULL[..],
        (NameKind::Month, true) => &MONTHS_SHORT[..],
        (NameKind::Weekday, false) => &WEEKDAYS_FULL[..],
        (NameKind::Weekday, true) => &WEEKDAYS_SHORT[..],
    };
    list.iter()
        .position(|name| name.to_ascii_lowercase() == lower)
}

fn text_number(text: &str) -> Option<(String, &str)> {
    let split = text
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_ascii_digit())
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let (prefix, digits) = text.split_at(split);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((prefix.to_owned(), digits))
}

fn numbers_consistent(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return Some(0.0);
    }
    let step = values[1] - values[0];
    for pair in values.windows(2) {
        let diff = pair[1] - pair[0];
        let scale = diff.abs().max(step.abs()).max(1.0);
        if (diff - step).abs() > scale * 1e-9 {
            return None;
        }
    }
    Some(step)
}

fn detect_series(values: &[Option<CellValue>]) -> Option<Series> {
    if values.is_empty() || values.iter().any(Option::is_none) {
        return None;
    }
    let present: Vec<&CellValue> = values.iter().filter_map(|value| value.as_ref()).collect();
    if present
        .iter()
        .any(|value| matches!(value, CellValue::Formula(_)))
    {
        return None;
    }
    if present
        .iter()
        .all(|value| matches!(value, CellValue::Number(_)))
    {
        let nums: Vec<f64> = present
            .iter()
            .map(|value| match value {
                CellValue::Number(number) => *number,
                _ => unreachable!(),
            })
            .collect();
        if nums.iter().any(|number| !number.is_finite()) {
            return None;
        }
        let step = numbers_consistent(&nums)?;
        return Some(Series::Numbers {
            first: nums[0],
            step,
        });
    }
    if present
        .iter()
        .all(|value| matches!(value, CellValue::Date(_)))
    {
        let dates: Vec<SpreadsheetDate> = present
            .iter()
            .map(|value| match value {
                CellValue::Date(date) => *date,
                _ => unreachable!(),
            })
            .collect();
        let time = dates[0].time;
        if dates.iter().any(|date| date.time != time) {
            return None;
        }
        if dates.len() == 1 {
            return Some(Series::DateDay {
                first: dates[0].date,
                time,
                step: 1,
            });
        }
        // Month series: either every date is the end of a month, or all share a day.
        let months: Vec<i64> = dates.iter().map(|d| month_index(d.date)).collect();
        let month_diffs: Vec<i64> = months.windows(2).map(|w| w[1] - w[0]).collect();
        let month_step = month_diffs[0];
        if month_step != 0 && month_diffs.iter().all(|diff| *diff == month_step) {
            let all_eom = dates.iter().all(|d| is_month_end(d.date));
            let same_day = dates.iter().all(|d| d.date.day() == dates[0].date.day());
            if all_eom {
                return Some(Series::DateMonth {
                    first_index: months[0],
                    day: MonthDay::EndOfMonth,
                    time,
                    step: month_step,
                });
            }
            if same_day {
                return Some(Series::DateMonth {
                    first_index: months[0],
                    day: MonthDay::Same(dates[0].date.day()),
                    time,
                    step: month_step,
                });
            }
        }
        let years: Vec<i32> = dates.iter().map(|d| d.date.year()).collect();
        let year_diffs: Vec<i32> = years.windows(2).map(|w| w[1] - w[0]).collect();
        let year_step = year_diffs[0];
        if year_step != 0
            && year_diffs.iter().all(|diff| *diff == year_step)
            && dates.iter().all(|d| {
                d.date.month() == dates[0].date.month() && d.date.day() == dates[0].date.day()
            })
        {
            return Some(Series::DateYear {
                first_year: years[0],
                month: dates[0].date.month(),
                day: dates[0].date.day(),
                time,
                step: i64::from(year_step),
            });
        }
        let days: Vec<i64> = dates
            .iter()
            .map(|d| d.date.num_days_from_ce() as i64)
            .collect();
        let day_step = days[1] - days[0];
        if day_step != 0 && days.windows(2).all(|w| w[1] - w[0] == day_step) {
            return Some(Series::DateDay {
                first: dates[0].date,
                time,
                step: day_step,
            });
        }
        return None;
    }
    if present
        .iter()
        .all(|value| matches!(value, CellValue::Text(_)))
    {
        let texts: Vec<&str> = present
            .iter()
            .map(|value| match value {
                CellValue::Text(text) => text.as_str(),
                _ => unreachable!(),
            })
            .collect();
        // Text ending in a number.
        let parsed: Option<Vec<(String, i64, usize)>> = texts
            .iter()
            .map(|text| {
                let (prefix, digits) = text_number(text)?;
                let value: i64 = digits.parse().ok()?;
                Some((prefix, value, digits.len()))
            })
            .collect();
        if let Some(parts) = parsed {
            let prefix = parts[0].0.clone();
            if parts.iter().all(|(p, _, _)| *p == prefix) {
                let nums: Vec<f64> = parts.iter().map(|(_, n, _)| *n as f64).collect();
                let single_step = if nums.len() == 1 {
                    Some(1.0)
                } else {
                    numbers_consistent(&nums)
                };
                if let Some(step) = single_step {
                    let pad = parts.iter().any(|(_, _, len)| *len > 1)
                        && texts.iter().any(|t| {
                            let (_, digits) = text_number(t).expect("parsed");
                            digits.starts_with('0')
                        });
                    return Some(Series::TextNumber {
                        prefix,
                        first: parts[0].1,
                        step: step.round() as i64,
                        width: parts.iter().map(|(_, _, len)| *len).max().unwrap_or(1),
                        pad,
                    });
                }
            }
        }
        // Month and weekday names.
        for (kind, short) in [
            (NameKind::Month, false),
            (NameKind::Month, true),
            (NameKind::Weekday, false),
            (NameKind::Weekday, true),
        ] {
            let style = style_of(texts[0]);
            if let Some(indices) = texts
                .iter()
                .map(|text| parse_name(text, kind, short))
                .collect::<Option<Vec<_>>>()
            {
                let cycle = if kind == NameKind::Month { 12 } else { 7 };
                let step = if indices.len() == 1 {
                    1
                } else {
                    let step = (indices[1] as i64 - indices[0] as i64).rem_euclid(cycle as i64);
                    let ok = indices.windows(2).all(|pair| {
                        (pair[1] as i64 - pair[0] as i64).rem_euclid(cycle as i64) == step
                    });
                    if !ok || step == 0 {
                        continue;
                    }
                    step
                };
                return Some(Series::Names {
                    kind,
                    first: indices[0],
                    step,
                    style,
                    short,
                });
            }
        }
        return None;
    }
    None
}

impl Series {
    fn value_at(&self, offset: i64) -> Option<CellValue> {
        match self {
            Self::Numbers { first, step } => {
                let mut value = first + step * offset as f64;
                if value == 0.0 {
                    value = 0.0;
                }
                Some(CellValue::Number(value))
            }
            Self::DateDay { first, time, step } => {
                let days = i32::try_from(step.checked_mul(offset)?).ok()?;
                let date = first.checked_add_signed(Duration::days(i64::from(days)))?;
                Some(CellValue::Date(SpreadsheetDate { date, time: *time }))
            }
            Self::DateMonth {
                first_index,
                day,
                time,
                step,
            } => {
                let index = first_index.checked_add(step.checked_mul(offset)?)?;
                if index < 0 {
                    return None;
                }
                let (year, month) = month_from_index(index);
                let day = match day {
                    MonthDay::EndOfMonth => days_in_month(year, month),
                    MonthDay::Same(day) => (*day).min(days_in_month(year, month)),
                };
                let date = NaiveDate::from_ymd_opt(year, month, day)?;
                Some(CellValue::Date(SpreadsheetDate { date, time: *time }))
            }
            Self::DateYear {
                first_year,
                month,
                day,
                time,
                step,
            } => {
                let year =
                    first_year.checked_add(i32::try_from(step.checked_mul(offset)?).ok()?)?;
                let day = (*day).min(days_in_month(year, *month));
                let date = NaiveDate::from_ymd_opt(year, *month, day)?;
                Some(CellValue::Date(SpreadsheetDate { date, time: *time }))
            }
            Self::TextNumber {
                prefix,
                first,
                step,
                width,
                pad,
            } => {
                let number = first.checked_add(step.checked_mul(offset)?)?;
                let rendered = if *pad {
                    format!("{number:0width$}", width = *width)
                } else {
                    number.to_string()
                };
                Some(CellValue::Text(format!("{prefix}{rendered}")))
            }
            Self::Names {
                kind,
                first,
                step,
                style,
                short,
            } => {
                let cycle = (if *kind == NameKind::Month { 12 } else { 7 }) as i64;
                let index = (*first as i64 + step.checked_mul(offset)?).rem_euclid(cycle) as usize;
                let list = match (*kind, *short) {
                    (NameKind::Month, false) => &MONTHS_FULL[..],
                    (NameKind::Month, true) => &MONTHS_SHORT[..],
                    (NameKind::Weekday, false) => &WEEKDAYS_FULL[..],
                    (NameKind::Weekday, true) => &WEEKDAYS_SHORT[..],
                };
                Some(CellValue::Text(apply_style(list[index], *style)))
            }
        }
    }
}

fn validate_range(range: CellRange) -> Result<(), EditError> {
    if range.start.row == 0
        || range.end.row == 0
        || range.start.column == 0
        || range.end.column == 0
        || range.start.row > range.end.row
        || range.start.column > range.end.column
        || range.end.row > MAX_ROWS
        || range.end.column > MAX_COLUMNS
    {
        return Err(EditError(
            "fill range is outside spreadsheet limits".to_owned(),
        ));
    }
    Ok(())
}

fn fill_layout(source: CellRange, target: CellRange) -> Result<Axis, EditError> {
    if source.start.column == target.start.column
        && source.end.column == target.end.column
        && (target.end.row + 1 == source.start.row || source.end.row + 1 == target.start.row)
    {
        return Ok(Axis::Vertical);
    }
    if source.start.row == target.start.row
        && source.end.row == target.end.row
        && (target.end.column + 1 == source.start.column
            || source.end.column + 1 == target.start.column)
    {
        return Ok(Axis::Horizontal);
    }
    Err(EditError(
        "fill range must be adjacent to the source on one side".to_owned(),
    ))
}

/// Validates a fill operation.
pub(crate) fn validate_fill(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    source: CellRange,
    target: CellRange,
) -> Result<(), EditError> {
    validate_range(source)?;
    validate_range(target)?;
    fill_layout(source, target)?;
    let count = area(target);
    if count > MAX_CLIPBOARD_CELLS {
        return Err(EditError(format!(
            "fill is too large: {count} cells; one Edit Batch allows at most {MAX_CLIPBOARD_CELLS}"
        )));
    }
    let Some(sheet) = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
    else {
        return Err(EditError(format!("sheet '{sheet_name}' not found")));
    };
    if !sheet.cells.keys().any(|cell| source.contains(*cell)) {
        return Err(EditError("fill source has no values".to_owned()));
    }
    validate_fill_spills(spreadsheet, sheet_name, target)?;
    Ok(())
}

fn area(range: CellRange) -> usize {
    let rows = (range.end.row - range.start.row + 1) as usize;
    let cols = (range.end.column - range.start.column + 1) as usize;
    rows.saturating_mul(cols)
}

fn shift_text(text: &str, rows: i64, cols: i64) -> String {
    if rows == 0 && cols == 0 {
        return text.to_owned();
    }
    rewrite_formula(text, "", &ReferenceEdit::Shift { rows, cols }).text
}

/// Applies a validated fill operation and returns the reversing operations.
pub(crate) fn apply_fill(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    source: CellRange,
    target: CellRange,
) -> Result<Vec<super::EditOp>, EditError> {
    let axis = fill_layout(source, target)?;
    let sheet_idx = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .expect("validated sheet");
    let original_formats = spreadsheet.sheets[sheet_idx].formats.clone();
    let original_preserved = spreadsheet.sheets[sheet_idx].preserved.clone();
    let clipped = clip_formats(&original_formats, source);

    let mut final_values: Vec<(CellRef, Option<CellValue>, Option<String>)> = Vec::new();
    let mut before_cells: BTreeMap<CellRef, (Option<CellValue>, Option<String>)> = BTreeMap::new();

    {
        let sheet = &spreadsheet.sheets[sheet_idx];
        match axis {
            Axis::Vertical => {
                for col in source.start.column..=source.end.column {
                    let src_len = (source.end.row - source.start.row + 1) as i64;
                    let mut values = Vec::new();
                    let mut kepts = Vec::new();
                    for row in source.start.row..=source.end.row {
                        let cell = CellRef::new(row, col);
                        values.push(sheet.cells.get(&cell).cloned());
                        kepts.push(sheet.kept_values.get(&cell).cloned());
                    }
                    let series = if kepts.iter().all(Option::is_none) {
                        detect_series(&values)
                    } else {
                        None
                    };
                    for row in target.start.row..=target.end.row {
                        let cell = CellRef::new(row, col);
                        before_cells.insert(
                            cell,
                            (
                                sheet.cells.get(&cell).cloned(),
                                sheet.kept_values.get(&cell).cloned(),
                            ),
                        );
                        let offset = i64::from(row) - i64::from(source.start.row);
                        let (value, kept) = if let Some(series) = &series {
                            (series.value_at(offset), None)
                        } else {
                            let idx = offset.rem_euclid(src_len) as usize;
                            let src_row = source.start.row + idx as u32;
                            let delta = i64::from(row) - i64::from(src_row);
                            let value = values[idx].as_ref().map(|value| match value {
                                CellValue::Formula(text) => {
                                    CellValue::Formula(shift_text(text, delta, 0))
                                }
                                other => other.clone(),
                            });
                            let kept = kepts[idx].as_ref().map(|text| shift_text(text, delta, 0));
                            (value, kept)
                        };
                        final_values.push((cell, value, kept));
                    }
                }
            }
            Axis::Horizontal => {
                for row in source.start.row..=source.end.row {
                    let src_len = (source.end.column - source.start.column + 1) as i64;
                    let mut values = Vec::new();
                    let mut kepts = Vec::new();
                    for col in source.start.column..=source.end.column {
                        let cell = CellRef::new(row, col);
                        values.push(sheet.cells.get(&cell).cloned());
                        kepts.push(sheet.kept_values.get(&cell).cloned());
                    }
                    let series = if kepts.iter().all(Option::is_none) {
                        detect_series(&values)
                    } else {
                        None
                    };
                    for col in target.start.column..=target.end.column {
                        let cell = CellRef::new(row, col);
                        before_cells.insert(
                            cell,
                            (
                                sheet.cells.get(&cell).cloned(),
                                sheet.kept_values.get(&cell).cloned(),
                            ),
                        );
                        let offset = i64::from(col) - i64::from(source.start.column);
                        let (value, kept) = if let Some(series) = &series {
                            (series.value_at(offset), None)
                        } else {
                            let idx = offset.rem_euclid(src_len) as usize;
                            let src_col = source.start.column + idx as u32;
                            let delta = i64::from(col) - i64::from(src_col);
                            let value = values[idx].as_ref().map(|value| match value {
                                CellValue::Formula(text) => {
                                    CellValue::Formula(shift_text(text, 0, delta))
                                }
                                other => other.clone(),
                            });
                            let kept = kepts[idx].as_ref().map(|text| shift_text(text, 0, delta));
                            (value, kept)
                        };
                        final_values.push((cell, value, kept));
                    }
                }
            }
        }
    }

    // Formatting: clear the target, then repeat the source's clipped rules.
    let mut rules = original_formats.clone();
    rules.push(FormatRule {
        target: rect_format(target),
        format: clear_format(),
    });
    let src_rows = (source.end.row - source.start.row + 1) as i64;
    let src_cols = (source.end.column - source.start.column + 1) as i64;
    match axis {
        Axis::Vertical => {
            let off_start = i64::from(target.start.row) - i64::from(source.start.row);
            let off_end = i64::from(target.end.row) - i64::from(source.start.row);
            for clip in &clipped {
                let r0 = i64::from(clip.start_row);
                let r1 = i64::from(clip.end_row);
                let target_c1 = source.start.column + clip.start_column;
                let target_c2 = source.start.column + clip.end_column;
                if r0 == 0 && r1 + 1 == src_rows {
                    rules.push(FormatRule {
                        target: rect_format(CellRange {
                            start: CellRef::new(target.start.row, target_c1),
                            end: CellRef::new(target.end.row, target_c2),
                        }),
                        format: clip.format.clone(),
                    });
                    continue;
                }
                let first_cycle = off_start.div_euclid(src_rows);
                let last_cycle = off_end.div_euclid(src_rows);
                for cycle in first_cycle..=last_cycle {
                    let base = cycle * src_rows;
                    let lo = (base + r0).max(off_start);
                    let hi = (base + r1).min(off_end);
                    if lo > hi {
                        continue;
                    }
                    let row1 = (source.start.row as i64 + lo) as u32;
                    let row2 = (source.start.row as i64 + hi) as u32;
                    rules.push(FormatRule {
                        target: rect_format(CellRange {
                            start: CellRef::new(row1, target_c1),
                            end: CellRef::new(row2, target_c2),
                        }),
                        format: clip.format.clone(),
                    });
                }
            }
        }
        Axis::Horizontal => {
            let off_start = i64::from(target.start.column) - i64::from(source.start.column);
            let off_end = i64::from(target.end.column) - i64::from(source.start.column);
            for clip in &clipped {
                let c0 = i64::from(clip.start_column);
                let c1 = i64::from(clip.end_column);
                let target_r1 = source.start.row + clip.start_row;
                let target_r2 = source.start.row + clip.end_row;
                if c0 == 0 && c1 + 1 == src_cols {
                    rules.push(FormatRule {
                        target: rect_format(CellRange {
                            start: CellRef::new(target_r1, target.start.column),
                            end: CellRef::new(target_r2, target.end.column),
                        }),
                        format: clip.format.clone(),
                    });
                    continue;
                }
                let first_cycle = off_start.div_euclid(src_cols);
                let last_cycle = off_end.div_euclid(src_cols);
                for cycle in first_cycle..=last_cycle {
                    let base = cycle * src_cols;
                    let lo = (base + c0).max(off_start);
                    let hi = (base + c1).min(off_end);
                    if lo > hi {
                        continue;
                    }
                    let col1 = (source.start.column as i64 + lo) as u32;
                    let col2 = (source.start.column as i64 + hi) as u32;
                    rules.push(FormatRule {
                        target: rect_format(CellRange {
                            start: CellRef::new(target_r1, col1),
                            end: CellRef::new(target_r2, col2),
                        }),
                        format: clip.format.clone(),
                    });
                }
            }
        }
    }
    let new_formats = super::simplify_format_rules(&rules);
    spreadsheet.sheets[sheet_idx].formats = new_formats;

    for (cell, value, kept) in final_values {
        let sheet = &mut spreadsheet.sheets[sheet_idx];
        match value {
            Some(value) => {
                sheet.cells.insert(cell, value);
            }
            None => {
                sheet.cells.remove(&cell);
            }
        }
        match kept {
            Some(kept) => {
                sheet.kept_values.insert(cell, kept);
            }
            None => {
                sheet.kept_values.remove(&cell);
            }
        }
    }
    let _ = area(target);

    let cells: Vec<CellRestoreEntry> = before_cells
        .into_iter()
        .map(|(cell, (value, kept))| CellRestoreEntry { cell, value, kept })
        .collect();
    let restore = CellEditRestore {
        sheets: vec![SheetCellRestore {
            sheet: sheet_name.to_owned(),
            cells,
            formats: Some(FormatsRestore {
                formats: original_formats,
                preserved: Some(original_preserved),
            }),
        }],
    };
    Ok(vec![super::EditOp::RestoreCells {
        restore: Box::new(restore),
    }])
}

/// Predicts the value a fill would put at `offset` cells after the start of
/// `source` (negative offsets before it). Used for the drag preview label.
#[must_use]
pub fn fill_preview_value(source: &[Option<CellValue>], offset: i64) -> Option<CellValue> {
    if source.is_empty() {
        return None;
    }
    if let Some(series) = detect_series(source) {
        return series.value_at(offset);
    }
    let len = source.len() as i64;
    let index = offset.rem_euclid(len) as usize;
    source[index].clone()
}
