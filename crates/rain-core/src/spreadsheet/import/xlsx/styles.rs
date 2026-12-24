use std::collections::HashSet;

use ironcalc_base::number_format::get_num_fmt;
use ironcalc_base::types::NumFmt;

use super::super::super::{Alignment, CellFormat, ColorChoice};
use super::super::xml::XmlNode;
use super::super::{ImportError, ImportReport, NoticeKind};
use super::theme::{
    ThemeColors, format_hex, is_automatic_text_color, is_no_fill_color, nearest_named_color,
    parse_hex,
};
use super::{report_changed_once, report_dropped_once};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormatKind {
    General,
    Number,
    Date,
    Time,
    Duration,
}

#[derive(Clone, Debug)]
enum ColorSpec {
    Rgb(u8, u8, u8),
    Indexed(i32),
    Theme(i32, f64),
}

#[derive(Clone, Debug, Default)]
struct FontDef {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    color: Option<ColorSpec>,
    size: Option<f64>,
    name: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct FillDef {
    color: Option<ColorSpec>,
    pattern: Option<String>,
    gradient: bool,
}

#[derive(Clone, Debug, Default)]
struct AlignmentDef {
    horizontal: Option<String>,
    vertical: Option<String>,
    wrap_text: bool,
    text_rotation: Option<i32>,
}

#[derive(Clone, Debug, Default)]
struct XfDef {
    num_fmt_id: i32,
    font_id: i32,
    fill_id: i32,
    border_id: i32,
    alignment: Option<AlignmentDef>,
    protection: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Styles {
    num_fmts: Vec<NumFmt>,
    fonts: Vec<FontDef>,
    fills: Vec<FillDef>,
    xfs: Vec<XfDef>,
    border_count: Vec<bool>,
    indexed_colors: Option<Vec<(u8, u8, u8)>>,
    theme: ThemeColors,
}

impl Default for Styles {
    fn default() -> Self {
        Self {
            num_fmts: Vec::new(),
            fonts: vec![FontDef::default()],
            fills: vec![FillDef::default(), FillDef::default()],
            xfs: vec![XfDef::default()],
            border_count: vec![false],
            indexed_colors: None,
            theme: ThemeColors::default(),
        }
    }
}

pub(crate) fn parse_styles(root: &XmlNode, theme: ThemeColors) -> Result<Styles, ImportError> {
    let mut styles = Styles {
        theme,
        ..Styles::default()
    };

    if let Some(colors) = root.child("colors")
        && let Some(indexed) = colors.child("indexedColors")
    {
        let mut palette = Vec::new();
        for entry in indexed.children_named("rgbColor") {
            if let Some(raw) = entry.attr("rgb") {
                if raw.chars().count() > 64 {
                    return Err(ImportError::new("styles.xml colour value is too long"));
                }
                palette.push(parse_hex(raw).unwrap_or((0, 0, 0)));
            } else {
                palette.push((0, 0, 0));
            }
        }
        if !palette.is_empty() {
            styles.indexed_colors = Some(palette);
        }
    }

    if let Some(num_fmts) = root.child("numFmts") {
        for fmt in num_fmts.children_named("numFmt") {
            let id = fmt
                .attr("numFmtId")
                .and_then(|value| value.trim().parse::<i32>().ok())
                .unwrap_or(0);
            if let Some(code) = fmt.attr("formatCode") {
                if code.chars().count() > 4096 {
                    return Err(ImportError::new("styles.xml number format is too long"));
                }
                if !code.is_empty() {
                    styles.num_fmts.push(NumFmt {
                        num_fmt_id: id,
                        format_code: code.to_owned(),
                    });
                }
            }
        }
    }

    if let Some(fonts) = root.child("fonts") {
        styles.fonts.clear();
        for font in fonts.children_named("font") {
            styles.fonts.push(parse_font(font));
        }
    }
    if styles.fonts.is_empty() {
        styles.fonts.push(FontDef::default());
    }

    if let Some(fills) = root.child("fills") {
        styles.fills.clear();
        for fill in fills.children_named("fill") {
            styles.fills.push(parse_fill(fill));
        }
    }
    if styles.fills.is_empty() {
        styles.fills = vec![FillDef::default(), FillDef::default()];
    }

    if let Some(borders) = root.child("borders") {
        styles.border_count.clear();
        for border in borders.children_named("border") {
            let mut has_border = false;
            for side in ["left", "right", "top", "bottom", "diagonal", "start", "end"] {
                if let Some(edge) = border.child(side)
                    && let Some(style) = edge.attr("style")
                    && style != "none"
                {
                    has_border = true;
                }
            }
            styles.border_count.push(has_border);
        }
    }

    if let Some(cell_xfs) = root.child("cellXfs") {
        styles.xfs.clear();
        for xf in cell_xfs.children_named("xf") {
            styles.xfs.push(parse_xf(xf));
        }
    }
    if styles.xfs.is_empty() {
        styles.xfs.push(XfDef::default());
    }
    Ok(styles)
}

fn parse_bool_child(node: &XmlNode) -> bool {
    !matches!(
        node.attr("val"),
        Some("0" | "false" | "False" | "FALSE" | "none" | "None" | "NONE")
    )
}

fn parse_font(font: &XmlNode) -> FontDef {
    let mut def = FontDef::default();
    for child in font.children() {
        match child.tag_name() {
            "b" => def.bold = parse_bool_child(child),
            "i" => def.italic = parse_bool_child(child),
            "u" => def.underline = parse_bool_child(child),
            "strike" => def.strike = parse_bool_child(child),
            "sz" => {
                def.size = child.attr("val").and_then(|v| v.trim().parse::<f64>().ok());
            }
            "name" => def.name = child.attr("val").map(str::to_owned),
            "color" => def.color = parse_color(child),
            _ => {}
        }
    }
    def
}

fn parse_fill(fill: &XmlNode) -> FillDef {
    let mut def = FillDef::default();
    if fill.child("gradientFill").is_some() {
        def.gradient = true;
    }
    if let Some(pattern) = fill.child("patternFill") {
        def.pattern = pattern.attr("patternType").map(str::to_owned);
        let fg = pattern.child("fgColor").and_then(parse_color);
        let bg = pattern.child("bgColor").and_then(parse_color);
        def.color = fg.or(bg);
    }
    def
}

fn parse_xf(xf: &XmlNode) -> XfDef {
    let get_i32 = |name: &str| {
        xf.attr(name)
            .and_then(|value| value.trim().parse::<i32>().ok())
            .unwrap_or(0)
    };
    let mut def = XfDef {
        num_fmt_id: get_i32("numFmtId"),
        font_id: get_i32("fontId"),
        fill_id: get_i32("fillId"),
        border_id: get_i32("borderId"),
        alignment: None,
        protection: false,
    };
    if let Some(alignment) = xf.child("alignment") {
        def.alignment = Some(AlignmentDef {
            horizontal: alignment.attr("horizontal").map(str::to_owned),
            vertical: alignment.attr("vertical").map(str::to_owned),
            wrap_text: alignment
                .attr("wrapText")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
            text_rotation: alignment
                .attr("textRotation")
                .and_then(|v| v.trim().parse::<i32>().ok())
                .filter(|v| *v != 0),
        });
    }
    if let Some(protection) = xf.child("protection") {
        let locked = protection
            .attr("locked")
            .is_none_or(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let hidden = protection
            .attr("hidden")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if !locked || hidden {
            def.protection = true;
        }
    }
    def
}

fn parse_color(node: &XmlNode) -> Option<ColorSpec> {
    if let Some(rgb) = node.attr("rgb") {
        return parse_hex(rgb).map(|(r, g, b)| ColorSpec::Rgb(r, g, b));
    }
    if let Some(indexed) = node.attr("indexed") {
        let index = indexed.trim().parse::<i32>().ok()?;
        if (0..=63).contains(&index) {
            return Some(ColorSpec::Indexed(index));
        }
        return None;
    }
    if let Some(theme) = node.attr("theme") {
        let index = theme.trim().parse::<i32>().ok()?;
        if !(0..=11).contains(&index) {
            return None;
        }
        let tint = node
            .attr("tint")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        return Some(ColorSpec::Theme(index, tint));
    }
    if node.attr("auto").is_some() {
        return None;
    }
    None
}

impl Styles {
    fn resolve_color(&self, spec: &ColorSpec) -> Option<(u8, u8, u8)> {
        match spec {
            ColorSpec::Rgb(r, g, b) => Some((*r, *g, *b)),
            ColorSpec::Indexed(index) => {
                let index = usize::try_from(*index).ok()?;
                if let Some(palette) = &self.indexed_colors
                    && let Some(rgb) = palette.get(index)
                {
                    return Some(*rgb);
                }
                let hex = ironcalc_base::colors::get_indexed_color(index as i32);
                parse_hex(&hex)
            }
            ColorSpec::Theme(index, tint) => self.theme.resolve(*index, *tint),
        }
    }

    pub(crate) fn number_format_code(&self, xf_id: i32) -> String {
        let Some(xf) = self.xfs.get(xf_id.max(0) as usize) else {
            return "general".to_owned();
        };
        get_num_fmt(xf.num_fmt_id, &self.num_fmts)
    }

    pub(crate) fn format_kind(&self, xf_id: i32) -> FormatKind {
        classify_format(&self.number_format_code(xf_id))
    }

    /// Builds a complete format rule for an xf, reporting style features that
    /// Rain cannot store. The location is the rule target or cell address.
    pub(crate) fn build_format(
        &self,
        xf_id: i32,
        report: &mut ImportReport,
        seen: &mut HashSet<String>,
        location: &str,
    ) -> CellFormat {
        let xf = self
            .xfs
            .get(xf_id.max(0) as usize)
            .cloned()
            .unwrap_or_default();
        let font = self
            .fonts
            .get(xf.font_id.max(0) as usize)
            .cloned()
            .unwrap_or_default();
        let fill = self
            .fills
            .get(xf.fill_id.max(0) as usize)
            .cloned()
            .unwrap_or_default();

        if font.size.is_some_and(|size| (size - 11.0).abs() > 0.01) {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                format!(
                    "font size {} is not kept",
                    format_float(font.size.unwrap_or(11.0))
                ),
            );
        }
        if let Some(name) = &font.name
            && !matches!(name.as_str(), "Calibri" | "Aptos" | "Inter")
        {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                format!("font family {name} is not kept"),
            );
        }

        let text_choice = if let Some(spec) = &font.color {
            if let Some(rgb) = self.resolve_color(spec) {
                if is_automatic_text_color(rgb) {
                    None
                } else {
                    let named = nearest_named_color(rgb);
                    report_changed_once(
                        report,
                        seen,
                        NoticeKind::Color,
                        location,
                        format!("text {} -> {}", format_hex(rgb), named.as_str()),
                    );
                    Some(ColorChoice::Named(named))
                }
            } else {
                None
            }
        } else {
            None
        };

        let fill_choice = if fill.gradient {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                "gradient fill is not kept",
            );
            None
        } else if let Some(spec) = &fill.color {
            if let Some(rgb) = self.resolve_color(spec) {
                if is_no_fill_color(rgb) {
                    None
                } else {
                    let named = nearest_named_color(rgb);
                    report_changed_once(
                        report,
                        seen,
                        NoticeKind::Color,
                        location,
                        format!("fill {} -> {}", format_hex(rgb), named.as_str()),
                    );
                    Some(ColorChoice::Named(named))
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(pattern) = &fill.pattern
            && !matches!(pattern.as_str(), "none" | "gray125" | "solid" | "")
        {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                format!("pattern fill {pattern} is not kept"),
            );
        }
        let align = match xf.alignment.as_ref().and_then(|a| a.horizontal.as_deref()) {
            Some("left") => Some(Alignment::Left),
            Some("center" | "centerContinuous") => Some(Alignment::Center),
            Some("right") => Some(Alignment::Right),
            Some(other) if other != "general" => {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::Style,
                    location,
                    format!("horizontal alignment {other} is mapped to automatic"),
                );
                None
            }
            _ => None,
        };
        if let Some(alignment) = &xf.alignment {
            if alignment.wrap_text {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::Style,
                    location,
                    "wrapped text is not kept",
                );
            }
            if let Some(vertical) = &alignment.vertical
                && vertical != "bottom"
            {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::Style,
                    location,
                    format!("vertical alignment {vertical} is not kept"),
                );
            }
            if alignment.text_rotation.is_some() {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::Style,
                    location,
                    "rotated text is not kept",
                );
            }
        }
        if self
            .border_count
            .get(xf.border_id.max(0) as usize)
            .copied()
            .unwrap_or(false)
        {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                "cell borders are not kept",
            );
        }
        if xf.protection {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Style,
                location,
                "cell protection is not kept",
            );
        }

        let code = self.number_format_code(xf_id);
        let number_format = if code.is_empty() || code.eq_ignore_ascii_case("general") {
            None
        } else {
            Some(code)
        };

        CellFormat {
            bold: if font.bold { Some(true) } else { None },
            italic: if font.italic { Some(true) } else { None },
            underline: if font.underline { Some(true) } else { None },
            strike: if font.strike { Some(true) } else { None },
            align,
            text: text_choice,
            fill: fill_choice,
            number_format,
        }
    }
}

