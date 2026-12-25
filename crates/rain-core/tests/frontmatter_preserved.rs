//! Saving a Page must not lose anything a person wrote in its frontmatter.

use rain_core::{
    Block, BlockKind, Frontmatter, PagePath, PageRevision, Vault, parse_frontmatter,
    parse_markdown, serialize_page,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::{prop_assert_eq, property};

const OBSIDIAN: &str = "\
---
# kept by hand
tags:
  - work
  - \"planning: 2027\"
aliases:
- Budget talk
- Money

cssclasses: [wide]
author:
  name: Sam
  title: Editor
summary: |
  First line

  # not a comment
title: 'Yearly plan'
created: 2026-01-02
---

Body.
";

fn path() -> PagePath {
    PagePath::new("Plan.md").unwrap()
}

fn round_trip(input: &str) -> String {
    serialize_page(&parse_markdown(path(), PageRevision::new(1), input))
}

#[test]
fn unchanged_frontmatter_keeps_every_byte() {
    for input in [
        OBSIDIAN,
        "---\ntags:\n  - a\n  - b\n---\n\nBody.\n",
        "---\ntags:\n- a\n---\n\nBody.\n",
        "---\nlist: [\n  a,\n  b\n]\n---\n\nBody.\n",
        "---\ntitle: >-\n  A long\n  title\n---\n\nBody.\n",
        "---\nzebra: 1\napple: 2\n---\n\nBody.\n",
        "---\nempty:\nkey:   spaced\n---\n\nBody.\n",
        "---\nsame: 1\nsame: 2\n---\n\nBody.\n",
        "---\nNote: a page that starts with a rule\na line without a colon\n---\n\nBody.\n",
    ] {
        assert_eq!(round_trip(input), input);
    }
    let windows = OBSIDIAN.replace('\n', "\r\n");
    assert_eq!(round_trip(&windows), OBSIDIAN);
}

#[test]
fn only_top_level_keys_are_fields_and_values_keep_their_lines() {
    let (fm, _) = parse_frontmatter(OBSIDIAN);
    assert_eq!(fm.title.as_deref(), Some("Yearly plan"));
    assert_eq!(
        fm.extra.get("tags").map(String::as_str),
        Some("\n  - work\n  - \"planning: 2027\"")
    );
    assert_eq!(fm.extra.get("name"), None);

    let (folded, _) = parse_frontmatter("---\ntitle: >-\n  A long\n  title\n---\n");
    assert_eq!(folded.title.as_deref(), Some("A long title"));
}

#[test]
fn changed_fields_replace_only_their_own_lines() {
    let mut page = parse_markdown(path(), PageRevision::new(1), OBSIDIAN);
    page.frontmatter.title = Some("Plan: 2027".into());
    page.frontmatter.updated = Some("2026-12-24".into());
    page.frontmatter.extra.remove("aliases");
    page.frontmatter
        .extra
        .insert("cssclasses".into(), "[narrow]".into());
    let expected = OBSIDIAN
        .replace("title: 'Yearly plan'", "title: \"Plan: 2027\"")
        .replace("aliases:\n- Budget talk\n- Money\n", "")
        .replace("[wide]", "[narrow]")
        .replace(
            "created: 2026-01-02\n",
            "created: 2026-01-02\nupdated: 2026-12-24\n",
        );
    assert_eq!(serialize_page(&page), expected);
}

#[test]
fn frontmatter_survives_json_and_ignores_a_source_that_would_end_the_block() {
    let (fm, _) = parse_frontmatter(OBSIDIAN);
    let sent: Frontmatter = serde_json::from_str(&serde_json::to_string(&fm).unwrap()).unwrap();
    assert_eq!(sent, fm);

    // A client from before `source` existed sends the fields only.
    let mut fields_only = fm.clone();
    fields_only.source = None;
    let text = rain_core::serialize_markdown(&fields_only, &[]);
    assert!(text.contains("tags:\n  - work\n  - \"planning: 2027\"\n"));

    let mut hostile = fm;
    hostile.source = Some("id: 1\n---\ninjected\n".into());
    assert!(!rain_core::serialize_markdown(&hostile, &[]).contains("injected"));
}

#[test]
fn saving_appending_and_ticking_keep_lists_and_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let on_disk = || std::fs::read_to_string(tmp.path().join("Plan.md")).unwrap();
    let kept = |step: &str| {
        let text = on_disk();
        let without_updated: String = text
            .split_inclusive('\n')
            .filter(|line| !line.starts_with("updated: "))
            .collect();
        assert!(
            without_updated.starts_with(OBSIDIAN.trim_end_matches("Body.\n")),
            "{step}: {text}"
        );
        assert_eq!(text.matches("\nupdated: ").count(), 1, "{step}: {text}");
    };

    let page = vault.write_raw_markdown(&path(), OBSIDIAN, None).unwrap();
    let page = vault
        .write_page(&path(), page.frontmatter, page.blocks, Some(page.rev))
        .unwrap();
    kept("save");
    let todo = Block {
        id: "t".into(),
        indent: 0,
        kind: BlockKind::Todo {
            checked: false,
            text: "Call".into(),
        },
    };
    let page = vault
        .append_blocks(&path(), vec![todo], Some(page.rev))
        .unwrap();
    kept("append");
    vault
        .toggle_todo(&path(), page.blocks.len() - 1, Some(true), Some(page.rev))
        .unwrap();
    kept("tick");
}

#[tear_pbt::test(runs = 400)]
fn any_frontmatter_round_trips_and_a_new_title_changes_nothing_else() {
    let line = pbt_gen::constant_from([
        "tags:",
        "title: Old",
        "title:Old",
        "rating: 5",
        "key:   spaced  ",
        "  - item",
        "- item",
        "  nested: 1",
        "  title: nested",
        "text: |",
        "  # inside",
        "# comment",
        "",
        "   ",
        "no colon here",
        "\"quoted\": yes",
        "]",
        ": odd",
    ]);
    property(pbt_gen::vec(line, 0..=12), |_cx, lines| {
        let block: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let input = format!("---\nid: 1\n{block}---\n\nBody.\n");
        prop_assert_eq!(&round_trip(&input), &input);

        let mut page = parse_markdown(path(), PageRevision::new(1), &input);
        page.frontmatter.title = Some("New".into());
        let out = serialize_page(&page);
        let reparsed = parse_markdown(path(), PageRevision::new(1), &out);
        prop_assert_eq!(reparsed.frontmatter.title.as_deref(), Some("New"));
        prop_assert_eq!(&reparsed.frontmatter.extra, &page.frontmatter.extra);
        if !lines.iter().any(|line| line.starts_with("title:")) {
            prop_assert_eq!(&out.replacen("title: New\n", "", 1), &input);
        }
    })
    .check();
}
