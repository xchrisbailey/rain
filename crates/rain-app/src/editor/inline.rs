//! Bidirectional inline Markdown <-> Rune `TextEdit` `Mark` codec.

use rune::{Key, KeyEvent, Mark, MarkRange, TextEdit};
use rune_markdown::{Event, Options, Parser, Tag, TagEnd};

/// Prefix used for wikilink `Mark::Pill` identifiers.
pub const WIKILINK_PILL_PREFIX: &str = "wikilink:";

/// Parses inline Markdown (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`,
/// `[label](url)`, `[[Target]]`, `[[Target|Alias]]`) into a rich [`TextEdit`].
#[must_use]
pub fn markdown_to_text_edit(inline_md: &str) -> TextEdit {
    let options = Options::ENABLE_STRIKETHROUGH;
    let mut plain = String::with_capacity(inline_md.len());
    let mut marks: Vec<MarkRange> = Vec::new();
    let mut open_stack: Vec<(Mark, usize)> = Vec::new();
    let mut text_buf = String::new();

    let flush_text = |buf: &mut String, out: &mut String, mks: &mut Vec<MarkRange>| {
        if buf.is_empty() {
            return;
        }
        let bytes = buf.as_bytes();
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
                    && let Some((target, label)) = parse_wikilink(&buf[start..end])
                {
                    out.push_str(&buf[last..i]);
                    let pill_start = out.len();
                    out.push_str(&label);
                    let pill_end = out.len();
                    if pill_end > pill_start {
                        mks.push(MarkRange::new(
                            pill_start..pill_end,
                            Mark::Pill(format!("{WIKILINK_PILL_PREFIX}{target}")),
                        ));
                    }
                    i = end + 2;
                    last = i;
                    continue;
                }
            }
            i += 1;
        }
        out.push_str(&buf[last..]);
        buf.clear();
    };

    for ev in Parser::new_ext(inline_md, options) {
        match ev {
            Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
            Event::Start(Tag::Strong) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                open_stack.push((Mark::Bold, plain.len()));
            }
            Event::End(TagEnd::Strong) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                pop_mark(&mut open_stack, &mut marks, &Mark::Bold, plain.len());
            }
            Event::Start(Tag::Emphasis) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                open_stack.push((Mark::Italic, plain.len()));
            }
            Event::End(TagEnd::Emphasis) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                pop_mark(&mut open_stack, &mut marks, &Mark::Italic, plain.len());
            }
            Event::Start(Tag::Strikethrough) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                open_stack.push((Mark::Strike, plain.len()));
            }
            Event::End(TagEnd::Strikethrough) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                pop_mark(&mut open_stack, &mut marks, &Mark::Strike, plain.len());
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                open_stack.push((Mark::Link(dest_url.into_owned()), plain.len()));
            }
            Event::End(TagEnd::Link) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                if let Some(pos) = open_stack
                    .iter()
                    .rposition(|(m, _)| matches!(m, Mark::Link(_)))
                {
                    let (mark, start) = open_stack.remove(pos);
                    if plain.len() > start {
                        marks.push(MarkRange::new(start..plain.len(), mark));
                    }
                }
            }
            Event::Code(code) => {
                flush_text(&mut text_buf, &mut plain, &mut marks);
                let start = plain.len();
                plain.push_str(&code);
                let end = plain.len();
                if end > start {
                    marks.push(MarkRange::new(start..end, Mark::Code));
                }
            }
            Event::Text(text) => {
                text_buf.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak => {
                text_buf.push('\n');
            }
            Event::InlineHtml(html) => {
                text_buf.push_str(&html);
            }
            _ => {}
        }
    }
    flush_text(&mut text_buf, &mut plain, &mut marks);
    marks.sort_by_key(|m| (m.start, m.end));

    let mut edit = TextEdit::new(plain).rich();
    if !marks.is_empty() {
        edit.set_marks(marks);
    }
    edit
}

