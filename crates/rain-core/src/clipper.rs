//! Pure-Rust HTML readability extraction and GFM Markdown conversion for the web clipper.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::domain::PagePath;
use crate::markdown::normalize_tag;

/// Validates a clip URL and blocks non-HTTP schemes plus private/loopback/metadata hosts.
///
/// When `allow_private` is true (for local mock-server tests) the scheme and host syntax are
/// still validated, but private and loopback addresses are permitted.
pub fn validate_clip_url(raw: &str, allow_private: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".to_owned());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL cannot contain whitespace or control characters".to_owned());
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err("URL must start with http:// or https://".to_owned());
    };
    if !scheme_raw.eq_ignore_ascii_case("http") && !scheme_raw.eq_ignore_ascii_case("https") {
        return Err(format!(
            "unsupported URL scheme '{scheme_raw}': only http and https are allowed"
        ));
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err("URL is missing a host".to_owned());
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return Err("URL is missing a host".to_owned());
    }

    let host = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((addr, tail)) = after_bracket.split_once(']') else {
            return Err("URL has an unterminated IPv6 host".to_owned());
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return Err("URL has an invalid IPv6 host".to_owned());
        }
        let Ok(ip) = addr.parse::<Ipv6Addr>() else {
            return Err(format!("invalid IPv6 host '{addr}'"));
        };
        if !allow_private && is_forbidden_ipv6(ip) {
            return Err(format!(
                "URL host '{addr}' is not allowed (private or loopback address)"
            ));
        }
        addr.to_ascii_lowercase()
    } else {
        let host_raw = if let Some((h, port)) = host_port.rsplit_once(':') {
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return Err("URL has an invalid port".to_owned());
            }
            h
        } else {
            host_port
        };
        if host_raw.is_empty() {
            return Err("URL is missing a host".to_owned());
        }
        if !host_raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        {
            return Err(format!("invalid URL host '{host_raw}'"));
        }
        let lower = host_raw.trim_end_matches('.').to_ascii_lowercase();
        if lower.is_empty() {
            return Err("URL is missing a host".to_owned());
        }
        if let Ok(ip) = lower.parse::<Ipv4Addr>() {
            if !allow_private && is_forbidden_ipv4(ip) {
                return Err(format!(
                    "URL host '{lower}' is not allowed (private or loopback address)"
                ));
            }
        } else {
            if looks_like_numeric_host(&lower) {
                return Err(format!("URL host '{lower}' is not allowed"));
            }
            let forbidden_name = lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower == "local";
            if !allow_private && forbidden_name {
                return Err(format!("URL host '{lower}' is not allowed"));
            }
        }
        lower
    };
    let _ = host;
    Ok(trimmed.to_owned())
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || octets[0] == 0
        || octets[0] >= 224
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let first = ip.segments()[0];
    if first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
        return true;
    }
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped);
    }
    let segments = ip.segments();
    if segments[..6] == [0, 0, 0, 0, 0, 0] {
        let v4 = Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            segments[6] as u8,
            (segments[7] >> 8) as u8,
            segments[7] as u8,
        );
        return is_forbidden_ipv4(v4);
    }
    false
}

fn looks_like_numeric_host(host: &str) -> bool {
    host.split('.').all(|label| {
        !label.is_empty()
            && (label.chars().all(|c| c.is_ascii_digit())
                || label.strip_prefix("0x").is_some_and(|hex| {
                    !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
                }))
    })
}

/// A clipped web article ready to be written into the vault as a Page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClippedArticle {
    /// Extracted page title.
    pub title: String,
    /// Converted GFM Markdown body without frontmatter.
    pub markdown_body: String,
    /// Original source URL.
    pub source_url: String,
    /// RFC 3339 clip timestamp.
    pub clipped_at: String,
}

#[derive(Clone, Debug)]
enum Node {
    Element(Element),
    Text(String),
}

#[derive(Clone, Debug)]
struct Element {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn text_content(&self) -> String {
        let mut out = String::new();
        collect_text(self, &mut out);
        out
    }

    fn has_meaningful_text(&self) -> bool {
        !self.text_content().trim().is_empty()
    }
}

fn collect_text(element: &Element, out: &mut String) {
    for child in &element.children {
        match child {
            Node::Text(text) => out.push_str(text),
            Node::Element(el) => {
                if !matches!(
                    el.tag.as_str(),
                    "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "head"
                ) {
                    collect_text(el, out);
                }
            }
        }
    }
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "canvas"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "ul"
    )
}

fn is_skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "noscript"
            | "nav"
            | "footer"
            | "aside"
            | "svg"
            | "iframe"
            | "template"
            | "head"
    )
}

