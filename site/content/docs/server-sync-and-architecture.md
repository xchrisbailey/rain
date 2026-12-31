---
title: Server, Sync & Architecture
order: 6
chapter: "06"
summary: How Rain Server owns vault writes, how Tailscale QR pairing and Git sync work, what lives inside .rain/, and how the 6 Rust crates fit together.
prev_path: /docs/cli-reference/
prev_title: CLI Reference
---

## One Authoritative Server, Many Thin Clients

Rather than wrestling with fragile CRDTs or a mandatory cloud service, Rain puts one authoritative **Rain Server** (`rain-server`) in front of the vault (see ADR 0003). Every client talks to it over clean HTTP REST, WebSocket events, or MCP.

```mermaid
flowchart LR
    App["Rain.app (macOS Rune)"] --> Client["rain-client"]
    CLI["rain CLI & rain mcp"] --> Client
    Remote["Remote Mac / Phone (Tailscale)"] --> Client
    Agent["AI Agent (HTTP /mcp)"] --> Server["Rain Server"]
    Client --> Server
    Server --> Lock[".rain/vault.lock"]
    Server --> Disk["Plain .md & .sheet files"]
    Server --> Index[".rain/index.db (SQLite FTS5)"]
    Server --> Watch["FSEvents Watcher"]
    Watch --> Server
    Server --> Events["WebSocket /v1/events"]
```

- **Local zero-setup mode:** when you launch `Rain.app`, it connects to an already-running local `rain serve` or embeds `RainServer` directly in-process on `127.0.0.1`.
- **Standalone server mode:** run `rain serve --bind 127.0.0.1:7426` (or add `--tailscale` to auto-detect your Tailscale host and expose the server on `0.0.0.0`).
- **Atomic writes & optimistic concurrency:** writes go through `tmp` → `sync_all` → `rename`, Pages check `base_rev` (`409 Conflict` on stale edits), and Spreadsheets validate cell-level overlap on Edit Batches.

## Tailscale QR Device Pairing

Pair another device on your tailnet without passwords or accounts:

```sh
rain serve --tailscale
# In another terminal (or Cmd+Shift+P inside Rain.app)
rain pair
```

1. Rain mints a **single-use 128-bit pairing code** with a **120-second TTL**.
2. The code is encoded into `rain://pair?url=http://<host>:<port>&code=<code>` and shown as a QR code.
3. When claimed (`POST /v1/pair/claim`), Rain issues a random bearer token, stores only its **SHA-256 hash** in `.rain/devices.json`, and compares tokens in constant time.
4. Revoke any device immediately with `rain devices revoke <id>`.

Local loopback requests authenticate using `.rain/local.token` (created with `0600` permissions).

## Git Snapshots & Sync

Because your vault is plain `.md` and `.sheet` text, Git works brilliantly as your version history and cross-machine backup:

```sh
rain git init
rain git status
rain git commit --message "Weekly review notes"
rain git sync
```

`rain git init` writes a `.gitignore` so disposable `.rain/` state is never committed. `rain git sync` snapshots local changes, pulls with rebase/autostash, and pushes to your configured remote.

## What Lives Inside `.rain/`

| File / Directory | Purpose | Safe to delete? |
| --- | --- | --- |
| `.rain/index.db` | Disposable SQLite WAL + FTS5 index (`pages`, `pages_fts`, `todos`, `links`, Spreadsheet index) | Yes—rebuilds cleanly from disk |
| `.rain/vault.lock` | Exclusive writer lock held by the active `RainServer` | Recreated automatically |
| `.rain/server.json` | Loopback discovery info for `rain` CLI and `rain mcp` | Recreated when server starts |
| `.rain/local.token` | `0600` bearer token for local clients | Rotated when recreated |
| `.rain/devices.json` | SHA-256 hashes of paired remote device tokens | Deleting revokes paired devices |
| `.rain/folders.json` | Optional folder icon & color swatch metadata | Only clears visual icons/colors |
| `.rain/views.json` | Saved database views (Table / Board layouts) | Only clears saved views |
| `.rain/trash/` & `trash.json` | Soft-deleted Pages and Spreadsheets waiting to be restored | Deleting permanently removes trashed items |

## HTTP REST & WebSocket Surface

Every route except `/v1/health` and `/v1/pair/claim` requires `Authorization: Bearer <token>` (WebSocket upgrades also accept `?token=<token>`).

| Area | Key Endpoints |
| --- | --- |
| **Health & Vault** | `GET /v1/health`, `GET /v1/vault`, `GET /v1/activity`, `GET /v1/tags`, `GET /v1/graph`, `GET /v1/search`, `POST /v1/query` |
| **Pages, Todos & Links** | `/v1/pages`, `/v1/pages/{*path}`, `/v1/todos`, `/v1/todos/toggle`, `GET /v1/backlinks/{*path}` |
| **Folders & Views** | `/v1/folders`, `/v1/views`, `DELETE /v1/views/{id}`, `/v1/trash/{id}`, `POST /v1/trash/{id}/restore` |
| **Spreadsheets** | `/v1/spreadsheets` (create, read, batch edit, sort, import, export, rename, delete) |
| **Daily, Templates & Clip** | `POST /v1/daily`, `/v1/templates`, `POST /v1/templates/apply`, `POST /v1/clip`, `/v1/attachments/{*path}` |
| **Calendar & Git** | `/v1/calendar/*`, `GET /v1/git/status`, `POST /v1/git/init`, `POST /v1/git/commit`, `POST /v1/git/sync` |
| **Events, Pairing & MCP** | `GET /v1/events` (WebSocket), `POST /v1/pair/start`, `POST /v1/pair/claim`, `/v1/devices`, `POST /mcp` |

## Workspace Crate Map

All six crates live in one Rust edition 2024 workspace (`resolver = "3"`) with `unsafe_code = "forbid"`, `unused_must_use = "deny"`, and `clippy::dbg_macro = "deny"`:

| Crate | Responsibility |
| --- | --- |
| `rain-core` | Domain types, Markdown ↔ Block codec, `.sheet` format codec & IronCalc engine, atomic vault storage, SQLite WAL + FTS5 index, FSEvents watcher, config/paths, web clipper, Obsidian importer, HTML/PDF exporter |
| `rain-server` | Authoritative Axum HTTP REST (`/v1/*`), WebSocket (`/v1/events`), Streamable HTTP `/mcp`, EventKit calendar bridge, and Tailscale QR pairing |
| `rain-client` | Platform-agnostic typed Rust client (`reqwest` + `tokio-tungstenite`) |
| `rain-cli` | Single `rain` binary (`--json` scripting, `serve`, `pair`, `devices`, `git`, and stdio `rain mcp` bridge) |
| `rain-app` | Native macOS Rune thin client (auto-embeds local `RainServer` or connects remotely) plus `--smoke` headless UI suite |
| `rain-tear` | `tear-host` + `tear-run` model-based concurrency & protocol verification suite (simultaneous vault writers, folder renames, pairing auth, and two-writer Spreadsheet batches) |

Architecture Decision Records live in [`docs/adr/`](https://github.com/xchrisbailey/rain/tree/main/docs/adr) inside the repository.
