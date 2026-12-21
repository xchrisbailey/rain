---
name: rain
description: Read, write, search, and manage notes and todos in a local Rain Markdown vault via the `rain` CLI (`--json`) or MCP (`rain mcp` / `POST /mcp`).
---

# Rain

Rain stores notes as plain GFM `.md` files in a local vault (`~/Documents/Rain` by default) with a disposable SQLite WAL + FTS5 index at `.rain/index.db`.

Always pass `--json` for structured scripting. Every `--json` command emits:

- Success: `{"ok":true,"data":...}` (exit code `0`)
- Failure: `{"ok":false,"error":"..."}` (non-zero exit code)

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
- `rain page list [--folder <dir>] --json`
- `rain page read <target> [--blocks] --json`
- `rain page create <path> [--title <t>] [--body <md> | --stdin] --json`
- `rain page write <path> [--body <md> | --stdin] --json`
- `rain page append <path> [--text <md> | --todo <text> | --stdin] --json`
- `rain page delete <path> [--permanent] --json` (moves to `.rain/trash/` unless `--permanent`)
- `rain page rename <from> <to> [--update-links] --json`
- `rain folder list --json`
- `rain folder create <path> [--icon <slug>] [--color <slug>] --json`
- `rain folder update <path> [--icon <slug>] [--color <slug>] --json`
- `rain folder rename <from> <to> [--update-links] --json`
- `rain folder delete <path> [--permanent] --json` (moves contained pages to `.rain/trash/` unless `--permanent`)
- `rain todo list [--open | --done | --all] [--page <path>] --json`
- `rain todo add <text> [--page <path>] --json` (defaults to `Inbox.md` / `inbox.md`)
- `rain todo toggle <page> <block-index> [--checked true|false] --json`
- `rain search <query> [--limit <n>] --json`
- `rain backlinks <target> --json`
- `rain cal status|sources|today|week|sync|note <event-uid> --json`

### MCP

- `rain mcp`: stdio JSON-RPC 2.0 MCP server (proxies to `rain-server` when running/configured, or runs directly over local `rain-core`). Exposes 18 tools (`list_pages`, `read_page`, `create_page`, `write_page`, `append_blocks`, `search_pages`, `list_todos`, `add_todo`, `toggle_todo`, `get_backlinks`, `list_folders`, `create_folder`, `update_folder_meta`, `rename_folder`, `delete_folder`, `list_calendars`, `list_calendar_events`, `create_event_note`) and `rain://page/<path>` resources.
- `POST /mcp`: Streamable HTTP MCP endpoint on `rain-server` with the same tools and resources.

## Vault Conventions

- Plain GFM `.md` files are the sole source of truth. Never write HTML-comment block IDs into pages.
- Minimal YAML frontmatter (`id`, `title`, `created`, `updated`); unknown keys are preserved verbatim.
- External frontmatter-free `.md` files are valid and never rewritten on read.
- Connect notes with `[[Target]]` or `[[Target|Alias]]` outside code spans and fenced code blocks.
- Deleting a page moves it to `.rain/trash/<timestamp>-<name>.md` by default; pass `--permanent` only when explicitly requested.
