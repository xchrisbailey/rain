use rain_app::editor::inline::{
    is_external_http_url, link_at_caret_or_selection, sanitize_external_url,
};
use rain_app::editor::ops::{apply_inline_link, remove_inline_link};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::editor::highlight::{
    CodeSyntaxPalette, TokenKind, apply_code_highlights, highlight_code,
};
use rain_app::editor::inline::{
    WIKILINK_PILL_PREFIX, apply_inline_shortcut, markdown_to_text_edit, text_edit_to_markdown,
};
use rain_app::editor::model::{
    CalloutKind, EditorBlockKind, EditorDoc, SlashCommand, compute_numbered_ordinals,
    extract_page_outline, parse_callout_prefix,
};
use rain_app::editor::ops::{
    apply_slash_command, apply_wikilink_selection, backspace_at_start, check_live_prefix,
    copy_selected_blocks_markdown, delete_selected_blocks, extend_block_selection, indent_block,
    indent_selected_blocks, normalize_code_language, paste_markdown_blocks, paste_tsv_into_table,
    redo_doc, reorder_block, select_all_blocks, set_code_block_language, split_block_on_enter,
    sync_raw_extension_body, sync_slash_menu, sync_wikilink_menu, table_add_column, table_add_row,
    table_cycle_alignment, table_remove_column, table_remove_row, toggle_raw_edit,
    toggle_todo_block, undo_doc,
};
use rain_app::editor::properties::{
    add_page_tag, format_frontmatter_tags, parse_frontmatter_tags, remove_page_property,
    remove_page_tag, set_page_property, validate_property_key,
};
use rain_app::editor::table::{EditableTable, TableAlign, parse_tabular_paste};
use rain_app::smoke::traffic_light_overlaps;
use rain_client::RainClient;
use rain_core::{
    AppSettings, Block, BlockKind, ConnectionMode, Frontmatter, Page, PagePath, PageRevision,
};
use rain_server::{RainServer, ServerConfig};
use rune::{App, ChromeInsets, Env, Key, KeyEvent, Mark, Mods, TextEdit};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn sample_doc(blocks: Vec<Block>) -> EditorDoc {
    EditorDoc::from_page(Page {
        path: PagePath::new("Test.md").unwrap(),
        title: "Test".into(),
        rev: PageRevision::new(1),
        frontmatter: Frontmatter::default(),
        blocks,
    })
}

#[test]
fn image_blocks_edit_caption_split_and_delete() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Image {
            alt: "Old caption".into(),
            url: "attachments/photo.png".into(),
        },
    }]);
    assert_eq!(
        doc.blocks[0].kind,
        EditorBlockKind::Image {
            alt: "Old caption".into(),
            url: "attachments/photo.png".into(),
        }
    );
    assert_eq!(doc.blocks[0].edit.text, "Old caption");
    assert!(doc.blocks[0].is_image());
    assert_eq!(doc.blocks[0].image_url(), Some("attachments/photo.png"));

    // Caption edits flow back into BlockKind::Image.
    doc.blocks[0].edit.replace_text("New caption");
    assert_eq!(
        doc.to_core_blocks()[0].kind,
        BlockKind::Image {
            alt: "New caption".into(),
            url: "attachments/photo.png".into(),
        }
    );

    // Enter after an image inserts a paragraph without splitting the caption.
    let next = split_block_on_enter(&mut doc, 0);
    assert_eq!(next, 1);
    assert!(matches!(doc.blocks[0].kind, EditorBlockKind::Image { .. }));
    assert!(matches!(doc.blocks[1].kind, EditorBlockKind::Paragraph));

    // Slash command inserts an image block.
    let mut slash_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    slash_doc.blocks[0].edit = TextEdit::new("/image").rich();
    check_live_prefix(&mut slash_doc, 0);
    sync_slash_menu(&mut slash_doc, 0);
    assert!(SlashCommand::filter("image").contains(&SlashCommand::Image));
    assert_eq!(SlashCommand::Image.label(), "Image");
    assert_eq!(SlashCommand::Image.hint(), "![]");
    assert!(apply_slash_command(&mut slash_doc, SlashCommand::Image));
    assert!(matches!(
        slash_doc.blocks[0].kind,
        EditorBlockKind::Image { .. }
    ));

    // Backspace removes an image block only when its caption is empty.
    let mut delete_doc = sample_doc(vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Image {
                alt: "".into(),
                url: "attachments/photo.png".into(),
            },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "After".into(),
            },
        },
    ]);
    delete_doc.blocks[0].edit = TextEdit::new("").rich();
    delete_doc.blocks[0].edit.anchor = 0;
    delete_doc.blocks[0].edit.focus = 0;
    assert_eq!(backspace_at_start(&mut delete_doc, 0), Some(0));
    assert_eq!(delete_doc.blocks.len(), 1);
    assert!(matches!(
        delete_doc.blocks[0].kind,
        EditorBlockKind::Paragraph
    ));

    let mut keep_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Image {
            alt: "Caption".into(),
            url: "attachments/photo.png".into(),
        },
    }]);
    keep_doc.blocks[0].edit.anchor = 0;
    keep_doc.blocks[0].edit.focus = 0;
    assert_eq!(backspace_at_start(&mut keep_doc, 0), None);
    assert!(keep_doc.blocks[0].is_image());
}
#[test]
fn inline_markdown_round_trips_marks_and_wikilinks() {
    let md = "Hello **bold** *italic* `code` ~~old~~ [site](https://example.com) [[Inbox]] [[Guide|Rain Guide]]";
    let edit = markdown_to_text_edit(md);
    assert!(edit.marks().iter().any(|m| m.mark == Mark::Bold));
    assert!(edit.marks().iter().any(|m| m.mark == Mark::Italic));
    assert!(edit.marks().iter().any(|m| m.mark == Mark::Code));
    assert!(edit.marks().iter().any(|m| m.mark == Mark::Strike));
    assert!(
        edit.marks()
            .iter()
            .any(|m| m.mark == Mark::Link("https://example.com".into()))
    );
    assert!(edit.marks().iter().any(|m| {
        matches!(&m.mark, Mark::Pill(id) if id == &format!("{WIKILINK_PILL_PREFIX}Inbox"))
    }));
    assert!(edit.marks().iter().any(|m| {
        matches!(&m.mark, Mark::Pill(id) if id == &format!("{WIKILINK_PILL_PREFIX}Guide"))
    }));

    let out = text_edit_to_markdown(&edit);
    assert_eq!(out, md);
}

