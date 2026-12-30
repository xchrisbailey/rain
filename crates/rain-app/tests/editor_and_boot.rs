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
    EditorBlockKind, EditorDoc, SlashCommand, compute_numbered_ordinals,
};
use rain_app::editor::ops::{
    apply_slash_command, apply_wikilink_selection, backspace_at_start, check_live_prefix,
    indent_block, normalize_code_language, redo_doc, reorder_block, set_code_block_language,
    split_block_on_enter, sync_slash_menu, sync_wikilink_menu, toggle_todo_block, undo_doc,
};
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
        (editor_col[2] - 740.0).abs() < 1.0,
        "expected 740 pt reading column, got w={}",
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
