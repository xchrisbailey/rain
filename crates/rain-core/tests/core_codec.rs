use std::collections::BTreeMap;

use rain_core::{
    Block, BlockKind, DomainError, Frontmatter, PagePath, PageRevision, Wikilink,
    extract_frontmatter_tags, extract_page_tags, extract_tags, extract_wikilinks,
    extract_wikilinks_from_blocks, inline_to_plain, normalize_tag, parse_frontmatter,
    parse_markdown, serialize_markdown, serialize_page,
};

#[test]
fn page_path_valid_and_helpers() {
    let root = PagePath::new("Inbox.md").unwrap();
    assert_eq!(root.as_str(), "Inbox.md");
    assert_eq!(root.file_name(), "Inbox.md");
    assert_eq!(root.file_stem(), "Inbox");
    assert_eq!(root.folder(), None);

    let nested = PagePath::new("projects/rain/Spec.md").unwrap();
    assert_eq!(nested.file_name(), "Spec.md");
    assert_eq!(nested.file_stem(), "Spec");
    assert_eq!(nested.folder(), Some("projects/rain"));

    let norm = PagePath::normalize_with_extension("notes/daily").unwrap();
    assert_eq!(norm.as_str(), "notes/daily.md");
}

#[test]
fn page_path_rejects_invalid_and_traversal() {
    let invalid = [
        "",
        "/abs/path.md",
        "C:/win/path.md",
        "dir\\note.md",
        "../secret.md",
        "a/../b.md",
        "./note.md",
        "dir//note.md",
        "dir/",
        ".rain/index.db",
        ".rain/secret.md",
        ".RAIN/secret.md",
        "sub/.rain/x.md",
        "notes/readme.txt",
        ".md",
        "dir/.md",
        "bad\0name.md",
    ];
    for raw in invalid {
        let err = PagePath::new(raw).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidPagePath { .. }),
            "expected InvalidPagePath for {raw:?}, got {err:?}"
        );
    }

    let json_err = serde_json::from_str::<PagePath>(r#""../escape.md""#).unwrap_err();
    assert!(json_err.to_string().contains("invalid page path"));
}

#[test]
fn frontmatter_free_page_derives_title_and_stays_clean() {
    let path = PagePath::new("notes/my-note.md").unwrap();
    let input = "# Hello *World*\n\nSome body text.\n";
    let page = parse_markdown(path.clone(), PageRevision::new(1), input);
    assert!(page.frontmatter.is_empty());
    assert_eq!(page.title, "Hello World");
    assert_eq!(serialize_page(&page), input);

    let no_h1 = "Just a paragraph.\n";
    let page2 = parse_markdown(path, PageRevision::new(1), no_h1);
    assert!(page2.frontmatter.is_empty());
    assert_eq!(page2.title, "my-note");
    assert_eq!(serialize_page(&page2), no_h1);
}

#[test]
fn frontmatter_preserves_extra_keys_verbatim() {
    let input = "\
---
id: abc-123
title: \"Design: Rain v1\"
created: 2026-12-19T00:00:00Z
updated: 2026-12-19T01:00:00Z
custom_list: [rust, rune]
rating: 5
---

Body paragraph.
";
    let (fm, body) = parse_frontmatter(input);
    assert_eq!(fm.id.as_deref(), Some("abc-123"));
    assert_eq!(fm.title.as_deref(), Some("Design: Rain v1"));
    assert_eq!(
        fm.extra.get("custom_list").map(String::as_str),
        Some("[rust, rune]")
    );
    assert_eq!(fm.extra.get("rating").map(String::as_str), Some("5"));
    assert_eq!(body, "\nBody paragraph.\n");

    let page = parse_markdown(
        PagePath::new("Design.md").unwrap(),
        PageRevision::new(2),
        input,
    );
    let out = serialize_page(&page);
    assert_eq!(out, input);
    let reparsed = parse_markdown(
        PagePath::new("Design.md").unwrap(),
        PageRevision::new(2),
        &out,
    );
    assert_eq!(reparsed.frontmatter, page.frontmatter);
    assert_eq!(reparsed.blocks, page.blocks);
}

