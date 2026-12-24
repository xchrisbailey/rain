//! Regional date order and number/date parsing for typed cell text.

use chrono::NaiveDate;
use rain_core::{CellValue, parse_typed_cell, typed_cell_text};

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

/// Formats a stored cell value for editing in the given region.
///
/// The result reads back as the same value through normalize_cell_text.
#[must_use]
pub fn display_cell_text(value: &CellValue, region: &SheetRegion) -> String {
    match value {
        CellValue::Text(text) => {
            let normalized = normalize_cell_text(text, region);
            if parse_typed_cell(&normalized).as_ref() == Some(value) {
                text.clone()
            } else {
                format!("'{text}")
            }
        }
        CellValue::Number(number) => {
            let base = typed_cell_text(value);
            if region.decimal == DecimalMark::Comma && base.contains('.') {
                let candidate = base.replace('.', ",");
                if parse_typed_cell(&normalize_cell_text(&candidate, region)).as_ref()
                    == Some(value)
                {
                    return candidate;
                }
            }
            if parse_typed_cell(&normalize_cell_text(&base, region)).as_ref() == Some(value) {
                base
            } else {
                // Fall back to an escaped literal only when the value cannot round-trip.
                typed_cell_text(&CellValue::Number(*number))
            }
        }
        CellValue::Bool(_) | CellValue::Date(_) | CellValue::Formula(_) => typed_cell_text(value),
    }
}

/// Formats a stored cell value for editing, including percent cells shown as Excel does.
///
/// A percent-formatted number moves its decimal point two places right in text and
/// gains a percent sign, so 0.05 opens as 5% and 0.011 as 1.1%.
#[must_use]
pub fn display_cell_text_for_format(
    value: &CellValue,
    region: &SheetRegion,
    number_format: Option<&str>,
) -> String {
    if let CellValue::Number(_) = value
        && number_format.is_some_and(|format| format.contains('%'))
    {
        let base = display_cell_text(value, region);
        let mark = match region.decimal {
            DecimalMark::Dot => '.',
            DecimalMark::Comma => ',',
        };
        if let Some(moved) = rain_core::move_decimal_point(&base, 2, mark) {
            return format!("{moved}%");
        }
    }
    display_cell_text(value, region)
}

pub(crate) fn parse_edit_cell_text(
    raw: &str,
    region: &SheetRegion,
    percent_cell: bool,
) -> (String, Option<CellValue>, bool) {
    if raw.is_empty() {
        return (String::new(), None, false);
    }
    if raw.starts_with('=') || raw.starts_with('\'') {
        let normalized = normalize_cell_text(raw, region);
        let value = parse_typed_cell(&normalized);
        return (normalized, value, false);
    }
    if let Some(body) = raw.strip_suffix('%')
        && !body.is_empty()
    {
        let normalized_body = normalize_cell_text(body, region);
        if matches!(
            parse_typed_cell(&normalized_body),
            Some(CellValue::Number(_))
        ) {
            let percent_text = format!("{normalized_body}%");
            if let Some(CellValue::Number(number)) = parse_typed_cell(&percent_text) {
                let value = CellValue::Number(number);
                return (typed_cell_text(&value), Some(value), true);
            }
        }
        let normalized = normalize_cell_text(raw, region);
        let value = parse_typed_cell(&normalized);
        return (normalized, value, false);
    }
    let normalized = normalize_cell_text(raw, region);
    if percent_cell && matches!(parse_typed_cell(&normalized), Some(CellValue::Number(_))) {
        let percent_text = format!("{normalized}%");
        if let Some(CellValue::Number(number)) = parse_typed_cell(&percent_text) {
            let value = CellValue::Number(number);
            return (typed_cell_text(&value), Some(value), false);
        }
    }
    let value = parse_typed_cell(&normalized);
    (normalized, value, false)
}

fn parse_regional_date(raw: &str, region: &SheetRegion) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != raw.len() || trimmed.is_empty() {
        return None;
    }
    if let Some(date) = parse_numeric_date(trimmed, region) {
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

fn parse_numeric_date(raw: &str, region: &SheetRegion) -> Option<String> {
    let sep = raw.chars().find(|c| matches!(c, '/' | '.' | '-'))?;
    if !matches!(sep, '/' | '.' | '-') {
        return None;
    }
    // A dot is a decimal mark in dot-decimal locales such as en_US, where 1.2.26 is text.
    // Locales that use a comma decimal also write dates with dots (24.12.2026).
    if sep == '.' && region.decimal != DecimalMark::Comma {
        return None;
    }
    let order = region.date_order;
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
