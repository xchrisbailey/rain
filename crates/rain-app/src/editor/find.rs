//! Pure find and replace matching, navigation, and replacement over [`EditorDoc`].

use rune::TextEdit;

use crate::editor::model::EditorDoc;

/// One match within a block's editable text, as UTF-8 byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub block_idx: usize,
    pub start: usize,
    pub end: usize,
}

/// State for the in-page find and replace bar.
pub struct FindReplaceState {
    pub open: bool,
    pub replace_open: bool,
    pub query: TextEdit,
    pub replacement: TextEdit,
    pub case_sensitive: bool,
    pub matches: Vec<FindMatch>,
    pub current: usize,
}

impl Default for FindReplaceState {
    fn default() -> Self {
        Self {
            open: false,
            replace_open: false,
            query: TextEdit::new(""),
            replacement: TextEdit::new(""),
            case_sensitive: false,
            matches: Vec::new(),
            current: 0,
        }
    }
}

/// Scans every text-editable block in document order for non-overlapping matches.
///
/// Case-insensitive matching folds both haystack and query with Unicode `to_lowercase()` while
/// mapping every folded byte back to the originating character range, so expansions such as
/// `İ` or `ẞ` never shift offsets in the source block.
#[must_use]
pub fn find_matches(doc: &EditorDoc, query: &str, case_sensitive: bool) -> Vec<FindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let folded_query = if case_sensitive {
        None
    } else {
        Some(query.to_lowercase())
    };
    let mut out = Vec::new();
    for (block_idx, block) in doc.blocks.iter().enumerate() {
        if !block.is_text_editable() {
            continue;
        }
        let text = block.edit.text.as_str();
        if case_sensitive {
            out.extend(text.match_indices(query).map(|(start, found)| FindMatch {
                block_idx,
                start,
                end: start + found.len(),
            }));
        } else if let Some(folded_query) = folded_query.as_deref() {
            let mut folded = String::with_capacity(text.len());
            // For each folded byte, the original character's byte range.
            let mut origin: Vec<(usize, usize)> = Vec::with_capacity(text.len());
            for (start, ch) in text.char_indices() {
                let end = start + ch.len_utf8();
                for lower in ch.to_lowercase() {
                    let before = folded.len();
                    folded.push(lower);
                    let added = folded.len() - before;
                    origin.extend(std::iter::repeat_n((start, end), added));
                }
            }
            for (folded_start, found) in folded.match_indices(folded_query) {
                let folded_end = folded_start + found.len();
                if let (Some((orig_start, _)), Some((_, orig_end))) = (
                    origin.get(folded_start),
                    origin.get(folded_end.saturating_sub(1)),
                ) {
                    out.push(FindMatch {
                        block_idx,
                        start: *orig_start,
                        end: *orig_end,
                    });
                }
            }
        }
    }
    out
}

/// Recomputes `state.matches` for the current document and clamps `current`.
pub fn recompute_matches(doc: &EditorDoc, state: &mut FindReplaceState) {
    state.matches = find_matches(doc, &state.query.text, state.case_sensitive);
    if state.matches.is_empty() {
        state.current = 0;
    } else if state.current >= state.matches.len() {
        state.current = state.matches.len() - 1;
    }
}

/// Advances or rewinds `state.current` by `delta`, wrapping around the match list.
pub fn step_match(state: &mut FindReplaceState, delta: isize) -> Option<FindMatch> {
    if state.matches.is_empty() {
        state.current = 0;
        return None;
    }
    let len = state.matches.len() as isize;
    let cur = if state.current < state.matches.len() {
        state.current as isize
    } else {
        0
    };
    let next = (cur + delta).rem_euclid(len) as usize;
    state.current = next;
    state.matches.get(next).copied()
}

/// Replaces the active match, pushing one undo snapshot, and advances to the next match.
pub fn replace_current(doc: &mut EditorDoc, state: &mut FindReplaceState) -> bool {
    let Some(m) = state.matches.get(state.current).copied() else {
        return false;
    };
    if !is_valid_match(doc, m) {
        return false;
    }
    let replacement = state.replacement.text.clone();
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let after_offset = {
        let edit = &mut doc.blocks[m.block_idx].edit;
        edit.set_selection(m.start, m.end);
        edit.paste(&replacement);
        edit.focus
    };
    doc.focused_block = m.block_idx;
    doc.mark_dirty();
    recompute_matches(doc, state);

    if state.matches.is_empty() {
        state.current = 0;
    } else {
        let next = state
            .matches
            .iter()
            .position(|cand| {
                cand.block_idx > m.block_idx
                    || (cand.block_idx == m.block_idx && cand.start >= after_offset)
            })
            .unwrap_or(0);
        state.current = next;
    }
    true
}

