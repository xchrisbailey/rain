---
title: Pages, Links & Organizing
order: 2
chapter: "02"
summary: How plain GFM Markdown Pages, wikilinks, tags, todos, folders, daily notes, templates, database views, themes, and keyboard shortcuts work.
prev_path: /docs/getting-started/
prev_title: Getting Started
next_path: /docs/spreadsheets/
next_title: Plain-Text Spreadsheets
---

## Plain GFM Pages

Every note in Rain is a plain GitHub-Flavored Markdown (`.md`) file inside your vault. Rain stays intentionally gentle with your files:

- **No noisy block IDs.** Block identifiers only live in memory; Rain never writes HTML-comment IDs into your Markdown.
- **Minimal frontmatter.** Managed Pages use a small YAML header (`id`, `title`, `created`, `updated`). Any unknown custom keys (like `tags:`, `status:`, or `project:`) are preserved verbatim.
- **External files welcome.** Drop a frontmatter-free `.md` file into `~/Documents/Rain` from any editor and Rain reads it happily without rewriting it.
- **Lossless extensions.** GFM tables, raw HTML, footnotes, and future typed fenced blocks (such as ```` ```rain-habit ```` or ```` ```rain-db ````) round-trip verbatim through `BlockKind::RawExtension`.

## Wikilinks, Backlinks & Graph

Link Vault Items anywhere outside inline code and fenced code blocks:

- `[[Project Plan]]` — matches a Page first, then a Spreadsheet.
- `[[Project Plan|Plan]]` — custom display label.
- `[[Household/Budget.sheet]]` — always targets the Spreadsheet explicitly.

Every incoming reference is indexed in `.rain/index.db` with a context snippet so the **Backlinks** panel (`Cmd+Shift+B`) updates live as you write. Press **`Cmd+Shift+G`** to open the interactive vault **Graph View** showing all nodes, links, and unresolved targets.

When you rename a Page or Folder through Rain (`rain page rename` or `rain folder rename`), incoming wikilinks can be rewritten automatically with `--update-links`.

## Tags & Aggregated Todos

Tags work in two places and stay normalized together:

- YAML frontmatter keys `tags:` or `tag:`
- Inline `#tag` tokens in body text, including nested hierarchies like `#work/rain`

Rain ignores `#` tokens inside code spans, fenced code blocks, URL fragments (`https://example.com/#section`), and numeric tokens like `#123`. Filtering by `work` automatically matches nested tags like `work/rain`.

Todos are simply standard GFM task-list items (`- [ ]` and `- [x]`) living inside your Pages. Rain indexes them into a single vault-wide **All Todos** view where you can filter open, completed, or tagged tasks and toggle them in place without duplicating data.

## Folders, Daily Notes, Templates & Views

- **Folders** are real directories inside your vault (nested and empty folders both supported). Optional folder icons and color swatches live in `.rain/folders.json` and never modify your Markdown files.
- **Daily Notes (`Cmd+D`)** open or idempotently create today's note (`YYYY-MM-DD`). Configure the folder with `rain daily config --folder Journal` (pass `""` for vault root).
- **Templates** are plain Markdown files under your templates folder supporting `{{title}}`, `{{date}}`, `{{time}}`, `{{datetime}}`, and `{{weekday}}` substitutions while preserving custom frontmatter keys with fresh `id`/`created`/`updated`.
- **Saved Database Views (`Cmd+Shift+V`)** let you query Pages by folder, tag, and frontmatter properties in **Table** or **Board** (Kanban) layouts. View definitions live in `.rain/views.json`.

## Web Clipper, Attachments, Trash & Export

- **Web Clipper (`Cmd+Shift+U` / `rain clip <url>`)** turns a public `http(s)` web page into a clean GFM Markdown Page with `title`, `source`, `clipped_at`, and `tags: [clipped, ...]` frontmatter under `Clippings/<Title>.md`. Rejects private/loopback/metadata URLs and supports offline `--html-file` input.
- **Attachments** live in `attachments/` inside the vault. `rain attachment add <file>` copies files with collision-free sanitized names and returns a ready-to-paste Markdown image or link snippet.
- **Soft Trash** moves deleted Pages, Spreadsheets, and Folder contents into `.rain/trash/<timestamp>-<name>` (tracked in `.rain/trash.json`) instead of deleting immediately. Restore anytime from the Trash view or `rain trash restore <id>`. Permanent deletion always requires an explicit flag.
- **Export** writes any Page as a standalone print-friendly HTML5 document or a pure-Rust PDF 1.4 file (`File → Export Page as HTML/PDF...` or `rain export`).

## Calendar & Event Notes

On macOS, Rain syncs calendars via the bundled `rain-eventkit-helper` (iCloud, Gmail, and any other EventKit source). Open the Calendar view to browse upcoming events and generate idempotent **Event Notes** linked to each event UID via `rain cal note <event-uid>` or MCP `create_event_note`.

## Themes

Rain includes four aesthetic presets, each paired with **Light**, **Dark**, or **System** mode. Choose a preset and mode in **Settings → Appearance** (**`Cmd+,`**), or cycle presets anytime with **`Cmd+Shift+T`** or from the **View** menu:

| Preset | Vibe |
| --- | --- |
| **Atelier (Studio)** | Warm paper light theme and crisp neutral dark theme |
| **Sunshower Glass** | Dreamy frosted glass over soft sky, peach, lavender, and mint orbs |
| **Cloudberry Plush** | Tactile frosted acrylic with glossy jelly accents and pillowy shadows |
| **Prism Greenhouse** | Botanical conservatory glass over sage, honey, and rose washes |

## Keyboard Shortcuts (macOS)

| Shortcut | Action |
| --- | --- |
| `Cmd+N` | New Page |
| `Cmd+Shift+N` | Quick Capture |
| `Cmd+K` | Quick Switcher |
| `Cmd+D` | Today's Daily Note |
| `Cmd+Shift+G` | Graph View |
| `Cmd+Shift+V` | Database Views |
| `Cmd+Shift+B` | Toggle Backlinks |
| `Cmd+\` | Toggle Split View |
| `Cmd+0` | Home View |
| `Cmd+F` / `Cmd+Alt+F` | Find / Find & Replace in Page |
| `Cmd+L` | Insert / Edit Link |
| `Cmd+[` / `Cmd+]` | Navigate Back / Forward |
| `Cmd+Shift+U` | Clip Web Page |
| `Cmd+Shift+I` | Import Spreadsheet |
| `Cmd+Shift+E` | Export Spreadsheet |
| `Cmd+Shift+H` | Activity & Version History |
| `Cmd+Shift+P` | Connect Device (QR Pairing) |
| `Cmd+Shift+T` | Cycle Theme Preset |
| `Cmd+S` | Save Page |
| `Cmd+W` | Close Tab |
| `Cmd+,` | Settings |