#[test]
fn inline_shortcuts_toggle_marks() {
    let mut edit = TextEdit::new("hello").rich();
    edit.anchor = 0;
    edit.focus = 5;

    let ev_bold = KeyEvent {
        key: Key::Command('b'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    assert!(apply_inline_shortcut(&mut edit, &ev_bold));
    assert_eq!(text_edit_to_markdown(&edit), "**hello**");

    assert!(apply_inline_shortcut(&mut edit, &ev_bold));
    assert_eq!(text_edit_to_markdown(&edit), "hello");

    let ev_strike = KeyEvent {
        key: Key::Command('x'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert!(apply_inline_shortcut(&mut edit, &ev_strike));
    assert_eq!(text_edit_to_markdown(&edit), "~~hello~~");
}

#[test]
fn live_prefixes_and_slash_menu() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    doc.blocks[0].edit = TextEdit::new("# Title").rich();
    assert!(check_live_prefix(&mut doc, 0));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Heading { level: 1 });
    assert_eq!(doc.blocks[0].edit.text, "Title");

    // Todo prefix trigger
    doc.blocks[0].kind = EditorBlockKind::Paragraph;
    doc.blocks[0].edit = TextEdit::new("- [ ] Ship").rich();
    assert!(check_live_prefix(&mut doc, 0));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Todo { checked: false });
    assert_eq!(doc.blocks[0].edit.text, "Ship");

    // Toggle todo
    assert!(toggle_todo_block(&mut doc, 0));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Todo { checked: true });

    // Divider trigger inserts trailing paragraph
    doc.blocks[0].kind = EditorBlockKind::Paragraph;
    doc.blocks[0].edit = TextEdit::new("---").rich();
    assert!(check_live_prefix(&mut doc, 0));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Divider);
    assert_eq!(doc.blocks.len(), 2);

    // Slash menu flow
    doc.blocks[1].edit = TextEdit::new("/quo").rich();
    sync_slash_menu(&mut doc, 1);
    assert!(doc.slash_menu.is_some());
    assert_eq!(SlashCommand::filter("quo"), vec![SlashCommand::Quote]);
    assert!(apply_slash_command(&mut doc, SlashCommand::Quote));
    assert_eq!(doc.blocks[1].kind, EditorBlockKind::Quote);
    assert!(doc.slash_menu.is_none());
}

#[test]
fn enter_split_backspace_merge_indent_reorder_wikilink_and_undo() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Todo {
            checked: false,
            text: "First Second".into(),
        },
    }]);

    // Split inside todo continues as unchecked todo
    doc.blocks[0].edit.anchor = 6;
    doc.blocks[0].edit.focus = 6;
    let next = split_block_on_enter(&mut doc, 0);
    assert_eq!(next, 1);
    assert_eq!(doc.blocks.len(), 2);
    assert_eq!(doc.blocks[0].edit.text, "First ");
    assert_eq!(doc.blocks[1].edit.text, "Second");
    assert_eq!(doc.blocks[1].kind, EditorBlockKind::Todo { checked: false });

    // Indent clamped to 0..=6
    assert!(indent_block(&mut doc, 1, 1));
    assert_eq!(doc.blocks[1].indent, 1);
    assert!(!indent_block(&mut doc, 1, -5) || doc.blocks[1].indent == 0);
    assert_eq!(doc.blocks[1].indent, 0);

    // Reorder
    assert_eq!(reorder_block(&mut doc, 1, -1), Some(0));
    assert_eq!(doc.blocks[0].edit.text, "Second");

    // Backspace at start downgrades Todo -> Paragraph, then merges with prev
    doc.blocks[1].edit.anchor = 0;
    doc.blocks[1].edit.focus = 0;
    assert_eq!(backspace_at_start(&mut doc, 1), Some(1));
    assert_eq!(doc.blocks[1].kind, EditorBlockKind::Paragraph);
    assert_eq!(backspace_at_start(&mut doc, 1), Some(0));
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].edit.text, "SecondFirst ");

    // Undo / Redo restores split state
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 2);
    assert!(redo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 1);

    // Wikilink autocomplete replaces [[Gui with pill
    doc.blocks[0].edit = TextEdit::new("Read [[Gui").rich();
    doc.blocks[0].edit.anchor = 10;
    doc.blocks[0].edit.focus = 10;
    sync_wikilink_menu(&mut doc, 0);
    assert!(doc.wikilink_menu.is_some());
    assert!(apply_wikilink_selection(&mut doc, "Rain Guide"));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Read [[Rain Guide]]"
    );
}

#[test]
fn numbered_ordinals_reset_between_lists() {
    let doc = sample_doc(vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Numbered {
                number: 1,
                text: "a".into(),
            },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::Numbered {
                number: 1,
                text: "b".into(),
            },
        },
        Block {
            id: "b2".into(),
            indent: 0,
            kind: BlockKind::Paragraph { text: "gap".into() },
        },
        Block {
            id: "b3".into(),
            indent: 0,
            kind: BlockKind::Numbered {
                number: 1,
                text: "c".into(),
            },
        },
    ]);
    assert_eq!(compute_numbered_ordinals(&doc.blocks), vec![1, 2, 1, 1]);
}

#[test]
fn syntax_highlighting_produces_valid_marks_and_preserves_code() {
    let samples = [
        (
            "rust",
            "fn main() {\n    // greet\n    let x: u32 = 42;\n    println!(\"hi {}\", x);\n}\n",
        ),
        (
            "typescript",
            "// comment\nconst x: number = 42;\nfunction greet(name: string) { return \"${name}\"; }\n",
        ),
        (
            "python",
            "# comment\ndef greet(name: str) -> None:\n    x = 42\n    print(\"hi\", name)\n",
        ),
        (
            "json",
            "{\n  \"name\": \"rain\",\n  \"count\": 42,\n  \"ok\": true\n}\n",
        ),
        (
            "sql",
            "-- comment\nSELECT id, name FROM users WHERE id = 42 AND name = 'rain';\n",
        ),
        (
            "bash",
            "#!/bin/bash\n# comment\nname=\"rain\"\necho \"hello $name\"\nfor x in 1 2 3; do echo $x; done\n",
        ),
    ];

    for (lang, code) in samples {
        for dark in [false, true] {
            let marks = highlight_code(Some(lang), code, dark);
            assert!(!marks.is_empty(), "{lang} dark={dark} produced no marks");
            let palette = CodeSyntaxPalette::for_dark(dark);
            let palette_colors = [
                palette.keyword,
                palette.string,
                palette.comment,
                palette.number,
                palette.ty,
                palette.macro_token,
                palette.key,
            ];
            for mark in &marks {
                assert!(mark.start < mark.end, "{lang} invalid span {mark:?}");
                assert!(mark.end <= code.len(), "{lang} span past end {mark:?}");
                assert!(code.is_char_boundary(mark.start));
                assert!(code.is_char_boundary(mark.end));
                match &mark.mark {
                    Mark::Color(hex) => {
                        assert!(
                            hex.len() == 7
                                && hex.starts_with('#')
                                && hex[1..]
                                    .chars()
                                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                            "invalid hex {hex}"
                        );
                        assert!(palette_colors.contains(&hex.as_str()));
                    }
                    Mark::Italic => {}
                    other => panic!("unexpected highlight mark: {other:?}"),
                }
            }
            assert!(marks.windows(2).all(|w| w[0].start <= w[1].start));
        }
        let light = highlight_code(Some(lang), code, false);
        let dark = highlight_code(Some(lang), code, true);
        assert_ne!(light, dark, "{lang} should adapt to light/dark");
        assert!(light.iter().any(|m| matches!(&m.mark, Mark::Color(_))));
    }

    // Unsupported / plain languages stay untouched.
    for lang in [None, Some(""), Some("plain"), Some("not-a-language")] {
        assert!(highlight_code(lang, "let x = 1; // hi", false).is_empty());
    }

    // Unicode text keeps every span on char boundaries.
    let unicode = "// café 日本語\nlet s = \"héllo\";\n";
    let unicode_marks = highlight_code(Some("rust"), unicode, false);
    assert!(!unicode_marks.is_empty());
    for mark in &unicode_marks {
        assert!(unicode.is_char_boundary(mark.start));
        assert!(unicode.is_char_boundary(mark.end));
        assert!(mark.end <= unicode.len());
    }

    // Keyword, macro, and italic comment tokens map to their palette colours.
    let code = "fn main() { // hi\n    println!(\"x\");\n}";
    let marks = highlight_code(Some("rust"), code, false);
    let palette = CodeSyntaxPalette::from_is_dark(false);
    let fn_mark = marks
        .iter()
        .find(|m| &code[m.start..m.end] == "fn")
        .expect("keyword mark");
    assert_eq!(fn_mark.mark, Mark::Color(palette.keyword.into()));
    assert_eq!(palette.color(TokenKind::Keyword), palette.keyword);
    assert!(marks.iter().any(|m| &code[m.start..m.end] == "println!"));
    let comment = marks
        .iter()
        .find(|m| matches!(m.mark, Mark::Italic))
        .expect("italic comment");
    assert_eq!(&code[comment.start..comment.end], "// hi");
    assert!(
        marks
            .iter()
            .any(|m| m.start == comment.start && m.mark == Mark::Color(palette.comment.into()))
    );

    // Highlighting only sets visual marks; raw code text and Markdown stay identical.
    let raw = "fn main() {\n    let x = 42; // note\n}\n";
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Code {
            language: Some("rust".into()),
            code: raw.into(),
        },
    }]);
    apply_code_highlights(&mut doc, true);
    assert_eq!(doc.blocks[0].edit.text, raw);
    assert!(!doc.blocks[0].edit.marks().is_empty());
    let core = doc.to_core_blocks();
    assert_eq!(
        core[0].kind,
        BlockKind::Code {
            language: Some("rust".into()),
            code: raw.into(),
        }
    );
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &core);
    assert!(markdown.contains(raw));
    assert!(!markdown.contains("#c4a7ff"));
    assert!(!markdown.contains("<!--"));
}