fn pop_mark(stack: &mut Vec<(Mark, usize)>, out: &mut Vec<MarkRange>, target: &Mark, end: usize) {
    if let Some(pos) = stack.iter().rposition(|(m, _)| m == target) {
        let (mark, start) = stack.remove(pos);
        if end > start {
            out.push(MarkRange::new(start..end, mark));
        }
    }
}

fn parse_wikilink(inner: &str) -> Option<(String, String)> {
    if inner.contains('\n') || inner.contains('\r') {
        return None;
    }
    let (target, alias) = match inner.split_once('|') {
        Some((t, a)) => {
            let t = t.trim();
            let a = a.trim();
            if t.is_empty() {
                return None;
            }
            (t.to_owned(), (!a.is_empty()).then(|| a.to_owned()))
        }
        None => {
            let t = inner.trim();
            if t.is_empty() {
                return None;
            }
            (t.to_owned(), None)
        }
    };
    let label = alias.unwrap_or_else(|| target.clone());
    Some((target, label))
}

/// Serializes a rich [`TextEdit`] back into canonical inline Markdown.
#[must_use]
pub fn text_edit_to_markdown(edit: &TextEdit) -> String {
    let text = &edit.text;
    let marks = edit.marks();
    if marks.is_empty() {
        return text.clone();
    }

    // Collect boundary byte offsets from all marks.
    let mut bounds: Vec<usize> = vec![0, text.len()];
    for m in marks {
        let s = m.start.min(text.len());
        let e = m.end.min(text.len());
        if s < e && text.is_char_boundary(s) && text.is_char_boundary(e) {
            bounds.push(s);
            bounds.push(e);
        }
    }
    bounds.sort_unstable();
    bounds.dedup();

    // Emit segment-by-segment handling atomic pills/code first, then formatting wrappers.
    let mut out = String::with_capacity(text.len() + marks.len() * 4);
    let mut idx = 0usize;
    while idx + 1 < bounds.len() {
        let s = bounds[idx];
        let e = bounds[idx + 1];
        if s >= e {
            idx += 1;
            continue;
        }

        // Atomic wikilink pill spanning [m.start..m.end].
        if let Some(pill) = marks.iter().find(|m| {
            m.start == s
                && matches!(&m.mark, Mark::Pill(id) if id.starts_with(WIKILINK_PILL_PREFIX))
        }) && let Mark::Pill(id) = &pill.mark
            && let Some(target) = id.strip_prefix(WIKILINK_PILL_PREFIX)
        {
            let pe = pill.end.min(text.len());
            let label = &text[s..pe];
            if label == target {
                out.push_str("[[");
                out.push_str(target);
                out.push_str("]]");
            } else {
                out.push_str("[[");
                out.push_str(target);
                out.push('|');
                out.push_str(label);
                out.push_str("]]");
            }
            while idx + 1 < bounds.len() && bounds[idx + 1] <= pe {
                idx += 1;
            }
            continue;
        }

        let seg = &text[s..e];
        let active: Vec<&Mark> = marks
            .iter()
            .filter(|m| m.start <= s && e <= m.end)
            .map(|m| &m.mark)
            .collect();

        let has_code = active.iter().any(|m| matches!(m, Mark::Code));
        let has_bold = active.iter().any(|m| matches!(m, Mark::Bold));
        let has_italic = active.iter().any(|m| matches!(m, Mark::Italic));
        let has_strike = active.iter().any(|m| matches!(m, Mark::Strike));
        let link_url = active.iter().find_map(|m| m.link_url());

        if link_url.is_some() {
            out.push('[');
        }
        if has_strike {
            out.push_str("~~");
        }
        if has_bold {
            out.push_str("**");
        }
        if has_italic {
            out.push('*');
        }
        if has_code {
            let ticks = if seg.contains('`') { "``" } else { "`" };
            out.push_str(ticks);
            out.push_str(seg);
            out.push_str(ticks);
        } else {
            out.push_str(seg);
        }
        if has_italic {
            out.push('*');
        }
        if has_bold {
            out.push_str("**");
        }
        if has_strike {
            out.push_str("~~");
        }
        if let Some(url) = link_url {
            out.push_str("](");
            out.push_str(url);
            out.push(')');
        }

        idx += 1;
    }

    out
}

