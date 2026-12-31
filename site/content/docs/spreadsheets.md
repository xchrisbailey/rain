---
title: Plain-Text Spreadsheets
order: 3
chapter: "03"
summary: Learn the UTF-8 .sheet format, IronCalc formula engine, atomic Edit Batches, conflict handling, conditional formatting, charts, and .xlsx/.csv import & export.
prev_path: /docs/pages-and-vault/
prev_title: Pages, Links & Organizing
next_path: /docs/mcp-and-skill/
next_title: MCP Server & Agent Skill
---

## Why `.sheet` Files?

Rain stores each Spreadsheet as a single plain-text UTF-8 `.sheet` file right beside your `.md` Pages. Editing `.xlsx` in place was intentionally rejected (see ADR 0004) because calculation engines silently drop unsupported workbook features.

With `.sheet` files you get:

- **Readable Git diffs** — tab-separated rows with normal A1 formulas like `=SUM(B2:B3)`.
- **Lossless preservation** — unknown `@` directives, future operators, and `#` comments stay word for word across round-trips.
- **Safety for damaged or newer files** — if a `.sheet` file is malformed or uses a newer format version than Rain knows, Rain refuses to rewrite it and opens it read-only showing the exact problem line.

## Anatomy of a `.sheet` File

```text
# rain-spreadsheet 1

@sheet Budget
@columns A=150 B=100 C=100
@frozen rows=1 columns=1
@format A1:C1 bold fill=blue
@format B2:C4 num="$#,##0.00"
@condfmt C2:C3 gt=550 tone=amber
@chart id=spend kind=bar range=A1:C3 title="Monthly Spend"
@rows 1
Category	Planned	Actual
Rent	1450	1450
Groceries	600	512.4
Total	=SUM(B2:B3)	=SUM(C2:C3)
```

| Directive | Purpose |
| --- | --- |
| `# rain-spreadsheet 1` | Required header line with the file format version |
| `@sheet <name>` | Starts a named Sheet tab (names are case-insensitively unique) |
| `@columns A=150 B=100` | Explicit column widths |
| `@frozen rows=1 columns=1` | Frozen header rows and/or columns |
| `@format <range> ...` | Formatting rules (ranges accept `"B2:C5"`, `"A:C"`, `"2:4"`, or `"*"`) |
| `@condfmt ...` | Ordered conditional formatting rules (`green`, `amber`, `red`, `blue`, `violet`, `accent`) |
| `@chart ...` | Inline chart definitions (`bar`, `line`, or `pie`) |
| `@kept <cell> <formula>` | Preserved **Kept Value** for an imported formula Rain cannot evaluate yet |
| `@rows <start-row>` | Starts a block of tab-separated row lines |

Calculated results are never written into the `.sheet` file, so changing a single input doesn't rewrite dozens of lines in Git.

## Authoritative Edit Batches

Unlike Pages (which send whole-file content with a `base_rev`), Spreadsheets apply small **Edit Batches** exclusively on **Rain Server** using [IronCalc](https://github.com/ironcalc/IronCalc). Every client—`Rain.app`, `rain` CLI, and MCP agents—sees the exact same calculated results.

All 15 batch operations:

| Category | Operations |
| --- | --- |
| **Values** | `set_cells`, `clear_cells`, `fill` |
| **Appearance** | `format`, `set_column_widths`, `set_frozen` |
| **Organize** | `sort`, `insert_rows`, `delete_rows`, `insert_columns`, `delete_columns` |
| **Sheets** | `add_sheet`, `rename_sheet`, `move_sheet`, `delete_sheet` |

Example batch shapes:

```json
{
  "ops": [
    {
      "op": "set_cells",
      "sheet": "Budget",
      "cells": { "A1": "Category", "B1": "Planned", "A2": "Rent", "B2": 1450 }
    },
    {
      "op": "format",
      "sheet": "Budget",
      "range": "A1:B1",
      "format": { "bold": true, "fill": "blue" }
    },
    {
      "op": "fill",
      "sheet": "Budget",
      "source": "B2",
      "target": "B3:B20"
    },
    {
      "op": "sort",
      "sheet": "Budget",
      "range": "A1:B20",
      "columns": [{ "column": 2, "direction": "asc" }],
      "heading_row": true
    }
  ]
}
```

- `fill` adjusts relative formula references, copies formatting, and extends series (numbers, dates, quarters, months, weekdays, and text with trailing numbers).
- `sort` takes 1-based column indices with `asc`/`desc` and refuses ranges that cut through a spill or contain formulas referencing another row in the range.
- Undo is powered by a server-supplied reverse batch so undoing in one window only touches that window's own edits.

## Revisions & Conflict Handling

Spreadsheet revisions are positive integers (usually large—never assume they start at `1`). Always read the revision before sending an edit.

When you send a `base_rev`:

- **Non-overlapping edits succeed!** If someone else edited `Budget!C9` after your `base_rev` and you edit `Budget!B2`, Rain accepts your batch cleanly.
- **Overlapping cell edits refuse** with `409 Conflict` (or MCP `kind:"conflict"`), naming the exact cells that changed (for example `Items!A6`) and giving `current_rev`.
- **Structural changes** (inserting/deleting rows, columns, or Sheets) refuse older batches with a clear explanation and `current_rev` so you can re-read and retry.
- **Formatting, column widths, and frozen panes** do not conflict with cell edits; the later format wins.
- **Position-sensitive formulas** (`INDEX`, `OFFSET`, `ROWS`, `COLUMNS`, `COUNTBLANK`) trigger a `result_change` refusal if a batch would unexpectedly alter their results. Pass `--allow-changed-results` (CLI) or `allow_changed_results: true` (MCP) when those changes are intentional.

> [!TIP]
> Running offline with no `rain-server`? Omit `--base-rev` on the CLI, because edit history does not survive a restart and any explicit `base_rev` is refused offline.

## Kept Values

When you import an `.xlsx` file containing a formula Rain's calculation engine cannot evaluate yet, Rain preserves the last known result as a **Kept Value**. It displays in place of a live result and is clearly marked `kept:true` over MCP so neither humans nor agents mistake it for a freshly calculated value.

## Import & Export (`.xlsx` and `.csv`)

```sh
# Import an Excel workbook or CSV (prints an import report first)
rain sheet import ~/Downloads/budget.xlsx --to Household/Budget.sheet --yes --json

# Export a Spreadsheet as a new .xlsx file
rain sheet export Household/Budget.sheet ~/Desktop/Budget.xlsx --json

# Export one Sheet to CSV with spreadsheet formula-injection protection
rain sheet export Household/Budget.sheet ~/Desktop/Budget.csv \
  --sheet Budget --escape-formulas --force --json
```

`--escape-formulas` (aliases: `--protect-formulas`, `--excel-safe`, `--apostrophe`) prefixes CSV text values that could execute as formulas in Excel with a leading apostrophe.

For CLI and MCP examples of creating and editing Spreadsheets, check [MCP Server & Agent Skill](../mcp-and-skill/) and [CLI Reference](../cli-reference/).