#[test]
fn code_block_language_fences_normalize_and_undo() {
    assert_eq!(normalize_code_language(""), None);
    assert_eq!(normalize_code_language("   "), None);
    assert_eq!(normalize_code_language("plain"), None);
    assert_eq!(normalize_code_language(" PLAIN "), None);
    assert_eq!(normalize_code_language(" rust "), Some("rust".to_owned()));

    let raw = "fn main() {}\n";
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Code {
            language: None,
            code: raw.into(),
        },
    }]);
    assert!(set_code_block_language(&mut doc, 0, "rust"));
    assert_eq!(
        doc.blocks[0].kind,
        EditorBlockKind::Code {
            language: Some("rust".into())
        }
    );
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains("```rust\n"), "{markdown}");
    assert!(markdown.contains(raw));

    // Same language is a no-op.
    assert!(!set_code_block_language(&mut doc, 0, "rust"));

    // "plain" normalizes to a bare fence.
    assert!(set_code_block_language(&mut doc, 0, "plain"));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Code { language: None });
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains("```\n"), "{markdown}");
    assert!(!markdown.contains("```plain"));

    // Undo/redo walks the language changes.
    assert!(undo_doc(&mut doc));
    assert_eq!(
        doc.blocks[0].kind,
        EditorBlockKind::Code {
            language: Some("rust".into())
        }
    );
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Code { language: None });
    assert!(redo_doc(&mut doc));
    assert_eq!(
        doc.blocks[0].kind,
        EditorBlockKind::Code {
            language: Some("rust".into())
        }
    );
}

#[test]
fn gfm_tables_parse_serialize_and_round_trip() {
    let raw =
        "| Name | Qty | Note |\n| :--- | ---: | :---: |\n| Apples | 3 | a \\| b |\n|  |  | empty |";
    let table = EditableTable::parse_gfm(raw).expect("valid GFM table");
    assert_eq!(table.headers.len(), 3);
    assert_eq!(table.headers[0].text, "Name");
    assert_eq!(table.headers[1].text, "Qty");
    assert_eq!(table.headers[2].text, "Note");
    assert_eq!(
        table.alignments,
        vec![TableAlign::Left, TableAlign::Right, TableAlign::Center]
    );
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.rows[0][2].text, "a | b");
    assert_eq!(table.rows[1][0].text, "");
    assert_eq!(table.rows[1][2].text, "empty");

    let gfm = table.to_gfm();
    assert_eq!(
        gfm,
        "| Name | Qty | Note |\n| :--- | ---: | :---: |\n| Apples | 3 | a \\| b |\n|  |  | empty |"
    );
    let reparsed = EditableTable::parse_gfm(&gfm).expect("reparse");
    assert_eq!(reparsed.to_gfm(), gfm);
    assert_eq!(reparsed.rows[0][2].text, "a | b");

    // Newlines inside cells become spaces and pipes get escaped so GFM never breaks.
    let mut cells = table;
    cells.rows[0][0].replace_text("line1\nline2 | x");
    let gfm = cells.to_gfm();
    assert!(gfm.contains("| line1 line2 \\| x | 3 |"), "{gfm}");
    assert!(EditableTable::parse_gfm(&gfm).is_some());

    // Malformed tables decline parsing so callers fall back to raw editing.
    assert!(EditableTable::parse_gfm("just text").is_none());
    assert!(EditableTable::parse_gfm("| a | b |\n| --- |").is_none());
    assert!(EditableTable::parse_gfm("| a | b |\n| nope | --- |").is_none());
    assert!(EditableTable::parse_gfm("| a |\n| --- |\n| 1 | 2 |").is_none());
}

#[test]
fn table_operations_slash_command_and_undo() {
    let raw = "| A | B |\n| --- | ---: |\n| 1 | 2 |";
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::RawExtension {
            kind: "table".into(),
            body: raw.into(),
        },
    }]);
    let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
        panic!("expected parsed table block, got {:?}", doc.blocks[0].kind);
    };
    assert_eq!(table.headers.len(), 2);
    assert_eq!(table.alignments, vec![TableAlign::None, TableAlign::Right]);

    // Row and column operations update the table and serialize to valid GFM.
    assert!(table_add_row(&mut doc, 0));
    assert!(table_add_column(&mut doc, 0));
    assert!(table_cycle_alignment(&mut doc, 0, 0));
    {
        let EditorBlockKind::Table(table) = &mut doc.blocks[0].kind else {
            panic!("table");
        };
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.headers.len(), 3);
        assert_eq!(table.alignments[0], TableAlign::Left);
        assert_eq!(table.rows[1].len(), 3);
        table.headers[2].replace_text("C");
        table.rows[0][2].replace_text("3");
        table.rows[1][0].replace_text("x");
    }
    let gfm = match &doc.blocks[0].kind {
        EditorBlockKind::Table(table) => table.to_gfm(),
        _ => unreachable!(),
    };
    assert_eq!(
        gfm,
        "| A | B | C |\n| :--- | ---: | --- |\n| 1 | 2 | 3 |\n| x |  |  |"
    );
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains(&gfm), "{markdown}");

    // Remove row, then remove columns while keeping at least one.
    assert!(table_remove_row(&mut doc, 0, 0));
    assert!(table_remove_column(&mut doc, 0, 2));
    {
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("table");
        };
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.headers.len(), 2);
    }
    while match &doc.blocks[0].kind {
        EditorBlockKind::Table(t) => t.columns() > 1,
        _ => false,
    } {
        assert!(table_remove_column(&mut doc, 0, 0));
    }
    assert_eq!(
        match &doc.blocks[0].kind {
            EditorBlockKind::Table(t) => t.columns(),
            _ => 0,
        },
        1
    );
    assert!(!table_remove_column(&mut doc, 0, 0));

    // Undo restores earlier table states including cell edits and alignment.
    let mut undone = 0;
    while undo_doc(&mut doc) {
        undone += 1;
        if undone > 20 {
            panic!("undo loop did not converge");
        }
    }
    assert!(undone >= 5);
    let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
        panic!("table");
    };
    assert_eq!(table.to_gfm(), raw);
    assert!(redo_doc(&mut doc));

    // /table slash command inserts an editable 2x2 starter table.
    let mut slash_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph {
            text: "/table".into(),
        },
    }]);
    slash_doc.blocks[0].edit = TextEdit::new("/table").rich();
    sync_slash_menu(&mut slash_doc, 0);
    assert!(slash_doc.slash_menu.is_some());
    assert_eq!(SlashCommand::filter("table"), vec![SlashCommand::Table]);
    assert_eq!(SlashCommand::Table.label(), "Table");
    assert_eq!(SlashCommand::Table.hint(), "| a | b |");
    assert!(apply_slash_command(&mut slash_doc, SlashCommand::Table));
    let EditorBlockKind::Table(table) = &slash_doc.blocks[0].kind else {
        panic!("expected table from /table");
    };
    assert_eq!(table.headers[0].text, "Column 1");
    assert_eq!(table.headers[1].text, "Column 2");
    assert_eq!(table.alignments, vec![TableAlign::None, TableAlign::None]);
    assert_eq!(table.rows.len(), 1);
    assert_eq!(table.rows[0].len(), 2);
    assert!(slash_doc.blocks[0].edit.text.is_empty());
}