#[test]
fn raw_extensions_round_trip_losslessly() {
    let input = "\
# Extensions

| Name | Role |
| --- | --- |
| Chris | Author |

<div class=\"callout\">
  <p>Raw HTML preserved</p>
</div>

```rain-habit
habit: read
cadence: daily
```

```rain-db
query: open todos
```
";
    let path = PagePath::new("Ext.md").unwrap();
    let page = parse_markdown(path.clone(), PageRevision::new(1), input);
    assert_eq!(page.blocks.len(), 5);
    assert!(
        matches!(&page.blocks[1].kind, BlockKind::RawExtension { kind, .. } if kind == "table")
    );
    assert!(matches!(&page.blocks[2].kind, BlockKind::RawExtension { kind, .. } if kind == "html"));
    assert!(
        matches!(&page.blocks[3].kind, BlockKind::RawExtension { kind, body } if kind == "rain-habit" && body == "habit: read\ncadence: daily")
    );
    assert!(
        matches!(&page.blocks[4].kind, BlockKind::RawExtension { kind, body } if kind == "rain-db" && body == "query: open todos")
    );

    let out = serialize_page(&page);
    assert!(!out.contains("<!--"));
    assert_eq!(out, input);

    let reparsed = parse_markdown(path, PageRevision::new(1), &out);
    assert_eq!(reparsed.blocks, page.blocks);
}

#[test]
fn extract_wikilinks_skips_code_spans_and_fences() {
    let md = "\
See [[Inbox]] and [[projects/rain|Rain Spec]] today.
Ignore `[[InlineCode]]` and ``[[DoubleTick]]`` and [[]].
Also [[Bad
Newline]] and [[Nested [bracket]]].

```markdown
[[InsideFence]]
```

~~~txt
[[InsideTildeFence|Ignored]]
~~~

After fence: [[Final Target|Final]].
";
    let links = extract_wikilinks(md);
    assert_eq!(
        links,
        vec![
            Wikilink {
                target: "Inbox".into(),
                alias: None,
            },
            Wikilink {
                target: "projects/rain".into(),
                alias: Some("Rain Spec".into()),
            },
            Wikilink {
                target: "Final Target".into(),
                alias: Some("Final".into()),
            },
        ]
    );

    let blocks = vec![
        Block {
            id: "b0".into(),
            indent: 0,
            kind: BlockKind::Paragraph {
                text: "Read [[Guide]]".into(),
            },
        },
        Block {
            id: "b1".into(),
            indent: 0,
            kind: BlockKind::Code {
                language: Some("md".into()),
                code: "[[SkipMe]]".into(),
            },
        },
        Block {
            id: "b2".into(),
            indent: 0,
            kind: BlockKind::Todo {
                checked: false,
                text: "Finish [[Rain v1|v1]]".into(),
            },
        },
    ];
    let extracted = extract_wikilinks_from_blocks(&blocks);
    assert_eq!(extracted.len(), 2);
    assert_eq!(extracted[0].0, 0);
    assert_eq!(extracted[0].1.target, "Guide");
    assert_eq!(extracted[1].0, 2);
    assert_eq!(extracted[1].1.target, "Rain v1");
    assert_eq!(extracted[1].1.alias.as_deref(), Some("v1"));
}

#[test]
fn inline_to_plain_strips_markdown_and_resolves_wikilinks() {
    let s = "Hello **bold** *italic* ~~old~~ `[[raw]]` [link](https://example.com) [[Target]] and [[Path|Alias]]!";
    assert_eq!(
        inline_to_plain(s),
        "Hello bold italic old [[raw]] link Target and Alias!"
    );
}

#[test]
fn nested_lists_and_mixed_blocks_round_trip() {
    let input = "\
# Plan

Intro paragraph.

- Parent bullet
  - [ ] Child todo
  - [x] Done todo
- Second bullet

1. First
2. Second
   - Sub bullet

> Quote line 1
> Quote line 2

---

```rust
fn main() {
    println!(\"hi\");
}
```
";
    let path = PagePath::new("Plan.md").unwrap();
    let page = parse_markdown(path.clone(), PageRevision::new(1), input);
    let serialized = serialize_markdown(&Frontmatter::default(), &page.blocks);
    let reparsed = parse_markdown(path, PageRevision::new(1), &serialized);
    assert_eq!(reparsed.blocks, page.blocks);
    assert_eq!(
        serialize_markdown(&Frontmatter::default(), &reparsed.blocks),
        serialized
    );
}

