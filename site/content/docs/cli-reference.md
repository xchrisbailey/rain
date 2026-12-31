---
title: CLI Reference
order: 5
chapter: "05"
summary: Every rain command, global flag, JSON envelope convention, and copy-ready scripting example for vaults, pages, todos, spreadsheets, calendars, Git, and pairing.
prev_path: /docs/mcp-and-skill/
prev_title: MCP Server & Agent Skill
next_path: /docs/server-sync-and-architecture/
next_title: Server, Sync & Architecture
---

The `rain` binary works cleanly for both humans and scripts. It automatically discovers a running `rain-server` via `.rain/server.json` and falls back directly to local `rain-core` when no server is running.

## Global Flags & `--json` Envelopes

| Flag | Environment Variable | Purpose |
| --- | --- | --- |
| `--vault <path>` | `RAIN_VAULT` | Override vault directory (`--vault` > `RAIN_VAULT` > `settings.json` > `~/Documents/Rain`) |
| `--server <url>` | — | Explicit `rain-server` URL (e.g. `http://127.0.0.1:7426`) |
| `--token <token>` | `RAIN_TOKEN` | Bearer token override (falls back to `.rain/local.token` or `settings.json`) |
| `--json` | — | Emit stable machine-readable JSON envelopes on stdout |

When `--json` is passed:

- **Success (exit `0`)**: `{"ok":true,"data":...}`
- **Failure (non-zero exit)**: `{"ok":false,"error":"..."}`

## Server, Pairing & MCP

| Command | Description |
| --- | --- |
| `rain serve [--bind 127.0.0.1:7426] [--tailscale]` | Start the authoritative HTTP, WebSocket, and Streamable HTTP `/mcp` server |
| `rain pair [--host <override>]` | Mint a single-use 128-bit pairing code and print a `rain://pair?...` URI + terminal QR code |
| `rain devices list` | List paired devices |
| `rain devices revoke <id>` | Immediately revoke a paired device token |
| `rain mcp` | Run the stdio JSON-RPC 2.0 MCP server bridge |

## Vault, Pages, Folders & Search

| Command | Description |
| --- | --- |
| `rain vault info` | Show vault path, Page count, and todo totals |
| `rain page list [--folder <dir>] [--tag <tag>]` | List Pages (optionally filtered by folder and/or tag) |
| `rain page read <target> [--blocks]` | Read a Page as Markdown or structured blocks |
| `rain page create <path> [--title <t>] [--body <md> \| --stdin]` | Create a new Page |
| `rain page write <path> [--body <md> \| --stdin]` | Overwrite a Page with raw Markdown |
| `rain page append <path> [--text <md> \| --todo <text> \| --stdin]` | Append text or a todo block |
| `rain page rename <from> <to> [--update-links]` | Rename/move a Page and optionally rewrite incoming wikilinks |
| `rain page delete <path> [--permanent]` | Move to `.rain/trash/` unless `--permanent` |
| `rain folder list` | List folders including empty folders and metadata |
| `rain folder create <path> [--icon <slug>] [--color <slug>]` | Create a folder with optional icon/color |
| `rain folder update <path> [--icon <slug>] [--color <slug>]` | Update folder icon/color metadata |
| `rain folder rename <from> <to> [--update-links]` | Rename/move a folder and optionally rewrite wikilinks |
| `rain folder delete <path> [--permanent]` | Trash contained Pages and Spreadsheets unless `--permanent` |
| `rain search <query> [--limit <n>]` | Full-text search across Pages and Spreadsheets |
| `rain backlinks <target>` | Incoming backlinks and outgoing wikilinks |
| `rain tag list` | All tags with Page counts (ordered by count then name) |

## Todos, Daily Notes, Templates & Trash

