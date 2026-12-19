# Rain Agent Guide

Rain is a native, local-first second brain written in Rust (edition 2024) and `anomalyco/rune`.

## Issue Tracker

Issues are tracked in GitHub Issues for `xchrisbailey/rain` via the `gh` CLI. See `docs/agents/issue-tracker.md`.

## Triage Labels

Uses the standard triage labels: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

## Domain Docs

Single-context repo: `GLOSSARY.md` and `docs/adr/` live at the repo root.

- `docs/adr/0001-rust-and-rune.md`
- `docs/adr/0002-markdown-vault-with-sqlite-index.md`
- `docs/adr/0003-server-thin-client-and-tailscale-pairing.md`

Rune UI and testing conventions live in `docs/agents/rune.md`.

## Workspace Layout

- `crates/rain-core`: domain types, Markdown <-> Block codec, atomic vault storage, SQLite WAL + FTS5 index, FSEvents watcher, config/paths, starter seeding.
- `crates/rain-server`: authoritative HTTP REST (`/v1/*`), WebSocket (`/v1/events`), Streamable HTTP MCP (`/mcp`), and Tailscale QR device pairing.
- `crates/rain-client`: thin platform-agnostic typed Rust client (`reqwest` + `tokio-tungstenite`).
- `crates/rain-cli`: single `rain` binary (human/`--json` CLI, `rain serve`, `rain pair`, `rain devices`, `rain mcp` stdio bridge).
- `crates/rain-app`: native macOS Rune thin client (auto-embeds local `RainServer` or connects remotely) plus `--smoke` headless UI suite.
- `crates/rain-tear`: `tear-host` + `tear-run` model-based concurrency and protocol verification suite.

Crates are added to root `Cargo.toml` members as their tickets land.

## Verification Gate

Run before committing or closing a ticket (once `rain-tear` and `rain-app` exist, include the last two):

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo test -p rain-tear`
- `cargo run -p rain-app -- --smoke`

## Coding Standards

- Rust edition 2024, `resolver = "3"`.
- Workspace lints: `unsafe_code = "forbid"`, `unused_must_use = "deny"`, `clippy::dbg_macro = "deny"`.
- In Rust 2024 `tear-pbt` tests, `gen` is a keyword: import `use tear_pbt::r#gen as pbt_gen;`.
- Plain GFM `.md` files are the sole source of truth: never write noisy HTML-comment block IDs into `.md` files, preserve unknown frontmatter keys verbatim in `Frontmatter::extra`, and never rewrite frontmatter-free external `.md` files on read.
- Preserve unknown GFM constructs (tables, raw HTML, footnotes) and `rain-*` fenced extension blocks losslessly via `BlockKind::RawExtension`.
- Keep public-repo hygiene clean: no home directory paths, temp paths, secrets, tokens, or personal tailnet hostnames in committed files.
