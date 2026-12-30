//! Pure, unit-tested block editing operations on [`EditorDoc`].

use rune::{Mark, MarkRange, TextEdit};

use crate::editor::inline::{
    WIKILINK_PILL_PREFIX, markdown_to_text_edit, sanitize_external_url, text_edit_to_markdown,
};
use crate::editor::model::{
    EditorBlock, EditorBlockKind, EditorDoc, SlashCommand, SlashMenuState, WikilinkMenuState,
};
use crate::editor::table::EditableTable;

/// Checks if a `Paragraph` block begins with a live Markdown prefix trigger
/// (`# `, `## `, `### `, `- [ ] `, `[] `, `[x] `, `- `, `1. `, `> `, ```` ``` ````, `---`)
/// and converts the block in place.
pub fn check_live_prefix(doc: &mut EditorDoc, idx: usize) -> bool {
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    if !matches!(block.kind, EditorBlockKind::Paragraph) {
        return false;
    }

    let text = block.edit.text.clone();
    let conversion: Option<(EditorBlockKind, usize)> = if let Some(rest) = text.strip_prefix("### ")
    {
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
    } else if matches!(block.kind, EditorBlockKind::Code { .. }) {
        block.edit = TextEdit::new("").allow_color(true);
    } else {
        block.edit = markdown_to_text_edit(&remainder);
        block.edit.anchor = 0;
        block.edit.focus = 0;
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
        SlashCommand::Quote => EditorBlockKind::Quote,
        SlashCommand::Code => EditorBlockKind::Code { language: None },
        SlashCommand::Divider => EditorBlockKind::Divider,
        SlashCommand::Image => EditorBlockKind::Image {
            alt: String::new(),
            url: String::new(),
        },
        SlashCommand::Table => EditorBlockKind::Table(EditableTable::default_empty()),
    };

    let is_code = matches!(kind, EditorBlockKind::Code { .. });
    doc.blocks[idx].kind = kind;
    doc.blocks[idx].edit = if is_code {
        TextEdit::new("").allow_color(true)
    } else {
        TextEdit::new("").rich()
    };
    if matches!(cmd, SlashCommand::Divider) {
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
