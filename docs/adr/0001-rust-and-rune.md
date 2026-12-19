# 0001: Rust and Rune

Rain v1 is built in Rust (edition 2024, `resolver = "3"`) with `anomalyco/rune` (pinned rev `5139366a59856140d5703463abc706679560d013`) as the native desktop UI runtime.

## Context

Rain aims to combine Obsidian-style local Markdown ownership with Notion-style responsive block editing, while sharing vault parsing, indexing, server logic, and client protocol code across macOS desktop, CLI, MCP bridge, model tests, and a future iOS client.

## Decision

- Use a single Cargo workspace with `#![forbid(unsafe_code)]`, `unused_must_use = "deny"`, and `clippy::dbg_macro = "deny"`.
- Build the desktop app with `anomalyco/rune` for GPU-rendered native UI, per-block `TextEdit` controls, OKLCH theming, and headless `rune::Runtime` smoke testing.
- Use `rune-markdown` (zero-dependency, `#![forbid(unsafe_code)]`, GFM extensions + exact UTF-8 byte offsets) as the Markdown parser in `rain-core`.

## Consequences

- `rain-core`, `rain-server`, `rain-client`, `rain-cli`, `rain-app`, and `rain-tear` share one language, type system, and verification toolchain.
- No Electron, Chromium, or embedded WebView overhead is required for core editing or navigation.
- Future iOS clients can reuse `rain-client` directly over Rust FFI or Rune iOS.
