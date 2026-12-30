---
name: rain
description: Read, write, search, and manage Rain Pages, Spreadsheets, todos and calendars in a local Rain vault via the `rain` CLI (`--json`) or MCP (`rain mcp` / `POST /mcp`).
---

# Rain

Rain stores notes as plain GFM `.md` Pages and spreadsheets as plain-text `.sheet` Spreadsheets in a local vault (`~/Documents/Rain` by default), with a disposable SQLite WAL + FTS5 index at `.rain/index.db`.

Always pass `--json` for structured scripting. Every `--json` command emits:

- Success: `{"ok":true,"data":...}` (exit code `0`)
- Failure: `{"ok":false,"error":"..."}` (non-zero exit code)

Spreadsheet revisions are positive integers (usually large; do not assume they start at 1). Read the revision before editing.

## Global Flags

- `--vault <path>`: override vault directory (precedence: `--vault` > `RAIN_VAULT` > `settings.json` > `~/Documents/Rain`)
- `--server <url>`: talk to an explicit `rain-server` URL (otherwise auto-discovers `.rain/server.json` or falls back directly to local `rain-core`)
- `--token <token>`: bearer token override (falls back to `RAIN_TOKEN`, `.rain/local.token`, or `settings.json`)
- `--json`: emit stable JSON envelopes on stdout

## Commands

### Server and Pairing

- `rain serve [--bind 127.0.0.1:7426] [--tailscale]`
- `rain pair [--host <override>]` (prints `rain://pair?...` URI and terminal QR code)
- `rain devices list`
- `rain devices revoke <id>`

### Vault, Pages, Todos, Search, Backlinks

