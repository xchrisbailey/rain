//! Block editor document model, slash commands, autocomplete menus, and page undo stack.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use rain_core::{Block, BlockKind, Frontmatter, Page, PagePath, PageRevision};
use rune::TextEdit;

use crate::editor::highlight::apply_code_highlights;
use crate::editor::inline::{markdown_to_text_edit, text_edit_to_markdown};
use crate::editor::table::EditableTable;

pub use crate::editor::callout::{CalloutInfo, CalloutKind, parse_callout_prefix};

const MAX_UNDO_ENTRIES: usize = 100;

/// Curated language options offered by the code block language picker.
pub const CODE_LANGUAGES: &[&str] = &[
    "plain",
    "rust",
    "typescript",
    "javascript",
    "python",
    "bash",
    "json",
    "sql",
    "toml",
    "yaml",
    "swift",
    "go",
    "html",
    "css",
    "markdown",
];

/// Filters curated language options by a case-insensitive substring query.
#[must_use]
pub fn filter_code_languages(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return CODE_LANGUAGES.to_vec();
    }
    CODE_LANGUAGES
        .iter()
        .copied()
        .filter(|lang| lang.contains(&q))
        .collect()
}

/// One heading entry in the right-panel Page Outline (TOC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem {
    pub block_index: usize,
    pub block_id: String,
    pub level: u8,
    pub title: String,
}

/// Collects every non-empty heading block in document order for the Page Outline.
#[must_use]
pub fn extract_page_outline(doc: &EditorDoc) -> Vec<OutlineItem> {
    doc.blocks
        .iter()
        .enumerate()
        .filter_map(|(block_index, block)| {
            let EditorBlockKind::Heading { level } = &block.kind else {
                return None;
            };
            let title = rain_core::inline_to_plain(&block.edit.text);
            let title = title.trim().to_owned();
            if title.is_empty() {
                return None;
            }
            Some(OutlineItem {
                block_index,
                block_id: block.id.clone(),
                level: *level,
                title,
            })
        })
        .collect()
}

/// Active code block language picker popover state.
#[derive(Clone, Debug)]
pub struct CodeLangPickerState {
    pub block_id: String,
    pub input: TextEdit,
    pub selected: usize,
}

/// Active external-link popover state anchored to one editor block.
#[derive(Clone, Debug)]
pub struct LinkPopoverState {
    pub block_id: String,
    pub range: (usize, usize),
    pub label: TextEdit,
    pub url: TextEdit,
    pub editing_existing: bool,
    pub error: Option<String>,
}

/// UI block variant stored inside [`EditorDoc`].
#[derive(Clone, Debug, PartialEq)]
pub enum EditorBlockKind {
    Paragraph,
    Heading {
        level: u8,
    },
    Todo {
        checked: bool,
    },
    Bullet,
    Numbered,
    Quote,
    Code {
        language: Option<String>,
    },
    Divider,
    Image {
        alt: String,
        url: String,
    },
    Table(EditableTable),
    RawExtension {
        kind: String,
        body: String,
        raw_edit_open: bool,
    },
}

/// A single editable block row inside [`EditorDoc`].
#[derive(Clone)]
pub struct EditorBlock {
    pub id: String,
    pub indent: u8,
    pub kind: EditorBlockKind,
    pub edit: TextEdit,
}

