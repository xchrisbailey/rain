//! Bidirectional Markdown <-> Block codec backed by `rune-markdown`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use rune_markdown::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::domain::{Block, BlockKind, Frontmatter, Page, PagePath, PageRevision, Wikilink};

/// Splits optional YAML frontmatter from the Markdown body.
///
/// If there is no opening `---` at byte 0 (after an optional UTF-8 BOM) or no closing
/// `---` delimiter line, returns an empty [`Frontmatter`] and the original body slice.
/// Unknown keys are preserved verbatim in [`Frontmatter::extra`], everything else that
/// the fields cannot express in [`Frontmatter::source`].
#[must_use]
pub fn parse_frontmatter(input: &str) -> (Frontmatter, &str) {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let Some(after_open) = strip_opening_fence(input) else {
        return (Frontmatter::default(), input);
    };

    let mut pos = 0usize;
    let mut closing_start = None;
    let mut body_start = None;
    for chunk in after_open.split_inclusive('\n') {
        let trimmed = chunk.strip_suffix('\n').unwrap_or(chunk);
        let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
        if trimmed == "---" {
            closing_start = Some(pos);
            body_start = Some(pos + chunk.len());
            break;
        }
        pos += chunk.len();
    }

    let (Some(close_idx), Some(body_idx)) = (closing_start, body_start) else {
        return (Frontmatter::default(), input);
    };

    let yaml = &after_open[..close_idx];
    let body = &after_open[body_idx..];
    let mut fm = Frontmatter::default();

    for entry in frontmatter_entries(&yaml.lines().collect::<Vec<_>>()) {
        match entry.key {
            "id" => fm.id = Some(entry.scalar()),
            "title" => fm.title = Some(entry.scalar()),
            "created" => fm.created = Some(entry.scalar()),
            "updated" => fm.updated = Some(entry.scalar()),
            key => {
                fm.extra.insert(key.to_owned(), entry.value);
            }
        }
    }

    if fm.is_empty() {
        return (Frontmatter::default(), input);
    }

    // Comments, key order, quoting and the like have no field of their own, so
    // keep the text whenever the fields alone would not write it back unchanged.
    let source: String = yaml.lines().flat_map(|line| [line, "\n"]).collect();
    if canonical_frontmatter(&fm) != source {
        fm.source = Some(source);
    }

    (fm, body)
}

/// One top-level `key: value` of a frontmatter block.
struct FrontmatterEntry<'a> {
    key: &'a str,
    /// Text after the colon, followed by any nested lines exactly as written.
    value: String,
    lines: std::ops::Range<usize>,
}

impl FrontmatterEntry<'_> {
    /// Value of a single-text field; YAML's folded and multi-line forms become one line.
    fn scalar(&self) -> String {
        let Some((first, rest)) = self.value.split_once('\n') else {
            return unquote_yaml(&self.value);
        };
        let first = if first.starts_with(['>', '|']) {
            ""
        } else {
            first
        };
        let words: Vec<&str> = std::iter::once(first)
            .chain(rest.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        unquote_yaml(&words.join(" "))
    }
}

/// Finds the top-level keys. Lines that belong to none (comments, blank lines, text
/// Rain cannot read) are left out; [`frontmatter_on_source`] keeps them in place.
fn frontmatter_entries<'a>(lines: &[&'a str]) -> Vec<FrontmatterEntry<'a>> {
    let mut entries: Vec<FrontmatterEntry<'a>> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let nested = line.starts_with([' ', '\t']) || line.starts_with("- ") || *line == "-";
        if nested {
            if let Some(entry) = entries.last_mut() {
                for nested_line in &lines[entry.lines.end..=index] {
                    entry.value.push('\n');
                    entry.value.push_str(nested_line);
                }
                entry.lines.end = index + 1;
            }
            continue;
        }
        if let Some((key, value)) = line.split_once(':')
            && !key.trim().is_empty()
        {
            entries.push(FrontmatterEntry {
                key: key.trim(),
                value: value.trim().to_owned(),
                lines: index..index + 1,
            });
        }
    }
    entries
}
fn strip_opening_fence(input: &str) -> Option<&str> {
    if let Some(rest) = input.strip_prefix("---\r\n") {
        Some(rest)
    } else {
        input.strip_prefix("---\n")
    }
}

fn unquote_yaml(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].replace("''", "'")
    } else {
        raw.to_owned()
    }
}

