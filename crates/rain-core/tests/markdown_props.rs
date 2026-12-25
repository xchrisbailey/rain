use std::collections::BTreeMap;

use rain_core::{
    Block, BlockKind, Frontmatter, PagePath, PageRevision, parse_markdown, serialize_markdown,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn prose_gen() -> Gen<String> {
    let word = pbt_gen::alphanumeric().min_len(1).max_len(10);
    pbt_gen::vec(word, 1..=5).map(|words| {
        let mut s = words.join(" ");
        // Ensure prose starts with an ASCII alphanumeric char (never a block marker).
        if !s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) {
            s.insert(0, 'x');
        }
        s
    })
}

fn code_line_gen() -> Gen<String> {
    pbt_gen::ascii_printable()
        .min_len(0)
        .max_len(24)
        .map(|s| s.replace('\r', ""))
}

fn block_kind_gen() -> Gen<BlockKind> {
    let paragraph = prose_gen().map(|text| BlockKind::Paragraph { text });
    let heading = pbt_gen::tuple((pbt_gen::u8_range(1..=3), prose_gen()))
        .map(|(level, text)| BlockKind::Heading { level, text });
    let todo = pbt_gen::tuple((pbt_gen::bool(), prose_gen()))
        .map(|(checked, text)| BlockKind::Todo { checked, text });
    let bullet = prose_gen().map(|text| BlockKind::Bullet { text });
    let numbered = prose_gen().map(|text| BlockKind::Numbered { number: 1, text });
    let quote = prose_gen().map(|text| BlockKind::Quote { text });
    let code = pbt_gen::tuple((
        pbt_gen::option(pbt_gen::constant_from(["rust", "md", "json", "sh"])),
        pbt_gen::vec(code_line_gen(), 0..=3),
    ))
    .map(|(language, lines)| BlockKind::Code {
        language: language.map(str::to_owned),
        code: lines.join("\n"),
    });
    let divider = pbt_gen::constant(BlockKind::Divider);
    let rain_ext = pbt_gen::tuple((
        pbt_gen::constant_from(["rain-habit", "rain-db"]),
        pbt_gen::vec(code_line_gen(), 0..=3),
    ))
    .map(|(kind, lines)| BlockKind::RawExtension {
        kind: kind.to_owned(),
        body: lines.join("\n"),
    });

    pbt_gen::one_of([
        paragraph, heading, todo, bullet, numbered, quote, code, divider, rain_ext,
    ])
}

fn blocks_gen() -> Gen<Vec<Block>> {
    pbt_gen::vec(
        pbt_gen::tuple((block_kind_gen(), pbt_gen::u8_range(0..=3))),
        0..=12,
    )
    .map(|raw| {
        let mut out: Vec<Block> = Vec::with_capacity(raw.len());
        let mut active_list_depth: Option<u8> = None;
        let mut ordered_counters: Vec<(bool, u64)> = Vec::new();

        for (idx, (mut kind, wanted_indent)) in raw.into_iter().enumerate() {
            let is_list = matches!(
                kind,
                BlockKind::Todo { .. } | BlockKind::Bullet { .. } | BlockKind::Numbered { .. }
            );
            let indent = if is_list {
                let is_ordered = matches!(kind, BlockKind::Numbered { .. });
                let max_next = active_list_depth.map_or(0, |d| d.saturating_add(1)).min(3);
                let lvl = wanted_indent.min(max_next);

                if lvl == 0
                    && let Some((prev_ord, _)) = ordered_counters.first()
                    && *prev_ord != is_ordered
                {
                    ordered_counters.clear();
                }
                if (lvl as usize) < ordered_counters.len() {
                    ordered_counters.truncate(lvl as usize + 1);
                }
                if (lvl as usize) == ordered_counters.len() {
                    ordered_counters.push((is_ordered, 1));
                }
                if let BlockKind::Numbered { number, .. } = &mut kind {
                    let slot = &mut ordered_counters[lvl as usize];
                    if slot.0 {
                        *number = slot.1;
                        slot.1 += 1;
                    } else {
                        *number = 1;
                        *slot = (true, 2);
                    }
                } else {
                    ordered_counters[lvl as usize].0 = false;
                }
                active_list_depth = Some(lvl);
                lvl
            } else {
                active_list_depth = None;
                ordered_counters.clear();
                0
            };

            out.push(Block {
                id: format!("b{idx}"),
                indent,
                kind,
            });
        }
        out
    })
}

fn frontmatter_gen() -> Gen<Frontmatter> {
    let val = pbt_gen::alphanumeric().min_len(1).max_len(12);
    let extra_entry = pbt_gen::tuple((
        pbt_gen::constant_from(["tag", "status", "source"]),
        pbt_gen::alphanumeric().min_len(1).max_len(10),
    ));
    pbt_gen::tuple((
        pbt_gen::option(val.clone()),
        pbt_gen::option(prose_gen()),
        pbt_gen::vec(extra_entry, 0..=2),
    ))
    .map(|(id, title, extras)| {
        let mut extra = BTreeMap::new();
        for (k, v) in extras {
            extra.insert(k.to_owned(), v);
        }
        Frontmatter {
            id,
            title,
            created: None,
            updated: None,
            extra,
            source: None,
        }
    })
}

#[tear_pbt::test(runs = 150)]
fn markdown_codec_round_trips_idempotently() {
    let path = PagePath::new("prop/test.md").unwrap();
    let rev = PageRevision::new(1);

    property(
        pbt_gen::tuple((frontmatter_gen(), blocks_gen())),
        |cx, (fm, blocks)| {
            cx.collect(if fm.is_empty() {
                "no-frontmatter"
            } else {
                "with-frontmatter"
            });
            cx.collect(if blocks.is_empty() {
                "empty-blocks"
            } else {
                "non-empty-blocks"
            });

            let serialized_once = serialize_markdown(&fm, &blocks);
            prop_assert!(!serialized_once.contains("<!--"));

            let parsed_once = parse_markdown(path.clone(), rev, &serialized_once);
            prop_assert_eq!(&parsed_once.frontmatter, &fm);

            let serialized_twice =
                serialize_markdown(&parsed_once.frontmatter, &parsed_once.blocks);
            prop_assert_eq!(&serialized_twice, &serialized_once);

            let parsed_twice = parse_markdown(path.clone(), rev, &serialized_twice);
            prop_assert_eq!(&parsed_twice.blocks, &parsed_once.blocks);
            prop_assert_eq!(&parsed_twice.frontmatter, &parsed_once.frontmatter);
        },
    )
    .check();
}