impl EditorBlock {
    /// Converts a core domain [`Block`] into an [`EditorBlock`].
    #[must_use]
    pub fn from_core(block: &Block) -> Self {
        let (kind, edit) = match &block.kind {
            BlockKind::Paragraph { text } => {
                (EditorBlockKind::Paragraph, markdown_to_text_edit(text))
            }
            BlockKind::Heading { level, text } => (
                EditorBlockKind::Heading {
                    level: (*level).clamp(1, 6),
                },
                markdown_to_text_edit(text),
            ),
            BlockKind::Todo { checked, text } => (
                EditorBlockKind::Todo { checked: *checked },
                markdown_to_text_edit(text),
            ),
            BlockKind::Bullet { text } => (EditorBlockKind::Bullet, markdown_to_text_edit(text)),
            BlockKind::Numbered { text, .. } => {
                (EditorBlockKind::Numbered, markdown_to_text_edit(text))
            }
            BlockKind::Quote { text } => (EditorBlockKind::Quote, markdown_to_text_edit(text)),
            BlockKind::Code { language, code } => (
                EditorBlockKind::Code {
                    language: language.clone(),
                },
                TextEdit::new(code.clone()).allow_color(true),
            ),
            BlockKind::Divider => (EditorBlockKind::Divider, TextEdit::new("")),
            BlockKind::Image { alt, url } => (
                EditorBlockKind::Image {
                    alt: alt.clone(),
                    url: url.clone(),
                },
                TextEdit::new(alt.clone()).rich(),
            ),
            BlockKind::RawExtension { kind, body } => {
                if kind == "table"
                    && let Some(table) = EditableTable::parse_gfm(body)
                {
                    (EditorBlockKind::Table(table), TextEdit::new(""))
                } else {
                    (
                        EditorBlockKind::RawExtension {
                            kind: kind.clone(),
                            body: body.clone(),
                            raw_edit_open: false,
                        },
                        TextEdit::new(body.clone()),
                    )
                }
            }
        };
        Self {
            id: block.id.clone(),
            indent: block.indent.min(6),
            kind,
            edit,
        }
    }

