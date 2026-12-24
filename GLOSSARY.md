# Rain

A native, local-first second brain where humans and AI agents share a plain Markdown vault over an authoritative server and thin clients.

## Language

### Storage and Notes

**Vault**:
The directory of plain-text **Vault Items** (GFM `.md` files and `.sheet` files) that is the sole source of truth for a user's notes (default `~/Documents/Rain`), plus internal disposable/runtime state inside `.rain/`.
_Avoid_: Workspace, repo, database

**Vault Item**:
A **Page** or a **Spreadsheet**.
_Avoid_: File, document, entry

**Page**:
A single Markdown file inside the **Vault**, parsed into optional **Frontmatter**, a derived title, a monotonic **PageRevision**, and an ordered list of **Blocks**.
_Avoid_: Document, note file, entry

**PagePath**:
A validated vault-relative forward-slash path ending in `.md` (for example `Inbox.md` or `projects/rain.md`). Rejects traversal (`..`), absolute paths, backslashes, and anything inside `.rain/`.
_Avoid_: File path, slug, URI

**Folder**:
A real directory inside the **Vault** (optionally nested, empty folders supported) used to group **Pages**, validated by **FolderPath**. Optional presentation metadata (icon slug and color swatch) lives in `.rain/folders.json` and never modifies `.md` files.
_Avoid_: Space, notebook, collection

**FolderPath**:
A validated vault-relative forward-slash directory path (for example `Work` or `Work/Projects`). Rejects traversal (`..`), absolute paths, backslashes, `.rain`, and `.git`.
_Avoid_: Directory path, category

**Spreadsheet**:
A single plain-text `.sheet` file inside the **Vault** holding one or more **Sheets** of cells and formulas. It sits beside **Pages** in **Folders** but is not a **Page**.
_Avoid_: Workbook, sheet (when referring to the file), table

**Sheet**:
One named grid of cells inside a **Spreadsheet**, shown as a tab. Formulas can refer to cells in other **Sheets** of the same **Spreadsheet**.
_Avoid_: Tab, worksheet, page

**SpreadsheetPath**:
A validated vault-relative forward-slash path ending in `.sheet` (for example `Household/Budget.sheet`), with the same safety rules as a **PagePath**.
_Avoid_: File path, slug

**Edit Batch**:
A list of changes to one **Spreadsheet** that is applied completely or not at all, such as setting cells, formatting, or inserting rows.
_Avoid_: Patch, transaction, diff

**Kept Value**:
The last known result of an imported formula that Rain cannot calculate, shown in place of a live result.
_Avoid_: Cached value, fallback

**Frontmatter**:
Optional minimal YAML header at the top of a **Page** carrying `id`, `title`, `created`, `updated`, and any unknown `extra` keys preserved verbatim. External frontmatter-free `.md` files remain valid without rewriting.
_Avoid_: Metadata block, properties

**Block**:
A structural unit of a **Page** with an ephemeral in-memory ID, indentation depth, and `BlockKind` (`Paragraph`, `Heading`, `Todo`, `Bullet`, `Numbered`, `Quote`, `Code`, `Divider`, or `RawExtension`). Block IDs are never written as HTML comments into `.md` files.
_Avoid_: Node, line, element

**RawExtension**:
A `BlockKind` that preserves unknown GFM constructs (tables, raw HTML, footnotes) and future typed fenced blocks (such as ```` ```rain-habit ```` or ```` ```rain-db ````) losslessly across parse and serialize cycles.
_Avoid_: Unknown block, fallback

**PageRevision**:
A monotonic `u64` counter for a **Page** used for optimistic concurrency control (`base_rev`). Writes carrying a stale revision are rejected with `409 Conflict` rather than silently overwriting newer edits.
_Avoid_: Version hash, etag, timestamp

**Todo**:
A GFM task-list **Block** (`- [ ]` or `- [x]`) owned by its **Page** and indexed into the **Derived Index** so it can be queried and toggled across the whole **Vault**.
_Avoid_: Task record, separate checklist item

### Linking and Search

**Wikilink**:
An inline reference written `[[Target]]` or `[[Target|Alias]]` outside code spans and fenced code blocks.
_Avoid_: Internal link, hashtag

**Backlink**:
An incoming reference in the **Derived Index** pointing from a source **Page** block to a target **Page**, including a context snippet.
_Avoid_: Reference, citation

**Derived Index**:
The disposable SQLite WAL + FTS5 database at `.rain/index.db` storing `pages`, `pages_fts`, `todos`, `links`, and Spreadsheet names and rows. Deleting it loses zero user data; Rain rebuilds it cleanly from the `.md` and `.sheet` files.
_Avoid_: Primary store, database

**Trash**:
The `.rain/trash/` directory where deleted **Pages** are moved as `<timestamp>-<name>.md` by default (permanent deletion is explicit).
_Avoid_: Recycle bin, archive

### Server, Clients, and Pairing

**Rain Server**:
The single authoritative owner of **Vault** writes, FSEvents watching, REST `/v1/*`, WebSocket `/v1/events`, Streamable HTTP `/mcp`, and device pairing (`rain-server`). Runs standalone (`rain serve`) or embedded in-process by `rain-app`.
_Avoid_: Sync engine, daemon (when referring to embedded mode)

**Thin Client**:
Any consumer of **Rain Server** via `rain-client` (`rain-app`, `rain-cli`, `rain-tear`, and future iOS clients). Holds no authoritative vault lock of its own when talking to a server.
_Avoid_: Replica, peer

**Paired Device**:
A remote client authorized with a random bearer token stored only as a SHA-256 hash in `.rain/devices.json`. Can be revoked immediately.
_Avoid_: Session, user account

**Pairing Code**:
A single-use 128-bit secret with a 120 s TTL encoded into `rain://pair?url=http://<host>:<port>&code=<code>` (and rendered as a QR code) to mint a **Paired Device** token over Tailscale.
_Avoid_: Invite link, password