fn auto_close_for(stack: &mut Vec<Element>, root: &mut Vec<Node>, tag: &str) {
    let should_close = |open: &str| -> bool {
        match tag {
            "p" => open == "p",
            "li" => open == "li",
            "dt" | "dd" => open == "dt" || open == "dd",
            "option" => open == "option",
            "tr" => matches!(open, "tr" | "td" | "th"),
            "td" | "th" => open == "td" || open == "th",
            "thead" | "tbody" | "tfoot" => matches!(open, "tr" | "td" | "th"),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                matches!(open, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
            }
            _ => false,
        }
    };
    if is_block_tag(tag) && stack.last().is_some_and(|e| e.tag == "p") && tag != "li" {
        let el = stack.pop().expect("checked");
        push_child(stack, root, el);
    }
    while stack.last().is_some_and(|e| should_close(&e.tag)) {
        let el = stack.pop().expect("checked");
        push_child(stack, root, el);
    }
}

fn push_child(stack: &mut [Element], root: &mut Vec<Node>, el: Element) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(Node::Element(el));
    } else {
        root.push(Node::Element(el));
    }
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hay_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.is_empty() || needle_bytes.len() > hay_bytes.len() {
        return None;
    }
    let first = needle_bytes[0].to_ascii_lowercase();
    let mut i = 0;
    while i + needle_bytes.len() <= hay_bytes.len() {
        if hay_bytes[i].to_ascii_lowercase() == first
            && hay_bytes[i..i + needle_bytes.len()]
                .iter()
                .zip(needle_bytes)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_html(input: &str) -> Vec<Node> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut root: Vec<Node> = Vec::new();
    let mut stack: Vec<Element> = Vec::new();
    let mut pos = 0usize;
    let mut text_buf = String::new();

    let flush_text = |stack: &mut [Element], root: &mut Vec<Node>, buf: &mut String| {
        if buf.is_empty() {
            return;
        }
        let text = std::mem::take(buf);
        if let Some(parent) = stack.last_mut() {
            parent.children.push(Node::Text(text));
        } else {
            root.push(Node::Text(text));
        }
    };

    while pos < len {
        if bytes[pos] == b'<' {
            if input[pos..].starts_with("<!--") {
                flush_text(&mut stack, &mut root, &mut text_buf);
                if let Some(end) = input[pos + 4..].find("-->") {
                    pos += 4 + end + 3;
                } else {
                    pos = len;
                }
                continue;
            }
            if input[pos..].starts_with("<!") || input[pos..].starts_with("<?") {
                flush_text(&mut stack, &mut root, &mut text_buf);
                if let Some(end) = input[pos..].find('>') {
                    pos += end + 1;
                } else {
                    pos = len;
                }
                continue;
            }
            if input[pos..].starts_with("</") {
                let name_start = pos + 2;
                let mut p = name_start;
                while p < len && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-') {
                    p += 1;
                }
                let name = input[name_start..p].to_ascii_lowercase();
                flush_text(&mut stack, &mut root, &mut text_buf);
                if let Some(end) = input[p..].find('>') {
                    pos = p + end + 1;
                } else {
                    pos = len;
                }
                if let Some(idx) = stack.iter().rposition(|el| el.tag == name) {
                    while stack.len() > idx {
                        let el = stack.pop().expect("checked");
                        push_child(&mut stack, &mut root, el);
                    }
                }
                continue;
            }
            if pos + 1 < len && bytes[pos + 1].is_ascii_alphabetic() {
                flush_text(&mut stack, &mut root, &mut text_buf);
                let mut p = pos + 1;
                let name_start = p;
                while p < len
                    && (bytes[p].is_ascii_alphanumeric() || matches!(bytes[p], b'-' | b':' | b'_'))
                {
                    p += 1;
                }
                let tag = input[name_start..p].to_ascii_lowercase();
                let mut attrs: Vec<(String, String)> = Vec::new();
                let mut self_closing = false;
                loop {
                    while p < len && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p >= len {
                        break;
                    }
                    if bytes[p] == b'>' {
                        p += 1;
                        break;
                    }
                    if bytes[p] == b'/' && p + 1 < len && bytes[p + 1] == b'>' {
                        self_closing = true;
                        p += 2;
                        break;
                    }
                    if bytes[p] == b'/' {
                        p += 1;
                        continue;
                    }
                    let attr_start = p;
                    while p < len
                        && !bytes[p].is_ascii_whitespace()
                        && !matches!(bytes[p], b'=' | b'>' | b'/')
                    {
                        p += 1;
                    }
                    if p == attr_start {
                        p += 1;
                        continue;
                    }
                    let attr_name = input[attr_start..p].to_ascii_lowercase();
                    while p < len && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    let mut value = String::new();
                    if p < len && bytes[p] == b'=' {
                        p += 1;
                        while p < len && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < len && (bytes[p] == b'"' || bytes[p] == b'\'') {
                            let quote = bytes[p];
                            p += 1;
                            let val_start = p;
                            while p < len && bytes[p] != quote {
                                p += 1;
                            }
                            value = decode_entities(&input[val_start..p]);
                            if p < len {
                                p += 1;
                            }
                        } else {
                            let val_start = p;
                            while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' {
                                p += 1;
                            }
                            value = decode_entities(&input[val_start..p]);
                        }
                    }
                    attrs.push((attr_name, value));
                }
                if is_void_tag(&tag) || self_closing {
                    let el = Element {
                        tag,
                        attrs,
                        children: Vec::new(),
                    };
                    push_child(&mut stack, &mut root, el);
                    pos = p;
                    continue;
                }
                if matches!(
                    tag.as_str(),
                    "script" | "style" | "title" | "textarea" | "xmp"
                ) {
                    let close_needle = format!("</{tag}");
                    let content_start = p;
                    let mut content_end = len;
                    let mut next_pos = len;
                    if let Some(rel) = find_case_insensitive(&input[content_start..], &close_needle)
                    {
                        content_end = content_start + rel;
                        let after = content_end + close_needle.len();
                        if let Some(gt) = input[after..].find('>') {
                            next_pos = after + gt + 1;
                        } else {
                            next_pos = len;
                        }
                    }
                    let raw = &input[content_start..content_end];
                    let text = decode_entities(raw);
                    let el = Element {
                        tag: tag.clone(),
                        attrs,
                        children: vec![Node::Text(text)],
                    };
                    // Raw-text elements cannot contain children, so close immediately.
                    auto_close_for(&mut stack, &mut root, &tag);
                    pos = next_pos;
                    if tag == "title" && stack.iter().any(|e| e.tag == "head") {
                        push_child(&mut stack, &mut root, el);
                    } else if matches!(tag.as_str(), "script" | "style") {
                        // Keep script/style as skipped subtrees but attach them.
                        push_child(&mut stack, &mut root, el);
                    } else if let Some(parent) = stack.last_mut() {
                        parent.children.push(Node::Element(el));
                    } else {
                        root.push(Node::Element(el));
                    }
                    continue;
                }
                auto_close_for(&mut stack, &mut root, &tag);
                stack.push(Element {
                    tag,
                    attrs,
                    children: Vec::new(),
                });
                pos = p;
                continue;
            }
            // Literal '<' in text.
            text_buf.push('<');
            pos += 1;
            continue;
        }
        let next = input[pos..].find('<').map_or(len, |rel| pos + rel);
        let raw = &input[pos..next];
        text_buf.push_str(&decode_entities(raw));
        pos = next;
    }
    flush_text(&mut stack, &mut root, &mut text_buf);
    while let Some(el) = stack.pop() {
        push_child(&mut stack, &mut root, el);
    }
    root
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi];
        if entity.len() > 32 || entity.is_empty() {
            out.push('&');
            rest = after;
            continue;
        }
        let decoded = decode_entity(entity);
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        return char::from_u32(code).or(Some('\u{fffd}'));
    }
    let ch = match entity.to_ascii_lowercase().as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "middot" => '·',
        "bull" => '•',
        "deg" => '°',
        "plusmn" => '±',
        "times" => '×',
        "divide" => '÷',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        _ => return None,
    };
    Some(ch)
}