#[test]
fn raw_extension_blocks_edit_without_touching_untouched_blocks() {
    let footnote = "[^1]: Original note";
    let html = "<div>\n  raw <b>HTML</b>\n</div>";
    let habit = "- name: stretch\n  cadence: daily";
    let mut doc = sample_doc(vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "Intro".into(),
            },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::RawExtension {
                kind: "footnote".into(),
                body: footnote.into(),
            },
        },
        Block {
            id: "b2".into(),
            indent: 0,
            kind: BlockKind::RawExtension {
                kind: "html".into(),
                body: html.into(),
            },
        },
        Block {
            id: "b3".into(),
            indent: 0,
            kind: BlockKind::RawExtension {
                kind: "rain-habit".into(),
                body: habit.into(),
            },
        },
    ]);
    assert!(matches!(
        &doc.blocks[1].kind,
        EditorBlockKind::RawExtension {
            kind,
            raw_edit_open: false,
            ..
        } if kind == "footnote"
    ));
    assert_eq!(doc.blocks[2].edit.text, html);
    assert!(!doc.blocks[1].is_text_editable());

    // Unread raw blocks serialize back verbatim.
    let habit_fence = format!("```rain-habit\n{habit}\n```");
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains(footnote), "{markdown}");
    assert!(markdown.contains(html), "{markdown}");
    assert!(markdown.contains(&habit_fence), "{markdown}");

    // Open and edit the footnote through the raw editor input.
    assert!(toggle_raw_edit(&mut doc, 1));
    assert!(matches!(
        &doc.blocks[1].kind,
        EditorBlockKind::RawExtension {
            raw_edit_open: true,
            ..
        }
    ));
    doc.begin_interactive_edit("raw-ext-input-b1");
    doc.blocks[1].edit.replace_text("[^1]: Edited note");
    doc.commit_interactive_edit("raw-ext-input-b1");
    assert!(sync_raw_extension_body(&mut doc, 1));
    doc.mark_dirty();
    // Untouched raw extension blocks remain byte-for-byte identical.
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains("[^1]: Edited note"), "{markdown}");
    assert!(!markdown.contains(footnote), "{markdown}");
    assert!(markdown.contains(html), "{markdown}");
    assert!(markdown.contains(&habit_fence), "{markdown}");

    // Toggling edits on the rain-habit fenced block preserves unknown content verbatim.
    assert!(toggle_raw_edit(&mut doc, 3));
    doc.begin_interactive_edit("raw-ext-input-b3");
    doc.blocks[3]
        .edit
        .replace_text("- name: walk\n  cadence: weekly");
    doc.commit_interactive_edit("raw-ext-input-b3");
    assert!(sync_raw_extension_body(&mut doc, 3));
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(
        markdown.contains("```rain-habit\n- name: walk\n  cadence: weekly\n```"),
        "{markdown}"
    );
    assert!(markdown.contains(html), "{markdown}");

    // Undo restores the previous rain-habit body from the snapshot.
    assert!(undo_doc(&mut doc));
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains(&habit_fence), "{markdown}");
}

#[test]
fn headless_boot_renders_seeded_vault_with_zero_overflows() {
    let tmp = TempDir::new().unwrap();
    let rt_tokio = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.seed_if_empty = true;
    let handle = rt_tokio.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state = RainApp::from_existing_client(
        rt_tokio,
        client,
        conn,
        AppSettings::default(),
        settings_path,
    )
    .unwrap();
    assert_eq!(app_state.pages.len(), 3);
    assert!(app_state.doc.is_some());
    assert_eq!(app_state.active_view, ActiveView::Home);

    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    let overflows = rt.overflow_warnings();
    assert!(
        overflows.is_empty(),
        "unexpected layout overflow warnings on home: {overflows:?}"
    );
    let overlaps = traffic_light_overlaps(&rt);
    assert!(
        overlaps.is_empty(),
        "unexpected traffic-light overlaps on home: {overlaps:?}"
    );

    let rect_of = |rt: &rune::Runtime<RainApp>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .rect
    };

    // Home dashboard starts near the top (below the 38 pt topbar) and centers horizontally.
    let home_pane = rect_of(&rt, "home-view");
    let home_col = rect_of(&rt, "home-column");
    assert!(
        home_col[1] < 90.0,
        "expected home-column near top, got y={}",
        home_col[1]
    );
    let home_pane_cx = home_pane[0] + home_pane[2] / 2.0;
    let home_col_cx = home_col[0] + home_col[2] / 2.0;
    assert!(
        (home_pane_cx - home_col_cx).abs() < 1.5,
        "expected home-column centered horizontally: pane_cx={home_pane_cx}, col_cx={home_col_cx}"
    );

    // Editor column starts near the top (below the 38 pt topbar) and centers horizontally.
    rt.update(|app, _tx| {
        app.active_view = ActiveView::Editor;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "unexpected layout overflow warnings on editor: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        traffic_light_overlaps(&rt).is_empty(),
        "unexpected traffic-light overlaps on editor: {:?}",
        traffic_light_overlaps(&rt)
    );
    let editor_pane = rect_of(&rt, "editor-pane");
    let editor_col = rect_of(&rt, "editor-column");
    assert!(
        editor_col[1] < 90.0,
        "expected editor-column near top, got y={}",
        editor_col[1]
    );
    assert!(
        (editor_col[2] - 680.0).abs() < 1.0,
        "expected 680 pt reading column, got w={}",
        editor_col[2]
    );
    let editor_pane_cx = editor_pane[0] + editor_pane[2] / 2.0;
    let editor_col_cx = editor_col[0] + editor_col[2] / 2.0;
    assert!(
        (editor_pane_cx - editor_col_cx).abs() < 1.5,
        "expected editor-column centered horizontally: pane_cx={editor_pane_cx}, col_cx={editor_col_cx}"
    );

    // Todos column also starts near the top and centers horizontally.
    rt.update(|app, _tx| {
        app.open_todos_view();
    });
    rt.frame(1.0 / 60.0);
    let todos_pane = rect_of(&rt, "todos-view");
    let todos_col = rect_of(&rt, "todos-column");
    assert!(
        todos_col[1] < 90.0,
        "expected todos-column near top, got y={}",
        todos_col[1]
    );
    assert!(
        (todos_col[2] - 740.0).abs() < 1.0,
        "expected 740 pt todos column, got w={}",
        todos_col[2]
    );
    let todos_pane_cx = todos_pane[0] + todos_pane[2] / 2.0;
    let todos_col_cx = todos_col[0] + todos_col[2] / 2.0;
    assert!(
        (todos_pane_cx - todos_col_cx).abs() < 1.5,
        "expected todos-column centered horizontally: pane_cx={todos_pane_cx}, col_cx={todos_col_cx}"
    );
}

