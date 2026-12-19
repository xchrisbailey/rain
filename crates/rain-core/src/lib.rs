//! Core domain types and Markdown <-> Block codec for Rain.

pub mod domain;
pub mod markdown;

pub use domain::{
    Backlink, Block, BlockKind, DomainError, Frontmatter, OutgoingLink, Page, PagePath,
    PageRevision, SearchHit, TodoItem, VaultEvent, Wikilink,
};
pub use markdown::{
    extract_wikilinks, extract_wikilinks_from_blocks, inline_to_plain, parse_frontmatter,
    parse_markdown, serialize_markdown, serialize_page,
};