fn find_element<'a>(nodes: &'a [Node], tag: &str) -> Option<&'a Element> {
    for node in nodes {
        if let Node::Element(el) = node {
            if el.tag == tag {
                return Some(el);
            }
            if let Some(found) = find_element(&el.children, tag) {
                return Some(found);
            }
        }
    }
    None
}

fn find_all_elements<'a>(nodes: &'a [Node], tag: &str, out: &mut Vec<&'a Element>) {
    for node in nodes {
        if let Node::Element(el) = node {
            if el.tag == tag {
                out.push(el);
            }
            find_all_elements(&el.children, tag, out);
        }
    }
}

fn find_all_meta<'a>(nodes: &'a [Node], out: &mut Vec<&'a Element>) {
    find_all_elements(nodes, "meta", out);
}

fn extract_og_title(nodes: &[Node]) -> Option<String> {
    let mut metas = Vec::new();
    find_all_meta(nodes, &mut metas);
    for meta in metas {
        let property = meta.attr("property").or_else(|| meta.attr("name"));
        if property.is_some_and(|p| p.eq_ignore_ascii_case("og:title"))
            && let Some(content) = meta.attr("content")
        {
            let cleaned = collapse_text(content);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn extract_title(nodes: &[Node]) -> Option<String> {
    if let Some(title) = extract_og_title(nodes) {
        return Some(title);
    }
    if let Some(title_el) = find_element(nodes, "title") {
        let cleaned = collapse_text(&title_el.text_content());
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    if let Some(h1) = find_element(nodes, "h1") {
        let cleaned = collapse_text(&h1.text_content());
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn collapse_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_owned()
}

struct Converter {
    base_url: String,
}

impl Converter {
    fn new(source_url: &str) -> Self {
        Self {
            base_url: source_url.trim().to_owned(),
        }
    }

    fn render_blocks(&self, nodes: &[Node]) -> Vec<String> {
        let mut blocks = Vec::new();
        self.collect_blocks(nodes, &mut blocks);
        blocks
    }

    fn collect_blocks(&self, nodes: &[Node], blocks: &mut Vec<String>) {
        let mut inline = String::new();
        for node in nodes {
            match node {
                Node::Text(text) => {
                    inline.push_str(&collapse_inline_text(text));
                }
                Node::Element(el) => {
                    if is_skipped_tag(&el.tag) {
                        continue;
                    }
                    if el.tag == "br" {
                        inline.push('\n');
                    } else if is_block_tag(&el.tag) || el.tag == "table" {
                        self.flush_inline(&mut inline, blocks);
                        self.render_block(el, blocks);
                    } else {
                        inline.push_str(&self.render_inline_element(el));
                    }
                }
            }
        }
        self.flush_inline(&mut inline, blocks);
    }

    fn flush_inline(&self, inline: &mut String, blocks: &mut Vec<String>) {
        if inline.is_empty() {
            return;
        }
        let normalized = normalize_inline(inline);
        inline.clear();
        if !normalized.is_empty() {
            blocks.push(normalized);
        }
    }

    fn render_block(&self, el: &Element, blocks: &mut Vec<String>) {
        match el.tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = el.tag[1..].parse::<usize>().unwrap_or(1).clamp(1, 6);
                let text = normalize_inline(&render_inline_nodes(&el.children, &self.base_url));
                if !text.is_empty() {
                    let single_line = text.replace('\n', " ");
                    blocks.push(format!("{} {}", "#".repeat(level), single_line.trim()));
                }
            }
            "p" => {
                let text = normalize_inline(&render_inline_nodes(&el.children, &self.base_url));
                if !text.is_empty() {
                    blocks.push(text);
                }
            }
            "pre" => {
                let (lang, content) = self.extract_pre(el);
                let mut fence_len = 3usize;
                let mut run = 0usize;
                for ch in content.chars() {
                    if ch == '`' {
                        run += 1;
                        fence_len = fence_len.max(run + 1);
                    } else {
                        run = 0;
                    }
                }
                let fence = "`".repeat(fence_len);
                let trimmed = content.trim_end_matches(['\n', '\r']);
                let mut block = format!("{fence}{lang}\n");
                block.push_str(trimmed);
                if !trimmed.is_empty() {
                    block.push('\n');
                }
                block.push_str(&fence);
                blocks.push(block);
            }
            "blockquote" => {
                let inner = self.render_blocks(&el.children);
                if !inner.is_empty() {
                    let joined = inner.join("\n\n");
                    let quoted = joined
                        .lines()
                        .map(|line| {
                            if line.trim().is_empty() {
                                ">".to_owned()
                            } else {
                                format!("> {line}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    blocks.push(quoted);
                }
            }
            "ul" | "ol" => {
                let mut lines = Vec::new();
                self.render_list_lines(el, el.tag == "ol", 0, &mut lines);
                if !lines.is_empty() {
                    blocks.push(lines.join("\n"));
                }
            }
            "table" => {
                if let Some(table) = self.render_table(el) {
                    blocks.push(table);
                }
            }
            "hr" => blocks.push("---".to_owned()),
            _ => {
                let mut inline = String::new();
                for child in &el.children {
                    match child {
                        Node::Text(text) => inline.push_str(&collapse_inline_text(text)),
                        Node::Element(child_el) => {
                            if is_skipped_tag(&child_el.tag) {
                                continue;
                            }
                            if child_el.tag == "br" {
                                inline.push('\n');
                            } else if is_block_tag(&child_el.tag) || child_el.tag == "table" {
                                self.flush_inline(&mut inline, blocks);
                                self.render_block(child_el, blocks);
                            } else {
                                inline.push_str(&self.render_inline_element(child_el));
                            }
                        }
                    }
                }
                self.flush_inline(&mut inline, blocks);
            }
        }
    }

    fn extract_pre(&self, el: &Element) -> (String, String) {
        let mut lang = String::new();
        for attr_source in std::iter::once(el).chain(el.children.iter().filter_map(|n| match n {
            Node::Element(e) if e.tag == "code" => Some(e),
            _ => None,
        })) {
            if let Some(class) = attr_source.attr("class") {
                for token in class.split_whitespace() {
                    if let Some(rest) = token.strip_prefix("language-") {
                        lang = sanitize_lang(rest);
                    } else if let Some(rest) = token.strip_prefix("lang-") {
                        lang = sanitize_lang(rest);
                    }
                }
            }
        }
        let text = pre_text(el);
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        (lang, normalized)
    }

    fn render_inline_element(&self, el: &Element) -> String {
        match el.tag.as_str() {
            "strong" | "b" => {
                wrap_emphasis(&render_inline_nodes(&el.children, &self.base_url), "**")
            }
            "em" | "i" => wrap_emphasis(&render_inline_nodes(&el.children, &self.base_url), "*"),
            "del" | "s" | "strike" => {
                wrap_emphasis(&render_inline_nodes(&el.children, &self.base_url), "~~")
            }
            "code" | "kbd" | "samp" => {
                let text = collapse_inline_text(&el.text_content());
                code_span(text.trim())
            }
            "a" => {
                let inner = normalize_inline(&render_inline_nodes(&el.children, &self.base_url));
                let Some(href_raw) = el.attr("href") else {
                    return inner;
                };
                let href = resolve_link(&self.base_url, href_raw);
                match href {
                    Some(url) => {
                        let label = if inner.trim().is_empty() {
                            url.clone()
                        } else {
                            inner
                        };
                        format!("[{label}]({})", url.replace(')', "%29"))
                    }
                    None => inner,
                }
            }
            "img" => {
                let alt = el.attr("alt").unwrap_or("").trim().to_owned();
                let Some(src_raw) = el.attr("src") else {
                    return String::new();
                };
                match resolve_link(&self.base_url, src_raw) {
                    Some(url) => format!("![{alt}]({})", url.replace(')', "%29")),
                    None => String::new(),
                }
            }
            "br" => "\n".to_owned(),
            _ => render_inline_nodes(&el.children, &self.base_url),
        }
    }

    fn render_list_lines(
        &self,
        el: &Element,
        ordered: bool,
        depth: usize,
        lines: &mut Vec<String>,
    ) {
        let start = el
            .attr("start")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1);
        let mut number = start;
        for child in &el.children {
            let Node::Element(item) = child else {
                continue;
            };
            if item.tag != "li" {
                continue;
            }
            let marker = if ordered {
                let m = format!("{number}. ");
                number += 1;
                m
            } else {
                "- ".to_owned()
            };
            self.render_list_item(item, &marker, depth, lines);
        }
    }

    fn render_list_item(
        &self,
        item: &Element,
        marker: &str,
        depth: usize,
        lines: &mut Vec<String>,
    ) {
        let base_indent = "  ".repeat(depth);
        let mut blocks: Vec<String> = Vec::new();
        let mut inline = String::new();
        let mut nested: Vec<(&Element, bool)> = Vec::new();
        for child in &item.children {
            match child {
                Node::Text(text) => inline.push_str(&collapse_inline_text(text)),
                Node::Element(child_el) => {
                    if is_skipped_tag(&child_el.tag) {
                        continue;
                    }
                    if child_el.tag == "ul" || child_el.tag == "ol" {
                        self.flush_inline(&mut inline, &mut blocks);
                        nested.push((child_el, child_el.tag == "ol"));
                    } else if child_el.tag == "br" {
                        inline.push('\n');
                    } else if is_block_tag(&child_el.tag) || child_el.tag == "table" {
                        self.flush_inline(&mut inline, &mut blocks);
                        self.render_block(child_el, &mut blocks);
                    } else {
                        inline.push_str(&self.render_inline_element(child_el));
                    }
                }
            }
        }
        self.flush_inline(&mut inline, &mut blocks);
        let continuation = " ".repeat(marker.len());
        if blocks.is_empty() {
            lines.push(format!("{base_indent}{marker}"));
        } else {
            for (index, block) in blocks.iter().enumerate() {
                let block_lines: Vec<&str> = block.lines().collect();
                for (line_idx, line) in block_lines.iter().enumerate() {
                    if index == 0 && line_idx == 0 {
                        lines.push(format!("{base_indent}{marker}{line}"));
                    } else if line.trim().is_empty() {
                        lines.push(format!("{base_indent}{continuation}"));
                    } else {
                        lines.push(format!("{base_indent}{continuation}{line}"));
                    }
                }
            }
        }
        for (list_el, is_ordered) in nested {
            self.render_list_lines(list_el, is_ordered, depth + 1, lines);
        }
    }

    fn render_table(&self, el: &Element) -> Option<String> {
        let mut rows: Vec<Vec<String>> = Vec::new();
        collect_table_rows(el, &mut rows, &self.base_url);
        if rows.is_empty() {
            return None;
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return None;
        }
        for row in &mut rows {
            while row.len() < cols {
                row.push(String::new());
            }
            for cell in row.iter_mut() {
                *cell = cell.replace('|', "\\|").replace('\n', " ");
            }
        }
        let mut lines = Vec::new();
        lines.push(format!("| {} |", rows[0].join(" | ")));
        let sep = vec!["---".to_owned(); cols].join(" | ");
        lines.push(format!("| {sep} |"));
        for row in rows.iter().skip(1) {
            lines.push(format!("| {} |", row.join(" | ")));
        }
        Some(lines.join("\n"))
    }
}

fn collect_table_rows(el: &Element, rows: &mut Vec<Vec<String>>, base_url: &str) {
    for child in &el.children {
        let Node::Element(child_el) = child else {
            continue;
        };
        match child_el.tag.as_str() {
            "tr" => {
                let mut row = Vec::new();
                for cell in &child_el.children {
                    if let Node::Element(cell_el) = cell
                        && matches!(cell_el.tag.as_str(), "td" | "th")
                    {
                        row.push(normalize_inline(&render_inline_nodes(
                            &cell_el.children,
                            base_url,
                        )));
                    }
                }
                if !row.is_empty() {
                    rows.push(row);
                }
            }
            "thead" | "tbody" | "tfoot" => collect_table_rows(child_el, rows, base_url),
            _ => {}
        }
    }
}

fn pre_text(el: &Element) -> String {
    let mut out = String::new();
    for child in &el.children {
        match child {
            Node::Text(text) => out.push_str(text),
            Node::Element(child_el) => {
                if child_el.tag == "br" {
                    out.push('\n');
                } else {
                    out.push_str(&pre_text(child_el));
                }
            }
        }
    }
    out
}

fn render_inline_nodes(nodes: &[Node], base_url: &str) -> String {
    let converter = Converter {
        base_url: base_url.to_owned(),
    };
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Text(text) => out.push_str(&collapse_inline_text(text)),
            Node::Element(el) => {
                if is_skipped_tag(&el.tag) {
                    continue;
                }
                out.push_str(&converter.render_inline_element(el));
            }
        }
    }
    out
}

fn collapse_inline_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn normalize_inline(input: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw_line in input.split('\n') {
        let mut cleaned = String::new();
        let mut last_space = false;
        for ch in raw_line.chars() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                if !last_space {
                    cleaned.push(' ');
                    last_space = true;
                }
            } else {
                cleaned.push(ch);
                last_space = false;
            }
        }
        lines.push(cleaned.trim().to_owned());
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn wrap_emphasis(inner: &str, marker: &str) -> String {
    let normalized = normalize_inline(inner);
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    format!("{marker}{trimmed}{marker}")
}

fn code_span(content: &str) -> String {
    if content.is_empty() {
        return "``".to_owned();
    }
    let mut fence_len = 1usize;
    let mut run = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            run += 1;
            fence_len = fence_len.max(run + 1);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(fence_len);
    let needs_pad = content.starts_with('`')
        || content.ends_with('`')
        || (content.starts_with(' ') && content.ends_with(' '));
    if needs_pad {
        format!("{fence} {content} {fence}")
    } else {
        format!("{fence}{content}{fence}")
    }
}

fn sanitize_lang(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
        .take(24)
        .collect()
}

fn resolve_link(base_url: &str, raw_href: &str) -> Option<String> {
    let href = raw_href.trim();
    if href.is_empty() {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    for bad in ["javascript:", "data:", "vbscript:"] {
        if lower.starts_with(bad) {
            return None;
        }
    }
    if href.starts_with('#') {
        let base = base_url.split('#').next().unwrap_or(base_url);
        return Some(format!("{base}{href}"));
    }
    let Some((scheme, _)) = href.split_once(':') else {
        // Relative URL.
        if href.starts_with("//") {
            let base_scheme = base_url.split_once("://").map_or("https", |(s, _)| s);
            return Some(format!("{base_scheme}:{href}"));
        }
        let Some((base_scheme, rest)) = base_url.split_once("://") else {
            return Some(href.to_owned());
        };
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let scheme_and_host = format!("{base_scheme}://{}", &rest[..authority_end]);
        if href.starts_with('/') {
            return Some(format!("{scheme_and_host}{href}"));
        }
        let path_and_more = &rest[authority_end..];
        let path_only = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        let base_dir = match path_only.rfind('/') {
            Some(idx) => &path_only[..=idx],
            None => "/",
        };
        let (rel_path, suffix) = match href.find(['?', '#']) {
            Some(idx) => (&href[..idx], &href[idx..]),
            None => (href, ""),
        };
        let joined = if rel_path.starts_with('/') {
            rel_path.to_owned()
        } else {
            format!("{base_dir}{rel_path}")
        };
        let normalized = normalize_url_path(&joined);
        return Some(format!("{scheme_and_host}{normalized}{suffix}"));
    };
    if matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto" | "tel"
    ) {
        Some(href.to_owned())
    } else {
        None
    }
}

fn normalize_url_path(path: &str) -> String {
    let leading = path.starts_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let body = segments.join("/");
    if leading {
        format!("/{body}")
    } else if body.is_empty() {
        "/".to_owned()
    } else {
        body
    }
}

/// Extracts readable article content from HTML and converts it to clean GFM Markdown.
#[must_use]
pub fn html_to_clipped_article(source_url: &str, html: &str) -> ClippedArticle {
    let tree = parse_html(html);
    let title = extract_title(&tree).unwrap_or_else(|| "Untitled".to_owned());
    let content_root: &[Node] = find_element(&tree, "article")
        .filter(|el| el.has_meaningful_text())
        .map(|el| el.children.as_slice())
        .or_else(|| {
            find_element(&tree, "main")
                .filter(|el| el.has_meaningful_text())
                .map(|el| el.children.as_slice())
        })
        .or_else(|| find_element(&tree, "body").map(|el| el.children.as_slice()))
        .unwrap_or(tree.as_slice());
    let converter = Converter::new(source_url);
    let blocks = converter.render_blocks(content_root);
    let markdown_body = blocks.join("\n\n").trim().to_owned();
    ClippedArticle {
        title,
        markdown_body,
        source_url: source_url.trim().to_owned(),
        clipped_at: chrono::Utc::now().to_rfc3339(),
    }
}

/// Builds clean GFM Markdown with YAML frontmatter for a clipped article.
#[must_use]
pub fn build_clipped_page_markdown(article: &ClippedArticle, extra_tags: &[String]) -> String {
    let mut tags: Vec<String> = Vec::new();
    tags.push("clipped".to_owned());
    for raw in extra_tags {
        for token in raw.split(|c: char| c == ',' || c.is_whitespace()) {
            if let Some(normalized) = normalize_tag(token)
                && !tags.contains(&normalized)
            {
                tags.push(normalized);
            }
        }
    }
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("title: {}\n", yaml_scalar(&article.title)));
    out.push_str(&format!("source: {}\n", yaml_scalar(&article.source_url)));
    out.push_str(&format!(
        "clipped_at: {}\n",
        yaml_scalar(&article.clipped_at)
    ));
    out.push_str(&format!("tags: [{}]\n", tags.join(", ")));
    out.push_str("---\n\n");
    if !article.markdown_body.trim().is_empty() {
        out.push_str(article.markdown_body.trim());
        out.push('\n');
    }
    out
}

fn yaml_scalar(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value.starts_with(' ')
        || value.ends_with(' ')
        || value.contains(": ")
        || value.ends_with(':')
        || value.contains(['#', '\n', '\r', '\t', '"', '\'', '[', ']', '{', '}']);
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
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Suggests a sanitized vault-relative Page path for a clipped title.
///
/// Uses `folder/Title.md` when a folder is supplied, or `Title.md` at the vault root.
#[must_use]
pub fn suggest_clip_path(title: &str, folder: Option<&str>) -> PagePath {
    let mut cleaned = String::new();
    let mut last_space = false;
    for ch in title.trim().chars() {
        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        };
        if mapped.is_whitespace() {
            if !last_space && !cleaned.is_empty() {
                cleaned.push(' ');
                last_space = true;
            }
        } else {
            cleaned.push(mapped);
            last_space = false;
        }
    }
    let mut filename = cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();
    if filename.chars().count() > 80 {
        filename = filename
            .chars()
            .take(80)
            .collect::<String>()
            .trim()
            .to_owned();
    }
    if filename.is_empty() || filename == "." || filename == ".." {
        filename = "Clipped Note".to_owned();
    }
    let folder = folder
        .map(str::trim)
        .map(|f| f.trim_matches('/'))
        .filter(|f| !f.is_empty());
    let raw = match folder {
        Some(dir) => format!("{dir}/{filename}.md"),
        None => format!("{filename}.md"),
    };
    PagePath::normalize_with_extension(&raw).unwrap_or_else(|_| {
        PagePath::new("Clipped Note.md").expect("static fallback path is valid")
    })
}

/// Resolves an optional custom clip destination (or trailing-slash folder) into a Page path.
pub fn resolve_clip_path(title: &str, custom_path: Option<&str>) -> Result<PagePath, String> {
    match custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) if raw.ends_with('/') => {
            let folder = raw.trim_end_matches('/');
            if folder.is_empty() {
                Ok(suggest_clip_path(title, None))
            } else {
                crate::domain::FolderPath::new(folder).map_err(|e| e.to_string())?;
                Ok(suggest_clip_path(title, Some(folder)))
            }
        }
        Some(raw) => PagePath::normalize_with_extension(raw).map_err(|e| e.to_string()),
        None => Ok(suggest_clip_path(title, Some("Clippings"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_frontmatter;

    #[test]
    fn validate_clip_url_allows_public_and_blocks_ssrf_and_bad_schemes() {
        assert_eq!(
            validate_clip_url("https://example.com/post", false).unwrap(),
            "https://example.com/post"
        );
        assert!(validate_clip_url("http://example.com/a?b=1#c", false).is_ok());
        assert!(validate_clip_url("https://8.8.8.8/x", false).is_ok());
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://example.com/file",
            "http://localhost/secret",
            "http://foo.localhost/secret",
            "http://printer.local/secret",
            "http://127.0.0.1/secret",
            "http://127.1.2.3/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://2130706433/",
            "http://0x7f000001/",
            "",
        ] {
            assert!(
                validate_clip_url(bad, false).is_err(),
                "should reject {bad}"
            );
        }
        assert!(validate_clip_url("http://127.0.0.1:8080/mock", true).is_ok());
        assert!(validate_clip_url("http://localhost:8080/mock", true).is_ok());
        assert!(validate_clip_url("file:///etc/passwd", true).is_err());
    }

    #[test]
    fn html_to_clipped_article_extracts_and_converts_gfm() {
        let html = r#"<!doctype html>
<html><head>
<title>Fallback Title</title>
<meta property="og:title" content="Tom &amp; Jerry&#39;s Guide">
<style>.hidden { display: none; }</style>
<script>window.alert("x")</script>
</head><body>
<nav>Home | About</nav>
<article>
<h1>Main Heading</h1>
<p>Hello <strong>bold</strong> and <em>italic</em> and <code>inline()</code>.</p>
<p><a href="/docs/page">Relative link</a> and <a href="javascript:alert(1)">bad link</a></p>
<ul><li>First</li><li>Second</li></ul>
<ol><li>One</li><li>Two</li></ol>
<blockquote><p>Quoted wisdom</p></blockquote>
<pre><code class="language-rust">fn main() {
    println!("hi");
}</code></pre>
<hr>
</article>
<footer>Copyright</footer>
</body></html>"#;
        let article = html_to_clipped_article("https://example.com/blog/guide", html);
        assert_eq!(article.title, "Tom & Jerry's Guide");
        assert_eq!(article.source_url, "https://example.com/blog/guide");
        assert!(article.clipped_at.contains('T'));
        let body = &article.markdown_body;
        assert!(body.contains("# Main Heading"), "{body}");
        assert!(body.contains("**bold**"), "{body}");
        assert!(body.contains("*italic*"), "{body}");
        assert!(body.contains("`inline()`"), "{body}");
        assert!(
            body.contains("[Relative link](https://example.com/docs/page)"),
            "{body}"
        );
        assert!(body.contains("bad link"), "{body}");
        assert!(!body.contains("javascript:"), "{body}");
        assert!(body.contains("- First"), "{body}");
        assert!(body.contains("- Second"), "{body}");
        assert!(body.contains("1. One"), "{body}");
        assert!(body.contains("2. Two"), "{body}");
        assert!(body.contains("> Quoted wisdom"), "{body}");
        assert!(body.contains("```rust"), "{body}");
        assert!(body.contains("println!(\"hi\");"), "{body}");
        assert!(body.contains("---"), "{body}");
        for leaked in ["display: none", "window.alert", "Home | About", "Copyright"] {
            assert!(!body.contains(leaked), "leaked {leaked}: {body}");
        }
        let page = build_clipped_page_markdown(
            &article,
            &["Research".to_owned(), "clipped, research".to_owned()],
        );
        assert!(page.starts_with("---\n"), "{page}");
        assert!(page.contains("title: \"Tom & Jerry's Guide\""), "{page}");
        assert!(
            page.contains("source: https://example.com/blog/guide"),
            "{page}"
        );
        assert!(page.contains("clipped_at: "), "{page}");
        assert!(page.contains("tags: [clipped, research]"), "{page}");
        let (fm, rest) = parse_frontmatter(&page);
        assert_eq!(fm.title.as_deref(), Some("Tom & Jerry's Guide"));
        assert!(rest.contains("# Main Heading"));
    }

    #[test]
    fn suggest_clip_path_sanitizes_titles_and_places_folder() {
        let path = suggest_clip_path("A/B: Test? *Name*", Some("Clippings"));
        assert_eq!(path.as_str(), "Clippings/A B Test Name.md");
        let root = suggest_clip_path("   ", None);
        assert_eq!(root.as_str(), "Clipped Note.md");
        let trailing = resolve_clip_path("Hello", Some("Work/")).unwrap();
        assert_eq!(trailing.as_str(), "Work/Hello.md");
        let custom = resolve_clip_path("Hello", Some("Work/Custom")).unwrap();
        assert_eq!(custom.as_str(), "Work/Custom.md");
    }
}