#[test]
fn titlebar_keeps_traffic_lights_clear_across_layouts_and_fullscreen() {
    let tmp = TempDir::new().unwrap();
    let rt_tokio = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.seed_if_empty = true;
    let handle = rt_tokio.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state = RainApp::from_existing_client(
        rt_tokio,
        client,
        conn,
        AppSettings::default(),
        settings_path,
    )
    .unwrap();

    // Check minimum window size (760x520) with sidebar open, collapsed in Editor, and collapsed in Todos.
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((760.0, 520.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(
        traffic_light_overlaps(&rt).is_empty(),
        "{:?}",
        traffic_light_overlaps(&rt)
    );
    assert!(rt.find("sidebar-titlebar-drag").is_some());

    // Collapse sidebar in Home view at minimum width.
    rt.key(KeyEvent {
        key: Key::Command('\\'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.sidebar_open);
    assert!(rt.find("topbar-sidebar-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "home collapsed: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        traffic_light_overlaps(&rt).is_empty(),
        "home collapsed: {:?}",
        traffic_light_overlaps(&rt)
    );

    // Switch to Editor view with sidebar collapsed at minimum width.
    rt.update(|app, _tx| {
        app.active_view = ActiveView::Editor;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("topbar-sidebar-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "editor collapsed: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        traffic_light_overlaps(&rt).is_empty(),
        "editor collapsed: {:?}",
        traffic_light_overlaps(&rt)
    );

    // Switch to Todos view with sidebar still collapsed.
    rt.update(|app, _tx| {
        app.open_todos_view();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("topbar-sidebar-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(
        traffic_light_overlaps(&rt).is_empty(),
        "{:?}",
        traffic_light_overlaps(&rt)
    );

    // Reopen sidebar and simulate macOS fullscreen (zero titlebar inset & chrome insets).
    rt.update(|app, _tx| {
        app.sidebar_open = true;
    });
    rt.set_titlebar_inset(0.0);
    rt.set_chrome_insets(ChromeInsets::default());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-titlebar-drag").is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn external_url_sanitize_accepts_only_safe_http_urls() {
    assert_eq!(
        sanitize_external_url("  https://example.com/path?x=1#top  "),
        Some("https://example.com/path?x=1#top".into())
    );
    assert_eq!(
        sanitize_external_url("HTTP://Example.COM:8080/a"),
        Some("http://Example.COM:8080/a".into())
    );
    assert!(is_external_http_url("https://rain.example"));
    assert!(is_external_http_url("http://localhost:3000"));
    assert!(!is_external_http_url("javascript:alert(1)"));

    for bad in [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<h1>hi</h1>",
        "vbscript:msgbox(1)",
        "ssh://host/path",
        "cmd:calc.exe",
        "https://",
        "https:///missing-host",
        "https://exa mple.com",
        "https://exa\tmple.com",
        "https://exa\nmple.com",
        "https://:8080",
        "https://example.com:port",
    ] {
        assert_eq!(
            sanitize_external_url(bad),
            None,
            "expected reject for {bad:?}"
        );
    }
}

#[test]
fn link_at_caret_or_selection_finds_existing_mark() {
    let mut edit = markdown_to_text_edit("See [Rain](https://rain.example) now");
    assert_eq!(edit.text, "See Rain now");
    edit.set_selection(6, 7);
    assert_eq!(
        link_at_caret_or_selection(&edit),
        Some((4, 8, "Rain".into(), "https://rain.example".into()))
    );
    edit.set_selection(4, 8);
    assert!(link_at_caret_or_selection(&edit).is_some());
    edit.set_selection(0, 3);
    assert!(link_at_caret_or_selection(&edit).is_none());
}

#[test]
fn inline_link_apply_remove_round_trip_and_undo() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph {
            text: "Visit Rain Docs".into(),
        },
    }]);
    assert_eq!(doc.blocks[0].edit.text, "Visit Rain Docs");

    assert!(apply_inline_link(
        &mut doc,
        0,
        6,
        10,
        "Rain",
        "https://example.com"
    ));
    assert!(doc.dirty);
    assert_eq!(doc.blocks[0].edit.text, "Visit Rain Docs");
    assert!(doc.blocks[0].edit.marks().iter().any(|m| {
        m.start == 6 && m.end == 10 && m.mark == Mark::Link("https://example.com".into())
    }));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit [Rain](https://example.com) Docs"
    );

    // Cmd+Z-style page undo restores the original unlinked text, redo restores the link.
    assert!(undo_doc(&mut doc));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit Rain Docs"
    );
    assert!(
        !doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, Mark::Link(_)))
    );
    assert!(redo_doc(&mut doc));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit [Rain](https://example.com) Docs"
    );

    // Blank labels fall back to the URL as visible text; unsafe URLs are rejected.
    assert!(!apply_inline_link(
        &mut doc,
        0,
        6,
        10,
        "Rain",
        "javascript:alert(1)"
    ));
    assert!(apply_inline_link(
        &mut doc,
        0,
        6,
        10,
        "   ",
        "https://example.com"
    ));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit [https://example.com](https://example.com) Docs"
    );
    assert!(undo_doc(&mut doc));

    // Removing the link keeps the text and is undoable.
    assert!(remove_inline_link(&mut doc, 0, 6, 10));
    assert_eq!(doc.blocks[0].edit.text, "Visit Rain Docs");
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit Rain Docs"
    );
    assert!(
        !doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, Mark::Link(_)))
    );
    assert!(undo_doc(&mut doc));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "Visit [Rain](https://example.com) Docs"
    );
}