    /// Converts back to a core domain [`Block`] for serialization and saving.
    #[must_use]
    pub fn to_core(&self, numbered_ordinal: u64) -> Block {
        let kind = match &self.kind {
            EditorBlockKind::Paragraph => BlockKind::Paragraph {
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Heading { level } => BlockKind::Heading {
                level: *level,
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Todo { checked } => BlockKind::Todo {
                checked: *checked,
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Bullet => BlockKind::Bullet {
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Numbered => BlockKind::Numbered {
                number: numbered_ordinal,
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Quote => BlockKind::Quote {
                text: text_edit_to_markdown(&self.edit),
            },
            EditorBlockKind::Code { language } => BlockKind::Code {
                language: language.clone(),
                code: self.edit.text.clone(),
            },
            EditorBlockKind::Divider => BlockKind::Divider,
            EditorBlockKind::Image { url, .. } => BlockKind::Image {
                alt: self.edit.text.clone(),
                url: url.clone(),
            },
            EditorBlockKind::Table(table) => BlockKind::RawExtension {
                kind: "table".to_owned(),
                body: table.to_gfm(),
            },
            EditorBlockKind::RawExtension { kind, body, .. } => BlockKind::RawExtension {
                kind: kind.clone(),
                body: body.clone(),
            },
        };
        Block {
            id: self.id.clone(),
            indent: self.indent,
            kind,
        }
    }

    /// Returns `true` when this block binds an interactive `TextEdit`.
    #[must_use]
    pub fn is_text_editable(&self) -> bool {
        !matches!(
            self.kind,
            EditorBlockKind::Divider
                | EditorBlockKind::Table(_)
                | EditorBlockKind::RawExtension { .. }
        )
    }

    /// Returns `true` when this block is a list item (`Todo`, `Bullet`, `Numbered`).
    #[must_use]
    pub fn is_list_item(&self) -> bool {
        matches!(
            self.kind,
            EditorBlockKind::Todo { .. } | EditorBlockKind::Bullet | EditorBlockKind::Numbered
        )
    }

    /// Returns `true` when this block renders an image attachment.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self.kind, EditorBlockKind::Image { .. })
    }

    /// Returns the image URL when this block is an image.
    #[must_use]
    pub fn image_url(&self) -> Option<&str> {
        match &self.kind {
            EditorBlockKind::Image { url, .. } => Some(url.as_str()),
            _ => None,
        }
    }
}

/// Computes automatic 1-based ordinals for consecutive numbered list items per indent level.
#[must_use]
pub fn compute_numbered_ordinals(blocks: &[EditorBlock]) -> Vec<u64> {
    let mut counters = [0u64; 8];
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let lvl = (block.indent as usize).min(7);
        if matches!(block.kind, EditorBlockKind::Numbered) {
            counters[lvl] += 1;
            for c in &mut counters[lvl + 1..] {
                *c = 0;
            }
            out.push(counters[lvl]);
        } else {
            if !block.is_list_item() {
                counters = [0u64; 8];
            } else {
                for c in &mut counters[lvl + 1..] {
                    *c = 0;
                }
                if lvl == 0 {
                    counters[0] = 0;
                }
            }
            out.push(1);
        }
    }
    out
}

/// Slash command entries inserted via the `/` menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlashCommand {
    Paragraph,
    Heading1,
    Heading2,
    Heading3,
    Todo,
    Bullet,
    Numbered,
    Quote,
    Callout,
    Code,
    Mermaid,
    Divider,
    Image,
    Table,
    EmbedSheet,
    EmbedQuery,
}

impl SlashCommand {
    /// All slash commands in menu display order.
    pub const ALL: &'static [Self] = &[
        Self::Paragraph,
        Self::Heading1,
        Self::Heading2,
        Self::Heading3,
        Self::Todo,
        Self::Bullet,
        Self::Numbered,
        Self::Quote,
        Self::Callout,
        Self::Code,
        Self::Mermaid,
        Self::Divider,
        Self::Image,
        Self::Table,
        Self::EmbedSheet,
        Self::EmbedQuery,
    ];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paragraph => "Text",
            Self::Heading1 => "Heading 1",
            Self::Heading2 => "Heading 2",
            Self::Heading3 => "Heading 3",
            Self::Todo => "Todo",
            Self::Bullet => "Bullet list",
            Self::Numbered => "Numbered list",
            Self::Quote => "Quote",
            Self::Callout => "Callout",
            Self::Code => "Code block",
            Self::Mermaid => "Mermaid diagram",
            Self::Divider => "Divider",
            Self::Image => "Image",
            Self::Table => "Table",
            Self::EmbedSheet => "Sheet embed",
            Self::EmbedQuery => "Query embed",
        }
    }

    /// Short syntax hint.
    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Paragraph => "Plain text",
            Self::Heading1 => "# ",
            Self::Heading2 => "## ",
            Self::Heading3 => "### ",
            Self::Todo => "- [ ] ",
            Self::Bullet => "- ",
            Self::Numbered => "1. ",
            Self::Quote => "> ",
            Self::Callout => "[!note]",
            Self::Code => "```",
            Self::Mermaid => "```mermaid",
            Self::Divider => "---",
            Self::Image => "![]",
            Self::Table => "| a | b |",
            Self::EmbedSheet => "/embed-sheet",
            Self::EmbedQuery => "/query",
        }
    }

    /// Extra slash-menu search aliases for commands with multiple names.
    const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Callout => &["note", "tip", "warning", "callout-block"],
            Self::Mermaid => &["mermaid", "diagram", "flowchart"],
            Self::EmbedSheet => &["sheet-embed", "embed-sheet", "rain-sheet"],
            Self::EmbedQuery => &["query", "rain-query"],
            _ => &[],
        }
    }

    /// Filters commands by a case-insensitive substring query.
    #[must_use]
    pub fn filter(query: &str) -> Vec<Self> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Self::ALL.to_vec();
        }
        Self::ALL
            .iter()
            .copied()
            .filter(|cmd| {
                cmd.label().to_ascii_lowercase().contains(&q)
                    || cmd.hint().to_ascii_lowercase().contains(&q)
                    || cmd.aliases().iter().any(|alias| alias.contains(&q))
            })
            .collect()
    }
}

