---
title: MCP Server & Agent Skill
order: 4
chapter: "04"
summary: Connect Claude, Codex, Cursor, or any MCP client to Rain over stdio or Streamable HTTP, install the Rain Agent Skill, and explore all 38 MCP tools and refusal rules.
prev_path: /docs/spreadsheets/
prev_title: Plain-Text Spreadsheets
next_path: /docs/cli-reference/
next_title: CLI Reference
---

Rain was designed from day one so AI agents can read, search, organize, and edit your vault safely right alongside you—whether `Rain.app` is open or closed.

You get two complementary layers:

1. **The MCP Server** (`rain mcp` over stdio or `POST /mcp` over HTTP) exposing **38 structured tools** plus `rain://page/<path>` resources.
2. **The Rain Agent Skill** (`docs/skills/rain/SKILL.md`), a compact guide teaching agents about `--json` envelopes, reading `base_rev` before editing, Edit Batches, and clean conflict recovery.

## 1. Install the Rain Agent Skill

Rain's official skill lives at [`docs/skills/rain/SKILL.md`](https://github.com/xchrisbailey/rain/blob/main/docs/skills/rain/SKILL.md).

Drop it into your agent's skills directory (for example `~/.agents/skills/rain/SKILL.md`):

```sh
mkdir -p ~/.agents/skills/rain
curl -fsSL \
  https://raw.githubusercontent.com/xchrisbailey/rain/main/docs/skills/rain/SKILL.md \
  -o ~/.agents/skills/rain/SKILL.md
```

> [!TIP]
> The skill works for both MCP and shell-based (`rain ... --json`) agents. It reminds agents not to assume Spreadsheet revisions start at `1`, never to write HTML-comment block IDs into `.md` files, and how to recover cleanly from `conflict`, `result_change`, and `invalid_edit` refusals.

## 2. Connect via MCP

### Option A: Stdio Bridge (`rain mcp`) — Recommended Locally

`rain mcp` speaks JSON-RPC 2.0 (`protocolVersion: "2025-03-26"`) over stdin/stdout. It auto-discovers a running `rain-server` via `.rain/server.json` and proxies to it—or falls back directly to local `rain-core` when no server is running.

```json
{
  "mcpServers": {
    "rain": {
      "command": "rain",
      "args": ["mcp"]
    }
  }
}
```

To target a specific vault instead of the default (`~/Documents/Rain`):

```json
{
  "mcpServers": {
    "rain": {
      "command": "rain",
      "args": ["--vault", "/path/to/your/vault", "mcp"]
    }
  }
}
```

### Option B: Streamable HTTP (`POST /mcp`)