- `rain vault info --json`
- `rain git status --json` (branch, remote, dirty counts, ahead/behind, recent snapshots)
- `rain git init --json` (initializes Git and writes Rain's `.gitignore` so derived `.rain/` state is never committed)
- `rain git commit [--message <msg>] --json` (commits vault changes as a snapshot; defaults to a timestamped Rain snapshot message)
- `rain git sync --json` (snapshots local changes, pulls with rebase/autostash, and pushes to the configured remote)
- `rain page list [--folder <dir>] [--tag <tag>] --json`
- `rain page read <target> [--blocks] --json`
- `rain page create <path> [--title <t>] [--body <md> | --stdin] --json`
- `rain page write <path> [--body <md> | --stdin] --json`
- `rain page append <path> [--text <md> | --todo <text> | --stdin] --json`
- `rain page delete <path> [--permanent] --json` (moves to `.rain/trash/` unless `--permanent`)
- `rain page rename <from> <to> [--update-links] --json`
- `rain clip <url> [--path <dest>] [--tag <t>...] [--html-file <path>] --json` (clips a public http(s) web page into a clean GFM Markdown Page with `title`, `source`, `clipped_at`, and `tags: [clipped, ...]` frontmatter; defaults to `Clippings/<Title>.md`, adds a numeric suffix on collision, rejects private/loopback/metadata URLs, and works offline with `--html-file`)
- `rain import-vault <source-dir> [--dest-folder <dir>] [--on-conflict <rename|skip>] [--dry-run] --json` (imports a Markdown or Obsidian folder into the vault as plain GFM Pages, preserving YAML frontmatter and fenced code blocks; rewrites `![[file]]` embeds to `attachments/` links, lowercases Obsidian callout tags, copies referenced attachments, and skips hidden folders such as `.obsidian/`, `.git/`, `.trash/` and `.rain/`; `--dry-run` previews the plan without writing)
- `rain export <page> --format <html|pdf> --output <path> [--frontmatter] --json` (exports a Page as a standalone print-friendly HTML5 document or pure-Rust PDF 1.4; `--format` may be omitted when the output path ends in `.html` or `.pdf`; works against a running server or offline; returns the page, format, output path and byte count)
- `rain folder list --json`
- `rain folder create <path> [--icon <slug>] [--color <slug>] --json`
- `rain folder update <path> [--icon <slug>] [--color <slug>] --json`
- `rain folder rename <from> <to> [--update-links] --json`
- `rain folder delete <path> [--permanent] --json` (moves contained Pages and Spreadsheets to `.rain/trash/` unless `--permanent`)
- `rain todo list [--open | --done | --all] [--page <path>] [--tag <tag>] --json`
- `rain tag list --json` (all tags with Page counts, ordered by count then name)
- `rain todo add <text> [--page <path>] --json` (defaults to `Inbox.md` / `inbox.md`)
- `rain todo toggle <page> <block-index> [--checked true|false] --json`
- `rain search <query> [--limit <n>] --json` (Pages and Spreadsheets; Spreadsheet hits have `kind:"spreadsheet"`, `sheet`, `cell`)
- `rain backlinks <target> --json`
- `rain cal status|sources|today|week|sync|note <event-uid> --json`
- `rain daily [YYYY-MM-DD] [--folder <dir>] --json` (opens or creates the Daily Note for a date, defaulting to today)
- `rain daily config [--folder <dir>] --json` (shows or updates the Daily Notes folder; `""` puts daily notes at the vault root)
- `rain template list --json` (lists plain Markdown templates under the configured templates folder with preferences)
- `rain template apply <template> <dest-path> [--title <t>] --json` (creates a page from a template, substituting `{{title}}`, `{{date}}`, `{{time}}`, `{{datetime}}`, `{{weekday}}` while preserving custom frontmatter keys with fresh id/created/updated)
- `rain template config [--folder <dir>] [--daily <path|none>] [--event <path|none>] --json` (shows or updates the templates folder and optional Daily Note / Calendar Event templates)
- `rain trash list --json` (deleted Pages and Spreadsheets, newest first)
- `rain trash restore <id> [--to <path>] [--rename-on-conflict] --json` (never overwrites; refuses with an existing-destination error unless `--rename-on-conflict` picks a ` (restored)` name)
- `rain trash delete <id> --json` (permanently deletes one Trash item)
- `rain trash empty --confirm --json` (permanently deletes every Trash item; requires `--confirm`)
- `rain attachment list --json` (lists stored files under `attachments/` with MIME type, byte size and image flag)
- `rain attachment add <local-file> --json` (copies a local file into `attachments/` with a collision-free sanitized name; returns the attachment info and a ready-to-paste Markdown `markdown` snippet: `![alt](attachments/...)` for images or `[file](attachments/...)` for other files)

### Spreadsheets

- `rain sheet list [--folder <dir>] --json`
- `rain sheet info <target> --json` (Sheets, used ranges, formats, Kept Values, revision; damaged/newer files show problem line and raw text)
- `rain sheet create <target> [--sheet <name>] --json` (defaults to `Sheet1`; `.sheet` is appended if omitted)
- `rain sheet read <target> [--sheet <name>] [--range <A1:C10>] [--from <cell>] [--limit <n>] [--show results|formulas|both | --formulas | --both] --json` (defaults to first Sheet's used range; at most 2,000 cells per call)
- `rain sheet set <target> <sheet> CELL=VALUE... [--clear <cell>] [--base-rev <rev>] --json` (CELL=VALUE pairs such as `A1=Rent B1=1450 C1==B1*2`)
- `rain sheet edit <target> [--base-rev <rev>] [--allow-changed-results] --json` (reads an Edit Batch `{"ops":[...]}` or array from stdin; when `--base-rev` is omitted the CLI sends the current revision, so edits still check a base revision; pass `--base-rev` to require a revision you read earlier and refuse the edit if anything changed since)
- `rain sheet import <file.xlsx|file.csv> [--to <path>] [--yes] [--all-text] --json` (source is read locally; shows the import report)
- `rain sheet export <target> (<output.xlsx|output.csv> | --to <path>) [--sheet <name>] [--force] [--escape-formulas] --json` (exports a new .xlsx, or one Sheet to CSV; pass the output path positionally or with `--to`, not both; `--sheet` selects the Sheet to export as CSV and is required when the Spreadsheet has several Sheets; `--force` overwrites an existing output file; `--escape-formulas` prefixes CSV text that could run as a formula with an apostrophe, and its aliases are `--protect-formulas`, `--excel-safe` and `--apostrophe`)
- `rain sheet rename <target> <to> [--base-rev <rev>] --json`
- `rain sheet delete <target> [--permanent] --json` (moves to `.rain/trash/` unless `--permanent`)

Against a running Rain server (the normal case), pass `--base-rev` to make a stale edit refuse. Offline with no server, an explicit `base_rev` is always refused because history does not survive a restart, so omit it to apply to the file as it is now.

Conflicts: a batch is refused when cells it touches changed since its base revision, and the conflict names those cells (such as `Items!A6`); later edits to unrelated cells do not block it. Formatting, column widths and frozen panes do not conflict with cell edits; the later format wins. Any structural change (rows, columns or Sheets) refuses older batches with a reason and carries the newer revision so you can read and retry. A Rain window may skip its own earlier cell revisions through its edit origin; CLI and MCP edits have no origin and check every later revision for overlap with the batch, including its regions. Undo and redo from a window only skip that window's own revisions and leave cells others changed alone with a message.

Edit Batch operations: `set_cells`, `clear_cells`, `format`, `set_column_widths`, `set_frozen`, `sort`, `insert_rows`, `delete_rows`, `insert_columns`, `delete_columns`, `add_sheet`, `rename_sheet`, `move_sheet`, `delete_sheet`, `fill`. Short forms: ranges `"B2:C5"`, `"A:C"`, `"2:4"`, `"*"`; colours `"blue"`, `"none"`, `"auto"`; widths `{"B": 90, "D": null}`; `set_cells` `{"A1": 5, "B1": "=A1*2"}`; `sort` `{"op": "sort", "sheet": "Sheet1", "range": "A1:C10", "columns": [{"column": 2, "direction": "asc"}], "heading_row": true}` (one or more 1-based columns, `asc`/`desc`, calculated results from the same revision; a formula in the range that refers to another row of the range or a range cutting through a spill is refused with a reason); `fill` `{"op": "fill", "sheet": "Items", "source": "B2", "target": "B3:B500"}` copies formulas, formatting and series (numbers, dates, quarters, months, weekdays, text with numbers) from adjacent source to target. A result change from a formula that depends on where cells are in its range (INDEX, OFFSET, ROWS, COLUMNS, COUNTBLANK) is refused unless `allow_changed_results` is true.

### MCP

- `rain mcp`: stdio JSON-RPC 2.0 MCP server (proxies to `rain-server` when running/configured, or runs directly over local `rain-core`). Exposes 38 tools: `list_pages`, `list_tags`, `read_page`, `create_page`, `write_page`, `append_blocks`, `rename_page`, `delete_page`, `search_pages`, `query_pages`, `set_page_property`, `get_backlinks`, `get_graph`, `list_templates`, `apply_template`, `list_views`, `upsert_view`, `delete_view`, `export_page`, `list_todos`, `add_todo`, `toggle_todo`, `list_folders`, `create_folder`, `update_folder_meta`, `rename_folder`, `delete_folder`, `list_calendars`, `list_calendar_events`, `create_event_note`, `open_daily_note`, `list_spreadsheets`, `read_spreadsheet`, `read_cells`, `create_spreadsheet`, `edit_spreadsheet`, `set_sheet_conditional_formats`, `set_sheet_charts`, plus `rain://page/<path>` resources.
- `list_tags {}`: returns `{"tags":[{"tag":"work","count":3},...]}` ordered by count descending then tag. Tags come from frontmatter `tags:`/`tag:` and inline `#tag` tokens (including nested `#work/rain`; code spans/blocks, URLs and hex colors are ignored).
- `list_pages {folder?, tag?}` and `list_todos {filter?, page?, tag?}`: optional `tag` filters Pages carrying the tag (nested tags match too) and Todos on tagged Pages or whose text carries `#tag`.
- `rename_page {from, to, update_links?}`: renames or moves a Page and rewrites incoming wikilinks by default; returns `{"page": ..., "updated_referrers": [...]}`.
- `delete_page {path, permanent?}`: moves a Page to `.rain/trash/` by default (set `permanent:true` only to delete it outright); returns `{"deleted": path, "trashed": true|false}`.
- `query_pages {folder?, tag?, filters?, columns?, sort_by?, sort_desc?, limit?}`: structured Page query with frontmatter filters (`eq`, `not_eq`, `contains`) combined with AND, projected columns, sorting by `title`/`updated`/`created`/property, limit 1..=200; returns `{"rows":[...]}`.
- `set_page_property {path, key, value?}`: sets a custom frontmatter property (or removes it when `value` is omitted/null), preserving YAML comments, key order and the Markdown body verbatim; broadcasts PageUpdated.
- `get_graph {}`: returns the deterministic vault wikilink graph of nodes and edges (including unresolved targets).
- `list_templates {}`: returns `{"templates":[...], "preferences": ...}`. `apply_template {template, path, title?}`: creates a Page from a template with fresh id/created/updated and custom frontmatter preserved.
- `list_views {}`, `upsert_view {id, name, layout?, folder?, tag?, columns?, group_by?, sort_by?, sort_desc?}`, `delete_view {id}`: manage saved database views in `.rain/views.json`; delete returns `{"deleted": true|false}`.
- `export_page {page, format, output?, frontmatter?}`: exports a Page as `html` or `pdf`. With `output` it writes atomically and returns `{page, format, output, bytes}`; without `output`, `format:"html"` returns inline `html`, while PDF requires an `output` path.
- `open_daily_note {date?}`: opens or idempotently creates the Daily Note for a `YYYY-MM-DD` date (defaults to today) and returns the page JSON with a `created` boolean.
- `POST /mcp`: Streamable HTTP MCP endpoint on `rain-server` with the same tools and resources.

Spreadsheet MCP tools:

- `list_spreadsheets {folder?}`: paths, revisions, Sheet names, and any problem.
- `read_spreadsheet {path}`: revision, every Sheet's used range and cell count, first rows (5 rows x 12 columns), first formula errors, Kept Values; never every cell. Damaged/newer files return problem and raw text read-only.
- `read_cells {path, sheet?, range?, from?, limit?, max_chars?}`: non-empty cells only, each with `cell`, `contents` (formulas as text), `displayed`, `type`, and optional `error`, `kept:true`, `spilled:true`, `truncated:true`. Spilled cells show their own number format, or the formula cell's format when they have none. Default `limit` 200, maximum 2,000; pass `next` back as `from` unchanged. Default `max_chars` 200, maximum 32,767; hints say how to read cut text.
- `create_spreadsheet {path, sheet?}`: creates a Spreadsheet with one empty Sheet; refuses an existing path.
- `edit_spreadsheet {path, base_rev, ops, allow_changed_results?, include_reverse?}`: `base_rev` is required so stale edits are refused instead of overwriting newer changes. Reply has `rev`, `changed` (at most 200 results), `changed_total`, `new_errors`, `changed_ranges`; the reverse batch is omitted unless `include_reverse:true` because it can be very large.
- `set_sheet_conditional_formats {path, sheet, base_rev, rules}`: replaces a Sheet's ordered `@condfmt` rules as an authoritative Edit Batch (each rule has `range`, an externally tagged `op` such as `{"Gt":10}`, `{"Contains":"x"}`, `{"Between":{"min":0,"max":10}}` or `"NotEmpty"`, and `tone`). Returns the full `EditSpreadsheetResponse` including `reverse` for undo.
- `set_sheet_charts {path, sheet, base_rev, charts}`: replaces a Sheet's `@chart` definitions (`id`, `kind`: `bar`/`line`/`pie`, `range`, `title`) as an authoritative Edit Batch. Returns the full `EditSpreadsheetResponse` including `reverse` for undo.
- `edit_spreadsheet` accepts only its documented arguments and operation fields at every level. Over MCP, unknown fields, nested extra fields, `origin` and `restore` are refused by name with `kind:"invalid_edit"`, and `paste` / `restore_cells` are not offered; nothing is changed. On the CLI, a raw Edit Batch may include `restore` data from a reverse batch.
- Refusals set `isError:true` with JSON text: `refused:true`, `kind`, `message`, `next`, plus details such as `current_rev`, `cells`, `available_sheets`, `changes`. Conflict refusals name the cells that changed and give `current_rev`; structural conflicts also explain what changed. Read again for the current revision and retry. Spreadsheet import, spreadsheet export, rename and delete are not offered over MCP.
- `search_pages`: returns Pages and Spreadsheets. Page hits keep `path`, `title`, `snippet`, `score` and now add `kind:"page"`; Spreadsheet hits have `kind:"spreadsheet"`, `path`, `title`, `sheet`, `cell`, `row`, `snippet`, `score`. Pass a Spreadsheet hit's `path`, `sheet` and `range: cell` to `read_cells`.
- Kept Values are formulas Rain cannot calculate; they retain their last saved value and are marked `kept:true` with a sentence explaining them.

## Worked Examples

### 1. A budget from nothing

```sh
rain sheet create Work/Budget --sheet Budget --json
rain sheet edit Work/Budget --json <<'JSON'
{"ops": [
  {"op": "set_cells", "sheet": "Budget", "cells": {
    "A1": "Category", "B1": "Planned", "C1": "Actual",
    "A2": "Rent", "B2": 1450, "C2": 1450,
    "A3": "Groceries", "B3": 600, "C3": 512.4,
    "A4": "Total", "B4": "=SUM(B2:B3)", "C4": "=SUM(C2:C3)"
  }},
  {"op": "format", "sheet": "Budget", "range": "A1:C1", "format": {"bold": true, "fill": "blue"}},
  {"op": "format", "sheet": "Budget", "range": "B2:C4", "format": {"number_format": "$#,##0.00"}},
  {"op": "set_column_widths", "sheet": "Budget", "widths": {"A": 150, "B": 100, "C": 100}},
  {"op": "set_frozen", "sheet": "Budget", "frozen": {"rows": 1, "columns": 1}}
]}
JSON
rain sheet read Work/Budget --sheet Budget --range A1:C4 --both --json
```

Fill the formula in `B2` down through neighboring rows with `{"op": "fill", "sheet": "Budget", "source": "B2", "target": "B3:B500"}`; it adjusts relative references, extends series and copies formatting, and the reply lists at most 200 changed results with changed_ranges covering the rest.

### 2. Adding a row to a list with totals

```sh
rain sheet create Work/List --sheet Items --json
rain sheet edit Work/List --json <<'JSON'
{"ops": [{"op": "set_cells", "sheet": "Items", "cells": {
  "A1": "Item", "B1": "Cost",
  "A2": "Coffee", "B2": 4,
  "A3": "Lunch", "B3": 12,
  "A4": "Total", "B4": "=SUM(B2:B3)"
}}]}
JSON
rain sheet edit Work/List --json <<'JSON'
{"ops": [
  {"op": "insert_rows", "sheet": "Items", "row": 3, "count": 1},
  {"op": "set_cells", "sheet": "Items", "cells": {"A3": "Tea", "B3": 3}}
]}
JSON
rain sheet read Work/List --sheet Items --range A1:B5 --json
```

The inserted row is inside the summed range, so the total moved to `B5`, holds `=SUM(B2:B4)` and shows `19`.

Sort the items by cost, keeping the heading row:

```sh
rain sheet edit Work/List --json <<'JSON'
{"ops": [{"op": "sort", "sheet": "Items", "range": "A1:B4", "columns": [{"column": 2, "direction": "asc"}], "heading_row": true}]}
JSON
```

Sorting is one Edit Batch and its reply carries the reverse batch, so the same edit can be undone.

### 3. Handling a refusal

Read the current revision with `rain sheet info Work/List --json` (or `read_spreadsheet` over MCP). If another edit changed the same cell after that revision, or rows/columns/Sheets changed, an edit with the old revision is refused. For example, if `Items!A6` changed after `<old-rev>` was read:

```sh
rain sheet edit Work/List --base-rev <old-rev> --json <<'JSON'
{"ops": [{"op": "set_cells", "sheet": "Items", "cells": {"A6": "Stale"}}]}
JSON
```

With a running server the reply is `{"ok":false,"error":"revision conflict: current revision is N ..."}`; offline it says the `base_rev` is from before a restart and names the current revision. Over MCP the error text is JSON with `kind:"conflict"`, `current_rev`, `cells` (such as `["Items!A6"]`), `reason` explaining what changed, and `next`. Read the Spreadsheet again (`info` / `read_spreadsheet`) to see what changed, then retry with the current revision: `--base-rev <current-rev>` (or `base_rev` over MCP). A result-check refusal (`kind:"result_change"`) lists old and new results and the reason each would change (for example `INDEX depends on where cells are in its range`); retry with `--allow-changed-results` / `allow_changed_results:true` if those changes are intended. For unknown or nested extra fields over MCP, fix the arguments to the documented schema (`kind:"invalid_edit"` names the field or operation) and retry with the same base revision.

### 4. Tags across pages and todos

```sh
rain page write Work/Plan.md --body $'---\ntags: [work, project/alpha]\n---\n\n# Plan\n\nShip #work/rain\n\n- [ ] Review #release\n'
rain tag list --json
rain page list --tag work --json
rain todo list --tag work --all --json
```

Filtering by `work` also matches nested tags like `work/rain`. Code spans, fenced code blocks, URL fragments (`https://example.com/#section`), and numeric tokens like `#123` are not tags.

## Vault Conventions

- Plain GFM `.md` Pages and plain-text `.sheet` Spreadsheets are the source of truth. Never write HTML-comment block IDs into pages.
- Minimal YAML frontmatter (`id`, `title`, `created`, `updated`); unknown keys such as `tags:` are preserved verbatim. Tags also come from inline `#tag` tokens in text blocks.
- External frontmatter-free `.md` files are valid and never rewritten on read.
- Connect notes with `[[Target]]` or `[[Target|Alias]]` outside code spans and fenced code blocks. `[[Name]]` tries Pages first, then Spreadsheets; `[[Name.sheet]]` always means the Spreadsheet.
- Deleting a page or Spreadsheet moves it to `.rain/trash/<timestamp>-<name>` by default (metadata in `.rain/trash.json`), so `rain trash list` can show its title and original path and `rain trash restore` can put it back; pass `--permanent` only when explicitly requested.
- A damaged or newer-version `.sheet` file is never rewritten or edited; Rain opens it as read-only text naming the first problem line.