/// Active `/` slash command menu state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashMenuState {
    pub block_idx: usize,
    pub query: String,
    pub selected: usize,
}

/// Active `[[` wikilink autocomplete popover state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikilinkMenuState {
    pub block_idx: usize,
    pub trigger_byte: usize,
    pub query: String,
    pub selected: usize,
}

/// Non-destructive `409 Conflict` banner state.
#[derive(Clone, Debug)]
pub struct ConflictBanner {
    pub current_rev: PageRevision,
    pub current_page: Page,
}

/// Snapshot captured for page-level undo/redo.
#[derive(Clone, Debug)]
pub struct EditorSnapshot {
    pub title: String,
    pub frontmatter: Frontmatter,
    pub blocks: Vec<Block>,
    pub focused_block: usize,
    pub caret: usize,
}

/// Bounded per-page undo/redo stack.
#[derive(Clone, Debug, Default)]
pub struct PageUndoStack {
    undo: Vec<EditorSnapshot>,
    redo: Vec<EditorSnapshot>,
}

impl PageUndoStack {
    /// Pushes a snapshot before a structural/text edit and clears the redo stack.
    pub fn push_before_edit(&mut self, snap: EditorSnapshot) {
        if self.undo.len() >= MAX_UNDO_ENTRIES {
            self.undo.remove(0);
        }
        self.undo.push(snap);
        self.redo.clear();
    }

    /// Pops the previous snapshot, pushing `current` onto redo.
    pub fn undo(&mut self, current: EditorSnapshot) -> Option<EditorSnapshot> {
        let prev = self.undo.pop()?;
        self.redo.push(current);
        Some(prev)
    }

    /// Pops the next snapshot, pushing `current` onto undo.
    pub fn redo(&mut self, current: EditorSnapshot) -> Option<EditorSnapshot> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }

    /// Clears both stacks.
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// UI state for the collapsible Page Properties / frontmatter inspector.
#[derive(Clone, Debug)]
pub struct PropertiesInspectorState {
    pub expanded: bool,
    /// Single-line property value editors keyed by frontmatter property name.
    pub editors: BTreeMap<String, TextEdit>,
    pub tag_input: TextEdit,
    pub new_key: TextEdit,
    pub new_value: TextEdit,
    pub error: Option<String>,
    pub adding: bool,
}

impl Default for PropertiesInspectorState {
    fn default() -> Self {
        Self {
            expanded: false,
            editors: BTreeMap::new(),
            tag_input: TextEdit::new(""),
            new_key: TextEdit::new(""),
            new_value: TextEdit::new(""),
            error: None,
            adding: false,
        }
    }
}

impl PropertiesInspectorState {
    /// Refreshes inline value editors so every single-line frontmatter property has one.
    ///
    /// Existing editors keep their identity and caret when their value is unchanged so a save
    /// round-trip never steals focus while a person is editing a property.
    pub fn sync_editors_from(&mut self, extra: &BTreeMap<String, String>) {
        self.editors
            .retain(|key, _| extra.get(key).is_some_and(|value| !value.contains('\n')));
        for (key, value) in extra {
            if value.contains('\n') {
                continue;
            }
            match self.editors.get_mut(key) {
                Some(editor) if editor.text == *value => {}
                Some(editor) => editor.replace_text(value.clone()),
                None => {
                    self.editors
                        .insert(key.clone(), TextEdit::new(value.clone()));
                }
            }
        }
    }

    /// Updates (or creates) the editor for one property after a programmatic mutation.
    pub fn set_editor_value(&mut self, key: &str, value: &str) {
        if value.contains('\n') {
            self.editors.remove(key);
            return;
        }
        match self.editors.get_mut(key) {
            Some(editor) if editor.text == value => {}
            Some(editor) => editor.replace_text(value.to_owned()),
            None => {
                self.editors
                    .insert(key.to_owned(), TextEdit::new(value.to_owned()));
            }
        }
    }
}