| Command | Description |
| --- | --- |
| `rain todo list [--open \| --done \| --all] [--page <path>] [--tag <tag>]` | List aggregated todos across the vault |
| `rain todo add <text> [--page <path>]` | Add a todo (defaults to `Inbox.md` / `inbox.md`) |
| `rain todo toggle <page> <block-index> [--checked true\|false]` | Toggle or explicitly check/uncheck a todo |
| `rain daily [YYYY-MM-DD] [--folder <dir>]` | Open or idempotently create a Daily Note |
| `rain daily config [--folder <dir>]` | Show or update the Daily Notes folder |
| `rain template list` | List templates and template preferences |
| `rain template apply <template> <dest-path> [--title <t>]` | Create a Page from a template |
| `rain template config [--folder <dir>] [--daily <path\|none>] [--event <path\|none>]` | Configure templates folder and Daily/Event templates |
| `rain trash list` | List soft-deleted Pages and Spreadsheets (newest first) |
| `rain trash restore <id> [--to <path>] [--rename-on-conflict]` | Restore without overwriting existing files |
| `rain trash delete <id>` | Permanently delete one Trash item |
| `rain trash empty --confirm` | Permanently empty all Trash items |

## Clipping, Importing, Exporting, Attachments & Calendar

| Command | Description |
| --- | --- |
| `rain clip <url> [--path <dest>] [--tag <t>...] [--html-file <path>]` | Clip a public `http(s)` page into a clean Markdown Page |
| `rain import-vault <source-dir> [--dest-folder <dir>] [--on-conflict rename\|skip] [--dry-run]` | Import a Markdown or Obsidian folder |
| `rain export <page> --output <path> [--format html\|pdf] [--frontmatter]` | Export a Page to standalone HTML or pure-Rust PDF 1.4 |
| `rain attachment list` | List files under `attachments/` with MIME type and size |
| `rain attachment add <local-file>` | Copy a file into `attachments/` and print its Markdown snippet |
| `rain cal status \| sources \| today \| week \| sync \| note <event-uid>` | Inspect, sync, and create event notes for macOS EventKit calendars |

## Git Sync

| Command | Description |
| --- | --- |
| `rain git status` | Branch, remote, dirty counts, ahead/behind, and recent snapshots |
| `rain git init` | Initialize Git and write `.gitignore` so `.rain/` is never committed |
| `rain git commit [--message <msg>]` | Commit vault changes as a timestamped snapshot |
| `rain git sync` | Snapshot local changes, pull with rebase/autostash, and push |

## Spreadsheets (`rain sheet`)

| Command | Description |
| --- | --- |
| `rain sheet list [--folder <dir>]` | List Spreadsheets in the vault |
| `rain sheet info <target>` | Show Sheets, used ranges, formats, Kept Values, revision, and any parse problem |
| `rain sheet create <target> [--sheet <name>]` | Create a new `.sheet` file (defaults to `Sheet1`) |
| `rain sheet read <target> [--sheet <name>] [--range <A1:C10>] [--from <cell>] [--limit <n>] [--show results\|formulas\|both \| --formulas \| --both]` | Read up to 2,000 non-empty cells |
| `rain sheet set <target> <sheet> CELL=VALUE... [--clear <cell>] [--base-rev <rev>]` | Quick cell updates like `A1=Rent B1=1450 C1==B1*2` |
| `rain sheet edit <target> [--base-rev <rev>] [--allow-changed-results]` | Apply a JSON Edit Batch (`{"ops":[...]}` or array) from stdin |
| `rain sheet import <file.xlsx\|file.csv> [--to <path>] [--yes] [--all-text]` | Import a local Excel or CSV file |
| `rain sheet export <target> (<out.xlsx\|out.csv> \| --to <path>) [--sheet <name>] [--force] [--escape-formulas]` | Export to `.xlsx` or single-Sheet `.csv` |
| `rain sheet rename <target> <to> [--base-rev <rev>]` | Rename or move a Spreadsheet |
| `rain sheet delete <target> [--permanent]` | Move to `.rain/trash/` unless `--permanent` |

## Quick Worked Example

```sh
rain sheet create Work/Budget --sheet Budget --json
rain sheet edit Work/Budget --json <<'JSON'
{
  "ops": [
    {"op": "set_cells", "sheet": "Budget", "cells": {
      "A1": "Item", "B1": "Cost",
      "A2": "Coffee", "B2": 4,
      "A3": "Lunch", "B3": 12,
      "A4": "Total", "B4": "=SUM(B2:B3)"
    }},
    {"op": "format", "sheet": "Budget", "range": "A1:B1", "format": {"bold": true, "fill": "blue"}},
    {"op": "format", "sheet": "Budget", "range": "B2:B4", "format": {"number_format": "$#,##0.00"}}
  ]
}
JSON
rain sheet read Work/Budget --sheet Budget --range A1:B4 --both --json
```