#[test]
fn paste_markdown_blocks_splits_blocks_preserves_inline_and_undoes_once() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    doc.blocks[0].edit = TextEdit::new("").rich();
    let markdown = "# Title\n\nHello **bold** [[Inbox]]\n\n- [ ] Ship\n- Bullet\n\n```rust\nfn main() {}\n```\n";
    let focus = paste_markdown_blocks(&mut doc, 0, markdown).expect("multi-block paste applies");
    assert_eq!(focus, 4);
    assert_eq!(doc.focused_block, 4);
    assert_eq!(doc.blocks.len(), 5);
    assert!(doc.dirty);
    assert!(doc.selected_blocks.is_none());

    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Heading { level: 1 });
    assert_eq!(doc.blocks[0].edit.text, "Title");
    assert_eq!(doc.blocks[1].kind, EditorBlockKind::Paragraph);
    assert_eq!(doc.blocks[1].edit.text, "Hello bold Inbox");
    assert!(
        doc.blocks[1]
            .edit
            .marks()
            .iter()
            .any(|m| m.mark == Mark::Bold)
    );
    assert!(doc.blocks[1].edit.marks().iter().any(|m| {
        matches!(&m.mark, Mark::Pill(id) if id == &format!("{WIKILINK_PILL_PREFIX}Inbox"))
    }));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[1].edit),
        "Hello **bold** [[Inbox]]"
    );
    assert_eq!(doc.blocks[2].kind, EditorBlockKind::Todo { checked: false });
    assert_eq!(doc.blocks[2].edit.text, "Ship");
    assert_eq!(doc.blocks[3].kind, EditorBlockKind::Bullet);
    assert_eq!(doc.blocks[3].edit.text, "Bullet");
    assert_eq!(
        doc.blocks[4].kind,
        EditorBlockKind::Code {
            language: Some("rust".into())
        }
    );
    assert!(doc.blocks[4].edit.text.contains("fn main() {}"));
    // Every pasted block receives a fresh unique ID.
    let ids: std::collections::HashSet<&str> = doc.blocks.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids.len(), doc.blocks.len());

    // One undo restores the original single empty paragraph.
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].edit.text, "");

    // Single-line plain text and structured pastes into non-empty prose are left to TextEdit.
    let mut plain_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    plain_doc.blocks[0].edit = TextEdit::new("").rich();
    assert_eq!(paste_markdown_blocks(&mut plain_doc, 0, "hello"), None);
    // Single-line structured paste into an empty paragraph converts it.
    let focus = paste_markdown_blocks(&mut plain_doc, 0, "# Heading");
    assert_eq!(focus, Some(0));
    assert_eq!(
        plain_doc.blocks[0].kind,
        EditorBlockKind::Heading { level: 1 }
    );
    // Never intercepts into code blocks.
    let mut code_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Code {
            language: None,
            code: String::new(),
        },
    }]);
    assert_eq!(paste_markdown_blocks(&mut code_doc, 0, "# A\n\nB"), None);
}

#[test]
fn parse_tabular_paste_detects_tsv_and_uniform_csv_but_not_prose() {
    let tsv = parse_tabular_paste("Name\tAmount\nCoffee\t4.50\n").expect("tsv");
    assert_eq!(
        tsv,
        vec![
            vec!["Name".to_owned(), "Amount".to_owned()],
            vec!["Coffee".to_owned(), "4.50".to_owned()],
        ]
    );

    // Ragged TSV rows are padded with empty cells.
    let ragged = parse_tabular_paste("A\tB\tC\n1\t2\n").expect("ragged tsv");
    assert_eq!(
        ragged,
        vec![
            vec!["A".to_owned(), "B".to_owned(), "C".to_owned()],
            vec!["1".to_owned(), "2".to_owned(), String::new()],
        ]
    );
    // A single TSV row with multiple columns still parses for in-table paste.
    assert_eq!(
        parse_tabular_paste("x\ty"),
        Some(vec![vec!["x".to_owned(), "y".to_owned()]])
    );

    // RFC 4180 CSV with quoted commas and escaped quotes.
    let csv = parse_tabular_paste("Name,Amount\n\"Coffee, Large\",4.50\n\"Tea \"\"Green\"\"\",3\n")
        .expect("csv");
    assert_eq!(
        csv,
        vec![
            vec!["Name".to_owned(), "Amount".to_owned()],
            vec!["Coffee, Large".to_owned(), "4.50".to_owned()],
            vec!["Tea \"Green\"".to_owned(), "3".to_owned()],
        ]
    );

    // Ordinary prose with commas and ragged CSV rows are never turned into tables.
    assert_eq!(
        parse_tabular_paste(
            "Rain is local, plain-text, and fast.\nIt works with agents and phones."
        ),
        None
    );
    assert_eq!(parse_tabular_paste("Hello, world"), None);
    assert_eq!(parse_tabular_paste("a,b\n1,2,3\n"), None);
    assert_eq!(parse_tabular_paste("just plain text\nsecond line"), None);
}

#[test]
fn paste_tsv_into_paragraph_creates_table_and_undoes_once() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    doc.blocks[0].edit = TextEdit::new("").rich();
    let focus = paste_markdown_blocks(&mut doc, 0, "Name\tScore\nAda\t10\nLin\t20\n")
        .expect("tsv paste creates table");
    assert_eq!(focus, 0);
    assert!(doc.dirty);
    let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
        panic!("expected table block, got {:?}", doc.blocks[0].kind);
    };
    assert_eq!(table.headers[0].text, "Name");
    assert_eq!(table.headers[1].text, "Score");
    assert_eq!(table.alignments, vec![TableAlign::None, TableAlign::None]);
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.rows[0][0].text, "Ada");
    assert_eq!(table.rows[1][1].text, "20");
    let gfm = table.to_gfm();
    assert_eq!(
        gfm,
        "| Name | Score |\n| --- | --- |\n| Ada | 10 |\n| Lin | 20 |"
    );
    let markdown = rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
    assert!(markdown.contains(&gfm), "{markdown}");

    // One undo restores the original empty paragraph.
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Paragraph);
    assert_eq!(doc.blocks[0].edit.text, "");
}

#[test]
fn paste_tsv_into_table_cell_expands_grid_and_undoes_once() {
    let raw = "| A | B |\n| --- | --- |\n| 1 | 2 |";
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::RawExtension {
            kind: "table".into(),
            body: raw.into(),
        },
    }]);
    assert!(paste_tsv_into_table(&mut doc, 0, false, 0, 1, "x\ty\nz\tw"));
    let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
        panic!("expected table");
    };
    assert_eq!(table.headers.len(), 3);
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.headers[2].text, "");
    assert_eq!(table.rows[0][0].text, "1");
    assert_eq!(table.rows[0][1].text, "x");
    assert_eq!(table.rows[0][2].text, "y");
    assert_eq!(table.rows[1][0].text, "");
    assert_eq!(table.rows[1][1].text, "z");
    assert_eq!(table.rows[1][2].text, "w");

    // Pasting a single plain value is left to the normal text input.
    assert!(!paste_tsv_into_table(&mut doc, 0, false, 0, 0, "plain"));

    // One undo restores the original 2x2 table.
    assert!(undo_doc(&mut doc));
    let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
        panic!("expected table after undo");
    };
    assert_eq!(table.to_gfm(), raw);
}