/// Active editable page loaded into the block editor.
pub struct EditorDoc {
    pub path: PagePath,
    pub rev: PageRevision,
    pub frontmatter: Frontmatter,
    /// Page title as last loaded from or saved by the server.
    pub initial_title: String,
    pub title_edit: TextEdit,
    pub blocks: Vec<EditorBlock>,
    pub focused_block: usize,
    pub dirty: bool,
    pub dirty_since: Option<Instant>,
    pub save_in_flight: bool,
    pub undo: PageUndoStack,
    pub next_seq: u64,
    pub slash_menu: Option<SlashMenuState>,
    pub wikilink_menu: Option<WikilinkMenuState>,
    /// Inclusive `(anchor, focus)` block range for cross-block selection.
    pub selected_blocks: Option<(usize, usize)>,
    pub conflict: Option<ConflictBanner>,
    /// Light/dark scheme currently reflected by code block syntax marks.
    pub highlight_dark: Option<bool>,
    /// Baseline snapshot captured when an interactive input gains focus, pushed lazily on the
    /// first actual edit so one focus session undoes as a single step.
    pub edit_baseline: Option<(String, EditorSnapshot)>,
    /// Collapsible Page Properties inspector state.
    pub properties: PropertiesInspectorState,
    /// Mermaid code block IDs currently open in raw source-edit mode.
    pub mermaid_edit_blocks: BTreeSet<String>,
}

impl EditorDoc {
    /// Builds an [`EditorDoc`] from a domain [`Page`]. Always ensures at least one editable block.
    #[must_use]
    pub fn from_page(page: Page) -> Self {
        let mut blocks: Vec<EditorBlock> = page.blocks.iter().map(EditorBlock::from_core).collect();
        if blocks.is_empty() {
            blocks.push(EditorBlock {
                id: "b0".to_owned(),
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: TextEdit::new("").rich(),
            });
        }
        let next_seq = blocks.len() as u64;
        let mut properties = PropertiesInspectorState::default();
        properties.sync_editors_from(&page.frontmatter.extra);
        let mut doc = Self {
            path: page.path,
            rev: page.rev,
            frontmatter: page.frontmatter,
            initial_title: page.title.clone(),
            title_edit: TextEdit::new(page.title),
            blocks,
            focused_block: 0,
            dirty: false,
            dirty_since: None,
            save_in_flight: false,
            undo: PageUndoStack::default(),
            next_seq,
            slash_menu: None,
            wikilink_menu: None,
            selected_blocks: None,
            conflict: None,
            highlight_dark: None,
            edit_baseline: None,
            properties,
            mermaid_edit_blocks: BTreeSet::new(),
        };
        apply_code_highlights(&mut doc, false);
        doc
    }

    /// Recomputes syntax highlighting marks for all Code blocks under `is_dark`.
    pub fn sync_code_highlights(&mut self, is_dark: bool) {
        apply_code_highlights(self, is_dark);
    }

    /// Allocates a fresh unique in-memory block ID.
    pub fn fresh_block_id(&mut self) -> String {
        let id = format!("nb{}", self.next_seq);
        self.next_seq += 1;
        id
    }

    /// Returns the Rune element key for a block ID.
    #[must_use]
    pub fn block_key(block_id: &str) -> String {
        format!("editor-block-{block_id}")
    }

    /// Returns the inclusive selected block range clamped to the current blocks.
    #[must_use]
    pub fn selected_block_range(&self) -> Option<std::ops::RangeInclusive<usize>> {
        let (a, b) = self.selected_blocks?;
        if self.blocks.is_empty() {
            return None;
        }
        let last = self.blocks.len() - 1;
        let lo = a.min(b).min(last);
        let hi = a.max(b).min(last);
        Some(lo..=hi)
    }

    /// Returns `true` when block `idx` lies inside the active cross-block selection.
    #[must_use]
    pub fn is_block_selected(&self, idx: usize) -> bool {
        self.selected_block_range()
            .is_some_and(|range| range.contains(&idx))
    }

