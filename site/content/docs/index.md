---
title: Handbook
order: 0
summary: Everything you need to know about Rain—plain-text Pages, .sheet Spreadsheets, 38 MCP tools, the Agent Skill, CLI, Tailscale pairing, and architecture.
---

Welcome to **Rain**, a cozy, native macOS second brain written in Rust and [Rune](https://github.com/anomalyco/rune). Humans and AI agents share the exact same plain-text folder over an authoritative local server and lightweight thin clients.

Start with **Getting Started** if you are installing Rain for the first time, or jump straight to **MCP Server & Agent Skill** if you want to connect your coding or writing agent right away.

## Core Vocabulary

| Term | Meaning |
| --- | --- |
| **Vault** | The folder of plain-text **Vault Items** (GFM `.md` and `.sheet` files) that is the sole source of truth—`~/Documents/Rain` by default—plus disposable runtime state inside `.rain/`. |
| **Vault Item** | Either a **Page** (`.md`) or a **Spreadsheet** (`.sheet`). |
| **Page** | A single Markdown file parsed into optional YAML frontmatter, a derived title, a monotonic `base_rev`, and ordered blocks. |
| **Spreadsheet** | A single plain-text UTF-8 `.sheet` file holding one or more **Sheets** of cells, formulas, formatting, conditional formats, and charts. |
| **Sheet** | One named grid of cells inside a **Spreadsheet**, shown as a tab. Formulas can reference cells across Sheets. |
| **Edit Batch** | A list of changes to one Spreadsheet applied completely or not at all by Rain Server (never whole-file overwrites). |
| **Kept Value** | The last known result of an imported formula that Rain cannot calculate yet, kept intact and marked `kept:true`. |
| **Derived Index** | The disposable SQLite WAL + FTS5 database at `.rain/index.db`. Deleting it loses zero user data. |
| **Rain Server** | The single authoritative writer for a vault: holds `.rain/vault.lock`, runs atomic writes, watches FSEvents, and serves REST `/v1/*`, WebSocket `/v1/events`, and Streamable HTTP `/mcp`. |
| **Thin Client** | Any consumer talking to Rain Server through `rain-client` (`Rain.app`, `rain` CLI, `rain-tear`, and future mobile clients). |
| **Paired Device** | A remote client authorized via a revocable SHA-256 hashed bearer token stored in `.rain/devices.json`. |

Pick a chapter below or use the search bar in the sidebar to jump straight to any command, shortcut, or MCP tool.