#[test]
fn cross_block_selection_copy_delete_and_indent_undo_in_one_step() {
    let mut doc = sample_doc(vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Paragraph { text: "One".into() },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::Numbered {
                number: 1,
                text: "First".into(),
            },
        },
        Block {
            id: "b2".into(),
            indent: 0,
            kind: BlockKind::Numbered {
                number: 2,
                text: "Second".into(),
            },
        },
        Block {
            id: "b3".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "Tail".into(),
            },
        },
    ]);

    doc.focused_block = 0;
    assert_eq!(extend_block_selection(&mut doc, 1), Some(1));
    assert_eq!(doc.selected_blocks, Some((0, 1)));
    assert_eq!(doc.focused_block, 1);
    assert!(doc.is_block_selected(1));
    assert_eq!(doc.selected_block_range(), Some(0..=1));
    assert!(select_all_blocks(&mut doc));
    assert_eq!(doc.selected_block_range(), Some(0..=3));

    // Copying the numbered range keeps its ordinals and round-trips through parse_markdown.
    doc.selected_blocks = Some((1, 2));
    let copied = copy_selected_blocks_markdown(&doc).expect("copy succeeds");
    assert!(copied.contains("1. First"), "{copied}");
    assert!(copied.contains("2. Second"), "{copied}");
    let reparsed = rain_core::parse_markdown(
        PagePath::new("copy.md").unwrap(),
        PageRevision::new(1),
        &copied,
    );
    assert_eq!(reparsed.blocks.len(), 2);
    assert_eq!(
        reparsed.blocks[0].kind,
        BlockKind::Numbered {
            number: 1,
            text: "First".into()
        }
    );
    assert_eq!(
        reparsed.blocks[1].kind,
        BlockKind::Numbered {
            number: 2,
            text: "Second".into()
        }
    );

    // Delete removes the selected range and undoes in one step.
    let focus = delete_selected_blocks(&mut doc).expect("delete succeeds");
    assert_eq!(focus, 1);
    assert_eq!(doc.blocks.len(), 2);
    assert_eq!(doc.blocks[0].edit.text, "One");
    assert_eq!(doc.blocks[1].edit.text, "Tail");
    assert!(doc.selected_blocks.is_none());
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 4);
    assert_eq!(doc.blocks[2].edit.text, "Second");

    // Indent applies to every selected block and undoes in one step.
    assert!(select_all_blocks(&mut doc));
    assert!(indent_selected_blocks(&mut doc, 1));
    assert!(doc.blocks.iter().all(|b| b.indent == 1));
    assert!(undo_doc(&mut doc));
    assert!(doc.blocks.iter().all(|b| b.indent == 0));

    // Deleting all blocks leaves a fresh empty paragraph and undoes in one step.
    assert!(select_all_blocks(&mut doc));
    assert!(delete_selected_blocks(&mut doc).is_some());
    assert_eq!(doc.blocks.len(), 1);
    assert!(matches!(doc.blocks[0].kind, EditorBlockKind::Paragraph));
    assert!(doc.blocks[0].edit.text.is_empty());
    assert!(undo_doc(&mut doc));
    assert_eq!(doc.blocks.len(), 4);
}

#[test]
fn property_key_validation_accepts_and_rejects_expected_keys() {
    for valid in ["status", "author", "due_date", "custom-key"] {
        assert_eq!(validate_property_key(valid).as_deref(), Ok(valid));
    }
    assert_eq!(validate_property_key("  status  ").as_deref(), Ok("status"));
    for reserved in ["id", "title", "created", "updated", "ID", "Title"] {
        assert!(
            validate_property_key(reserved).is_err(),
            "reserved key {reserved:?} must be rejected"
        );
    }
    for malformed in [
        "",
        "   ",
        "bad:key",
        "a\nb",
        "has space",
        "#hash",
        "-leading",
        "é",
    ] {
        assert!(
            validate_property_key(malformed).is_err(),
            "malformed key {malformed:?} must be rejected"
        );
    }
}

#[test]
fn set_and_remove_page_property_update_extra_dirty_and_undo() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph {
            text: "Body".into(),
        },
    }]);
    assert!(!doc.dirty);
    assert!(doc.frontmatter.extra.is_empty());

    set_page_property(&mut doc, "status", "active").unwrap();
    assert_eq!(
        doc.frontmatter.extra.get("status").map(String::as_str),
        Some("active")
    );
    assert!(doc.dirty);
    assert_eq!(
        doc.properties
            .editors
            .get("status")
            .map(|e| e.text.as_str()),
        Some("active")
    );

    set_page_property(&mut doc, "status", "paused\r").unwrap();
    assert_eq!(
        doc.frontmatter.extra.get("status").map(String::as_str),
        Some("paused")
    );

    assert!(remove_page_property(&mut doc, "status"));
    assert!(!doc.frontmatter.extra.contains_key("status"));
    assert!(!remove_page_property(&mut doc, "status"));

    // Undo restores the previous value, then the original empty state.
    assert!(undo_doc(&mut doc));
    assert_eq!(
        doc.frontmatter.extra.get("status").map(String::as_str),
        Some("paused")
    );
    assert!(undo_doc(&mut doc));
    assert_eq!(
        doc.frontmatter.extra.get("status").map(String::as_str),
        Some("active")
    );
    assert!(undo_doc(&mut doc));
    assert!(doc.frontmatter.extra.is_empty());
}

#[test]
fn frontmatter_free_page_stays_frontmatter_free_for_body_edits() {
    let mut doc = EditorDoc::from_page(Page {
        path: PagePath::new("External.md").unwrap(),
        title: "External".into(),
        rev: PageRevision::new(1),
        frontmatter: Frontmatter::default(),
        blocks: vec![Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "Before".into(),
            },
        }],
    });
    doc.blocks[0].edit.replace_text("After body edit");
    doc.mark_dirty();
    assert!(doc.build_frontmatter().is_empty());

    // Adding a property synthesizes frontmatter and keeps the derived title.
    set_page_property(&mut doc, "status", "active").unwrap();
    let fm = doc.build_frontmatter();
    assert!(!fm.is_empty());
    assert_eq!(fm.extra.get("status").map(String::as_str), Some("active"));
    assert_eq!(fm.title.as_deref(), Some("External"));

    // Editing the title on a fresh frontmatter-free page also synthesizes frontmatter.
    let mut renamed = EditorDoc::from_page(Page {
        path: PagePath::new("External.md").unwrap(),
        title: "External".into(),
        rev: PageRevision::new(1),
        frontmatter: Frontmatter::default(),
        blocks: vec![],
    });
    renamed.title_edit.replace_text("Renamed");
    let fm = renamed.build_frontmatter();
    assert_eq!(fm.title.as_deref(), Some("Renamed"));
    assert!(fm.extra.is_empty());
}

#[test]
fn frontmatter_tag_helpers_parse_and_format_inline_and_block_lists() {
    let mut extra = std::collections::BTreeMap::new();
    extra.insert(
        "tags".to_owned(),
        "[Work, rain/app, \"planning\"]".to_owned(),
    );
    assert_eq!(
        parse_frontmatter_tags(&extra),
        vec!["planning", "rain/app", "work"]
    );
    extra.insert("tags".to_owned(), "\n  - work\n  - rain".to_owned());
    assert_eq!(parse_frontmatter_tags(&extra), vec!["rain", "work"]);
    assert_eq!(
        format_frontmatter_tags(&["Work".into(), "rain/app".into()]),
        "[work, rain/app]"
    );

    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph {
            text: "Body".into(),
        },
    }]);
    add_page_tag(&mut doc, "#Work").unwrap();
    add_page_tag(&mut doc, "rain").unwrap();
    assert_eq!(
        doc.frontmatter.extra.get("tags").map(String::as_str),
        Some("[work, rain]")
    );
    assert!(remove_page_tag(&mut doc, "work"));
    assert_eq!(
        doc.frontmatter.extra.get("tags").map(String::as_str),
        Some("[rain]")
    );
    assert!(remove_page_tag(&mut doc, "rain"));
    assert!(!doc.frontmatter.extra.contains_key("tags"));
}

