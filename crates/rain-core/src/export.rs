//! Standalone Page export: self-contained HTML5 and pure-Rust PDF 1.4.
//!
//! Both formats are deterministic and dependency-free so the CLI, server and desktop
//! app can export a Page on any platform without shelling out or embedding fonts.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::domain::{Block, BlockKind, Frontmatter, Page};

/// Output format for exporting a single Page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageExportFormat {
    /// Standalone self-contained HTML5 document.
    Html,
    /// Pure-Rust PDF 1.4 document.
    Pdf,
}

impl PageExportFormat {
    /// Lowercase format name used by CLI output and file extensions.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
        }
    }

    /// Default file extension without the dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        self.as_str()
    }

    /// Parses a format name or output extension (for example `"html"` or `".pdf"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let cleaned = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        match cleaned.as_str() {
            "html" | "htm" => Some(Self::Html),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }
}

/// Options controlling Page export output.
#[derive(Clone, Debug, Default)]
pub struct PageExportOptions {
    /// Include a subtle frontmatter/properties table when the Page has frontmatter.
    pub include_frontmatter: bool,
}

/// Escapes text for safe inclusion in HTML text and attribute positions.
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Returns a safe URL for an href/src attribute, or `None` for unsafe schemes.
///
/// Only `http://`, `https://` and relative vault paths (including fragments)
/// are allowed. Schemes such as `javascript:`, `data:` or `file:` are rejected.
fn sanitize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.starts_with("//") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(trimmed.to_owned());
    }
    let bytes = trimmed.as_bytes();
    let mut scheme_end = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            scheme_end = Some(idx);
            break;
        }
        if matches!(b, b'/' | b'?' | b'#') {
            break;
        }
    }
    if let Some(end) = scheme_end {
        let scheme = &trimmed[..end];
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
    }
    Some(trimmed.to_owned())
}

/// Renders inline Markdown into safe HTML.
fn render_inline(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    render_inline_into(input, &mut out);
    out
}

fn push_escaped_char(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        other => out.push(other),
    }
}

fn find_closing<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    haystack.find(needle).map(|idx| &haystack[..idx])
}

fn render_inline_into(input: &str, out: &mut String) {
    let mut i = 0usize;
    while i < input.len() {
        let rest = &input[i..];
        let bytes = rest.as_bytes();

        if bytes[0] == b'`'
            && let Some(inner) = find_closing(&rest[1..], "`")
        {
            out.push_str("<code>");
            out.push_str(&escape_html(inner));
            out.push_str("</code>");
            i += 1 + inner.len() + 1;
            continue;
        }

        if let Some(after_open) = rest.strip_prefix("[[")
            && let Some(end) = after_open.find("]]")
        {
            let inner = &after_open[..end];
            if !inner.is_empty() && !inner.contains('[') && !inner.contains(']') {
                let (target, alias) = match inner.split_once('|') {
                    Some((target, alias)) => (target.trim(), Some(alias.trim())),
                    None => (inner.trim(), None),
                };
                let label = alias.filter(|value| !value.is_empty()).unwrap_or(target);
                out.push_str("<span class=\"wikilink\">");
                out.push_str(&escape_html(label));
                out.push_str("</span>");
                i += 2 + end + 2;
                continue;
            }
        }

        if bytes[0] == b'['
            && let Some(close_label) = rest[1..].find(']')
        {
            let label_end = 1 + close_label;
            if rest.as_bytes().get(label_end + 1) == Some(&b'(')
                && let Some(close_url) = rest[label_end + 2..].find(')')
            {
                let label = &rest[1..label_end];
                let url_raw = &rest[label_end + 2..label_end + 2 + close_url];
                match sanitize_url(url_raw) {
                    Some(url) => {
                        out.push_str("<a href=\"");
                        out.push_str(&escape_html(&url));
                        out.push_str("\" rel=\"noopener noreferrer\">");
                        render_inline_into(label, out);
                        out.push_str("</a>");
                    }
                    None => {
                        out.push_str("<span class=\"unsafe-link\">");
                        render_inline_into(label, out);
                        out.push_str("</span>");
                    }
                }
                i += label_end + 2 + close_url + 1;
                continue;
            }
        }

        if let Some(after_strike) = rest.strip_prefix("~~")
            && let Some(inner) = find_closing(after_strike, "~~")
            && !inner.is_empty()
        {
            out.push_str("<del>");
            render_inline_into(inner, out);
            out.push_str("</del>");
            i += 2 + inner.len() + 2;
            continue;
        }

        if let Some(after_bold) = rest.strip_prefix("**")
            && let Some(inner) = find_closing(after_bold, "**")
            && !inner.is_empty()
        {
            out.push_str("<strong>");
            render_inline_into(inner, out);
            out.push_str("</strong>");
            i += 2 + inner.len() + 2;
            continue;
        }

        if bytes[0] == b'*'
            && let Some(inner) = find_closing(&rest[1..], "*")
            && !inner.is_empty()
        {
            out.push_str("<em>");
            render_inline_into(inner, out);
            out.push_str("</em>");
            i += 1 + inner.len() + 1;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '\n' {
            out.push_str("<br>");
        } else {
            push_escaped_char(out, ch);
        }
        i += ch.len_utf8();
    }
}

/// Parsed GFM pipe table used by both HTML and PDF export.
struct ParsedTable {
    header: Vec<String>,
    alignments: Vec<TableAlign>,
    rows: Vec<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            chars.next();
        } else if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

fn parse_alignment(cell: &str) -> TableAlign {
    let trimmed = cell.trim();
    let left = trimmed.starts_with(':');
    let right = trimmed.ends_with(':');
    match (left, right) {
        (true, true) => TableAlign::Center,
        (true, false) => TableAlign::Left,
        (false, true) => TableAlign::Right,
        (false, false) => TableAlign::None,
    }
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let trimmed = cell.trim();
            let core = trimmed.trim_start_matches(':').trim_end_matches(':');
            !core.is_empty() && core.chars().all(|ch| ch == '-')
        })
}