fn format_float(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value}")
    }
}

pub(crate) fn classify_format(code: &str) -> FormatKind {
    if code.trim().is_empty() || code.eq_ignore_ascii_case("general") {
        return FormatKind::General;
    }
    let chars: Vec<char> = code.chars().collect();
    let mut index = 0usize;
    let mut has_date = false;
    let mut has_time = false;
    let mut has_month = false;
    let mut elapsed = false;
    let lower = code.to_ascii_lowercase();
    if lower.contains("am/pm") || lower.contains("a/p") {
        has_time = true;
    }
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '"' => {
                index += 1;
                while index < chars.len() {
                    if chars[index] == '"' {
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            '\\' | '_' | '*' => {
                index += 2;
            }
            '[' => {
                let start = index + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != ']' {
                    end += 1;
                }
                let inner: String = chars[start..end].iter().collect();
                let inner_lower = inner.to_ascii_lowercase();
                if !inner_lower.is_empty()
                    && inner_lower.chars().all(|c| matches!(c, 'h' | 'm' | 's'))
                {
                    elapsed = true;
                }
                index = (end + 1).min(chars.len());
            }
            other => {
                match other.to_ascii_lowercase() {
                    'y' | 'd' => has_date = true,
                    'h' | 's' => has_time = true,
                    'm' => has_month = true,
                    _ => {}
                }
                index += 1;
            }
        }
    }
    if has_date {
        FormatKind::Date
    } else if elapsed {
        FormatKind::Duration
    } else if has_time {
        FormatKind::Time
    } else if has_month {
        FormatKind::Date
    } else {
        FormatKind::Number
    }
}