fn format_yaml_scalar(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value.starts_with(' ')
        || value.ends_with(' ')
        || value.contains(": ")
        || value.ends_with(':')
        || value.contains('#')
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\t')
        || value.contains('"')
        || value.contains('\'')
        || value.contains('\\')
        || matches!(
            value.as_bytes()[0],
            b'-' | b'?'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b','
                | b'&'
                | b'*'
                | b'!'
                | b'|'
                | b'>'
                | b'%'
                | b'@'
                | b'`'
        );

    if !needs_quotes {
        return value.to_owned();
    }

    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Debug)]
struct ListFrame {
    ordered: bool,
    next_number: u64,
}

#[derive(Debug)]
struct ItemState {
    indent: u8,
    ordered: bool,
    number: u64,
    checked: Option<bool>,
    text_span: Option<(usize, usize)>,
    flushed: bool,
}

/// Parses a Markdown document into a [`Page`] with optional frontmatter, derived title, and blocks.
#[must_use]
pub fn parse_markdown(path: PagePath, rev: PageRevision, input: &str) -> Page {
    let (frontmatter, body) = parse_frontmatter(input);
    let options = Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES;

    let events: Vec<_> = Parser::new_ext(body, options).into_offset_iter().collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut list_stack: Vec<ListFrame> = Vec::new();
    let mut item_stack: Vec<ItemState> = Vec::new();

    let mut i = 0usize;
    while i < events.len() {
        let (ref ev, ref range) = events[i];
        match ev {
            Event::Start(Tag::List(start)) => {
                // Flush the parent item's own text before descending into a nested list.
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                list_stack.push(ListFrame {
                    ordered: start.is_some(),
                    next_number: start.unwrap_or(1),
                });
                i += 1;
            }
            Event::End(TagEnd::List(_)) => {
                list_stack.pop();
                i += 1;
            }
            Event::Start(Tag::Item) => {
                let indent = list_stack.len().saturating_sub(1).min(u8::MAX as usize) as u8;
                let (ordered, number) = if let Some(frame) = list_stack.last_mut() {
                    let n = frame.next_number;
                    frame.next_number = frame.next_number.saturating_add(1);
                    (frame.ordered, n)
                } else {
                    (false, 1)
                };
                item_stack.push(ItemState {
                    indent,
                    ordered,
                    number,
                    checked: None,
                    text_span: None,
                    flushed: false,
                });
                i += 1;
            }
            Event::End(TagEnd::Item) => {
                if let Some(mut item) = item_stack.pop()
                    && !item.flushed
                {
                    flush_item_block(&mut item, body, &mut blocks);
                }
                i += 1;
            }
            Event::TaskListMarker(checked) => {
                if let Some(item) = item_stack.last_mut()
                    && !item.flushed
                {
                    item.checked = Some(*checked);
                }
                i += 1;
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let lvl = *level as u8;
                let mut span: Option<(usize, usize)> = None;
                let mut depth = 1usize;
                i += 1;
                while i < events.len() && depth > 0 {
                    let (ref inner, ref ir) = events[i];
                    match inner {
                        Event::Start(_) => {
                            depth += 1;
                            if depth > 1 {
                                extend_span(&mut span, ir.start, ir.end);
                            }
                        }
                        Event::End(_) => {
                            depth -= 1;
                        }
                        _ => {
                            extend_span(&mut span, ir.start, ir.end);
                        }
                    }
                    i += 1;
                }
                let text = span
                    .map(|(s, e)| body[s..e].trim().to_owned())
                    .unwrap_or_default();
                let indent = current_indent(&list_stack);
                push_block(&mut blocks, indent, BlockKind::Heading { level: lvl, text });
            }
            Event::Start(Tag::Paragraph) => {
                if !item_stack.is_empty() {
                    // Inside a list item: collect paragraph inline span into the item if not flushed yet.
                    let mut depth = 1usize;
                    i += 1;
                    while i < events.len() && depth > 0 {
                        let (ref inner, ref ir) = events[i];
                        match inner {
                            Event::Start(_) => {
                                depth += 1;
                                if let Some(item) = item_stack.last_mut()
                                    && !item.flushed
                                {
                                    extend_span(&mut item.text_span, ir.start, ir.end);
                                }
                            }
                            Event::End(_) => {
                                depth -= 1;
                            }
                            Event::TaskListMarker(checked) => {
                                if let Some(item) = item_stack.last_mut()
                                    && !item.flushed
                                {
                                    item.checked = Some(*checked);
                                }
                            }
                            _ => {
                                if let Some(item) = item_stack.last_mut()
                                    && !item.flushed
                                {
                                    extend_span(&mut item.text_span, ir.start, ir.end);
                                }
                            }
                        }
                        i += 1;
                    }
                } else {
                    let raw = body[range.clone()].trim().to_owned();
                    let mut depth = 1usize;
                    i += 1;
                    while i < events.len() && depth > 0 {
                        match events[i].0 {
                            Event::Start(_) => depth += 1,
                            Event::End(_) => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    if let Some((alt, url)) = parse_standalone_image(&raw) {
                        push_block(&mut blocks, 0, BlockKind::Image { alt, url });
                    } else {
                        push_block(&mut blocks, 0, BlockKind::Paragraph { text: raw });
                    }
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                let raw = strip_blockquote_prefix(&body[range.clone()]);
                let mut depth = 1usize;
                i += 1;
                while i < events.len() && depth > 0 {
                    match events[i].0 {
                        Event::Start(_) => depth += 1,
                        Event::End(_) => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                let indent = item_stack
                    .last()
                    .map(|it| it.indent.saturating_add(1))
                    .unwrap_or(0);
                push_block(&mut blocks, indent, BlockKind::Quote { text: raw });
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                let info = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let trimmed = info.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    CodeBlockKind::Indented => None,
                };
                let mut code = String::new();
                i += 1;
                while i < events.len() {
                    match &events[i].0 {
                        Event::End(TagEnd::CodeBlock) => {
                            i += 1;
                            break;
                        }
                        Event::Text(chunk) => {
                            code.push_str(chunk);
                            i += 1;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
                if code.ends_with('\n') {
                    code.pop();
                }
                let indent = item_stack
                    .last()
                    .map(|it| it.indent.saturating_add(1))
                    .unwrap_or(0);
                if info.as_deref().is_some_and(|l| l.starts_with("rain-"))
                    && let Some(lang) = info
                {
                    push_block(
                        &mut blocks,
                        indent,
                        BlockKind::RawExtension {
                            kind: lang,
                            body: code,
                        },
                    );
                } else {
                    push_block(
                        &mut blocks,
                        indent,
                        BlockKind::Code {
                            language: info,
                            code,
                        },
                    );
                }
            }
            Event::Start(Tag::Table(_)) => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                let raw = body[range.clone()]
                    .trim_end_matches(['\r', '\n'])
                    .to_owned();
                skip_until_matching_end(&events, &mut i);
                let indent = item_stack
                    .last()
                    .map(|it| it.indent.saturating_add(1))
                    .unwrap_or(0);
                push_block(
                    &mut blocks,
                    indent,
                    BlockKind::RawExtension {
                        kind: "table".to_owned(),
                        body: raw,
                    },
                );
            }
            Event::Start(Tag::HtmlBlock) => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                let raw = body[range.clone()]
                    .trim_end_matches(['\r', '\n'])
                    .to_owned();
                skip_until_matching_end(&events, &mut i);
                let indent = item_stack
                    .last()
                    .map(|it| it.indent.saturating_add(1))
                    .unwrap_or(0);
                push_block(
                    &mut blocks,
                    indent,
                    BlockKind::RawExtension {
                        kind: "html".to_owned(),
                        body: raw,
                    },
                );
            }
            Event::Start(Tag::FootnoteDefinition(_)) => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                let raw = body[range.clone()]
                    .trim_end_matches(['\r', '\n'])
                    .to_owned();
                skip_until_matching_end(&events, &mut i);
                let indent = item_stack
                    .last()
                    .map(|it| it.indent.saturating_add(1))
                    .unwrap_or(0);
                push_block(
                    &mut blocks,
                    indent,
                    BlockKind::RawExtension {
                        kind: "footnote".to_owned(),
                        body: raw,
                    },
                );
            }
            Event::Rule => {
                if let Some(parent) = item_stack.last_mut()
                    && !parent.flushed
                {
                    flush_item_block(parent, body, &mut blocks);
                }
                push_block(&mut blocks, 0, BlockKind::Divider);
                i += 1;
            }
            _ => {
                if let Some(item) = item_stack.last_mut()
                    && !item.flushed
                {
                    extend_span(&mut item.text_span, range.start, range.end);
                }
                i += 1;
            }
        }
    }

    let title = derive_title(&path, &frontmatter, &blocks);
    Page {
        path,
        title,
        rev,
        frontmatter,
        blocks,
    }
}

fn skip_until_matching_end(events: &[(Event<'_>, std::ops::Range<usize>)], i: &mut usize) {
    let mut depth = 1usize;
    *i += 1;
    while *i < events.len() && depth > 0 {
        match events[*i].0 {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        *i += 1;
    }
}

fn extend_span(span: &mut Option<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    match span {
        Some((s, e)) => {
            if start < *s {
                *s = start;
            }
            if end > *e {
                *e = end;
            }
        }
        None => *span = Some((start, end)),
    }
}

fn current_indent(list_stack: &[ListFrame]) -> u8 {
    list_stack.len().min(u8::MAX as usize) as u8
}

fn flush_item_block(item: &mut ItemState, body: &str, blocks: &mut Vec<Block>) {
    item.flushed = true;
    let text = item
        .text_span
        .map(|(s, e)| normalize_item_text(&body[s..e]))
        .unwrap_or_default();
    let kind = if let Some(checked) = item.checked {
        BlockKind::Todo { checked, text }
    } else if item.ordered {
        BlockKind::Numbered {
            number: item.number,
            text,
        }
    } else {
        BlockKind::Bullet { text }
    };
    push_block(blocks, item.indent, kind);
}

fn normalize_item_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('\n') {
        return trimmed.to_owned();
    }
    let mut lines = trimmed.lines();
    let mut out = String::with_capacity(trimmed.len());
    if let Some(first) = lines.next() {
        out.push_str(first.trim_end());
    }
    for line in lines {
        out.push('\n');
        out.push_str(line.trim_start());
    }
    out
}

fn strip_blockquote_prefix(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(trimmed.len());
    for (idx, line) in trimmed.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("> ") {
            out.push_str(rest);
        } else if let Some(rest) = line.strip_prefix('>') {
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn push_block(blocks: &mut Vec<Block>, indent: u8, kind: BlockKind) {
    let id = format!("b{}", blocks.len());
    blocks.push(Block { id, indent, kind });
}

fn derive_title(path: &PagePath, fm: &Frontmatter, blocks: &[Block]) -> String {
    if let Some(title) = fm.title.as_deref() {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    for block in blocks {
        if let BlockKind::Heading { level: 1, text } = &block.kind {
            let plain = inline_to_plain(text);
            let trimmed = plain.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    path.file_stem().to_owned()
}

/// Parses a paragraph that consists solely of a single Markdown image, returning `(alt, url)`.
///
/// Inline images mixed with other prose are left as ordinary paragraph text.
fn parse_standalone_image(raw: &str) -> Option<(String, String)> {
    let s = raw.trim();
    if s.contains('\n') || s.contains('\r') {
        return None;
    }
    let body = s.strip_prefix("![")?;
    let mut alt_end = None;
    let mut chars = body.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                let _ = chars.next();
            }
            ']' => {
                alt_end = Some(idx);
                break;
            }
            '[' => return None,
            _ => {}
        }
    }
    let alt_end = alt_end?;
    let alt_raw = &body[..alt_end];
    let after = body[alt_end + 1..].strip_prefix('(')?.strip_suffix(')')?;
    let dest = after.trim();
    if dest.is_empty() {
        return None;
    }
    let url = if let Some(inner) = dest.strip_prefix('<') {
        let inner = inner.strip_suffix('>')?;
        unescape_image_url_angle(inner)?
    } else {
        if dest.chars().any(char::is_whitespace) {
            return None;
        }
        unescape_image_url_bare(dest)?
    };
    Some((unescape_image_alt(alt_raw), url))
}

fn unescape_image_alt(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(next @ ('\\' | '[' | ']')) => out.push(next),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape_image_url_angle(raw: &str) -> Option<String> {
    if raw.contains('\n') || raw.contains('\r') {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(next @ ('\\' | '<' | '>')) => out.push(next),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn unescape_image_url_bare(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn escape_image_alt(alt: &str) -> String {
    let mut out = String::with_capacity(alt.len());
    for ch in alt.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ']' => out.push_str("\\]"),
            '[' => out.push_str("\\["),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn format_image_url(url: &str) -> String {
    let clean: String = url
        .chars()
        .map(|ch| if matches!(ch, '\n' | '\r') { ' ' } else { ch })
        .collect();
    let needs_angle = clean
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>'));
    if needs_angle {
        let mut out = String::with_capacity(clean.len() + 2);
        out.push('<');
        for ch in clean.chars() {
            if matches!(ch, '\\' | '<' | '>') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('>');
        out
    } else {
        let mut out = String::with_capacity(clean.len());
        for ch in clean.chars() {
            if ch == '\\' {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    }
}

/// Serializes optional frontmatter and blocks to canonical GFM Markdown without HTML-comment IDs.
#[must_use]
pub fn serialize_markdown(frontmatter: &Frontmatter, blocks: &[Block]) -> String {
    let mut out = String::new();

    if !frontmatter.is_empty() {
        out.push_str("---\n");
        // A source sent by a client may not close the block early and spill into the Page.
        match frontmatter.source.as_deref() {
            Some(source) if !source.lines().any(|line| line == "---") => {
                out.push_str(&frontmatter_on_source(frontmatter, source));
            }
            _ => out.push_str(&canonical_frontmatter(frontmatter)),
        }
        out.push_str("---\n");
        if !blocks.is_empty() {
            out.push('\n');
        }
    }

    // Track (is_ordered, content_column) for each active list nesting level.
    let mut list_cols: Vec<(bool, usize)> = Vec::new();
    let mut prev_is_list = false;
    let mut first_block = true;

    for block in blocks {
        let is_list_item = matches!(
            block.kind,
            BlockKind::Todo { .. } | BlockKind::Bullet { .. } | BlockKind::Numbered { .. }
        );

        if is_list_item {
            let is_ordered = matches!(block.kind, BlockKind::Numbered { .. });
            let desired_level = (block.indent as usize).min(list_cols.len());

            let needs_blank_line = if first_block {
                false
            } else if !prev_is_list {
                true
            } else if desired_level == 0 {
                list_cols
                    .first()
                    .is_some_and(|(prev_ordered, _)| *prev_ordered != is_ordered)
            } else {
                false
            };

            if needs_blank_line {
                out.push_str("\n\n");
                list_cols.clear();
            } else if !first_block {
                out.push('\n');
            }

            let level = desired_level.min(list_cols.len());
            list_cols.truncate(level);

            let prefix_col = if level == 0 {
                0
            } else {
                list_cols.get(level - 1).map(|(_, col)| *col).unwrap_or(0)
            };

            let marker = match &block.kind {
                BlockKind::Todo { checked: false, .. } => "- [ ] ".to_owned(),
                BlockKind::Todo { checked: true, .. } => "- [x] ".to_owned(),
                BlockKind::Bullet { .. } => "- ".to_owned(),
                BlockKind::Numbered { number, .. } => format!("{number}. "),
                _ => unreachable!(),
            };
            let text = match &block.kind {
                BlockKind::Todo { text, .. }
                | BlockKind::Bullet { text }
                | BlockKind::Numbered { text, .. } => text.as_str(),
                _ => unreachable!(),
            };

            let marker_col = if matches!(block.kind, BlockKind::Numbered { .. }) {
                let digits = marker.len();
                prefix_col + digits
            } else {
                prefix_col + 2
            };
            list_cols.push((is_ordered, marker_col));

            push_spaces(&mut out, prefix_col);
            out.push_str(&marker);
            write_indented_rest(&mut out, text, marker_col);
            prev_is_list = true;
        } else {
            if !first_block {
                out.push_str("\n\n");
            }
            list_cols.clear();
            match &block.kind {
                BlockKind::Paragraph { text } => out.push_str(text),
                BlockKind::Heading { level, text } => {
                    let lvl = (*level).clamp(1, 6);
                    for _ in 0..lvl {
                        out.push('#');
                    }
                    if !text.is_empty() {
                        out.push(' ');
                        out.push_str(text);
                    }
                }
                BlockKind::Quote { text } => {
                    for (idx, line) in text.lines().enumerate() {
                        if idx > 0 {
                            out.push('\n');
                        }
                        if line.is_empty() {
                            out.push('>');
                        } else {
                            out.push_str("> ");
                            out.push_str(line);
                        }
                    }
                    if text.is_empty() {
                        out.push('>');
                    }
                }
                BlockKind::Code { language, code } => {
                    let fence = choose_backtick_fence(code);
                    out.push_str(&fence);
                    if let Some(lang) = language {
                        out.push_str(lang);
                    }
                    out.push('\n');
                    if !code.is_empty() {
                        out.push_str(code);
                        out.push('\n');
                    }
                    out.push_str(&fence);
                }
                BlockKind::Divider => out.push_str("---"),
                BlockKind::Image { alt, url } => {
                    out.push_str("![");
                    out.push_str(&escape_image_alt(alt));
                    out.push_str("](");
                    out.push_str(&format_image_url(url));
                    out.push(')');
                }
                BlockKind::RawExtension { kind, body } => {
                    if kind.starts_with("rain-") {
                        let fence = choose_backtick_fence(body);
                        out.push_str(&fence);
                        out.push_str(kind);
                        out.push('\n');
                        if !body.is_empty() {
                            out.push_str(body);
                            out.push('\n');
                        }
                        out.push_str(&fence);
                    } else {
                        out.push_str(body);
                    }
                }
                BlockKind::Todo { .. } | BlockKind::Bullet { .. } | BlockKind::Numbered { .. } => {
                    unreachable!()
                }
            }
            prev_is_list = false;
        }

        first_block = false;
    }

    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Convenience helper serializing a full [`Page`] via [`serialize_markdown`].
#[must_use]
pub fn serialize_page(page: &Page) -> String {
    serialize_markdown(&page.frontmatter, &page.blocks)
}

const KNOWN_KEYS: [&str; 4] = ["id", "title", "created", "updated"];

fn known_field<'a>(frontmatter: &'a Frontmatter, key: &str) -> Option<&'a str> {
    match key {
        "id" => frontmatter.id.as_deref(),
        "title" => frontmatter.title.as_deref(),
        "created" => frontmatter.created.as_deref(),
        "updated" => frontmatter.updated.as_deref(),
        _ => None,
    }
}

fn write_frontmatter_field(out: &mut String, frontmatter: &Frontmatter, key: &str) {
    if KNOWN_KEYS.contains(&key) {
        if let Some(value) = known_field(frontmatter, key) {
            writeln!(out, "{key}: {}", format_yaml_scalar(value)).ok();
        }
    } else if let Some(value) = frontmatter.extra.get(key) {
        let space = if value.is_empty() || value.starts_with('\n') {
            ""
        } else {
            " "
        };
        writeln!(out, "{key}:{space}{value}").ok();
    }
}

fn canonical_frontmatter(frontmatter: &Frontmatter) -> String {
    let mut out = String::new();
    for key in KNOWN_KEYS {
        write_frontmatter_field(&mut out, frontmatter, key);
    }
    for key in frontmatter.extra.keys() {
        write_frontmatter_field(&mut out, frontmatter, key);
    }
    out
}

/// Writes the fields back onto the text they were read from, touching only the lines
/// of fields that were changed, removed or added since.
fn frontmatter_on_source(frontmatter: &Frontmatter, source: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let entries = frontmatter_entries(&lines);
    let mut out = String::new();
    let mut next_line = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        push_lines(&mut out, &lines[next_line..entry.lines.start]);
        next_line = entry.lines.end;

        // The last of a repeated key is the one that was read into the field.
        let repeated = entries[index + 1..].iter().any(|e| e.key == entry.key);
        let unchanged = if KNOWN_KEYS.contains(&entry.key) {
            known_field(frontmatter, entry.key) == Some(entry.scalar().as_str())
        } else {
            frontmatter.extra.get(entry.key) == Some(&entry.value)
        };
        if repeated || unchanged {
            push_lines(&mut out, &lines[entry.lines.clone()]);
        } else {
            write_frontmatter_field(&mut out, frontmatter, entry.key);
        }
    }
    push_lines(&mut out, &lines[next_line..]);

    let added = KNOWN_KEYS
        .into_iter()
        .chain(frontmatter.extra.keys().map(String::as_str))
        .filter(|key| !entries.iter().any(|entry| entry.key == *key));
    for key in added {
        write_frontmatter_field(&mut out, frontmatter, key);
    }
    out
}

fn push_lines(out: &mut String, lines: &[&str]) {
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
}
fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

fn write_indented_rest(out: &mut String, text: &str, indent_col: usize) {
    let mut lines = text.lines();
    if let Some(first) = lines.next() {
        out.push_str(first);
    }
    for line in lines {
        out.push('\n');
        push_spaces(out, indent_col);
        out.push_str(line);
    }
}

fn choose_backtick_fence(content: &str) -> String {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for b in content.bytes() {
        if b == b'`' {
            cur += 1;
            if cur > max_run {
                max_run = cur;
            }
        } else {
            cur = 0;
        }
    }
    let len = (max_run + 1).max(3);
    "`".repeat(len)
}

/// Extracts `[[Target]]` and `[[Target|Alias]]` wikilinks from Markdown text,
/// ignoring inline backtick code spans and fenced code blocks.
#[must_use]
pub fn extract_wikilinks(input: &str) -> Vec<Wikilink> {
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;

    for line in input.lines() {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = fence {
            let count = count_leading(trimmed.as_bytes(), fence_ch);
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            continue;
        }

        if let Some((ch, len)) = detect_fence_open(trimmed) {
            fence = Some((ch, len));
            continue;
        }

        scan_line_wikilinks(line, &mut out);
    }

    out
}

/// Extracts wikilinks from all text-bearing blocks of a page.
#[must_use]
pub fn extract_wikilinks_from_blocks(blocks: &[Block]) -> Vec<(usize, Wikilink)> {
    let mut out = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        let text = match &block.kind {
            BlockKind::Paragraph { text }
            | BlockKind::Heading { text, .. }
            | BlockKind::Todo { text, .. }
            | BlockKind::Bullet { text }
            | BlockKind::Numbered { text, .. }
            | BlockKind::Quote { text } => text.as_str(),
            BlockKind::Code { .. }
            | BlockKind::Divider
            | BlockKind::Image { .. }
            | BlockKind::RawExtension { .. } => {
                continue;
            }
        };
        for link in extract_wikilinks(text) {
            out.push((idx, link));
        }
    }
    out
}

/// Normalizes a raw tag token (with or without a leading `#`).
///
/// Tags are lowercase ASCII slugs that start with a letter or `_`, contain only
/// ASCII alphanumerics, `_`, `-`, and `/`, have no empty segments, and are at most
/// 64 characters long.
#[must_use]
pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_hash = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if without_hash.is_empty() {
        return None;
    }
    let lower = without_hash.to_ascii_lowercase();
    if lower.len() > 64 {
        return None;
    }
    let first = lower.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !lower
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '/'))
    {
        return None;
    }
    if lower.split('/').any(str::is_empty) {
        return None;
    }
    Some(lower)
}

/// Extracts inline `#tag` tokens from Markdown text, ignoring inline backtick code
/// spans and fenced code blocks. Returns sorted, deduplicated normalized tags.
#[must_use]
pub fn extract_tags(input: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut fence: Option<(u8, usize)> = None;

    for line in input.lines() {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = fence {
            let count = count_leading(trimmed.as_bytes(), fence_ch);
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            continue;
        }

        if let Some((ch, len)) = detect_fence_open(trimmed) {
            fence = Some((ch, len));
            continue;
        }

        scan_line_tags(line, &mut out);
    }

    out.into_iter().collect()
}

fn scan_line_tags(line: &str, out: &mut BTreeSet<String>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let ticks = count_leading(&bytes[i..], b'`');
            let mut j = i + ticks;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_ticks = count_leading(&bytes[j..], b'`');
                    if close_ticks == ticks {
                        i = j + close_ticks;
                        closed = true;
                        break;
                    }
                    j += close_ticks;
                } else {
                    j += 1;
                }
            }
            if !closed {
                i += ticks;
            }
            continue;
        }

        if bytes[i] == b'#' {
            let boundary_ok = i == 0 || {
                let prev = bytes[i - 1];
                prev.is_ascii_whitespace() || matches!(prev, b'(' | b'[' | b'{' | b',' | b';')
            };
            if boundary_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() {
                    let b = bytes[end];
                    if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/') {
                        end += 1;
                    } else {
                        break;
                    }
                }
                if end > start
                    && let Some(tag) = normalize_tag(&line[start..end])
                {
                    out.insert(tag);
                }
                i = end.max(i + 1);
                continue;
            }
        }

        i += 1;
    }
}

/// Extracts tags from frontmatter `tags` and `tag` keys without mutating the frontmatter.
///
/// Supports YAML inline lists (`[work, rain/app, "my-tag"]`), block sequences
/// (`\n- work\n- rain`), and comma- or whitespace-separated scalars.
#[must_use]
pub fn extract_frontmatter_tags(fm: &Frontmatter) -> Vec<String> {
    let mut out = BTreeSet::new();
    for key in ["tags", "tag"] {
        if let Some(raw) = fm.extra.get(key) {
            for tag in parse_frontmatter_tag_value(raw) {
                out.insert(tag);
            }
        }
    }
    out.into_iter().collect()
}

fn parse_frontmatter_tag_value(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut tags = Vec::new();
    if trimmed.starts_with('[') {
        let inner = trimmed
            .strip_prefix('[')
            .unwrap_or(trimmed)
            .strip_suffix(']')
            .unwrap_or(trimmed.strip_prefix('[').unwrap_or(trimmed));
        for item in split_yaml_tag_list(inner) {
            push_normalized_tag(&mut tags, &item);
        }
        return tags;
    }

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('-')
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            push_normalized_tag(&mut tags, rest);
            continue;
        }
        for token in line.split(|ch: char| ch == ',' || ch.is_whitespace()) {
            push_normalized_tag(&mut tags, token);
        }
    }
    tags
}

fn split_yaml_tag_list(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if quote == Some('"') && ch == '\\' {
            current.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                out.push(current.trim().to_owned());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() || !out.is_empty() {
        out.push(current.trim().to_owned());
    }
    out
}

fn push_normalized_tag(out: &mut Vec<String>, raw: &str) {
    let cleaned = unquote_yaml(raw.trim());
    if let Some(tag) = normalize_tag(&cleaned) {
        out.push(tag);
    }
}

/// Extracts sorted, deduplicated tags from a Page's frontmatter and text-bearing blocks.
#[must_use]
pub fn extract_page_tags(page: &Page) -> Vec<String> {
    let mut out = BTreeSet::new();
    for tag in extract_frontmatter_tags(&page.frontmatter) {
        out.insert(tag);
    }
    for block in &page.blocks {
        let text = match &block.kind {
            BlockKind::Paragraph { text }
            | BlockKind::Heading { text, .. }
            | BlockKind::Todo { text, .. }
            | BlockKind::Bullet { text }
            | BlockKind::Numbered { text, .. }
            | BlockKind::Quote { text } => text.as_str(),
            BlockKind::Code { .. }
            | BlockKind::Divider
            | BlockKind::Image { .. }
            | BlockKind::RawExtension { .. } => {
                continue;
            }
        };
        for tag in extract_tags(text) {
            out.insert(tag);
        }
    }
    out.into_iter().collect()
}

fn count_leading(bytes: &[u8], ch: u8) -> usize {
    bytes.iter().take_while(|&&b| b == ch).count()
}

fn detect_fence_open(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = count_leading(bytes, ch);
    if count >= 3 {
        if ch == b'`' && trimmed[count..].contains('`') {
            return None;
        }
        Some((ch, count))
    } else {
        None
    }
}

fn scan_line_wikilinks(line: &str, out: &mut Vec<Wikilink>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let ticks = count_leading(&bytes[i..], b'`');
            let mut j = i + ticks;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_ticks = count_leading(&bytes[j..], b'`');
                    if close_ticks == ticks {
                        i = j + close_ticks;
                        closed = true;
                        break;
                    }
                    j += close_ticks;
                } else {
                    j += 1;
                }
            }
            if !closed {
                i += ticks;
            }
            continue;
        }

        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let content_start = i + 2;
            let mut j = content_start;
            let mut invalid = false;
            let mut found_end = None;
            while j < bytes.len() {
                if bytes[j] == b']' && j + 1 < bytes.len() && bytes[j + 1] == b']' {
                    found_end = Some(j);
                    break;
                }
                if bytes[j] == b'[' || bytes[j] == b']' {
                    invalid = true;
                    break;
                }
                j += 1;
            }
            if !invalid && let Some(end) = found_end {
                let inner = &line[content_start..end];
                if let Some(link) = parse_wikilink_inner(inner) {
                    out.push(link);
                }
                i = end + 2;
                continue;
            }
        }

        i += 1;
    }
}