/// Applies inline formatting keyboard shortcuts (`Cmd+B`, `Cmd+I`, `Cmd+E`, `Cmd+Shift+X`).
pub fn apply_inline_shortcut(edit: &mut TextEdit, ev: &KeyEvent) -> bool {
    let ch = match &ev.key {
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        Key::Text(t) if ev.mods.cmd && t.chars().count() == 1 => {
            t.chars().next().map(|c| c.to_ascii_lowercase())
        }
        _ => None,
    };
    let Some(c) = ch else {
        return false;
    };

    if ev.mods.alt || ev.mods.ctrl {
        return false;
    }

    match (c, ev.mods.shift) {
        ('b', false) => {
            edit.toggle_mark(Mark::Bold);
            true
        }
        ('i', false) => {
            edit.toggle_mark(Mark::Italic);
            true
        }
        ('e', false) => {
            edit.toggle_mark(Mark::Code);
            true
        }
        ('x', true) => {
            edit.toggle_mark(Mark::Strike);
            true
        }
        _ => false,
    }
}

/// Validates an external URL, allowing only safe `http://` and `https://` links.
///
/// Trims surrounding whitespace, rejects control characters and internal whitespace,
/// requires a non-empty host (with optional valid port), and canonicalizes the scheme
/// to lowercase. Unsafe schemes such as `javascript:`, `file:`, and `data:` return `None`.
#[must_use]
pub fn sanitize_external_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if !valid_external_host(host_port) {
        return None;
    }
    let lower_scheme = if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        "http"
    };
    Some(format!("{lower_scheme}://{rest}"))
}

/// Returns `true` when `raw` is a safe external `http(s)://` URL.
#[must_use]
pub fn is_external_http_url(raw: &str) -> bool {
    sanitize_external_url(raw).is_some()
}

fn valid_external_host(host_port: &str) -> bool {
    if host_port.is_empty() {
        return false;
    }
    if let Some(rest) = host_port.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return false;
        };
        let ipv6 = &rest[..close];
        if ipv6.is_empty()
            || !ipv6
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return false;
        }
        let after = &rest[close + 1..];
        if after.is_empty() {
            return true;
        }
        return after.strip_prefix(':').is_some_and(valid_external_port);
    }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => {
            if host.contains(':') {
                return false;
            }
            (host, Some(port))
        }
        None => (host_port, None),
    };
    if let Some(port) = port
        && !valid_external_port(port)
    {
        return false;
    }
    if host.is_empty() || host.starts_with('.') || host.contains("..") {
        return false;
    }
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') || !c.is_ascii())
        && host.chars().any(|c| c.is_alphanumeric())
}

fn valid_external_port(port: &str) -> bool {
    !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
}

/// Finds the existing `Mark::Link(url)` mark at the caret or containing the selection.
///
/// Returns `(start, end, label, url)` where `label` is the linked text in the edit.
#[must_use]
pub fn link_at_caret_or_selection(edit: &TextEdit) -> Option<(usize, usize, String, String)> {
    let (sel_start, sel_end) = edit.range();
    let text = &edit.text;
    for m in edit.marks() {
        let Mark::Link(url) = &m.mark else {
            continue;
        };
        let start = m.start.min(text.len());
        let end = m.end.min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let hit = if sel_start == sel_end {
            start <= sel_start && sel_start <= end
        } else {
            start <= sel_start && sel_end <= end
        };
        if hit {
            return Some((start, end, text[start..end].to_owned(), url.clone()));
        }
    }
    None
}