    /// Clears any active cross-block selection.
    pub fn clear_block_selection(&mut self) {
        self.selected_blocks = None;
    }

    /// Serializes current blocks into core domain [`Block`]s.
    #[must_use]
    pub fn to_core_blocks(&self) -> Vec<Block> {
        let ordinals = compute_numbered_ordinals(&self.blocks);
        self.blocks
            .iter()
            .zip(ordinals)
            .map(|(b, ord)| b.to_core(ord))
            .collect()
    }

    /// Builds frontmatter preserving unknown `extra` keys while updating `title`.
    ///
    /// Frontmatter-free external files stay frontmatter-free for unrelated body edits: a block
    /// is only synthesized once a property is added or the title differs from the loaded title.
    #[must_use]
    pub fn build_frontmatter(&self) -> Frontmatter {
        let mut fm = self.frontmatter.clone();
        let trimmed = self.title_edit.text.trim();
        if fm.is_empty() && trimmed == self.initial_title.trim() {
            return fm;
        }
        if !trimmed.is_empty() || fm.title.is_some() {
            fm.title = Some(trimmed.to_owned());
        }
        fm
    }

    /// Captures a snapshot suitable for [`PageUndoStack`].
    #[must_use]
    pub fn snapshot(&self) -> EditorSnapshot {
        let caret = self
            .blocks
            .get(self.focused_block)
            .map_or(0, |b| b.edit.focus);
        EditorSnapshot {
            title: self.title_edit.text.clone(),
            frontmatter: self.frontmatter.clone(),
            blocks: self.to_core_blocks(),
            focused_block: self.focused_block,
            caret,
        }
    }

    /// Restores an [`EditorSnapshot`].
    pub fn restore_snapshot(&mut self, snap: EditorSnapshot) {
        let highlight_dark = self.highlight_dark.unwrap_or(false);
        let had_block_focus = self.blocks.iter().any(|b| b.edit.focused);
        self.title_edit = TextEdit::new(snap.title);
        self.frontmatter = snap.frontmatter;
        self.properties.sync_editors_from(&self.frontmatter.extra);
        self.properties.error = None;
        self.blocks = snap.blocks.iter().map(EditorBlock::from_core).collect();
        if self.blocks.is_empty() {
            let id = self.fresh_block_id();
            self.blocks.push(EditorBlock {
                id,
                indent: 0,
                kind: EditorBlockKind::Paragraph,
                edit: TextEdit::new("").rich(),
            });
        }
        self.focused_block = snap.focused_block.min(self.blocks.len() - 1);
        if let Some(b) = self.blocks.get_mut(self.focused_block) {
            let c = snap.caret.min(b.edit.text.len());
            b.edit.anchor = c;
            b.edit.focus = c;
            if had_block_focus && b.is_text_editable() {
                b.edit.focused = true;
            }
        }
        self.slash_menu = None;
        self.wikilink_menu = None;
        self.selected_blocks = None;
        self.edit_baseline = None;
        self.mermaid_edit_blocks.clear();
        apply_code_highlights(self, highlight_dark);
        self.mark_dirty();
    }

    /// Marks the document dirty and arms the 200 ms debounce timer.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_since = Some(Instant::now());
    }

    /// Records the pre-edit document state for an interactive input key.
    pub fn begin_interactive_edit(&mut self, key: &str) {
        let snapshot = self.snapshot();
        self.edit_baseline = Some((key.to_owned(), snapshot));
    }

    /// Pushes the recorded baseline onto the undo stack on the first edit for `key`.
    pub fn commit_interactive_edit(&mut self, key: &str) {
        if self
            .edit_baseline
            .as_ref()
            .is_some_and(|(baseline_key, _)| baseline_key == key)
            && let Some((_, snapshot)) = self.edit_baseline.take()
        {
            self.undo.push_before_edit(snapshot);
        }
    }
}