fn parse_wikilink_inner(inner: &str) -> Option<Wikilink> {
    if inner.contains('\n') || inner.contains('\r') {
        return None;
    }
    let (target, alias) = match inner.split_once('|') {
        Some((t, a)) => {
            let a = a.trim();
            (t.trim(), (!a.is_empty()).then(|| a.to_owned()))
        }
        None => (inner.trim(), None),
    };
    if target.is_empty() {
        return None;
    }
    Some(Wikilink {
        target: target.to_owned(),
        alias,
    })
}

/// Converts inline Markdown (including `[[Target|Alias]]` wikilinks) into plain text
/// suitable for display titles and FTS5 indexing.
#[must_use]
pub fn inline_to_plain(inline_md: &str) -> String {
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut out = String::with_capacity(inline_md.len());
    let mut text_buf = String::new();
    let flush_text = |buf: &mut String, dst: &mut String| {
        if !buf.is_empty() {
            push_wikilink_plain(dst, buf);
            buf.clear();
        }
    };
    for ev in Parser::new_ext(inline_md, options) {
        match ev {
            Event::Text(text) => text_buf.push_str(&text),
            Event::Code(text) => {
                flush_text(&mut text_buf, &mut out);
                out.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak => {
                flush_text(&mut text_buf, &mut out);
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            _ => {}
        }
    }
    flush_text(&mut text_buf, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_wikilink_plain(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let start = i + 2;
            let mut j = start;
            let mut invalid = false;
            let mut end_idx = None;
            while j < bytes.len() {
                if bytes[j] == b']' && j + 1 < bytes.len() && bytes[j + 1] == b']' {
                    end_idx = Some(j);
                    break;
                }
                if bytes[j] == b'[' || bytes[j] == b']' {
                    invalid = true;
                    break;
                }
                j += 1;
            }
            if !invalid
                && let Some(end) = end_idx
                && let Some(link) = parse_wikilink_inner(&text[start..end])
            {
                out.push_str(&text[last..i]);
                if let Some(alias) = link.alias {
                    out.push_str(&alias);
                } else {
                    out.push_str(&link.target);
                }
                i = end + 2;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
}
