//! Pure, unit-tested frontmatter property and tag helpers for the Page Properties inspector.

use std::collections::BTreeMap;

use rain_core::{Frontmatter, extract_frontmatter_tags, normalize_tag};

use crate::editor::model::EditorDoc;

/// System frontmatter fields owned by Rain and never editable as custom properties.
const RESERVED_KEYS: &[&str] = &["id", "title", "created", "updated"];

/// Validates and trims a custom frontmatter property key.
///
/// Keys must be non-empty YAML-safe identifiers using ASCII letters, digits, `_`, `-`, `.`
/// or `/`, and may not shadow Rain's reserved system fields or begin with `-`.
pub fn validate_property_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("Property key cannot be empty".to_owned());
    }
    let lower = key.to_ascii_lowercase();
    if RESERVED_KEYS.contains(&lower.as_str()) {
        return Err(format!("'{key}' is a reserved system field"));
    }
    if key.starts_with('-') {
        return Err("Property key cannot start with '-'".to_owned());
    }
    if key.contains(':') {
        return Err("Property key cannot contain ':'".to_owned());
    }
    if key.contains('\n') || key.contains('\r') {
        return Err("Property key cannot contain a newline".to_owned());
    }
    if key.contains('#') {
        return Err("Property key cannot contain '#'".to_owned());
    }
    if !key
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
    {
        return Err(
            "Property key may only use ASCII letters, digits, '_', '-', '.' and '/'".to_owned(),
        );
    }
    Ok(key.to_owned())
}

/// Sets or updates a custom frontmatter property in one undoable step.
pub fn set_page_property(doc: &mut EditorDoc, key: &str, value: &str) -> Result<(), String> {
    let key = validate_property_key(key)?;
    let value = value.trim_end_matches('\r').to_owned();
    let snapshot = doc.snapshot();
    doc.undo.push_before_edit(snapshot);
    doc.frontmatter.extra.insert(key.clone(), value.clone());
    doc.properties.set_editor_value(&key, &value);
    doc.mark_dirty();
    Ok(())
}

/// Removes a custom frontmatter property in one undoable step, returning `true` when present.
pub fn remove_page_property(doc: &mut EditorDoc, key: &str) -> bool {
    if !doc.frontmatter.extra.contains_key(key) {
        return false;
    }
    let snapshot = doc.snapshot();
    doc.undo.push_before_edit(snapshot);
    doc.frontmatter.extra.remove(key);
    doc.properties.editors.remove(key);
    doc.mark_dirty();
    true
}

/// Parses the frontmatter `tags` value supporting inline lists (`[a, b]`) and block lists.
#[must_use]
pub fn parse_frontmatter_tags(extra: &BTreeMap<String, String>) -> Vec<String> {
    let Some(raw) = extra.get("tags") else {
        return Vec::new();
    };
    let mut frontmatter = Frontmatter::default();
    frontmatter.extra.insert("tags".to_owned(), raw.clone());
    extract_frontmatter_tags(&frontmatter)
}

/// Formats tags as an inline YAML list suitable for the frontmatter `tags` value.
#[must_use]
pub fn format_frontmatter_tags(tags: &[String]) -> String {
    let normalized = normalized_tags(tags);
    format!("[{}]", normalized.join(", "))
}

/// Formats tags using the same inline/block YAML style as the existing value so edits keep
/// the author's formatting habit.
#[must_use]
pub fn format_frontmatter_tags_preserving(existing: Option<&str>, tags: &[String]) -> String {
    let normalized = normalized_tags(tags);
    if normalized.is_empty() {
        return "[]".to_owned();
    }
    let block_style =
        existing.is_some_and(|raw| raw.contains('\n') && !raw.trim_start().starts_with('['));
    if !block_style {
        return format!("[{}]", normalized.join(", "));
    }
    let indent = if existing.is_some_and(|raw| raw.lines().any(|line| line.starts_with("  -"))) {
        "  "
    } else {
        ""
    };
    let mut out = String::new();
    for tag in normalized {
        out.push('\n');
        out.push_str(indent);
        out.push_str("- ");
        out.push_str(&tag);
    }
    out
}

fn normalized_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in tags {
        if let Some(tag) = normalize_tag(raw)
            && !out.contains(&tag)
        {
            out.push(tag);
        }
    }
    out
}

/// Adds one normalized tag to the page's frontmatter `tags` list in one undoable step.
pub fn add_page_tag(doc: &mut EditorDoc, raw: &str) -> Result<(), String> {
    let Some(tag) = normalize_tag(raw) else {
        return Err(
            "Tag must start with a letter or '_' and use letters, digits, '_', '-' or '/'"
                .to_owned(),
        );
    };
    let mut tags = parse_frontmatter_tags(&doc.frontmatter.extra);
    if tags.contains(&tag) {
        return Ok(());
    }
    tags.push(tag);
    let existing = doc.frontmatter.extra.get("tags").cloned();
    let formatted = format_frontmatter_tags_preserving(existing.as_deref(), &tags);
    set_page_property(doc, "tags", &formatted)
}

/// Removes one tag from the page's frontmatter `tags` list in one undoable step.
pub fn remove_page_tag(doc: &mut EditorDoc, tag: &str) -> bool {
    let mut tags = parse_frontmatter_tags(&doc.frontmatter.extra);
    let before = tags.len();
    tags.retain(|existing| existing != tag);
    if tags.len() == before {
        return false;
    }
    if tags.is_empty() {
        return remove_page_property(doc, "tags");
    }
    let existing = doc.frontmatter.extra.get("tags").cloned();
    let formatted = format_frontmatter_tags_preserving(existing.as_deref(), &tags);
    set_page_property(doc, "tags", &formatted).is_ok()
}
