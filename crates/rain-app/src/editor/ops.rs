//! Pure, unit-tested block editing operations on [`EditorDoc`].

use rain_core::{
    BlockKind, Frontmatter, PagePath, PageRevision, parse_markdown, serialize_markdown,
};
use rune::{Mark, MarkRange, TextEdit};

use crate::editor::inline::{
    WIKILINK_PILL_PREFIX, markdown_to_text_edit, sanitize_external_url, text_edit_to_markdown,
};
use crate::editor::model::{
    EditorBlock, EditorBlockKind, EditorDoc, SlashCommand, SlashMenuState, WikilinkMenuState,
};
use crate::editor::table::{EditableTable, TableAlign, parse_tabular_paste};

const SHEET_EMBED_STARTER: &str = "path: Budget.sheet\nsheet: Sheet1\nrange: A1:F12";
const QUERY_EMBED_STARTER: &str =
    "tag: project\ncolumns: status, due\nsort: updated desc\nlimit: 20";

/// Starter Mermaid flowchart inserted by the `/mermaid` slash command.
pub const MERMAID_STARTER: &str =
    "flowchart TD\n  A[Start] --> B{Ready?}\n  B -->|Yes| C[Ship it]\n  B -->|No| D[Iterate]";

/// Checks if a `Paragraph` block begins with a live Markdown prefix trigger
/// (`# `, `## `, `### `, `- [ ] `, `[] `, `[x] `, `- `, `1. `, `> `, ```` ``` ````, `---`)
/// and converts the block in place.
pub fn check_live_prefix(doc: &mut EditorDoc, idx: usize) -> bool {
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    let text = block.edit.text.clone();
    let conversion: Option<(EditorBlockKind, usize)> =
        if matches!(block.kind, EditorBlockKind::Bullet) {
            if let Some(rest) = text
                .strip_prefix("[ ] ")
                .or_else(|| text.strip_prefix("[] "))
            {
                Some((
                    EditorBlockKind::Todo { checked: false },
                    text.len() - rest.len(),
                ))
            } else {
                text.strip_prefix("[x] ")
                    .or_else(|| text.strip_prefix("[X] "))
                    .map(|rest| {
                        (
                            EditorBlockKind::Todo { checked: true },
                            text.len() - rest.len(),
                        )
                    })
            }
        } else if !matches!(block.kind, EditorBlockKind::Paragraph) {
            return false;
        } else if let Some(rest) = text.strip_prefix("### ") {
            Some((
                EditorBlockKind::Heading { level: 3 },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text.strip_prefix("## ") {
            Some((
                EditorBlockKind::Heading { level: 2 },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text.strip_prefix("# ") {
            Some((
                EditorBlockKind::Heading { level: 1 },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text.strip_prefix("- [ ] ") {
            Some((
                EditorBlockKind::Todo { checked: false },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text
            .strip_prefix("- [x] ")
            .or_else(|| text.strip_prefix("- [X] "))
        {
            Some((
                EditorBlockKind::Todo { checked: true },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text.strip_prefix("[] ") {
            Some((
                EditorBlockKind::Todo { checked: false },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text
            .strip_prefix("[x] ")
            .or_else(|| text.strip_prefix("[X] "))
        {
            Some((
                EditorBlockKind::Todo { checked: true },
                text.len() - rest.len(),
            ))
        } else if let Some(rest) = text.strip_prefix("- ") {
            Some((EditorBlockKind::Bullet, text.len() - rest.len()))
        } else if let Some(rest) = text.strip_prefix("1. ") {
            Some((EditorBlockKind::Numbered, text.len() - rest.len()))
        } else if let Some(rest) = text.strip_prefix("> ") {
            Some((EditorBlockKind::Quote, text.len() - rest.len()))
        } else if text == "---" {
            Some((EditorBlockKind::Divider, text.len()))
        } else if let Some(lang) = text.strip_prefix("```") {
            let trimmed = lang.trim();
            let language = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            Some((EditorBlockKind::Code { language }, text.len()))
        } else {
            None
        };

    let Some((new_kind, strip_len)) = conversion else {
        return false;
    };

    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let was_focused = doc.blocks[idx].edit.focused;
    let block = &mut doc.blocks[idx];
    let remainder = if strip_len <= block.edit.text.len() {
        block.edit.text[strip_len..].to_owned()
    } else {
        String::new()
    };
    block.kind = new_kind;
    if matches!(block.kind, EditorBlockKind::Divider) {
        block.edit = TextEdit::new("");
        // Ensure user can keep typing right after a newly created divider.
        let new_id = doc.fresh_block_id();
        let mut next_edit = TextEdit::new("").rich();
        next_edit.focused = was_focused;
        doc.blocks.insert(
            idx + 1,
            EditorBlock {
                id: new_id,
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: next_edit,
            },
        );
        doc.focused_block = idx + 1;
    } else if matches!(block.kind, EditorBlockKind::Code { .. }) {
        let mut edit = TextEdit::new("").allow_color(true);
        edit.focused = was_focused;
        block.edit = edit;
        doc.focused_block = idx;
    } else {
        let mut edit = markdown_to_text_edit(&remainder);
        edit.anchor = 0;
        edit.focus = 0;
        edit.focused = was_focused;
        block.edit = edit;
        doc.focused_block = idx;
    }
    doc.slash_menu = None;
    doc.mark_dirty();
    true
}

/// Handles `Enter` inside a block: splits at caret, continues lists, or downgrades empty list items.
///
/// Returns the block index that should receive focus next.
pub fn split_block_on_enter(doc: &mut EditorDoc, idx: usize) -> usize {
    if idx >= doc.blocks.len() {
        return 0;
    }
    if matches!(doc.blocks[idx].kind, EditorBlockKind::Image { .. }) {
        let snap = doc.snapshot();
        doc.undo.push_before_edit(snap);
        let new_id = doc.fresh_block_id();
        doc.blocks.insert(
            idx + 1,
            EditorBlock {
                id: new_id,
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: TextEdit::new("").rich(),
            },
        );
        doc.focused_block = idx + 1;
        doc.slash_menu = None;
        doc.wikilink_menu = None;
        doc.mark_dirty();
        return idx + 1;
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let is_empty_list = doc.blocks[idx].is_list_item() && doc.blocks[idx].edit.text.is_empty();
    if is_empty_list {
        if doc.blocks[idx].indent > 0 {
            doc.blocks[idx].indent -= 1;
        } else {
            doc.blocks[idx].kind = EditorBlockKind::Paragraph;
        }
        doc.mark_dirty();
        return idx;
    }

    let (before, after, had_marks, next_kind, next_indent) = {
        let b = &doc.blocks[idx];
        let caret = b.edit.focus.min(b.edit.text.len());
        let caret = clamp_boundary(&b.edit.text, caret);
        let full = text_edit_to_markdown(&b.edit);
        let had_marks = !b.edit.marks().is_empty();
        let (left_str, right_str) = if !had_marks {
            (
                b.edit.text[..caret].to_owned(),
                b.edit.text[caret..].to_owned(),
            )
        } else if caret == b.edit.text.len() {
            (full, String::new())
        } else if caret == 0 {
            (String::new(), full)
        } else {
            (
                b.edit.text[..caret].to_owned(),
                b.edit.text[caret..].to_owned(),
            )
        };
        let next_kind = match &b.kind {
            EditorBlockKind::Todo { .. } => EditorBlockKind::Todo { checked: false },
            EditorBlockKind::Bullet => EditorBlockKind::Bullet,
            EditorBlockKind::Numbered => EditorBlockKind::Numbered,
            _ => EditorBlockKind::Paragraph,
        };
        let next_indent = if b.is_list_item() { b.indent } else { 0 };
        (left_str, right_str, had_marks, next_kind, next_indent)
    };

    doc.blocks[idx].edit = if had_marks {
        markdown_to_text_edit(&before)
    } else {
        TextEdit::new(before).rich()
    };
    let end_len = doc.blocks[idx].edit.text.len();
    doc.blocks[idx].edit.anchor = end_len;
    doc.blocks[idx].edit.focus = end_len;

    let new_id = doc.fresh_block_id();
    doc.blocks.insert(
        idx + 1,
        EditorBlock {
            id: new_id,
            indent: next_indent,
            kind: next_kind,
            edit: if had_marks {
                markdown_to_text_edit(&after)
            } else {
                TextEdit::new(after).rich()
            },
        },
    );
    doc.blocks[idx + 1].edit.anchor = 0;
    doc.blocks[idx + 1].edit.focus = 0;
    doc.focused_block = idx + 1;
    doc.slash_menu = None;
    doc.wikilink_menu = None;
    doc.mark_dirty();
    idx + 1
}

/// Handles `Backspace` at caret offset 0 with an empty selection.
///
/// Outdents -> downgrades non-paragraph to paragraph -> merges into previous block (or deletes divider).
/// Returns the block index to focus if the active block changed.
pub fn backspace_at_start(doc: &mut EditorDoc, idx: usize) -> Option<usize> {
    let block = doc.blocks.get(idx)?;
    if block.edit.anchor != 0 || block.edit.focus != 0 {
        return None;
    }

    if matches!(block.kind, EditorBlockKind::Image { .. }) {
        if !block.edit.text.is_empty() {
            return None;
        }
        let snap = doc.snapshot();
        doc.undo.push_before_edit(snap);
        doc.blocks.remove(idx);
        if doc.blocks.is_empty() {
            let new_id = doc.fresh_block_id();
            doc.blocks.push(EditorBlock {
                id: new_id,
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: TextEdit::new("").rich(),
            });
        }
        let focus = idx.min(doc.blocks.len().saturating_sub(1));
        doc.focused_block = focus;
        doc.slash_menu = None;
        doc.wikilink_menu = None;
        doc.mark_dirty();
        return Some(focus);
    }

    let snap = doc.snapshot();
    if block.indent > 0 {
        doc.undo.push_before_edit(snap);
        doc.blocks[idx].indent -= 1;
        doc.mark_dirty();
        return Some(idx);
    }

    if !matches!(block.kind, EditorBlockKind::Paragraph) {
        doc.undo.push_before_edit(snap);
        doc.blocks[idx].kind = EditorBlockKind::Paragraph;
        doc.mark_dirty();
        return Some(idx);
    }

    if idx == 0 {
        return None;
    }

    doc.undo.push_before_edit(snap);
    if matches!(doc.blocks[idx - 1].kind, EditorBlockKind::Divider) {
        doc.blocks.remove(idx - 1);
        doc.focused_block = idx - 1;
        doc.mark_dirty();
        return Some(idx - 1);
    }

    if !doc.blocks[idx - 1].is_text_editable() {
        return None;
    }

    let removed = doc.blocks.remove(idx);
    let prev = &mut doc.blocks[idx - 1];
    let join_pos = prev.edit.text.len();
    let had_marks = !prev.edit.marks().is_empty() || !removed.edit.marks().is_empty();
    let prev_md = text_edit_to_markdown(&prev.edit);
    let cur_md = text_edit_to_markdown(&removed.edit);
    let merged_md = format!("{prev_md}{cur_md}");
    prev.edit = if had_marks {
        markdown_to_text_edit(&merged_md)
    } else {
        TextEdit::new(merged_md).rich()
    };
    let clamped = clamp_boundary(&prev.edit.text, join_pos);
    prev.edit.anchor = clamped;
    prev.edit.focus = clamped;
    prev.edit.focused = removed.edit.focused;
    doc.focused_block = idx - 1;
    doc.mark_dirty();
    Some(idx - 1)
}

/// Adjusts indentation depth of block `idx` within `0..=6`.
pub fn indent_block(doc: &mut EditorDoc, idx: usize, delta: i8) -> bool {
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    let next = (i16::from(block.indent) + i16::from(delta)).clamp(0, 6) as u8;
    if next == block.indent {
        return false;
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);
    doc.blocks[idx].indent = next;
    doc.mark_dirty();
    true
}

/// Moves block `idx` up (`delta < 0`) or down (`delta > 0`).
pub fn reorder_block(doc: &mut EditorDoc, idx: usize, delta: i8) -> Option<usize> {
    let target = if delta < 0 {
        idx.checked_sub(1)?
    } else {
        let t = idx + 1;
        if t >= doc.blocks.len() {
            return None;
        }
        t
    };
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);
    doc.blocks.swap(idx, target);
    doc.focused_block = target;
    doc.mark_dirty();
    Some(target)
}

/// Normalizes a raw language picker value into a Markdown fence language.
///
/// Empty and `plain` values clear the language (bare fence); anything else is trimmed.
#[must_use]
pub fn normalize_code_language(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("plain") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Updates a `Code` block's fence language, recording an undo snapshot when it changes.
pub fn set_code_block_language(doc: &mut EditorDoc, idx: usize, raw: &str) -> bool {
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    let EditorBlockKind::Code { language } = &block.kind else {
        return false;
    };
    let next = normalize_code_language(raw);
    if *language == next {
        return false;
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);
    doc.blocks[idx].kind = EditorBlockKind::Code { language: next };
    doc.mark_dirty();
    true
}

/// Toggles a `Todo` block's checkbox.
pub fn toggle_todo_block(doc: &mut EditorDoc, idx: usize) -> bool {
    let Some(block) = doc.blocks.get_mut(idx) else {
        return false;
    };
    if let EditorBlockKind::Todo { checked: _ } = &mut block.kind {
        let snap = doc.snapshot();
        doc.undo.push_before_edit(snap);
        if let EditorBlockKind::Todo { checked } = &mut doc.blocks[idx].kind {
            *checked = !*checked;
        }
        doc.mark_dirty();
        true
    } else {
        false
    }
}

/// Applies a mutation to a `Table` block, recording an undo snapshot when it changes.
fn with_table(doc: &mut EditorDoc, idx: usize, f: impl FnOnce(&mut EditableTable) -> bool) -> bool {
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    if !matches!(block.kind, EditorBlockKind::Table(_)) {
        return false;
    }
    let snap = doc.snapshot();
    let changed = match &mut doc.blocks[idx].kind {
        EditorBlockKind::Table(table) => f(table),
        _ => false,
    };
    if changed {
        doc.undo.push_before_edit(snap);
        doc.mark_dirty();
    }
    changed
}

/// Appends an empty row to the table block at `idx`.
pub fn table_add_row(doc: &mut EditorDoc, idx: usize) -> bool {
    with_table(doc, idx, |table| {
        table.add_row();
        true
    })
}

/// Removes body row `row` from the table block at `idx`.
pub fn table_remove_row(doc: &mut EditorDoc, idx: usize, row: usize) -> bool {
    with_table(doc, idx, |table| table.remove_row(row))
}

/// Appends an empty column to the table block at `idx`.
pub fn table_add_column(doc: &mut EditorDoc, idx: usize) -> bool {
    with_table(doc, idx, |table| {
        table.add_column();
        true
    })
}

/// Removes column `col` from the table block at `idx`, keeping at least one column.
pub fn table_remove_column(doc: &mut EditorDoc, idx: usize, col: usize) -> bool {
    with_table(doc, idx, |table| table.remove_column(col))
}

/// Cycles alignment for column `col` of the table block at `idx`.
pub fn table_cycle_alignment(doc: &mut EditorDoc, idx: usize, col: usize) -> bool {
    with_table(doc, idx, |table| table.cycle_alignment(col))
}

/// Toggles inline raw editing for a `RawExtension` block, syncing its `TextEdit` with `body`.
pub fn toggle_raw_edit(doc: &mut EditorDoc, idx: usize) -> bool {
    let Some(block) = doc.blocks.get_mut(idx) else {
        return false;
    };
    let EditorBlock { kind, edit, .. } = block;
    if let EditorBlockKind::RawExtension {
        body,
        raw_edit_open,
        ..
    } = kind
    {
        *raw_edit_open = !*raw_edit_open;
        *edit = TextEdit::new(body.clone());
        true
    } else {
        false
    }
}

/// Copies the raw extension's `TextEdit` into its `body` while raw editing is open.
///
/// Returns `true` when the body changed.
pub fn sync_raw_extension_body(doc: &mut EditorDoc, idx: usize) -> bool {
    let Some(block) = doc.blocks.get_mut(idx) else {
        return false;
    };
    let value = block.edit.text.clone();
    if let EditorBlockKind::RawExtension {
        body,
        raw_edit_open: true,
        ..
    } = &mut block.kind
        && *body != value
    {
        *body = value;
        return true;
    }
    false
}

/// Updates the active `/` slash menu based on block `idx`'s current text.
pub fn sync_slash_menu(doc: &mut EditorDoc, idx: usize) {
    let Some(block) = doc.blocks.get(idx) else {
        doc.slash_menu = None;
        return;
    };
    if !matches!(block.kind, EditorBlockKind::Paragraph) {
        doc.slash_menu = None;
        return;
    }
    if let Some(query) = block.edit.text.strip_prefix('/')
        && !query.contains(' ')
    {
        let selected = doc
            .slash_menu
            .as_ref()
            .filter(|m| m.block_idx == idx)
            .map_or(0, |m| m.selected);
        let count = SlashCommand::filter(query).len();
        doc.slash_menu = Some(SlashMenuState {
            block_idx: idx,
            query: query.to_owned(),
            selected: if count == 0 {
                0
            } else {
                selected.min(count - 1)
            },
        });
    } else if doc.slash_menu.as_ref().is_some_and(|m| m.block_idx == idx) {
        doc.slash_menu = None;
    }
}

/// Applies the selected [`SlashCommand`] to the active slash-menu block.
pub fn apply_slash_command(doc: &mut EditorDoc, cmd: SlashCommand) -> bool {
    let Some(menu) = doc.slash_menu.take() else {
        return false;
    };
    let idx = menu.block_idx;
    if idx >= doc.blocks.len() {
        return false;
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let kind = match cmd {
        SlashCommand::Paragraph => EditorBlockKind::Paragraph,
        SlashCommand::Heading1 => EditorBlockKind::Heading { level: 1 },
        SlashCommand::Heading2 => EditorBlockKind::Heading { level: 2 },
        SlashCommand::Heading3 => EditorBlockKind::Heading { level: 3 },
        SlashCommand::Todo => EditorBlockKind::Todo { checked: false },
        SlashCommand::Bullet => EditorBlockKind::Bullet,
        SlashCommand::Numbered => EditorBlockKind::Numbered,
        SlashCommand::Quote | SlashCommand::Callout => EditorBlockKind::Quote,
        SlashCommand::Code => EditorBlockKind::Code { language: None },
        SlashCommand::Mermaid => EditorBlockKind::Code {
            language: Some("mermaid".to_owned()),
        },
        SlashCommand::Divider => EditorBlockKind::Divider,
        SlashCommand::Image => EditorBlockKind::Image {
            alt: String::new(),
            url: String::new(),
        },
        SlashCommand::Table => EditorBlockKind::Table(EditableTable::default_empty()),
        SlashCommand::EmbedSheet => EditorBlockKind::RawExtension {
            kind: "rain-sheet".to_owned(),
            body: SHEET_EMBED_STARTER.to_owned(),
            raw_edit_open: true,
        },
        SlashCommand::EmbedQuery => EditorBlockKind::RawExtension {
            kind: "rain-query".to_owned(),
            body: QUERY_EMBED_STARTER.to_owned(),
            raw_edit_open: true,
        },
    };

    let was_focused = doc.blocks[idx].edit.focused;
    let mut edit = match &kind {
        EditorBlockKind::Quote if matches!(cmd, SlashCommand::Callout) => {
            let mut edit = TextEdit::new("[!note] ").rich();
            let end = edit.text.len();
            edit.anchor = end;
            edit.focus = end;
            edit
        }
        EditorBlockKind::Code { .. } if matches!(cmd, SlashCommand::Mermaid) => {
            let mut edit = TextEdit::new(MERMAID_STARTER).allow_color(true);
            let end = edit.text.len();
            edit.anchor = end;
            edit.focus = end;
            edit
        }
        EditorBlockKind::Code { .. } => TextEdit::new("").allow_color(true),
        EditorBlockKind::RawExtension {
            body,
            raw_edit_open: true,
            ..
        } => TextEdit::new(body.clone()),
        _ => TextEdit::new("").rich(),
    };
    if !matches!(
        cmd,
        SlashCommand::Divider | SlashCommand::Table | SlashCommand::Image
    ) {
        edit.focused = was_focused;
    }
    doc.blocks[idx].kind = kind;
    doc.blocks[idx].edit = edit;
    if matches!(cmd, SlashCommand::Mermaid) {
        let block_id = doc.blocks[idx].id.clone();
        doc.mermaid_edit_blocks.insert(block_id);
    }
    if matches!(cmd, SlashCommand::Divider) {
        let new_id = doc.fresh_block_id();
        let mut next_edit = TextEdit::new("").rich();
        next_edit.focused = was_focused;
        doc.blocks.insert(
            idx + 1,
            EditorBlock {
                id: new_id,
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: next_edit,
            },
        );
        doc.focused_block = idx + 1;
    } else {
        doc.focused_block = idx;
    }
    doc.mark_dirty();
    true
}

/// Updates the active `[[` wikilink autocomplete menu based on the caret position.
pub fn sync_wikilink_menu(doc: &mut EditorDoc, idx: usize) {
    let Some(block) = doc.blocks.get(idx) else {
        doc.wikilink_menu = None;
        return;
    };
    if !block.is_text_editable() || matches!(block.kind, EditorBlockKind::Code { .. }) {
        doc.wikilink_menu = None;
        return;
    }
    let text = &block.edit.text;
    let caret = clamp_boundary(text, block.edit.focus.min(text.len()));
    let before = &text[..caret];
    if let Some(open_pos) = before.rfind("[[") {
        let query = &before[open_pos + 2..];
        if !query.contains(']') && !query.contains('\n') {
            let selected = doc
                .wikilink_menu
                .as_ref()
                .filter(|m| m.block_idx == idx)
                .map_or(0, |m| m.selected);
            doc.wikilink_menu = Some(WikilinkMenuState {
                block_idx: idx,
                trigger_byte: open_pos,
                query: query.to_owned(),
                selected,
            });
            return;
        }
    }
    if doc
        .wikilink_menu
        .as_ref()
        .is_some_and(|m| m.block_idx == idx)
    {
        doc.wikilink_menu = None;
    }
}

/// Replaces the active `[[query` trigger with an atomic `wikilink:<target>` pill.
pub fn apply_wikilink_selection(doc: &mut EditorDoc, target: &str) -> bool {
    let Some(menu) = doc.wikilink_menu.take() else {
        return false;
    };
    let idx = menu.block_idx;
    if idx >= doc.blocks.len() {
        return false;
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let edit = &mut doc.blocks[idx].edit;
    let caret = clamp_boundary(&edit.text, edit.focus.min(edit.text.len()));
    let start = clamp_boundary(&edit.text, menu.trigger_byte.min(caret));
    edit.anchor = start;
    edit.focus = caret;
    edit.insert_pill(format!("{WIKILINK_PILL_PREFIX}{target}"), target);
    let _ = Mark::Bold; // keeps inline module aligned with rune::Mark
    doc.mark_dirty();
    true
}

/// Replaces `text[start..end]` with `label` (or `url` when the label is blank) while
/// applying a validated external `Mark::Link(url)` over the replacement, preserving all
/// other marks. Records a page-level undo snapshot and marks the document dirty.
pub fn apply_inline_link(
    doc: &mut EditorDoc,
    block_idx: usize,
    start: usize,
    end: usize,
    label: &str,
    url: &str,
) -> bool {
    let Some(safe_url) = sanitize_external_url(url) else {
        return false;
    };
    let Some(block) = doc.blocks.get(block_idx) else {
        return false;
    };
    if matches!(block.kind, EditorBlockKind::Code { .. }) {
        return false;
    }
    let old_text = block.edit.text.clone();
    if start > end
        || end > old_text.len()
        || !old_text.is_char_boundary(start)
        || !old_text.is_char_boundary(end)
    {
        return false;
    }
    let replacement = if label.trim().is_empty() {
        safe_url.clone()
    } else {
        label.to_owned()
    };
    let new_text = format!("{}{}{}", &old_text[..start], replacement, &old_text[end..]);
    let new_end = start + replacement.len();
    let delta = i64::try_from(new_end).unwrap_or(0) - i64::try_from(end).unwrap_or(0);
    let shift = |offset: usize, delta: i64| -> usize {
        usize::try_from(i64::try_from(offset).unwrap_or(0) + delta).unwrap_or(0)
    };

    let old_marks = block.edit.marks().to_vec();
    let mut new_marks: Vec<MarkRange> = Vec::with_capacity(old_marks.len() + 1);
    for m in old_marks {
        if m.end <= start {
            new_marks.push(m);
            continue;
        }
        if m.start >= end {
            let s = shift(m.start, delta);
            let e = shift(m.end, delta);
            if s < e {
                new_marks.push(MarkRange::new(s..e, m.mark));
            }
            continue;
        }
        match &m.mark {
            Mark::Link(_) => {}
            Mark::Pill(_) => {}
            _ => {
                let ms = if m.start < start { m.start } else { start };
                let me = if m.end > end {
                    shift(m.end, delta)
                } else {
                    new_end
                };
                if ms < me {
                    new_marks.push(MarkRange::new(ms..me, m.mark.clone()));
                }
            }
        }
    }
    new_marks.push(MarkRange::new(start..new_end, Mark::Link(safe_url)));

    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);
    let edit = &mut doc.blocks[block_idx].edit;
    edit.amend_text(new_text);
    edit.set_marks(new_marks);
    edit.set_caret(new_end);
    doc.mark_dirty();
    true
}

/// Removes any `Mark::Link` mark overlapping `text[start..end]` while keeping the text.
/// Records a page-level undo snapshot and marks the document dirty.
pub fn remove_inline_link(doc: &mut EditorDoc, block_idx: usize, start: usize, end: usize) -> bool {
    let Some(block) = doc.blocks.get(block_idx) else {
        return false;
    };
    if matches!(block.kind, EditorBlockKind::Code { .. }) {
        return false;
    }
    let text_len = block.edit.text.len();
    if start > end
        || end > text_len
        || !block.edit.text.is_char_boundary(start)
        || !block.edit.text.is_char_boundary(end)
    {
        return false;
    }
    let (start, end) = if start == end {
        match block
            .edit
            .marks()
            .iter()
            .find(|m| matches!(m.mark, Mark::Link(_)) && m.start <= start && start < m.end)
        {
            Some(m) => (m.start, m.end),
            None => return false,
        }
    } else {
        (start, end)
    };
    let has_link = block
        .edit
        .marks()
        .iter()
        .any(|m| matches!(m.mark, Mark::Link(_)) && m.start < end && m.end > start);
    if !has_link {
        return false;
    }
    let old_marks = block.edit.marks().to_vec();
    let mut new_marks: Vec<MarkRange> = Vec::with_capacity(old_marks.len());
    for m in old_marks {
        if matches!(m.mark, Mark::Link(_)) && m.start < end && m.end > start {
            if m.start < start {
                new_marks.push(MarkRange::new(m.start..start, m.mark.clone()));
            }
            if m.end > end {
                new_marks.push(MarkRange::new(end..m.end, m.mark));
            }
        } else {
            new_marks.push(m);
        }
    }
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);
    let edit = &mut doc.blocks[block_idx].edit;
    edit.set_marks(new_marks);
    edit.set_selection(start, end);
    doc.mark_dirty();
    true
}

/// Splits a rich [`TextEdit`] into the slice `from..to`, preserving inline marks.
fn slice_text_edit(edit: &TextEdit, from: usize, to: usize) -> TextEdit {
    let len = edit.text.len();
    let from = from.min(len);
    let to = to.max(from).min(len);
    let mut out = TextEdit::new(edit.text[from..to].to_owned()).rich();
    let marks: Vec<MarkRange> = edit
        .marks()
        .iter()
        .filter_map(|m| {
            let s = m.start.max(from).min(to);
            let e = m.end.min(to);
            if s < e {
                Some(MarkRange::new(s - from..e - from, m.mark.clone()))
            } else {
                None
            }
        })
        .collect();
    if !marks.is_empty() {
        out.set_marks(marks);
    }
    out
}

/// Parses pasted Markdown into blocks and splices them into prose-like block `idx`.
///
/// Only intercepts multi-line pastes, or a single-line structured construct pasted into an
/// empty `Paragraph`. Never intercepts into `Code`, `Table`, `Image`, or `RawExtension`.
/// Returns the index of the last pasted block, with the whole paste taking one undo step.
pub fn paste_markdown_blocks(doc: &mut EditorDoc, idx: usize, raw_text: &str) -> Option<usize> {
    let block = doc.blocks.get(idx)?;
    let kind_allowed = matches!(
        block.kind,
        EditorBlockKind::Paragraph
            | EditorBlockKind::Heading { .. }
            | EditorBlockKind::Todo { .. }
            | EditorBlockKind::Bullet
            | EditorBlockKind::Numbered
            | EditorBlockKind::Quote
    );
    if !kind_allowed {
        return None;
    }
    if !looks_like_markdown_table(raw_text)
        && let Some(grid) = parse_tabular_paste(raw_text)
        && grid.len() >= 2
        && grid[0].len() >= 2
    {
        let indent = block.indent;
        let pasted = vec![EditorBlock {
            id: doc.fresh_block_id(),
            indent,
            kind: EditorBlockKind::Table(editable_table_from_grid(&grid)),
            edit: TextEdit::new(""),
        }];
        return Some(splice_pasted_blocks(doc, idx, pasted));
    }
    let target_is_empty_paragraph =
        matches!(block.kind, EditorBlockKind::Paragraph) && block.edit.text.is_empty();
    let multi_line = raw_text.contains('\n') || raw_text.contains('\r');

    let parsed = parse_markdown(
        PagePath::new("paste.md").expect("valid paste path"),
        PageRevision::new(1),
        raw_text,
    )
    .blocks;
    if parsed.is_empty() {
        return None;
    }
    if !multi_line {
        let structured = parsed.iter().any(|b| match &b.kind {
            BlockKind::Heading { .. }
            | BlockKind::Todo { .. }
            | BlockKind::Bullet { .. }
            | BlockKind::Numbered { .. }
            | BlockKind::Quote { .. }
            | BlockKind::Code { .. }
            | BlockKind::Divider => true,
            BlockKind::RawExtension { kind, .. } => kind == "table",
            _ => false,
        });
        if !(target_is_empty_paragraph && structured) {
            return None;
        }
    }

    let mut pasted: Vec<EditorBlock> = Vec::with_capacity(parsed.len());
    for core in &parsed {
        let mut edit_block = EditorBlock::from_core(core);
        edit_block.id = doc.fresh_block_id();
        pasted.push(edit_block);
    }
    Some(splice_pasted_blocks(doc, idx, pasted))
}

fn looks_like_markdown_table(raw: &str) -> bool {
    raw.lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.trim_start().starts_with('|'))
}

fn editable_table_from_grid(grid: &[Vec<String>]) -> EditableTable {
    let cols = grid.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let mut headers: Vec<TextEdit> = grid
        .first()
        .map(|row| row.iter().cloned().map(TextEdit::new).collect())
        .unwrap_or_default();
    while headers.len() < cols {
        headers.push(TextEdit::new(""));
    }
    headers.truncate(cols);
    let mut rows = Vec::with_capacity(grid.len().saturating_sub(1));
    for source_row in grid.iter().skip(1) {
        let mut row: Vec<TextEdit> = source_row.iter().cloned().map(TextEdit::new).collect();
        while row.len() < cols {
            row.push(TextEdit::new(""));
        }
        row.truncate(cols);
        rows.push(row);
    }
    EditableTable {
        headers,
        alignments: vec![TableAlign::None; cols],
        rows,
    }
}

fn splice_pasted_blocks(doc: &mut EditorDoc, idx: usize, pasted: Vec<EditorBlock>) -> usize {
    let count = pasted.len();
    let target = &doc.blocks[idx];
    let target_indent = target.indent;
    let target_is_paragraph = matches!(target.kind, EditorBlockKind::Paragraph);
    let original_edit = target.edit.clone();
    let original_len = original_edit.text.len();
    let (start, end) = original_edit.range();
    let start = start.min(original_len);
    let end = end.clamp(start, original_len);
    let prefix_empty = start == 0;
    let suffix_nonempty = end < original_len;
    let suffix_edit = suffix_nonempty.then(|| slice_text_edit(&original_edit, end, original_len));

    let snapshot = doc.snapshot();
    doc.undo.push_before_edit(snapshot);

    let focus_idx = if prefix_empty && target_is_paragraph {
        doc.blocks.remove(idx);
        for (offset, pasted_block) in pasted.into_iter().enumerate() {
            doc.blocks.insert(idx + offset, pasted_block);
        }
        if let Some(suffix_edit) = suffix_edit {
            let id = doc.fresh_block_id();
            doc.blocks.insert(
                idx + count,
                EditorBlock {
                    id,
                    indent: target_indent,
                    kind: EditorBlockKind::Paragraph,
                    edit: suffix_edit,
                },
            );
        }
        idx + count - 1
    } else {
        let prefix_edit = slice_text_edit(&original_edit, 0, start);
        doc.blocks[idx].edit = prefix_edit;
        for (offset, pasted_block) in pasted.into_iter().enumerate() {
            doc.blocks.insert(idx + 1 + offset, pasted_block);
        }
        if let Some(suffix_edit) = suffix_edit {
            let id = doc.fresh_block_id();
            doc.blocks.insert(
                idx + 1 + count,
                EditorBlock {
                    id,
                    indent: target_indent,
                    kind: EditorBlockKind::Paragraph,
                    edit: suffix_edit,
                },
            );
        }
        idx + count
    };

    doc.focused_block = focus_idx.min(doc.blocks.len() - 1);
    doc.selected_blocks = None;
    doc.slash_menu = None;
    doc.wikilink_menu = None;
    doc.mark_dirty();
    doc.focused_block
}

/// Pastes a TSV/CSV grid into a table starting at `(is_header, row_idx, col_idx)`,
/// auto-expanding columns and body rows as needed. The whole paste is one undo step.
pub fn paste_tsv_into_table(
    doc: &mut EditorDoc,
    idx: usize,
    is_header: bool,
    row_idx: usize,
    col_idx: usize,
    raw: &str,
) -> bool {
    let Some(grid) = parse_tabular_paste(raw) else {
        return false;
    };
    let paste_cols = grid.iter().map(Vec::len).max().unwrap_or(0);
    if paste_cols == 0 {
        return false;
    }
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    if !matches!(block.kind, EditorBlockKind::Table(_)) {
        return false;
    }
    let snapshot = doc.snapshot();
    let EditorBlockKind::Table(table) = &mut doc.blocks[idx].kind else {
        return false;
    };
    let needed_cols = col_idx.saturating_add(paste_cols);
    while table.headers.len() < needed_cols {
        table.add_column();
    }
    let needed_body_rows = if is_header {
        grid.len().saturating_sub(1)
    } else {
        row_idx.saturating_add(grid.len())
    };
    while table.rows.len() < needed_body_rows {
        table.add_row();
    }
    for (r, cells) in grid.iter().enumerate() {
        let target_body = if is_header {
            if r == 0 { None } else { Some(r - 1) }
        } else {
            Some(row_idx + r)
        };
        for (c, value) in cells.iter().enumerate() {
            let col = col_idx + c;
            match target_body {
                None => {
                    if let Some(cell) = table.headers.get_mut(col) {
                        cell.replace_text(value);
                    }
                }
                Some(body_row) => {
                    if let Some(cell) = table
                        .rows
                        .get_mut(body_row)
                        .and_then(|row| row.get_mut(col))
                    {
                        cell.replace_text(value);
                    }
                }
            }
        }
    }
    doc.undo.push_before_edit(snapshot);
    doc.mark_dirty();
    true
}

/// Extends or starts a cross-block selection by moving the focus end `delta` blocks.
///
/// Starts from `focused_block` when no block selection is active. Returns the newly
/// focused block index.
pub fn extend_block_selection(doc: &mut EditorDoc, delta: i8) -> Option<usize> {
    if doc.blocks.is_empty() {
        return None;
    }
    let len = doc.blocks.len();
    let (anchor, current) = match doc.selected_blocks {
        Some((anchor, focus)) => (anchor.min(len - 1), focus.min(len - 1)),
        None => {
            let focus = doc.focused_block.min(len - 1);
            (focus, focus)
        }
    };
    let next = (current as i16 + i16::from(delta)).clamp(0, (len - 1) as i16) as usize;
    doc.selected_blocks = Some((anchor.min(len - 1), next));
    doc.focused_block = next;
    Some(next)
}

/// Selects every block in the document. Returns `false` when there are no blocks.
pub fn select_all_blocks(doc: &mut EditorDoc) -> bool {
    if doc.blocks.is_empty() {
        return false;
    }
    doc.selected_blocks = Some((0, doc.blocks.len() - 1));
    true
}

/// Serializes the selected block range to canonical GFM Markdown.
pub fn copy_selected_blocks_markdown(doc: &EditorDoc) -> Option<String> {
    let range = doc.selected_block_range()?;
    let core = doc.to_core_blocks();
    let lo = *range.start();
    let hi = *range.end();
    let selected = core.get(lo..=hi)?;
    Some(serialize_markdown(&Frontmatter::default(), selected))
}

/// Deletes the selected block range in one undo step, inserting an empty paragraph if empty.
///
/// Returns the block index that should receive focus next.
pub fn delete_selected_blocks(doc: &mut EditorDoc) -> Option<usize> {
    let range = doc.selected_block_range()?;
    let lo = *range.start();
    let hi = *range.end();
    let snapshot = doc.snapshot();
    doc.undo.push_before_edit(snapshot);
    doc.blocks.drain(lo..=hi);
    if doc.blocks.is_empty() {
        let id = doc.fresh_block_id();
        doc.blocks.push(EditorBlock {
            id,
            indent: 0,
            kind: EditorBlockKind::Paragraph,
            edit: TextEdit::new("").rich(),
        });
    }
    let focus_idx = lo.min(doc.blocks.len() - 1);
    doc.selected_blocks = None;
    doc.focused_block = focus_idx;
    doc.slash_menu = None;
    doc.wikilink_menu = None;
    doc.mark_dirty();
    Some(focus_idx)
}

/// Adjusts indentation depth (`0..=6`) for every selected block in one undo step.
pub fn indent_selected_blocks(doc: &mut EditorDoc, delta: i8) -> bool {
    let Some(range) = doc.selected_block_range() else {
        return false;
    };
    let lo = *range.start();
    let hi = *range.end();
    let any_changed = doc.blocks[lo..=hi].iter().any(|block| {
        let next = (i16::from(block.indent) + i16::from(delta)).clamp(0, 6) as u8;
        next != block.indent
    });
    if !any_changed {
        return false;
    }
    let snapshot = doc.snapshot();
    doc.undo.push_before_edit(snapshot);
    for block in &mut doc.blocks[lo..=hi] {
        block.indent = (i16::from(block.indent) + i16::from(delta)).clamp(0, 6) as u8;
    }
    doc.mark_dirty();
    true
}

/// Undoes the last page-level edit.
pub fn undo_doc(doc: &mut EditorDoc) -> bool {
    let cur = doc.snapshot();
    let Some(prev) = doc.undo.undo(cur) else {
        return false;
    };
    doc.restore_snapshot(prev);
    true
}

/// Redoes the last undone page-level edit.
pub fn redo_doc(doc: &mut EditorDoc) -> bool {
    let cur = doc.snapshot();
    let Some(next) = doc.undo.redo(cur) else {
        return false;
    };
    doc.restore_snapshot(next);
    true
}

fn clamp_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