When `rain serve` (or `Rain.app`'s embedded server) is running, send JSON-RPC 2.0 requests directly to `POST /mcp` with a bearer token:

- **Local loopback**: read `.rain/local.token` (`0600`) inside your vault.
- **Remote over Tailscale**: use a revocable token minted via `rain pair`.

```sh
curl -sS -X POST http://127.0.0.1:7426/mcp \
  -H "Authorization: Bearer $(cat ~/Documents/Rain/.rain/local.token)" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

## Resources

MCP also exposes every Markdown Page as a read-only resource:

- `resources/list` returns entries with `uri: "rain://page/<path>"`, `name` (Page title), and `mimeType: "text/markdown"`.
- `resources/read` returns the raw Markdown content for any `rain://page/<path>` URI.

## All 38 MCP Tools

### Pages, Properties & Export (9 tools)

| Tool | Required Args | Optional Args | Notes |
| --- | --- | --- | --- |
| `list_pages` | — | `folder`, `tag` | Lists Vault Items; nested tag matching (e.g. `work` matches `work/rain`) |
| `read_page` | `target` | — | Accepts vault-relative path, stem without `.md`, or title |
| `create_page` | `path` | `title`, `body` | Creates a new Markdown Page |
| `write_page` | `path`, `markdown` | `base_rev` | Overwrites a Page with optional optimistic `base_rev` |
| `append_blocks` | `path`, `markdown` | `base_rev` | Appends Markdown blocks to an existing Page |
| `rename_page` | `from`, `to` | `update_links` | Renames/moves a Page and rewrites incoming wikilinks by default |
| `delete_page` | `path` | `permanent` | Moves to `.rain/trash/` unless `permanent: true` |
| `set_page_property` | `path`, `key` | `value` | Sets/updates a frontmatter property (omit or `null` to remove); preserves YAML comments, order, and body |
| `export_page` | `page`, `format` | `output`, `frontmatter` | `html` or `pdf`; inline HTML when `output` is omitted (PDF requires `output`) |

### Search, Query, Graph & Views (7 tools)

| Tool | Required Args | Optional Args | Notes |
| --- | --- | --- | --- |
| `search_pages` | `query` | `limit` | FTS5 across Pages (`kind:"page"`) and Spreadsheets (`kind:"spreadsheet"` with `sheet`, `cell`, `row`) |
| `query_pages` | — | `folder`, `tag`, `filters`, `columns`, `sort_by`, `sort_desc`, `limit` | Frontmatter filters (`eq`, `not_eq`, `contains`) ANDed together; limit `1..=200` (default `50`) |
| `get_backlinks` | `target` | — | Incoming backlinks (with snippets) and outgoing wikilinks |
| `get_graph` | — | — | Deterministic vault wikilink graph nodes and edges (including unresolved targets) |
| `list_views` | — | — | Lists saved database views from `.rain/views.json` |
| `upsert_view` | `id`, `name` | `layout`, `folder`, `tag`, `columns`, `group_by`, `sort_by`, `sort_desc` | Creates or replaces a `table` or `board` view |
| `delete_view` | `id` | — | Deletes a saved view; returns `{"deleted": true\|false}` |

### Todos, Tags & Folders (9 tools)

| Tool | Required Args | Optional Args | Notes |
| --- | --- | --- | --- |
| `list_todos` | — | `filter`, `page`, `tag` | `filter`: `"open"`, `"done"`, or `"all"` |
| `add_todo` | `text` | `page` | Defaults to `Inbox.md` / `inbox.md` |
| `toggle_todo` | `page`, `block_index` | `checked`, `base_rev` | Toggles or sets a checkbox block |
| `list_tags` | — | — | Returns `{"tags":[{"tag":"...","count":N}]}` ordered by count then name |
| `list_folders` | — | — | Includes empty folders plus icon/color metadata |
| `create_folder` | `path` | `icon`, `color` | Creates a directory with optional metadata in `.rain/folders.json` |
| `update_folder_meta` | `path` | `icon`, `color` | Updates folder icon/color metadata |
| `rename_folder` | `from`, `to` | `update_links` | Renames/moves a folder and optionally rewrites incoming wikilinks |
| `delete_folder` | `path` | `permanent` | Moves contained Pages and Spreadsheets to `.rain/trash/` by default |

### Templates, Daily Notes & Calendars (6 tools)

| Tool | Required Args | Optional Args | Notes |
| --- | --- | --- | --- |
| `list_templates` | — | — | Lists templates under the configured templates folder plus preferences |
| `apply_template` | `template`, `path` | `title` | Creates a Page substituting template variables with fresh `id`/`created`/`updated` |
| `open_daily_note` | — | `date` | `YYYY-MM-DD` (defaults to today); idempotent, returns `created` boolean |
| `list_calendars` | — | — | Cached EventKit calendars and enabled status |
| `list_calendar_events` | — | `from`, `to`, `include_disabled` | Optional RFC 3339 timestamp bounds |
| `create_event_note` | `event_uid` | — | Opens or idempotently creates a linked Markdown event note |

### Spreadsheets, Conditional Formats & Charts (7 tools)

| Tool | Required Args | Optional Args | Notes |
| --- | --- | --- | --- |
| `list_spreadsheets` | — | `folder` | Paths, revisions, Sheet names, and any damage problem |
| `read_spreadsheet` | `path` | — | Overview: used ranges, cell counts, first 5×12 rows, first errors, Kept Values, and current `rev` (never every cell) |
| `read_cells` | `path` | `sheet`, `range`, `from`, `limit`, `max_chars` | Non-empty cells only; `limit` default `200` (max `2,000`); `max_chars` default `200` (max `32,767`); pass `next` back as `from` unchanged |
| `create_spreadsheet` | `path` | `sheet` | Creates one empty Sheet (default `Sheet1`); refuses existing paths |
| `edit_spreadsheet` | `path`, `base_rev`, `ops` | `allow_changed_results`, `include_reverse` | Atomic Edit Batch; `reverse` is omitted unless `include_reverse: true` |
| `set_sheet_conditional_formats` | `path`, `sheet`, `base_rev`, `rules` | — | Replaces `@condfmt` rules atomically; returns full `EditSpreadsheetResponse` including `reverse` |
| `set_sheet_charts` | `path`, `sheet`, `base_rev`, `charts` | — | Replaces `@chart` definitions (`bar`, `line`, `pie`) atomically; returns `reverse` |

Note that Spreadsheet import, export, rename, and delete are intentionally **CLI/UI-only** and not exposed over MCP.

## Guardrails & Refusal Protocol

`edit_spreadsheet` enforces strict JSON schemas at every level (`additionalProperties: false`). Unknown fields, nested extra fields, `origin`, `restore`, `paste`, and `restore_cells` are refused by name with nothing changed.

When an MCP Spreadsheet call is refused, it sets `isError: true` and returns structured JSON text:

```json
{
  "refused": true,
  "kind": "conflict",
  "message": "revision conflict: ...",
  "current_rev": 45,
  "cells": ["Items!A6"],
  "next": "Call read_spreadsheet to inspect the latest revision and retry."
}
```

| Refusal `kind` | What happened | How to recover |
| --- | --- | --- |
| `conflict` | Overlapping cells or rows/columns/Sheets changed since `base_rev` | Re-read with `read_spreadsheet` / `read_cells` and retry with `current_rev` |
| `result_change` | A position-sensitive formula (`INDEX`, `OFFSET`, `ROWS`, `COLUMNS`, `COUNTBLANK`) would change value | Review `changes`; retry with `allow_changed_results: true` only if intended |
| `invalid_edit` | Unknown field, nested extra field, or invalid operation payload | Fix the field named in `message` and retry with the same `base_rev` |

## Conditional Format & Chart Payloads

For `set_sheet_conditional_formats`, rule `op` is externally tagged:

- `{"Gt": 10}`, `{"Lt": 10}`, `{"Gte": 10}`, `{"Lte": 10}`
- `{"Eq": "x"}`, `{"NotEq": "x"}`, `{"Contains": "x"}`
- `{"Between": {"min": 0, "max": 10}}`
- `"NotEmpty"`

Allowed `tone` values: `"green"`, `"amber"`, `"red"`, `"blue"`, `"violet"`, `"accent"`.

For `set_sheet_charts`, each chart object specifies `id` (ASCII letters, digits, `_` or `-`), `kind` (`"bar"`, `"line"`, or `"pie"`), `range` (e.g. `"A1:B6"`), and `title` (string, may be empty).
