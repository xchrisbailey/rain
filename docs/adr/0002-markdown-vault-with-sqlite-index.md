# 0002: Markdown Vault with Disposable SQLite Index

Rain stores all user-authored notes as plain GFM `.md` files and keeps search/links/todos in a disposable SQLite WAL + FTS5 index at `.rain/index.db`.

## Context

The vault must remain human-readable, Git-friendly, and compatible with external editors without fragile dual-source-of-truth state. At the same time, instant full-text search, `Cmd+K` quick switching, aggregated todos, and backlinks require sub-millisecond queries.

## Decision

- Plain GFM `.md` files are the sole source of truth.
- Frontmatter is minimal YAML (`id`, `title`, `created`, `updated`). Unknown keys are preserved verbatim in `Frontmatter::extra`.
- External frontmatter-free `.md` files are parsed cleanly (deriving title from the first H1 heading or filename stem) and are never rewritten on read.
- Block IDs are ephemeral in-memory identifiers; no noisy HTML-comment block IDs are written into `.md` files.
- Unknown GFM constructs (tables, raw HTML, footnotes) and future typed fenced blocks (```` ```rain-habit ````, ```` ```rain-db ````) round-trip losslessly via `BlockKind::RawExtension`.
- Deleting a page moves it into `.rain/trash/<timestamp>-<name>.md` by default (permanent deletion is opt-in).
- `.rain/index.db` uses SQLite WAL + FTS5 (`unicode61 remove_diacritics 2`) and rebuilds automatically from `.md` files whenever missing, corrupt, or at a mismatched `user_version`.

## Consequences

- Deleting `.rain/index.db` loses no user data.
- External editors and Git workflows interoperate directly with the vault.
- Extensions can be added in later versions without breaking v1 parsers or silently dropping content.