#[test]
fn attachment_path_validation_and_metadata() {
    use rain_core::{AttachmentPath, resolve_attachment_path};

    for good in [
        "attachments/photo.png",
        "attachments/nested/Doc.PDF",
        "attachments/noext",
    ] {
        assert!(AttachmentPath::new(good).is_ok(), "expected {good:?} valid");
    }
    let png = AttachmentPath::new("attachments/Photo.PNG").unwrap();
    assert!(png.is_image());
    assert_eq!(png.mime_type(), "image/png");
    assert_eq!(png.file_name(), "Photo.PNG");
    assert_eq!(png.file_stem(), "Photo");

    let pdf = AttachmentPath::new("attachments/Doc.pdf").unwrap();
    assert!(!pdf.is_image());
    assert_eq!(pdf.mime_type(), "application/pdf");
    let bin = AttachmentPath::new("attachments/archive.bin").unwrap();
    assert_eq!(bin.mime_type(), "application/octet-stream");
    let svg = AttachmentPath::new("attachments/icon.svg").unwrap();
    assert_eq!(svg.mime_type(), "image/svg+xml");
    assert!(svg.is_image());

    for bad in [
        "",
        "/abs/photo.png",
        "attachments/photo.png/",
        "attachments\\photo.png",
        "../photo.png",
        "attachments/../photo.png",
        "attachments/./photo.png",
        "C:/photo.png",
        ".rain/photo.png",
        "attachments/.git/photo.png",
        "attachments/null\0byte.png",
        "attachments/note.md",
        "note.MD",
        "Sheet.sheet",
        "Nested/Book.SHEET",
    ] {
        assert!(
            AttachmentPath::new(bad).is_err(),
            "expected {bad:?} rejected"
        );
    }

    let page = PagePath::new("sub/Note.md").unwrap();
    let root_att = |u: &str| resolve_attachment_path(&page, u).map(|p| p.as_str().to_owned());
    assert_eq!(
        root_att("attachments/a.png").as_deref(),
        Some("attachments/a.png")
    );
    assert_eq!(
        root_att("../attachments/a.png").as_deref(),
        Some("attachments/a.png")
    );
    assert_eq!(root_att("./img.png").as_deref(), Some("sub/img.png"));
    assert_eq!(
        root_att("images/a.png").as_deref(),
        Some("sub/images/a.png")
    );
    assert_eq!(
        root_att("/attachments/a.png").as_deref(),
        Some("attachments/a.png")
    );
    assert_eq!(root_att("../../../etc/passwd"), None);
    assert_eq!(root_att("https://example.com/a.png"), None);
    assert_eq!(root_att("http://example.com/a.png"), None);
    assert_eq!(root_att("data:image/png;base64,abc"), None);
    assert_eq!(root_att("mailto:me@example.com"), None);
    assert_eq!(root_att("attachments/note.md"), None);
    assert_eq!(root_att("attachments\\evil.png"), None);
}

#[test]
fn image_block_parse_serialize_round_trip() {
    let path = PagePath::new("Gallery.md").unwrap();
    let page = parse_markdown(
        path.clone(),
        PageRevision::new(1),
        "![Sunset](attachments/sunset.png)\n",
    );
    assert_eq!(
        page.blocks[0].kind,
        BlockKind::Image {
            alt: "Sunset".into(),
            url: "attachments/sunset.png".into(),
        }
    );
    let md = serialize_page(&page);
    assert_eq!(md, "![Sunset](attachments/sunset.png)\n");

    // Inline images mixed with prose stay ordinary paragraph Markdown.
    let inline = parse_markdown(
        path.clone(),
        PageRevision::new(1),
        "Look ![Sunset](attachments/sunset.png) here\n",
    );
    assert_eq!(
        inline.blocks[0].kind,
        BlockKind::Paragraph {
            text: "Look ![Sunset](attachments/sunset.png) here".into()
        }
    );

    // Escaped alt brackets and URLs with spaces/parentheses round-trip canonically.
    let blocks = vec![Block {
        id: "b0".into(),
        indent: 0,
        kind: BlockKind::Image {
            alt: "A [b] \\ c".into(),
            url: "attachments/my (photo) 1.png".into(),
        },
    }];
    let once = serialize_markdown(&Frontmatter::default(), &blocks);
    let parsed = parse_markdown(path.clone(), PageRevision::new(1), &once);
    assert_eq!(parsed.blocks[0].kind, blocks[0].kind);
    let twice = serialize_markdown(&Frontmatter::default(), &parsed.blocks);
    assert_eq!(twice, once);
}
#[test]
fn frontmatter_with_only_extra_keys_is_not_empty() {
    let mut extra = BTreeMap::new();
    extra.insert("tag".into(), "focus".into());
    let fm = Frontmatter {
        extra,
        ..Frontmatter::default()
    };
    assert!(!fm.is_empty());
    let md = serialize_markdown(&fm, &[]);
    assert_eq!(md, "---\ntag: focus\n---\n");
}