#[test]
fn apply_inline_link_preserves_other_marks() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph {
            text: "**Rain** Guide".into(),
        },
    }]);
    assert!(
        doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| m.mark == Mark::Bold)
    );
    assert!(apply_inline_link(
        &mut doc,
        0,
        0,
        4,
        "Rain",
        "https://example.com"
    ));
    assert!(
        doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| { m.start == 0 && m.end == 4 && m.mark == Mark::Bold })
    );
    assert!(doc.blocks[0].edit.marks().iter().any(|m| {
        m.start == 0 && m.end == 4 && m.mark == Mark::Link("https://example.com".into())
    }));
    assert_eq!(
        text_edit_to_markdown(&doc.blocks[0].edit),
        "[**Rain**](https://example.com) Guide"
    );
}

#[test]
fn slash_commands_insert_live_embed_blocks_in_edit_mode() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    doc.blocks[0].edit = TextEdit::new("/embed-sheet").rich();
    sync_slash_menu(&mut doc, 0);
    assert!(doc.slash_menu.is_some());
    assert!(SlashCommand::filter("embed-sheet").contains(&SlashCommand::EmbedSheet));
    assert!(SlashCommand::filter("sheet-embed").contains(&SlashCommand::EmbedSheet));
    assert!(apply_slash_command(&mut doc, SlashCommand::EmbedSheet));
    match &doc.blocks[0].kind {
        EditorBlockKind::RawExtension {
            kind,
            body,
            raw_edit_open,
        } => {
            assert_eq!(kind, "rain-sheet");
            assert!(raw_edit_open);
            assert_eq!(doc.blocks[0].edit.text, *body);
            assert!(rain_core::parse_rain_sheet_spec(body).is_ok());
        }
        other => panic!("expected rain-sheet raw extension, got {other:?}"),
    }

    let mut query_doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    query_doc.blocks[0].edit = TextEdit::new("/query").rich();
    sync_slash_menu(&mut query_doc, 0);
    assert_eq!(
        SlashCommand::filter("query"),
        vec![SlashCommand::EmbedQuery]
    );
    assert!(apply_slash_command(
        &mut query_doc,
        SlashCommand::EmbedQuery
    ));
    match &query_doc.blocks[0].kind {
        EditorBlockKind::RawExtension {
            kind,
            body,
            raw_edit_open,
        } => {
            assert_eq!(kind, "rain-query");
            assert!(raw_edit_open);
            assert_eq!(query_doc.blocks[0].edit.text, *body);
            assert!(rain_core::parse_rain_query_spec(body).is_ok());
        }
        other => panic!("expected rain-query raw extension, got {other:?}"),
    }
}

#[test]
fn extract_page_outline_returns_exact_h1_to_h6_hierarchy_in_order() {
    let doc = sample_doc(vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 1,
                text: "Chapter One".into(),
            },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "Intro paragraph.".into(),
            },
        },
        Block {
            id: "b2".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 2,
                text: "Section **Two**".into(),
            },
        },
        Block {
            id: "b3".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 3,
                text: "Sub *three*".into(),
            },
        },
        Block {
            id: "b4".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 4,
                text: "Fourth".into(),
            },
        },
        Block {
            id: "b5".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 5,
                text: "Fifth".into(),
            },
        },
        Block {
            id: "b6".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 6,
                text: "Sixth".into(),
            },
        },
        Block {
            id: "b7".into(),
            indent: 0,
            kind: BlockKind::Heading {
                level: 2,
                text: "   ".into(),
            },
        },
    ]);

    let outline = extract_page_outline(&doc);
    assert_eq!(outline.len(), 6);
    let levels: Vec<u8> = outline.iter().map(|item| item.level).collect();
    assert_eq!(levels, vec![1, 2, 3, 4, 5, 6]);
    let titles: Vec<&str> = outline.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "Chapter One",
            "Section Two",
            "Sub three",
            "Fourth",
            "Fifth",
            "Sixth",
        ]
    );
    assert_eq!(outline[0].block_id, "b0");
    assert_eq!(outline[0].block_index, 0);
    assert_eq!(outline[1].block_id, "b2");
    assert_eq!(outline[1].block_index, 2);
    assert_eq!(outline[5].block_id, "b6");
    assert_eq!(outline[5].block_index, 6);

    // H4-H6 levels survive serialization instead of clamping to H3.
    let core = doc.to_core_blocks();
    assert!(matches!(core[4].kind, BlockKind::Heading { level: 4, .. }));
    assert!(matches!(core[6].kind, BlockKind::Heading { level: 6, .. }));
    assert!(matches!(core[7].kind, BlockKind::Heading { level: 2, .. }));
}

#[test]
fn parse_callout_prefix_parses_all_five_kinds_case_insensitively_and_ignores_quotes() {
    let cases = [
        (
            "[!note] Optional title\nBody text",
            CalloutKind::Note,
            "NOTE",
            "Optional title",
        ),
        (
            "[!TIP] Fast shortcut",
            CalloutKind::Tip,
            "TIP",
            "Fast shortcut",
        ),
        (
            "[!Important]\nKey detail",
            CalloutKind::Important,
            "IMPORTANT",
            "Important",
        ),
        (
            "[!wArNiNg] Careful",
            CalloutKind::Warning,
            "WARNING",
            "Careful",
        ),
        (
            "[!caution]\nStop",
            CalloutKind::Caution,
            "CAUTION",
            "Caution",
        ),
    ];
    for (text, kind, label, title) in cases {
        let info = parse_callout_prefix(text).expect(text);
        assert_eq!(info.kind, kind);
        assert_eq!(info.kind.label(), label);
        assert_eq!(info.title, title);
        assert!(info.body_start <= text.len());
    }

    let multi = parse_callout_prefix("[!note] Optional title\nBody text").unwrap();
    assert_eq!(multi.body_start, "[!note] Optional title\n".len());
    let single = parse_callout_prefix("[!tip] Great shortcut").unwrap();
    assert_eq!(single.body_start, "[!tip] Great shortcut".len());

    for ordinary in [
        "Ordinary quote",
        "> not stripped by parser",
        "[!unknown] nope",
        "[!note",
        "[]",
        "",
        "Some [!note] mid-quote",
    ] {
        assert!(parse_callout_prefix(ordinary).is_none(), "{ordinary}");
    }
}

#[test]
fn slash_callout_converts_paragraph_to_note_quote_with_ready_caret() {
    let mut doc = sample_doc(vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Paragraph { text: "".into() },
    }]);
    doc.blocks[0].edit = TextEdit::new("/callout").rich();
    sync_slash_menu(&mut doc, 0);
    assert!(doc.slash_menu.is_some());
    assert!(SlashCommand::filter("callout").contains(&SlashCommand::Callout));
    assert_eq!(SlashCommand::Callout.label(), "Callout");
    assert_eq!(SlashCommand::Callout.hint(), "[!note]");
    assert!(apply_slash_command(&mut doc, SlashCommand::Callout));
    assert_eq!(doc.blocks[0].kind, EditorBlockKind::Quote);
    assert_eq!(doc.blocks[0].edit.text, "[!note] ");
    assert_eq!(doc.blocks[0].edit.anchor, "[!note] ".len());
    assert_eq!(doc.blocks[0].edit.focus, "[!note] ".len());
    assert!(doc.dirty);
    assert_eq!(doc.focused_block, 0);
    assert_eq!(
        parse_callout_prefix(&doc.blocks[0].edit.text).unwrap().kind,
        CalloutKind::Note
    );
    assert!(matches!(
        &doc.to_core_blocks()[0].kind,
        BlockKind::Quote { text } if text == "[!note] "
    ));
}