/// Replaces every match back-to-front, pushing one shared undo snapshot, and returns the count.
pub fn replace_all(doc: &mut EditorDoc, state: &mut FindReplaceState) -> usize {
    if state.matches.is_empty() {
        return 0;
    }
    let valid: Vec<FindMatch> = state
        .matches
        .iter()
        .copied()
        .filter(|m| is_valid_match(doc, *m))
        .collect();
    if valid.is_empty() {
        return 0;
    }
    let replacement = state.replacement.text.clone();
    let snap = doc.snapshot();
    doc.undo.push_before_edit(snap);

    let count = valid.len();
    for m in valid.iter().rev() {
        let edit = &mut doc.blocks[m.block_idx].edit;
        edit.set_selection(m.start, m.end);
        edit.paste(&replacement);
    }
    if let Some(last) = valid.last() {
        doc.focused_block = last.block_idx;
    }
    doc.mark_dirty();
    recompute_matches(doc, state);
    state.current = 0;
    count
}

fn is_valid_match(doc: &EditorDoc, m: FindMatch) -> bool {
    doc.blocks.get(m.block_idx).is_some_and(|block| {
        block.is_text_editable()
            && m.start <= m.end
            && m.end <= block.edit.text.len()
            && block.edit.text.is_char_boundary(m.start)
            && block.edit.text.is_char_boundary(m.end)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::ops::undo_doc;
    use rain_core::{Block, BlockKind, Frontmatter, Page, PagePath, PageRevision};

    fn sample_doc(blocks: Vec<Block>) -> EditorDoc {
        EditorDoc::from_page(Page {
            path: PagePath::new("Find.md").unwrap(),
            title: "Find".into(),
            rev: PageRevision::new(1),
            frontmatter: Frontmatter::default(),
            blocks,
        })
    }

    fn para(id: &str, text: &str) -> Block {
        Block {
            id: id.into(),
            indent: 0,
            kind: BlockKind::Paragraph { text: text.into() },
        }
    }

    fn open_state(query: &str, replacement: &str) -> FindReplaceState {
        FindReplaceState {
            open: true,
            replace_open: false,
            query: TextEdit::new(query),
            replacement: TextEdit::new(replacement),
            case_sensitive: false,
            matches: Vec::new(),
            current: 0,
        }
    }

    #[test]
    fn finds_matches_across_blocks_in_document_order() {
        let doc = sample_doc(vec![
            para("b0", "alpha beta alpha"),
            Block {
                id: "b1".into(),
                indent: 0,
                kind: BlockKind::Heading {
                    level: 1,
                    text: "Alpha".into(),
                },
            },
            Block {
                id: "b2".into(),
                indent: 0,
                kind: BlockKind::Divider,
            },
            Block {
                id: "b3".into(),
                indent: 0,
                kind: BlockKind::Image {
                    alt: "alpha caption".into(),
                    url: "attachments/photo.png".into(),
                },
            },
            Block {
                id: "b4".into(),
                indent: 0,
                kind: BlockKind::Code {
                    language: None,
                    code: "alpha".into(),
                },
            },
            Block {
                id: "b5".into(),
                indent: 0,
                kind: BlockKind::RawExtension {
                    kind: "rain-x".into(),
                    body: "alpha".into(),
                },
            },
        ]);
        let matches = find_matches(&doc, "alpha", false);
        assert_eq!(
            matches,
            vec![
                FindMatch {
                    block_idx: 0,
                    start: 0,
                    end: 5
                },
                FindMatch {
                    block_idx: 0,
                    start: 11,
                    end: 16
                },
                FindMatch {
                    block_idx: 1,
                    start: 0,
                    end: 5
                },
                FindMatch {
                    block_idx: 3,
                    start: 0,
                    end: 5
                },
                FindMatch {
                    block_idx: 4,
                    start: 0,
                    end: 5
                },
            ]
        );
        assert!(find_matches(&doc, "alpha", true).len() == 4);
        assert!(find_matches(&doc, "", false).is_empty());
    }

    #[test]
    fn unicode_case_insensitive_offsets_stay_on_char_boundaries() {
        let doc = sample_doc(vec![
            para("b0", "İstanbul und Straße"),
            para("b1", "café CAFÉ"),
        ]);
        // "İ" lowercases to two code points ("i" + combining dot above); offsets still map
        // back to the full original character range.
        let matches = find_matches(&doc, "i\u{307}STANBUL", false);
        assert_eq!(
            matches,
            vec![FindMatch {
                block_idx: 0,
                start: 0,
                end: "İstanbul".len()
            }]
        );
        assert_eq!(
            &doc.blocks[0].edit.text[matches[0].start..matches[0].end],
            "İstanbul"
        );
        let matches = find_matches(&doc, "STRAßE", false);
        assert_eq!(matches.len(), 1);
        let text = &doc.blocks[0].edit.text;
        let m = matches[0];
        assert!(text.is_char_boundary(m.start) && text.is_char_boundary(m.end));
        assert_eq!(&text[m.start..m.end], "Straße");

        let folded = find_matches(&doc, "CAFÉ", false);
        assert_eq!(folded.len(), 2);
        assert_eq!(folded[1].block_idx, 1);
        let text = &doc.blocks[1].edit.text;
        assert_eq!(&text[folded[1].start..folded[1].end], "CAFÉ");
    }

    #[test]
    fn stepping_wraps_forward_and_backward() {
        let doc = sample_doc(vec![para("b0", "x x x")]);
        let mut state = open_state("x", "");
        recompute_matches(&doc, &mut state);
        assert_eq!(state.matches.len(), 3);
        assert_eq!(
            step_match(&mut state, 1),
            Some(FindMatch {
                block_idx: 0,
                start: 2,
                end: 3
            })
        );
        assert_eq!(state.current, 1);
        assert_eq!(
            step_match(&mut state, 1),
            Some(FindMatch {
                block_idx: 0,
                start: 4,
                end: 5
            })
        );
        assert_eq!(
            step_match(&mut state, 1),
            Some(FindMatch {
                block_idx: 0,
                start: 0,
                end: 1
            })
        );
        assert_eq!(
            step_match(&mut state, -1),
            Some(FindMatch {
                block_idx: 0,
                start: 4,
                end: 5
            })
        );
        assert_eq!(
            step_match(&mut state, -1),
            Some(FindMatch {
                block_idx: 0,
                start: 2,
                end: 3
            })
        );

        let mut empty = open_state("missing", "");
        recompute_matches(&doc, &mut empty);
        assert_eq!(step_match(&mut empty, 1), None);
        assert_eq!(empty.current, 0);
    }

    #[test]
    fn replace_current_preserves_marks_and_undoes_cleanly() {
        let doc = sample_doc(vec![para("b0", "Hello **world** and world")]);
        let mut doc = doc;
        // Rebuild block with marks so replacement exercises mark shifting.
        doc.blocks[0].edit =
            crate::editor::inline::markdown_to_text_edit("Hello **world** and world");
        let mut state = open_state("world", "Rain");
        recompute_matches(&doc, &mut state);
        assert_eq!(state.matches.len(), 2);
        assert!(replace_current(&mut doc, &mut state));
        assert!(doc.dirty);
        assert_eq!(doc.blocks[0].edit.text, "Hello Rain and world");
        assert_eq!(
            crate::editor::inline::text_edit_to_markdown(&doc.blocks[0].edit),
            "Hello **Rain** and world"
        );
        assert_eq!(state.matches.len(), 1);
        assert_eq!(state.current, 0);
        assert_eq!(
            &doc.blocks[0].edit.text[state.matches[0].start..state.matches[0].end],
            "world"
        );

        // Second replace, then a single Cmd+Z restores the second, another restores the first.
        assert!(replace_current(&mut doc, &mut state));
        assert_eq!(doc.blocks[0].edit.text, "Hello Rain and Rain");
        assert!(state.matches.is_empty());
        assert!(undo_doc(&mut doc));
        assert_eq!(doc.blocks[0].edit.text, "Hello Rain and world");
        assert!(undo_doc(&mut doc));
        assert_eq!(doc.blocks[0].edit.text, "Hello world and world");
        assert_eq!(
            crate::editor::inline::text_edit_to_markdown(&doc.blocks[0].edit),
            "Hello **world** and world"
        );
    }

    #[test]
    fn replace_all_across_blocks_is_one_undo_step() {
        let mut doc = sample_doc(vec![
            Block {
                id: "b0".into(),
                indent: 0,
                kind: BlockKind::Paragraph {
                    text: "cat dog cat".into(),
                },
            },
            Block {
                id: "b1".into(),
                indent: 0,
                kind: BlockKind::Todo {
                    checked: false,
                    text: "cat and Cat".into(),
                },
            },
            Block {
                id: "b2".into(),
                indent: 0,
                kind: BlockKind::Quote {
                    text: "no match here".into(),
                },
            },
        ]);
        let mut state = open_state("cat", "bird");
        recompute_matches(&doc, &mut state);
        assert_eq!(state.matches.len(), 4);
        let count = replace_all(&mut doc, &mut state);
        assert_eq!(count, 4);
        assert_eq!(doc.blocks[0].edit.text, "bird dog bird");
        assert_eq!(doc.blocks[1].edit.text, "bird and bird");
        assert_eq!(doc.blocks[2].edit.text, "no match here");
        assert!(state.matches.is_empty());
        assert!(doc.dirty);

        // One undo restores every replacement at once.
        assert!(undo_doc(&mut doc));
        assert_eq!(doc.blocks[0].edit.text, "cat dog cat");
        assert_eq!(doc.blocks[1].edit.text, "cat and Cat");
    }

    #[test]
    fn case_sensitive_toggle_changes_match_set() {
        let doc = sample_doc(vec![para("b0", "Rain rain RAIN")]);
        let mut state = open_state("rain", "");
        recompute_matches(&doc, &mut state);
        assert_eq!(state.matches.len(), 3);
        state.case_sensitive = true;
        recompute_matches(&doc, &mut state);
        assert_eq!(state.matches.len(), 1);
        assert_eq!(
            state.matches[0],
            FindMatch {
                block_idx: 0,
                start: 5,
                end: 9
            }
        );
    }
}