#[test]
fn tag_normalization_validates_and_lowercases() {
    assert_eq!(normalize_tag("  #Work/Rain "), Some("work/rain".into()));
    assert_eq!(normalize_tag("my-tag_2"), Some("my-tag_2".into()));
    assert_eq!(normalize_tag("_hidden"), Some("_hidden".into()));
    assert_eq!(normalize_tag("#MixedCase"), Some("mixedcase".into()));
    assert_eq!(normalize_tag(&"a".repeat(64)), Some("a".repeat(64)));

    for invalid in [
        "",
        "#",
        "123",
        "#123",
        "-dash",
        "a//b",
        "a/",
        "/a",
        "has space",
        "has.dot",
        "über",
    ] {
        assert_eq!(
            normalize_tag(invalid),
            None,
            "expected {invalid:?} to be rejected"
        );
    }
    assert_eq!(normalize_tag(&"a".repeat(65)), None);
}

#[test]
fn extract_tags_respects_boundaries_code_and_fences() {
    let md = "\
# Heading
## Sub Heading
Paragraph #Work and #work/rain, (#nested) [#bracket] #under_score #hyphen-1.
URL https://example.com/#section and color:#fff and ?#query and &#amp and ##double.
Code `#notatag` and ``#also `not` `` stay out.
#123 numeric and #--bad.
```rust
#fenced
```
~~~text
#tilde
~~~
[link](page.md#anchor)
#last
";
    assert_eq!(
        extract_tags(md),
        vec![
            "bracket",
            "hyphen-1",
            "last",
            "nested",
            "under_score",
            "work",
            "work/rain",
        ]
    );
}

#[test]
fn extract_frontmatter_tags_supports_inline_block_and_scalar_forms() {
    let inline = "---\ntags: [work, rain/app, \"my-tag\", MixedCase]\n---\n\nBody.\n";
    let (fm, _) = parse_frontmatter(inline);
    let before = fm.clone();
    assert_eq!(
        extract_frontmatter_tags(&fm),
        vec!["mixedcase", "my-tag", "rain/app", "work"]
    );
    assert_eq!(fm, before);
    let page = parse_markdown(
        PagePath::new("Inline.md").unwrap(),
        PageRevision::new(1),
        inline,
    );
    assert_eq!(serialize_page(&page), inline);

    let block = "---\ntags:\n- work\n- \"rain/app\"\ntag: urgent, ops\n---\n\nBody.\n";
    let (fm, _) = parse_frontmatter(block);
    assert_eq!(
        extract_frontmatter_tags(&fm),
        vec!["ops", "rain/app", "urgent", "work"]
    );

    let scalar = "---\ntag: work rain/app, Home\n---\n\nBody.\n";
    let (fm, _) = parse_frontmatter(scalar);
    assert_eq!(
        extract_frontmatter_tags(&fm),
        vec!["home", "rain/app", "work"]
    );
}

#[test]
fn extract_page_tags_merges_frontmatter_and_text_blocks_only() {
    let input = "\
---
tags: [fm-tag]
---

# Heading #heading-tag

Paragraph with #para.

- Bullet #bullet

1. Numbered #num

> Quote #quote

- [ ] Todo #todo

```rust
fn code() {} // #code
```

| Name | Note |
| --- | --- |
| A | #raw |
";
    let page = parse_markdown(
        PagePath::new("Tagged.md").unwrap(),
        PageRevision::new(1),
        input,
    );
    assert_eq!(
        extract_page_tags(&page),
        vec![
            "bullet",
            "fm-tag",
            "heading-tag",
            "num",
            "para",
            "quote",
            "todo",
        ]
    );
    assert_eq!(serialize_page(&page), input);
}