fn parse_table(body: &str) -> Option<ParsedTable> {
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    let header_line = lines.next()?;
    let header = split_table_row(header_line);
    let mut alignments = vec![TableAlign::None; header.len()];
    let mut rows = Vec::new();
    for line in lines {
        let cells = split_table_row(line);
        if rows.is_empty() && is_separator_row(&cells) && !header.is_empty() {
            for (idx, cell) in cells.iter().enumerate() {
                if let Some(slot) = alignments.get_mut(idx) {
                    *slot = parse_alignment(cell);
                }
            }
            continue;
        }
        rows.push(cells);
    }
    Some(ParsedTable {
        header,
        alignments,
        rows,
    })
}

fn render_table_html(body: &str) -> String {
    let Some(table) = parse_table(body) else {
        return "<pre><code></code></pre>".to_owned();
    };
    let mut out = String::new();
    out.push_str("<table><thead><tr>");
    for (idx, cell) in table.header.iter().enumerate() {
        out.push_str("<th");
        if let Some(align) = table.alignments.get(idx)
            && *align != TableAlign::None
        {
            out.push_str(&table_align_attr(*align));
        }
        out.push('>');
        out.push_str(&render_inline(cell));
        out.push_str("</th>");
    }
    out.push_str("</tr></thead><tbody>");
    for row in &table.rows {
        out.push_str("<tr>");
        for idx in 0..table.header.len().max(row.len()) {
            let cell = row.get(idx).map(String::as_str).unwrap_or("");
            out.push_str("<td");
            if let Some(align) = table.alignments.get(idx)
                && *align != TableAlign::None
            {
                out.push_str(&table_align_attr(*align));
            }
            out.push('>');
            out.push_str(&render_inline(cell));
            out.push_str("</td>");
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

fn table_align_attr(align: TableAlign) -> String {
    match align {
        TableAlign::None => String::new(),
        TableAlign::Left => " style=\"text-align:left\"".to_owned(),
        TableAlign::Center => " style=\"text-align:center\"".to_owned(),
        TableAlign::Right => " style=\"text-align:right\"".to_owned(),
    }
}

fn render_block_html(block: &Block, out: &mut String) {
    let indent_class = if block.indent > 0 {
        format!(" class=\"indent-{}\"", block.indent.min(6))
    } else {
        String::new()
    };
    match &block.kind {
        BlockKind::Paragraph { text } => {
            let _ = writeln!(out, "<p{indent_class}>{}</p>", render_inline(text));
        }
        BlockKind::Heading { level, text } => {
            let level = (*level).clamp(1, 6);
            let _ = writeln!(
                out,
                "<h{level}{indent_class}>{}</h{level}>",
                render_inline(text)
            );
        }
        BlockKind::Todo { checked, text } => {
            let checked_attr = if *checked { " checked" } else { "" };
            let state_class = if *checked { "checked" } else { "open" };
            let _ = writeln!(
                out,
                "<ul class=\"todo-list\"><li class=\"todo-item {state_class}\"><input type=\"checkbox\" disabled{checked_attr}> {}</li></ul>",
                render_inline(text)
            );
        }
        BlockKind::Bullet { text } => {
            let _ = writeln!(out, "<ul><li>{}</li></ul>", render_inline(text));
        }
        BlockKind::Numbered { text, .. } => {
            let _ = writeln!(out, "<ol><li>{}</li></ol>", render_inline(text));
        }
        BlockKind::Quote { text } => {
            let rendered: Vec<String> = text.lines().map(render_inline).collect();
            let joined = rendered.join("<br>");
            let _ = writeln!(out, "<blockquote><p>{joined}</p></blockquote>");
        }
        BlockKind::Code { language, code } => {
            let rendered_mermaid = language
                .as_deref()
                .filter(|lang| lang.trim().eq_ignore_ascii_case("mermaid"))
                .and_then(|_| crate::mermaid_svg::render_mermaid_svg(code));
            if let Some(svg) = rendered_mermaid {
                let _ = writeln!(out, "<figure class=\"mermaid-diagram\">{svg}</figure>");
            } else {
                match language.as_deref().filter(|lang| !lang.trim().is_empty()) {
                    Some(lang) => {
                        let _ = writeln!(
                            out,
                            "<pre><code class=\"language-{}\">{}</code></pre>",
                            escape_html(lang.trim()),
                            escape_html(code)
                        );
                    }
                    None => {
                        let _ = writeln!(out, "<pre><code>{}</code></pre>", escape_html(code));
                    }
                }
            }
        }
        BlockKind::Divider => {
            out.push_str("<hr>\n");
        }
        BlockKind::Image { alt, url } => {
            out.push_str("<figure>");
            match sanitize_url(url) {
                Some(safe) => {
                    let _ = write!(
                        out,
                        "<img src=\"{}\" alt=\"{}\">",
                        escape_html(&safe),
                        escape_html(alt)
                    );
                }
                None => {
                    let _ = write!(
                        out,
                        "<span class=\"blocked-image\">{}</span>",
                        escape_html(alt)
                    );
                }
            }
            if !alt.trim().is_empty() {
                let _ = write!(out, "<figcaption>{}</figcaption>", escape_html(alt));
            }
            out.push_str("</figure>\n");
        }
        BlockKind::RawExtension { kind, body } => {
            if kind == "table" {
                let _ = writeln!(out, "{}", render_table_html(body));
            } else {
                let _ = writeln!(out, "<pre><code>{}</code></pre>", escape_html(body));
            }
        }
    }
}

fn frontmatter_properties(frontmatter: &Frontmatter) -> Vec<(String, String)> {
    let mut props = Vec::new();
    if let Some(title) = &frontmatter.title
        && !title.trim().is_empty()
    {
        props.push(("title".to_owned(), title.clone()));
    }
    if let Some(id) = &frontmatter.id
        && !id.trim().is_empty()
    {
        props.push(("id".to_owned(), id.clone()));
    }
    if let Some(created) = &frontmatter.created
        && !created.trim().is_empty()
    {
        props.push(("created".to_owned(), created.clone()));
    }
    if let Some(updated) = &frontmatter.updated
        && !updated.trim().is_empty()
    {
        props.push(("updated".to_owned(), updated.clone()));
    }
    for (key, value) in &frontmatter.extra {
        props.push((key.clone(), value.clone()));
    }
    props
}

/// Renders a Page as a standalone, print-friendly HTML5 document.
#[must_use]
pub fn export_page_html(page: &Page, options: &PageExportOptions) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    let _ = writeln!(out, "<title>{}</title>", escape_html(&page.title));
    out.push_str("<style>\n");
    out.push_str(
        ":root{color-scheme:light dark}\n\
         *{box-sizing:border-box}\n\
         body{margin:0;background:#fff;color:#1f2328;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif;font-size:16px;line-height:1.7}\n\
         main.page{max-width:680px;margin:0 auto;padding:48px 32px 72px}\n\
         h1,h2,h3,h4,h5,h6{line-height:1.25;margin:1.8em 0 .55em;font-weight:650}\n\
         h2{margin-top:1.5em}\n\
         main.page > h1:first-child{margin-top:0}\n\
         h1{font-size:2rem}h2{font-size:1.55rem}h3{font-size:1.28rem}h4{font-size:1.1rem}h5{font-size:1rem}h6{font-size:.9rem;text-transform:uppercase;letter-spacing:.04em}\n\
         p{margin:.45em 0 .95em}\n\
         a{color:#0b63ce;text-decoration:none}a:hover{text-decoration:underline}\n\
         code{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.9em;background:#f3f4f6;padding:.12em .35em;border-radius:4px}\n\
         pre{background:#f6f8fa;border:1px solid #e5e7eb;border-radius:8px;padding:14px 16px;overflow:auto}\n\
         pre code{background:transparent;padding:0;font-size:.88em}\n\
         figure.mermaid-diagram{margin:1.2em 0;padding:14px;background:#f6f8fa;border:1px solid #e5e7eb;border-radius:8px;overflow:auto;text-align:center}\n\
         figure.mermaid-diagram svg{max-width:100%;height:auto}\n\
         blockquote{margin:1.1em 0;padding:.55em 1em;border-left:3px solid #d0d7de;color:#57606a;font-style:italic}\n\
         ul,ol{margin:.35em 0 .95em;padding-left:1.6em}\n\
         li{margin:.15em 0}\n\
         ul.todo-list{list-style:none;padding-left:.2em}\n\
         li.todo-item{display:flex;gap:.55em;align-items:baseline;margin:.2em 0}\n\
         li.todo-item.checked{color:#57606a;text-decoration:line-through}\n\
         hr{border:0;border-top:1px solid #d8dee4;margin:1.5em 0}\n\
         figure{margin:1.2em 0;text-align:center}\n\
         figure img{max-width:100%;height:auto;border-radius:6px}\n\
         figcaption{margin-top:.45em;color:#57606a;font-size:.88em}\n\
         table{border-collapse:collapse;width:100%;margin:1em 0;font-size:.94em}\n\
         th,td{border:1px solid #d0d7de;padding:6px 10px;text-align:left;vertical-align:top}\n\
         thead th{background:#f6f8fa;font-weight:650}\n\
         table.properties{font-size:.86em;color:#57606a;margin:0 0 1.6em}\n\
         table.properties th{width:11em;background:#fafbfc;font-weight:600;text-align:left}\n\
         .wikilink{color:#0b63ce;border-bottom:1px dotted #0b63ce}\n\
         .indent-1{margin-left:1.2em}.indent-2{margin-left:2.4em}.indent-3{margin-left:3.6em}.indent-4{margin-left:4.8em}.indent-5{margin-left:6em}.indent-6{margin-left:7.2em}\n\
         @media print{body{background:#fff;color:#000}main.page{max-width:none;padding:0}pre,blockquote,table{break-inside:avoid}}\n",
    );
    out.push_str("</style>\n</head>\n<body>\n<main class=\"page\">\n");
    let _ = writeln!(out, "<h1>{}</h1>", escape_html(&page.title));

    if options.include_frontmatter && !page.frontmatter.is_empty() {
        let props = frontmatter_properties(&page.frontmatter);
        if !props.is_empty() {
            out.push_str("<section class=\"frontmatter\">\n<table class=\"properties\"><tbody>\n");
            for (key, value) in props {
                let _ = writeln!(
                    out,
                    "<tr><th>{}</th><td>{}</td></tr>",
                    escape_html(&key),
                    escape_html(&value)
                );
            }
            out.push_str("</tbody></table>\n</section>\n");
        }
    }

    for block in &page.blocks {
        render_block_html(block, &mut out);
    }
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

// ---------------------------------------------------------------------------
// Pure-Rust PDF 1.4 writer
// ---------------------------------------------------------------------------

const PAGE_WIDTH: f32 = 612.0;
const PAGE_HEIGHT: f32 = 792.0;
const MARGIN: f32 = 54.0;
const CONTENT_WIDTH: f32 = PAGE_WIDTH - 2.0 * MARGIN;
const BOTTOM_MARGIN: f32 = 54.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PdfFont {
    Helvetica,
    HelveticaBold,
    Courier,
}

impl PdfFont {
    const fn resource(self) -> &'static str {
        match self {
            Self::Helvetica => "F1",
            Self::HelveticaBold => "F2",
            Self::Courier => "F3",
        }
    }

    const fn base_font(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::Courier => "Courier",
        }
    }
}

fn char_width_factor(ch: char) -> f32 {
    match ch {
        ' ' => 0.278,
        'i' | 'l' | 'I' | 'j' | '!' | '.' | ',' | ':' | ';' | '\'' | '|' => 0.278,
        'f' | 't' | 'r' | '(' | ')' | '[' | ']' => 0.333,
        'm' | 'w' | 'M' | 'W' => 0.833,
        'A'..='Z' => 0.667,
        '0'..='9' => 0.556,
        _ => 0.5,
    }
}

fn text_width(text: &str, font: PdfFont, size: f32) -> f32 {
    match font {
        PdfFont::Courier => text.chars().count() as f32 * size * 0.6,
        PdfFont::Helvetica => text
            .chars()
            .map(|ch| char_width_factor(ch) * size)
            .sum::<f32>(),
        PdfFont::HelveticaBold => text
            .chars()
            .map(|ch| char_width_factor(ch) * size * 1.06)
            .sum::<f32>(),
    }
}

fn wrap_text(text: &str, font: PdfFont, size: f32, max_width: f32) -> Vec<String> {
    let max_width = max_width.max(size);
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r').replace('\t', "    ");
        if line.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in line.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if text_width(&candidate, font, size) <= max_width {
                current = candidate;
            } else {
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
                if text_width(word, font, size) <= max_width {
                    current = word.to_owned();
                } else {
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        let next_width = text_width(&chunk, font, size)
                            + text_width(&ch.to_string(), font, size);
                        if !chunk.is_empty() && next_width > max_width {
                            lines.push(std::mem::take(&mut chunk));
                        }
                        chunk.push(ch);
                    }
                    current = chunk;
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn wrap_code_lines(code: &str, font: PdfFont, size: f32, max_width: f32) -> Vec<String> {
    let max_width = max_width.max(size);
    let mut lines = Vec::new();
    for raw_line in code.split('\n') {
        let line = raw_line.trim_end_matches('\r').replace('\t', "    ");
        if line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut chunk = String::new();
        for ch in line.chars() {
            let next_width =
                text_width(&chunk, font, size) + text_width(&ch.to_string(), font, size);
            if !chunk.is_empty() && next_width > max_width {
                lines.push(std::mem::take(&mut chunk));
            }
            chunk.push(ch);
        }
        if !chunk.is_empty() {
            lines.push(chunk);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn truncate_to_width(text: &str, font: PdfFont, size: f32, max_width: f32) -> String {
    if text_width(text, font, size) <= max_width {
        return text.to_owned();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let next = format!("{out}{ch}");
        if text_width(&next, font, size) > max_width - size * 0.6 {
            break;
        }
        out.push(ch);
    }
    out.push_str("...");
    out
}

/// Encodes Unicode text as WinAnsi bytes for standard PDF Type1 fonts.
fn encode_pdf_text(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let cp = ch as u32;
        let byte = match ch {
            '\n' | '\r' | '\t' => Some(b' '),
            ch if (0x20..=0x7E).contains(&(ch as u32)) => Some(ch as u8),
            '€' => Some(0x80),
            '‚' => Some(0x82),
            'ƒ' => Some(0x83),
            '„' => Some(0x84),
            '…' => Some(0x85),
            '†' => Some(0x86),
            '‡' => Some(0x87),
            'ˆ' => Some(0x88),
            '‰' => Some(0x89),
            'Š' => Some(0x8A),
            '‹' => Some(0x8B),
            'Œ' => Some(0x8C),
            'Ž' => Some(0x8E),
            '‘' => Some(0x91),
            '’' => Some(0x92),
            '“' => Some(0x93),
            '”' => Some(0x94),
            '•' => Some(0x95),
            '–' => Some(0x96),
            '—' => Some(0x97),
            '˜' => Some(0x98),
            '™' => Some(0x99),
            'š' => Some(0x9A),
            '›' => Some(0x9B),
            'œ' => Some(0x9C),
            'ž' => Some(0x9E),
            'Ÿ' => Some(0x9F),
            '\u{a0}'..='\u{ff}' => Some(cp as u8),
            '→' => Some(b'>'),
            '←' => Some(b'<'),
            '✓' | '✔' => Some(b'x'),
            _ => Some(b'?'),
        };
        if let Some(byte) = byte {
            out.push(byte);
        }
    }
    out
}

fn escape_pdf_string(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    for &byte in bytes {
        match byte {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'(' => out.extend_from_slice(b"\\("),
            b')' => out.extend_from_slice(b"\\)"),
            b'\r' | b'\n' => out.push(b' '),
            other => out.push(other),
        }
    }
    out
}

fn push_text(out: &mut Vec<u8>, font: PdfFont, size: f32, x: f32, y: f32, gray: f32, text: &str) {
    let mut prefix = String::new();
    let _ = write!(
        prefix,
        "{gray:.2} g\nBT /{} {size:.2} Tf 1 0 0 1 {x:.2} {y:.2} Tm (",
        font.resource()
    );
    out.extend_from_slice(prefix.as_bytes());
    let encoded = encode_pdf_text(text);
    out.extend_from_slice(&escape_pdf_string(&encoded));
    out.extend_from_slice(b") Tj ET\n");
}

fn push_hline(out: &mut Vec<u8>, x1: f32, y: f32, x2: f32, gray: f32, width: f32) {
    let mut cmd = String::new();
    let _ = write!(
        cmd,
        "{gray:.2} G\n{width:.2} w\n{x1:.2} {y:.2} m {x2:.2} {y:.2} l S\n0 G\n"
    );
    out.extend_from_slice(cmd.as_bytes());
}

fn push_rect_fill(out: &mut Vec<u8>, x: f32, bottom: f32, width: f32, height: f32, gray: f32) {
    let mut cmd = String::new();
    let _ = write!(
        cmd,
        "{gray:.2} g\n{x:.2} {bottom:.2} {width:.2} {height:.2} re f\n0 g\n"
    );
    out.extend_from_slice(cmd.as_bytes());
}

fn push_vline(out: &mut Vec<u8>, x: f32, top: f32, bottom: f32, gray: f32, width: f32) {
    let mut cmd = String::new();
    let _ = write!(
        cmd,
        "{gray:.2} G\n{width:.2} w\n{x:.2} {top:.2} m {x:.2} {bottom:.2} l S\n0 G\n"
    );
    out.extend_from_slice(cmd.as_bytes());
}

struct PdfLayout {
    title: String,
    pages: Vec<Vec<u8>>,
    current: Vec<u8>,
    y: f32,
    page_open: bool,
}

impl PdfLayout {
    fn new(title: String) -> Self {
        let mut layout = Self {
            title,
            pages: Vec::new(),
            current: Vec::new(),
            y: PAGE_HEIGHT - MARGIN,
            page_open: false,
        };
        layout.begin_page(true);
        layout
    }

    fn begin_page(&mut self, first: bool) {
        if self.page_open {
            self.pages.push(std::mem::take(&mut self.current));
        }
        self.page_open = true;
        self.y = PAGE_HEIGHT - MARGIN;
        if first {
            let lines = wrap_text(&self.title, PdfFont::HelveticaBold, 20.0, CONTENT_WIDTH);
            for line in lines {
                if self.y - 24.0 < BOTTOM_MARGIN {
                    self.begin_page(false);
                }
                push_text(
                    &mut self.current,
                    PdfFont::HelveticaBold,
                    20.0,
                    MARGIN,
                    self.y,
                    0.0,
                    &line,
                );
                self.y -= 25.0;
            }
            self.y -= 2.0;
            push_hline(
                &mut self.current,
                MARGIN,
                self.y + 4.0,
                PAGE_WIDTH - MARGIN,
                0.78,
                0.75,
            );
            self.y -= 12.0;
        } else {
            let header =
                truncate_to_width(&self.title, PdfFont::Helvetica, 9.0, CONTENT_WIDTH - 40.0);
            push_text(
                &mut self.current,
                PdfFont::Helvetica,
                9.0,
                MARGIN,
                PAGE_HEIGHT - 36.0,
                0.45,
                &header,
            );
            self.y = PAGE_HEIGHT - MARGIN - 4.0;
        }
    }

    fn ensure_height(&mut self, height: f32) {
        if self.y - height < BOTTOM_MARGIN {
            self.begin_page(false);
        }
    }

    fn render_paragraph_lines(
        &mut self,
        text: &str,
        font: PdfFont,
        size: f32,
        x: f32,
        available: f32,
        gray: f32,
    ) {
        let lines = wrap_text(text, font, size, available);
        let line_height = size * 1.38;
        for line in lines {
            self.ensure_height(line_height);
            if !line.is_empty() {
                push_text(&mut self.current, font, size, x, self.y, gray, &line);
            }
            self.y -= line_height;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_prefixed(
        &mut self,
        prefix: &str,
        text: &str,
        font: PdfFont,
        size: f32,
        x: f32,
        available: f32,
        gray: f32,
    ) {
        let prefix_width = text_width(prefix, font, size);
        let text_available = (available - prefix_width).max(size * 4.0);
        let lines = wrap_text(text, font, size, text_available);
        let line_height = size * 1.38;
        for (idx, line) in lines.into_iter().enumerate() {
            self.ensure_height(line_height);
            if idx == 0 {
                let combined = format!("{prefix}{line}");
                push_text(&mut self.current, font, size, x, self.y, gray, &combined);
            } else if !line.is_empty() {
                push_text(
                    &mut self.current,
                    font,
                    size,
                    x + prefix_width,
                    self.y,
                    gray,
                    &line,
                );
            }
            self.y -= line_height;
        }
    }

    fn render_quote(&mut self, text: &str, x: f32, available: f32) {
        let size = 11.0;
        let line_height = size * 1.42;
        let lines = wrap_text(text, PdfFont::Helvetica, size, available - 14.0);
        for line in lines {
            self.ensure_height(line_height);
            let top = self.y + size * 0.8;
            let bottom = self.y - line_height + 2.5;
            push_vline(&mut self.current, x + 2.0, top, bottom, 0.65, 1.5);
            if !line.is_empty() {
                push_text(
                    &mut self.current,
                    PdfFont::Helvetica,
                    size,
                    x + 14.0,
                    self.y,
                    0.2,
                    &line,
                );
            }
            self.y -= line_height;
        }
    }

    fn render_code(&mut self, code: &str) {
        let size = 8.5;
        let line_height = 11.0;
        let pad = 6.0;
        let x = MARGIN;
        let width = CONTENT_WIDTH;
        let lines = wrap_code_lines(code, PdfFont::Courier, size, width - pad * 2.0);
        let mut idx = 0usize;
        while idx < lines.len() {
            if self.y - (line_height + pad * 2.0) < BOTTOM_MARGIN {
                self.begin_page(false);
            }
            let available = self.y - BOTTOM_MARGIN - pad - size * 0.25;
            let max_lines = if available <= 0.0 {
                1
            } else {
                (available / line_height).floor() as usize + 1
            };
            let take = max_lines.max(1).min(lines.len() - idx);
            let first_baseline = self.y;
            let box_top = first_baseline + size * 0.8 + pad;
            let last_baseline = first_baseline - (take.saturating_sub(1) as f32) * line_height;
            let box_bottom = last_baseline - size * 0.25 - pad;
            let box_height = box_top - box_bottom;
            push_rect_fill(&mut self.current, x, box_bottom, width, box_height, 0.95);
            for line_idx in 0..take {
                let line = &lines[idx + line_idx];
                let baseline = first_baseline - line_idx as f32 * line_height;
                if !line.is_empty() {
                    push_text(
                        &mut self.current,
                        PdfFont::Courier,
                        size,
                        x + pad,
                        baseline,
                        0.08,
                        line,
                    );
                }
            }
            idx += take;
            self.y = box_bottom - 4.0;
        }
    }

    fn render_table(&mut self, body: &str) {
        let Some(table) = parse_table(body) else {
            return;
        };
        let size = 10.0;
        let join_cells = |cells: &[String]| -> String {
            let count = table.header.len().max(cells.len());
            let mut parts = Vec::with_capacity(count);
            for idx in 0..count {
                let raw = cells.get(idx).map(String::as_str).unwrap_or("");
                parts.push(crate::markdown::inline_to_plain(raw));
            }
            parts.join("  |  ")
        };
        let header_text = join_cells(&table.header);
        self.render_paragraph_lines(
            &header_text,
            PdfFont::HelveticaBold,
            size,
            MARGIN,
            CONTENT_WIDTH,
            0.0,
        );
        self.ensure_height(8.0);
        push_hline(
            &mut self.current,
            MARGIN,
            self.y + 3.0,
            PAGE_WIDTH - MARGIN,
            0.7,
            0.6,
        );
        self.y -= 8.0;
        for row in &table.rows {
            let row_text = join_cells(row);
            self.render_paragraph_lines(
                &row_text,
                PdfFont::Helvetica,
                size,
                MARGIN,
                CONTENT_WIDTH,
                0.12,
            );
            self.y -= 1.0;
        }
        self.y -= 4.0;
    }

    fn render_frontmatter(&mut self, frontmatter: &Frontmatter) {
        let props = frontmatter_properties(frontmatter);
        if props.is_empty() {
            return;
        }
        let size = 9.0;
        let line_height = size * 1.4;
        let key_width = 112.0;
        let value_x = MARGIN + key_width;
        let value_width = CONTENT_WIDTH - key_width;
        for (key, value) in props {
            let value_clean = value.replace(['\r', '\n'], " ");
            let lines = wrap_text(value_clean.trim(), PdfFont::Helvetica, size, value_width);
            for (idx, line) in lines.into_iter().enumerate() {
                self.ensure_height(line_height);
                if idx == 0 {
                    push_text(
                        &mut self.current,
                        PdfFont::HelveticaBold,
                        size,
                        MARGIN,
                        self.y,
                        0.25,
                        &key,
                    );
                }
                if !line.is_empty() {
                    push_text(
                        &mut self.current,
                        PdfFont::Helvetica,
                        size,
                        value_x,
                        self.y,
                        0.25,
                        &line,
                    );
                }
                self.y -= line_height;
            }
        }
        self.y -= 4.0;
        push_hline(
            &mut self.current,
            MARGIN,
            self.y + 4.0,
            PAGE_WIDTH - MARGIN,
            0.82,
            0.5,
        );
        self.y -= 10.0;
    }

    fn render_block(&mut self, block: &Block) {
        let indent = f32::from(block.indent) * 16.0;
        match &block.kind {
            BlockKind::Paragraph { text } => {
                let plain = crate::markdown::inline_to_plain(text);
                self.render_paragraph_lines(
                    &plain,
                    PdfFont::Helvetica,
                    11.0,
                    MARGIN + indent,
                    CONTENT_WIDTH - indent,
                    0.0,
                );
                self.y -= 4.0;
            }
            BlockKind::Heading { level, text } => {
                let level = (*level).clamp(1, 6);
                let size = match level {
                    1 => 20.0,
                    2 => 16.0,
                    3 => 13.5,
                    4 => 12.0,
                    5 => 11.0,
                    _ => 10.5,
                };
                self.y -= 6.0;
                let plain = crate::markdown::inline_to_plain(text);
                self.render_paragraph_lines(
                    &plain,
                    PdfFont::HelveticaBold,
                    size,
                    MARGIN,
                    CONTENT_WIDTH,
                    0.0,
                );
                self.y -= 4.0;
            }
            BlockKind::Todo { checked, text } => {
                let prefix = if *checked { "[x] " } else { "[ ] " };
                let plain = crate::markdown::inline_to_plain(text);
                self.render_prefixed(
                    prefix,
                    &plain,
                    PdfFont::Helvetica,
                    11.0,
                    MARGIN + indent,
                    CONTENT_WIDTH - indent,
                    if *checked { 0.3 } else { 0.0 },
                );
                self.y -= 2.0;
            }
            BlockKind::Bullet { text } => {
                let plain = crate::markdown::inline_to_plain(text);
                self.render_prefixed(
                    "- ",
                    &plain,
                    PdfFont::Helvetica,
                    11.0,
                    MARGIN + indent,
                    CONTENT_WIDTH - indent,
                    0.0,
                );
                self.y -= 2.0;
            }
            BlockKind::Numbered { number, text } => {
                let prefix = format!("{number}. ");
                let plain = crate::markdown::inline_to_plain(text);
                self.render_prefixed(
                    &prefix,
                    &plain,
                    PdfFont::Helvetica,
                    11.0,
                    MARGIN + indent,
                    CONTENT_WIDTH - indent,
                    0.0,
                );
                self.y -= 2.0;
            }
            BlockKind::Quote { text } => {
                let plain = crate::markdown::inline_to_plain(text);
                self.render_quote(&plain, MARGIN + indent, CONTENT_WIDTH - indent);
                self.y -= 4.0;
            }
            BlockKind::Code { code, .. } => {
                self.render_code(code);
                self.y -= 6.0;
            }
            BlockKind::Divider => {
                self.ensure_height(10.0);
                push_hline(
                    &mut self.current,
                    MARGIN,
                    self.y,
                    PAGE_WIDTH - MARGIN,
                    0.65,
                    0.8,
                );
                self.y -= 14.0;
            }
            BlockKind::Image { alt, url } => {
                let label = if alt.trim().is_empty() {
                    "[Image]".to_owned()
                } else {
                    format!("[Image: {}]", alt.trim())
                };
                self.render_paragraph_lines(
                    &label,
                    PdfFont::Helvetica,
                    10.5,
                    MARGIN + indent,
                    CONTENT_WIDTH - indent,
                    0.25,
                );
                if !url.trim().is_empty() {
                    self.render_paragraph_lines(
                        url.trim(),
                        PdfFont::Helvetica,
                        9.0,
                        MARGIN + indent,
                        CONTENT_WIDTH - indent,
                        0.45,
                    );
                }
                self.y -= 4.0;
            }
            BlockKind::RawExtension { kind, body } => {
                if kind == "table" {
                    self.render_table(body);
                } else {
                    self.render_code(body);
                    self.y -= 6.0;
                }
            }
        }
    }

    fn finalize(mut self) -> Vec<Vec<u8>> {
        if self.page_open {
            self.pages.push(std::mem::take(&mut self.current));
            self.page_open = false;
        }
        if self.pages.is_empty() {
            self.pages.push(Vec::new());
        }
        let total = self.pages.len();
        for (idx, page) in self.pages.iter_mut().enumerate() {
            let label = format!("{} / {}", idx + 1, total);
            let width = text_width(&label, PdfFont::Helvetica, 8.0);
            push_text(
                page,
                PdfFont::Helvetica,
                8.0,
                PAGE_WIDTH - MARGIN - width,
                30.0,
                0.5,
                &label,
            );
        }
        self.pages
    }
}

/// Renders a Page as a deterministic multi-page PDF 1.4 document.
///
/// Uses built-in standard Type1 fonts so no font embedding or external binary
/// is required.
#[must_use]
pub fn export_page_pdf(page: &Page, options: &PageExportOptions) -> Vec<u8> {
    let mut layout = PdfLayout::new(page.title.clone());
    if options.include_frontmatter && !page.frontmatter.is_empty() {
        layout.render_frontmatter(&page.frontmatter);
    }
    for block in &page.blocks {
        layout.render_block(block);
    }
    let page_streams = layout.finalize();

    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = Vec::new();
    let first_page_obj = 6usize;
    let mut page_obj_ids = Vec::with_capacity(page_streams.len());
    for idx in 0..page_streams.len() {
        page_obj_ids.push(first_page_obj + idx * 2);
    }

    let mut append_object = |id: usize, content: &[u8]| {
        offsets.push(body.len());
        let mut header = format!("{id} 0 obj\n").into_bytes();
        body.append(&mut header);
        body.extend_from_slice(content);
        if !content.ends_with(b"\n") {
            body.push(b'\n');
        }
        body.extend_from_slice(b"endobj\n");
    };

    append_object(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids = page_obj_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    append_object(
        2,
        format!(
            "<< /Type /Pages /Kids [ {kids} ] /Count {} >>",
            page_obj_ids.len()
        )
        .as_bytes(),
    );
    for (id, font) in [
        (3usize, PdfFont::Helvetica),
        (4usize, PdfFont::HelveticaBold),
        (5usize, PdfFont::Courier),
    ] {
        let dict = format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /{} /Encoding /WinAnsiEncoding >>",
            font.base_font()
        );
        append_object(id, dict.as_bytes());
    }

    for (idx, stream) in page_streams.iter().enumerate() {
        let page_id = first_page_obj + idx * 2;
        let content_id = page_id + 1;
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [ 0 0 {PAGE_WIDTH} {PAGE_HEIGHT} ] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents {content_id} 0 R >>"
        );
        append_object(page_id, page_dict.as_bytes());
        let mut stream_obj = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        stream_obj.extend_from_slice(stream);
        stream_obj.extend_from_slice(b"\nendstream");
        append_object(content_id, &stream_obj);
    }

    let xref_offset = body.len();
    let object_count = offsets.len() + 1;
    let mut xref = format!("xref\n0 {object_count}\n0000000000 65535 f \n");
    for offset in &offsets {
        let _ = writeln!(xref, "{offset:010} 00000 n ");
    }
    let _ = write!(
        xref,
        "trailer\n<< /Size {object_count} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );
    body.extend_from_slice(xref.as_bytes());
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Block, BlockKind, Frontmatter, Page, PagePath, PageRevision};
    use std::collections::BTreeMap;

    fn test_page(title: &str, blocks: Vec<Block>) -> Page {
        Page {
            path: PagePath::new("Test.md").unwrap(),
            title: title.to_owned(),
            rev: PageRevision::new(1),
            frontmatter: Frontmatter::default(),
            blocks,
        }
    }

    fn block(kind: BlockKind) -> Block {
        Block {
            id: "b1".to_owned(),
            indent: 0,
            kind,
        }
    }

    #[test]
    fn html_export_renders_blocks_markdown_and_frontmatter() {
        let mut extra = BTreeMap::new();
        extra.insert("tags".to_owned(), "work".to_owned());
        let page = Page {
            path: PagePath::new("Test.md").unwrap(),
            title: "My <Title> & Notes".to_owned(),
            rev: PageRevision::new(1),
            frontmatter: Frontmatter {
                id: Some("p1".to_owned()),
                title: Some("My <Title> & Notes".to_owned()),
                created: Some("2026-01-01".to_owned()),
                updated: None,
                extra,
                source: None,
            },
            blocks: vec![
                block(BlockKind::Heading {
                    level: 2,
                    text: "Hello **bold** and *italic*".to_owned(),
                }),
                block(BlockKind::Paragraph {
                    text:
                        "Inline `code`, ~~strike~~, [site](https://example.com), [[Target|Alias]]."
                            .to_owned(),
                }),
                block(BlockKind::Paragraph {
                    text: "Bad <script>alert(1)</script> [click](javascript:alert(1))".to_owned(),
                }),
                block(BlockKind::Todo {
                    checked: true,
                    text: "Done task".to_owned(),
                }),
                block(BlockKind::Todo {
                    checked: false,
                    text: "Open task".to_owned(),
                }),
                block(BlockKind::Bullet {
                    text: "Bullet item".to_owned(),
                }),
                block(BlockKind::Numbered {
                    number: 1,
                    text: "First".to_owned(),
                }),
                block(BlockKind::Quote {
                    text: "Quoted line".to_owned(),
                }),
                block(BlockKind::Code {
                    language: Some("rust".to_owned()),
                    code: "fn main() { println!(\"<hi>\"); }".to_owned(),
                }),
                block(BlockKind::Divider),
                block(BlockKind::Image {
                    alt: "Diagram".to_owned(),
                    url: "attachments/diagram.png".to_owned(),
                }),
                block(BlockKind::RawExtension {
                    kind: "table".to_owned(),
                    body: "| Name | Value |\n| --- | ---: |\n| Alpha | 1 |\n| Beta | 2 |"
                        .to_owned(),
                }),
                block(BlockKind::RawExtension {
                    kind: "rain-query".to_owned(),
                    body: "tag: work".to_owned(),
                }),
            ],
        };

        let html = export_page_html(
            &page,
            &PageExportOptions {
                include_frontmatter: true,
            },
        );
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<style>"));
        assert!(html.contains("<title>My &lt;Title&gt; &amp; Notes</title>"));
        assert!(html.contains("<h1>My &lt;Title&gt; &amp; Notes</h1>"));
        assert!(html.contains("<h2>Hello <strong>bold</strong> and <em>italic</em></h2>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<del>strike</del>"));
        assert!(html.contains("<a href=\"https://example.com\""));
        assert!(html.contains("<span class=\"wikilink\">Alias</span>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("javascript:"));
        assert!(!html.contains("href=\"javascript"));
        assert!(html.contains("type=\"checkbox\" disabled checked"));
        assert!(html.contains("type=\"checkbox\" disabled>"));
        assert!(html.contains("<ul><li>Bullet item</li></ul>"));
        assert!(html.contains("<ol><li>First</li></ol>"));
        assert!(html.contains("<blockquote>"));
        assert!(html.contains(
            "<pre><code class=\"language-rust\">fn main() { println!(&quot;&lt;hi&gt;&quot;); }</code></pre>"
        ));
        assert!(html.contains("<hr>"));
        assert!(html.contains(
            "<figure><img src=\"attachments/diagram.png\" alt=\"Diagram\"><figcaption>Diagram</figcaption></figure>"
        ));
        assert!(html.contains(
            "<table><thead><tr><th>Name</th><th style=\"text-align:right\">Value</th></tr></thead><tbody>"
        ));
        assert!(html.contains("<tr><td>Alpha</td><td style=\"text-align:right\">1</td></tr>"));
        assert!(html.contains("<pre><code>tag: work</code></pre>"));
        assert!(html.contains("table class=\"properties\""));
        assert!(html.contains("<th>tags</th><td>work</td>"));

        let without = export_page_html(&page, &PageExportOptions::default());
        assert!(!without.contains("table class=\"properties\""));
        assert!(!without.contains("<th>tags</th>"));
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn pdf_export_produces_valid_header_xref_and_eof() {
        let page = test_page(
            "PDF Title",
            vec![
                block(BlockKind::Heading {
                    level: 1,
                    text: "Heading One".to_owned(),
                }),
                block(BlockKind::Paragraph {
                    text: "Hello (world) with \\ slash and — dash “quotes” • bullet".to_owned(),
                }),
                block(BlockKind::Todo {
                    checked: true,
                    text: "Done".to_owned(),
                }),
                block(BlockKind::Bullet {
                    text: "Item".to_owned(),
                }),
                block(BlockKind::Numbered {
                    number: 2,
                    text: "Second".to_owned(),
                }),
                block(BlockKind::Quote {
                    text: "Quoted".to_owned(),
                }),
                block(BlockKind::Code {
                    language: None,
                    code: "let x = (1 + 2);\n// \\code".to_owned(),
                }),
                block(BlockKind::Divider),
                block(BlockKind::RawExtension {
                    kind: "table".to_owned(),
                    body: "| A | B |\n| --- | --- |\n| 1 | 2 |".to_owned(),
                }),
            ],
        );
        let pdf = export_page_pdf(&page, &PageExportOptions::default());
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(contains_bytes(&pdf, b"/Type /Catalog"));
        assert!(contains_bytes(&pdf, b"/Count 1"));
        assert!(contains_bytes(&pdf, b"xref"));
        assert!(contains_bytes(&pdf, b"startxref"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        assert!(contains_bytes(&pdf, b"PDF Title"));
        assert!(contains_bytes(&pdf, b"Heading One"));
        assert!(contains_bytes(&pdf, b"Hello \\(world\\) with \\\\ slash"));
        assert!(contains_bytes(&pdf, b"\x97"));
        assert!(contains_bytes(&pdf, b"re f"));
        assert!(contains_bytes(&pdf, b" l S"));

        // Deterministic output.
        let again = export_page_pdf(&page, &PageExportOptions::default());
        assert_eq!(pdf, again);

        // Verify xref offsets point at numbered objects.
        let text = String::from_utf8_lossy(&pdf);
        let startxref = text
            .rsplit_once("startxref\n")
            .and_then(|(_, tail)| tail.lines().next())
            .and_then(|line| line.trim().parse::<usize>().ok())
            .expect("startxref offset");
        assert!(pdf[startxref..].starts_with(b"xref"));
        let xref_text = String::from_utf8_lossy(&pdf[startxref..]);
        let mut lines = xref_text.lines();
        assert_eq!(lines.next(), Some("xref"));
        let first_section = lines.next().unwrap();
        let parts: Vec<&str> = first_section.split_whitespace().collect();
        assert_eq!(parts[0], "0");
        let object_count: usize = parts[1].parse().unwrap();
        assert_eq!(object_count, 8);
        let _free = lines.next().unwrap();
        for (idx, line) in lines.take(object_count - 1).enumerate() {
            let offset: usize = line.split_whitespace().next().unwrap().parse().unwrap();
            let expected_prefix = format!("{} 0 obj", idx + 1);
            assert!(
                String::from_utf8_lossy(&pdf[offset..]).starts_with(&expected_prefix),
                "object {} offset {offset} wrong",
                idx + 1
            );
        }
    }

    #[test]
    fn pdf_export_paginates_long_pages() {
        let blocks: Vec<Block> = (0..120)
            .map(|idx| {
                block(BlockKind::Paragraph {
                    text: format!(
                        "Paragraph {idx}: This is a reasonably long paragraph of text that should wrap across several lines on a US Letter page with margins."
                    ),
                })
            })
            .collect();
        let page = test_page("Long Document", blocks);
        let pdf = export_page_pdf(&page, &PageExportOptions::default());
        let text = String::from_utf8_lossy(&pdf);
        let count_line = text
            .split("/Count ")
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|num| num.parse::<usize>().ok());
        assert!(
            count_line.is_some_and(|count| count >= 2),
            "expected multi-page PDF, got count {count_line:?}"
        );
        assert!(contains_bytes(&pdf, b"Paragraph 119"));
    }

    #[test]
    fn pdf_export_includes_frontmatter_when_requested() {
        let mut extra = BTreeMap::new();
        extra.insert("status".to_owned(), "active".to_owned());
        let page = Page {
            path: PagePath::new("Test.md").unwrap(),
            title: "Properties".to_owned(),
            rev: PageRevision::new(1),
            frontmatter: Frontmatter {
                id: None,
                title: Some("Properties".to_owned()),
                created: None,
                updated: None,
                extra,
                source: None,
            },
            blocks: vec![block(BlockKind::Paragraph {
                text: "Body".to_owned(),
            })],
        };
        let without = export_page_pdf(&page, &PageExportOptions::default());
        assert!(!contains_bytes(&without, b"status"));
        let with = export_page_pdf(
            &page,
            &PageExportOptions {
                include_frontmatter: true,
            },
        );
        assert!(contains_bytes(&with, b"status"));
        assert!(contains_bytes(&with, b"active"));
    }
}
