# Plain-text formats for a multi-sheet Rain Spreadsheet

Research for issue [#13](https://github.com/xchrisbailey/rain/issues/13), in the context of the Spreadsheets map ([#10](https://github.com/xchrisbailey/rain/issues/10)). The vault stays a directory of plain-text files; a Spreadsheet is a second file type beside Markdown Pages, imported from and exported to `.xlsx` on the side.

## Shortlist and recommendation

1. **Flat ODS (`.fods`)** — the ODF standard written as one XML document. Holds sheets, formulas, cell and number formatting, and database ranges for sort/filter; row-ordered cells shrink with repeated-cell/row attributes. LibreOffice Calc opens it directly. Cost: verbose XML, formula syntax and number formats are OpenDocument's, not Excel's, and only pretty-printed output gives small Git diffs.
2. **sc-im's `.sc`** — a compact, readable, row-by-row text format with multi-sheet blocks, formulas, cell colours/bold, column widths, frozen rows/columns and hide/show. It is tiny and human-editable. Cost: sc-im's own dialect (rows start at `A0`, functions use `@sum`, cross-sheet references look like `{"Budget"}!B4`), no persisted sort/filter, limits of 702 columns and 65,536 rows by default, and unknown lines are parse errors.
3. **Rain-native row text (`.sheet` sketch below)** — a proposed format, not an existing one: a version header and `@` metadata directives plus row-ordered tab-separated rows, Excel-style formulas and number-format codes, sparse row jumps, and A1-keyed formatting directives kept out of the value rows. Only Rain opens it; `.xlsx` and CSV stay the interchange path.

**Recommendation: build Rain's native Spreadsheet as a Rain-owned format in the shape of the `.sheet` sketch, not Flat ODS and not `.sc` itself.** It keeps the formula engine and `.xlsx` import/export on one syntax (Excel A1 formulas and number-format strings), keeps values readable and Git-friendly, and leaves room to preserve unknown lines verbatim. Flat ODS is the better choice only if "LibreOffice can open the file today" outweighs XML verbosity, OpenFormula/number-style translation and dependency weight; `.sc` is good evidence for the pattern but a poor storage format to adopt.

The position-versus-row tension is real and measurable. Row-ordered value rows are cheap to insert into: adding a row to a 1,000-row sheet changed one line in pretty-printed `.fods` and one line in `.sheet`. `.sc` writes an A1 address on every cell line, so the same insertion rewrote 2,000 lines (every row below was renumbered). Formulas still use A1 references in every format, so inserting a row must also update formulas and style/filter ranges below it; keeping those overlays as separate A1-keyed directives means the data rows stay clean, at the cost of touching those directives on structural edits. ODF puts styles in a separate style block and references them by name from each cell, which avoids address rewriting for style ranges but puts a style name on every cell.

## Comparison

| Format | Lossless round trip for Rain? | Readable / small Git diffs | Row inserted | People and agents | 2,000 sparse cells in 10k x 200 grid | Unknown future fields | Apps that open it (official docs) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Flat ODS `.fods`** (shortlist) | Yes for ODF features (sheets, formulas, cell/number styles, sort/filter database ranges); needs mapping to/from Excel formulas and format codes; frozen view is app-specific settings, not core schema | Verbose XML, 4,494 bytes for the budget; pretty-printed per row gives small diffs (budget insert: 4 added/3 deleted lines). Single-line output rewrites the whole file (budget insert diff 8,147 bytes; 1000-row file would be rewritten) | Row-ordered; one row element added + formulas/ranges updated (1000-row insert: 1 line, 1,617-byte diff); minified producers would fail to merge well | Awkward to hand-edit, easy to break; programmatic/agent editing is possible but token-heavy | 551,406 bytes (~276 B/cell); far cell at `XFD1048576` still only 1,851 bytes | ODF defines foreign elements/attributes (§3.17), but conforming consumers only *may* preserve them; Rain would need raw-XML retention | LibreOffice Calc (official list includes `.fods`). Excel lists `.ods` but not `.fods`; Numbers does not list either |
| **sc-im `.sc`** (shortlist) | Only within sc-im's subset; colour/bold/italic, format strings, widths, freeze/hide, multi-sheet; no persisted sort/filter; xlsx/ods import is lossy and feature-limited | Very compact, 832 bytes for the budget; clear line directives; value edits are local. Row insert rewrites all A1-addressed lines below | A1-keyed cell lines; 1000-row insert rewrote 2,000 lines (93,285-byte diff); budget 9 added/6 deleted | Easy for people and agents to read; bespoke syntax, 0-based rows and `@sum`/JSON-sheet references trip up tools; unknown line aborts parsing | 35,504 bytes (~18 B/cell); limited to 702 cols and 65,536 rows | None; serializer emits only its known constructs and unknown lines print `syntax error` | sc-im only. LibreOffice lists `.slk`, `.fods`, Excel XML and CSV, not `.sc`; Excel and Numbers do not list it |
| **Rain-native `.sheet`** (proposed, shortlist) | By design: stores Rain's model directly (Excel formulas, format codes, sheets, frozen, sort/filter metadata); needs its own spec and parser | Clean TSV-like rows and short `@` directives, 393 bytes for the budget; budget insert 6 added/5 deleted lines; large row insert 1 added line, 190-byte diff | Row-ordered body; only formula/filter/format directives and the added row change | Easiest for both: TSV-like body, line-oriented metadata, familiar A1 formulas; sparse `@row N: A=...` lines avoid empty grid | 33,001 bytes (~16.5 B/cell); far cell 106 bytes | Design choice: keep unknown `@` directives and comments verbatim behind a version header; must be specified and tested | Rain only; interchange through `.xlsx`/CSV |
| CSV / TSV (one file or folder with sidecar) | No: no types beyond text, no guaranteed formulas, no formatting, frozen panes, sort/filter or multi-sheet without conventions/sidecars | Very readable; row-ordered diffs small for values only | Row-ordered values; a sidecar metadata file has its own A1 churn | Easy for people and agents; formulas are app-dependent and can execute on open | 2,015,780 / 2,005,790 bytes (rectangular 200-col rows; ragged rows still pay for leading empties) | None | Excel, Numbers, LibreOffice Calc, Google Sheets, text editors; not a lossless workbook |
| SYLK `.slk` | No for Rain: Excel saves only the active sheet and says saving in text formats loses formatting; no multi-sheet or full styling; ANSI-era encoding | Terse records; readable for small data; line-length and escaping limits | Records use explicit X/Y coordinates → renumbering like A1 keys | Obscure field codes; awkward for agents without a spec | Compact for its subset | No documented extension mechanism; no published Microsoft spec | Excel, LibreOffice Calc, Gnumeric, historical Multiplan/Works |
| Org-mode tables | No: a table plus `#+TBLFM` formulas; no multi-sheet workbook, cell styles, freeze, filter or shared format model | Excellent readable row text and small value diffs; formulas in a separate line | Row-ordered table; TBLFM row references are relative/absolute and need care | Great in Emacs/Org, not for external spreadsheet users | Poor: every cell/row position is written as pipe columns | Emacs Lisp/Calc extensions, not a data-format extension point | Emacs/Org only |
| Markdown fenced block / GFM table | No standard for formulas, multi-sheet, types, formats, filter or freeze; a fenced block is just a container for another format | Readable; fences preserve arbitrary text; inner format's diff applies | Inner format's problem | Easy to read; no calculation semantics | Bad for Markdown tables; fenced inner format again | Rain's RawExtension can preserve unknown blocks, but there is no spreadsheet schema | Markdown editors/browsers (render only) |
| JSON / TOML | Lossless only after designing a full schema; no spreadsheet app opens it as a workbook | JSON noisy and quote-heavy; TOML pleasant for metadata but awkward for large 2D grids; row insert renumbers A1-keyed maps | A1-keyed object keys renumber on insert; row arrays stay local but formatting stays separate | Very easy for agents, harder for people editing large sheets; sparse map is compact | JSON A1 map: 39,416 bytes for the same cells | Flexible if schema tolerant or raw nodes kept; typed deserialisers drop unknowns unless designed | Editors/tools only |
| XML Spreadsheet 2003 (XMLSS, `.xml`) — found beyond the ticket list | Persists formulas, cell formats and sheet/workbook settings; Microsoft says not charts, OLE, drawings, VBA, groups/outlines; old Excel dialect, no open formula spec | Flat XML, verbose like FODS; row-ordered; fewer users/tooling today | Row-ordered rows, formula refs update | Parseable, but old schema and Excel-specific style records | Sparse via indexed rows/cells; XML overhead | Schema-constrained Excel 2003 dialect | Excel; LibreOffice Calc lists Microsoft Excel 2003 XML; Numbers does not list it |

Sources for the table are in [Evidence and sources](#evidence-and-sources).

## Same budget in each shortlisted format

The budget has two sheets, `Budget` (a bold header row, amounts with thousands separators and decimals, currency format where the format supports it, a `Total` formula summing `B2:B4`) and `Summary` (a cross-sheet total `=Budget!B5` and a percentage `=Budget!B2/Budget!B5`), frozen top rows, column widths and a filter over `Budget!A1:B4`. Each file below was written in a scratch directory outside the repo; the FODS file validates against the ODF 1.4 Relax NG schema.

### Flat ODS (`.fods`, 4,494 bytes, validates against ODF 1.4 schema)

```xml
<?xml version="1.0" encoding="UTF-8"?>
<office:document
 xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"
 xmlns:number="urn:oasis:names:tc:opendocument:xmlns:datastyle:1.0"
 xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"
 xmlns:of="urn:oasis:names:tc:opendocument:xmlns:of:1.2"
 office:version="1.4"
 office:mimetype="application/vnd.oasis.opendocument.spreadsheet">
 <office:automatic-styles>
  <number:currency-style style:name="Ncur">
   <number:number number:decimal-places="2" number:min-decimal-places="2" number:min-integer-digits="1" number:grouping="true"/>
   <number:text> </number:text>
   <number:currency-symbol>$</number:currency-symbol>
  </number:currency-style>
  <number:percentage-style style:name="Npct">
   <number:number number:decimal-places="1" number:min-decimal-places="1" number:min-integer-digits="1"/>
   <number:text>%</number:text>
  </number:percentage-style>
  <style:style style:name="bold" style:family="table-cell"><style:text-properties fo:font-weight="bold"/></style:style>
  <style:style style:name="cur" style:family="table-cell" style:data-style-name="Ncur"/>
  <style:style style:name="boldcur" style:family="table-cell" style:data-style-name="Ncur"><style:text-properties fo:font-weight="bold"/></style:style>
  <style:style style:name="pct" style:family="table-cell" style:data-style-name="Npct"/>
  <style:style style:name="coA" style:family="table-column"><style:table-column-properties style:column-width="1.2in"/></style:style>
  <style:style style:name="coB" style:family="table-column"><style:table-column-properties style:column-width="0.9in"/></style:style>
 </office:automatic-styles>
 <office:body>
  <office:spreadsheet>
   <table:table table:name="Budget">
    <table:table-column table:style-name="coA"/>
    <table:table-column table:style-name="coB"/>
    <table:table-row><table:table-cell table:style-name="bold" office:value-type="string"><text:p>Category</text:p></table:table-cell><table:table-cell table:style-name="bold" office:value-type="string"><text:p>Amount</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell office:value-type="string"><text:p>Rent</text:p></table:table-cell><table:table-cell table:style-name="cur" office:value-type="float" office:value="1200"><text:p>1200</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell office:value-type="string"><text:p>Food</text:p></table:table-cell><table:table-cell table:style-name="cur" office:value-type="float" office:value="450"><text:p>450</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell office:value-type="string"><text:p>Transport</text:p></table:table-cell><table:table-cell table:style-name="cur" office:value-type="float" office:value="150"><text:p>150</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell table:style-name="bold" office:value-type="string"><text:p>Total</text:p></table:table-cell><table:table-cell table:style-name="boldcur" table:formula="of:=SUM([.B2:.B4])" office:value-type="float" office:value="1800"><text:p>1800</text:p></table:table-cell></table:table-row>
   </table:table>
   <table:table table:name="Summary">
    <table:table-column table:style-name="coA"/>
    <table:table-column table:style-name="coB"/>
    <table:table-row><table:table-cell table:style-name="bold" office:value-type="string"><text:p>Metric</text:p></table:table-cell><table:table-cell table:style-name="bold" office:value-type="string"><text:p>Value</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell office:value-type="string"><text:p>Total Spent</text:p></table:table-cell><table:table-cell table:style-name="cur" table:formula="of:=[Budget.B5]" office:value-type="float" office:value="1800"><text:p>1800.00</text:p></table:table-cell></table:table-row>
    <table:table-row><table:table-cell office:value-type="string"><text:p>Rent Share</text:p></table:table-cell><table:table-cell table:style-name="pct" table:formula="of:=[Budget.B2]/[Budget.B5]" office:value-type="float" office:value="0.6666666666666666"><text:p>0.67</text:p></table:table-cell></table:table-row>
   </table:table>
  </office:spreadsheet>
 </office:body>
</office:document>
```

The budget file does not include frozen/filter markup because those are view/database-range settings rather than cell content; the filter would be a `<table:database-range>` element with `<table:filter>` (and sort similarly with `<table:sort>`), and ODF's schema has no core frozen-pane element.

### sc-im `.sc` (832 bytes, loads in sc-im 0.8.6)

```text
# This data file was generated by the Spreadsheet Calculator Improvised (sc-im)
# You almost certainly shouldn't edit it.

newsheet "Budget"
newsheet "Summary"
movetosheet "Budget"
nb_frozen_rows 1
format A 18 2 0
format B 12 2 0
label A0 = "Category"
label B0 = "Amount"
leftstring A1 = "Rent"
let B1 = 1200
leftstring A2 = "Food"
let B2 = 450
leftstring A3 = "Transport"
let B3 = 150
leftstring A4 = "Total"
let B4 = @sum(B1:B3)
fmt B1 "###,###.00"
fmt B2 "###,###.00"
fmt B3 "###,###.00"
fmt B4 "###,###.00"
cellcolor A0:B0 "bold=1"
movetosheet "Summary"
nb_frozen_rows 1
format A 18 2 0
format B 12 2 0
label A0 = "Metric"
label B0 = "Value"
leftstring A1 = "Total Spent"
let B1 = {"Budget"}!B4
leftstring A2 = "Rent Share"
let B2 = {"Budget"}!B1/{"Budget"}!B4
fmt B1 "###,###.00"
fmt B2 "0.0%"
cellcolor A0:B0 "bold=1"
goto A1
```

The header is `A0` because sc-im numbers rows from 0; sc-im exported the Summary sheet's computed values as `"1,800.00"` and `66.7%`. There is no sorting/filter state in the file format, and `cellcolor`/`fmt` are separate A1-keyed lines from the values.

### Proposed Rain-native `.sheet` sketch (393 bytes; not an existing format)

```text
# rainsheet 1
# title: Monthly budget

@sheet Budget
@columns A=18 B=12
@frozen rows=1
@filter A1:B4
@format A1:B1 bold
@format B2:B5 "$#,##0.00"

Category	Amount
Rent	1200
Food	450
Transport	150
Total	=SUM(B2:B4)

@sheet Summary
@columns A=18 B=12
@frozen rows=1
@format A1:B1 bold
@format B2 "$#,##0.00"
@format B3 "0.0%"

Metric	Value
Total Spent	=Budget!B5
Rent Share	=Budget!B2/Budget!B5
```

Dense rows are plain tab-separated lines; sparse sheets can use `@row 10000: AZ=42` lines (shown in the sparse test); `@` lines carry sheet metadata and A1-keyed style overlays; unknown `@` directives can be kept verbatim. Values are not quoted or escaped beyond TSV's own rules, and no rule for escaping TSV cells is final here — that belongs in the format spec.

## Evidence and sources

### What was run

All files were made in a scratch directory outside the repository; nothing from the scratch directory is committed. The budget and a 1,000-row sheet were generated in each shortlisted format, committed to a throwaway Git repository, overwritten with a version containing one inserted row, then compared with `git diff --shortstat`, `git diff --numstat` and `git diff | wc -c`. The budget insert adds `Utilities | 90` above `Transport`, renumbers the total, and updates the cross-sheet references and style/filter ranges. FODS files were checked with:

```text
xmllint --noout --relaxng OpenDocument-v1.4-schema.rng budget.fods
xmllint --noout --relaxng OpenDocument-v1.4-schema.rng budget.inserted.fods
xmllint --noout --relaxng OpenDocument-v1.4-schema.rng sparse.fods
xmllint --noout --relaxng OpenDocument-v1.4-schema.rng far.fods
# all four: validates
```

sc-im 0.8.6 was built from source (commit `8cd391b19d4e17ca9a4cdb5e412f67ac587f2257`; optional xlsx/ods modules were not linked) and run without ncurses against the budget:

```text
sc-im budget.sc --quit_afterload --nocurses --export_csv
# exported Summary: Metric,Value / Total Spent,"1,800.00" / Rent Share,66.7%
```

An unknown line (`future_field foo bar`) added to the budget produced `syntax error: future_field foo bar`; the grammar's error rule calls `sc_error` and `YYABORT`. sc-im's `write_fd` in `src/file.c` serialises only sheets, formats, frozen/hidden rows and columns, cell values/formulas, colours, marks and triggers. The sparse benchmark has 2,000 non-empty cells in 1,600 rows of a 10,000-row by 200-column grid, created with a fixed random seed; the far-cell sheet has cells at A1, B2, Z10, AA1000 and XFD1048576. File sizes were measured with `wc -c`:

| File | Bytes |
| --- | ---: |
| Budget, `.fods` pretty-printed (base → inserted) | 4,494 → 4,747 |
| Budget, `.fods` single-line (base → inserted) | 4,337 → 4,585 |
| Budget, `.sc` (base → inserted) | 832 → 892 |
| Budget, `.sheet` (base → inserted) | 393 → 406 |
| 1,000-row sheet insert diff: `.fods` pretty (1 line added) | 1,617 diff bytes |
| 1,000-row sheet insert diff: `.sc` (2,000 added / 1,998 deleted lines) | 93,285 diff bytes |
| 1,000-row sheet insert diff: `.sheet` (1 line added) | 190 diff bytes |
| Sparse 2,000 cells: `.fods` | 551,406 |
| Sparse 2,000 cells: `.sc` | 35,504 |
| Sparse 2,000 cells: `.sheet` | 33,001 |
| Sparse 2,000 cells: CSV (RFC 4180-style, full 200-col rows) | 2,015,780 |
| Sparse 2,000 cells: TSV (full 200-col rows) | 2,005,790 |
| Sparse 2,000 cells: JSON A1 map (indented by 1) | 39,416 |
| Far-cell sheet: `.fods` / `.sheet` | 1,851 / 106 |
| Far-cell sheet: `.sc` | cannot represent: 702 columns and 65,536 rows max by default |

The budget insert diffs were: `.fods` pretty 4 added/3 deleted lines (3,747 diff bytes); `.sc` 9 added/6 deleted (909 diff bytes); `.sheet` 6 added/5 deleted (612 diff bytes); minified `.fods` 1 added/1 deleted line but 8,147 diff bytes because the entire single line changed. These are measurements of these small samples, not a claim about every editor's whitespace behaviour.

### Sources

- Ticket [#13](https://github.com/xchrisbailey/rain/issues/13) and map [#10](https://github.com/xchrisbailey/rain/issues/10); repo [ADR 0002](https://github.com/xchrisbailey/rain/blob/main/docs/adr/0002-markdown-vault-with-sqlite-index.md).
- CSV: [RFC 4180](https://www.rfc-editor.org/rfc/rfc4180) (syntax only; no types, formulas or formatting); current draft [shafranovich-rfc4180-bis-07](https://datatracker.ietf.org/doc/html/draft-shafranovich-rfc4180-bis-07) also only covers records and encoding.
- ODF 1.4 [Part 3: OpenDocument Schema](https://docs.oasis-open.org/office/OpenDocument/v1.4/os/part3-schema/OpenDocument-v1.4-os-part3-schema.html): §2.2 conformance (single XML document; consumers *may* parse single XML files), §3.1.2 single-file root, §3.17 foreign elements and attributes ("may preserve"), §3.19 MIME types/extensions (registered extensions and MIME types apply to packages; single XML files should use `text/xml`), §19.646 `table:formula`, §19.679/§19.681 repeated columns/rows, §9.4.15 database-range, §9.4.19 sort and §9.5 filter; [Part 4: OpenFormula](https://docs.oasis-open.org/office/OpenDocument/v1.4/os/part4-formula/OpenDocument-v1.4-os-part4-formula.html) §5.6 parameter separator `;` and §5.8 reference syntax `[Budget.B5]`. Schema: [Relax NG](https://docs.oasis-open.org/office/OpenDocument/v1.4/os/schemas/OpenDocument-v1.4-schema.rng). The `.fods` extension and flat media type are producer conventions, not ODF package extensions: [LibreOffice filter table](https://help.libreoffice.org/latest/en-US/text/shared/guide/convertfilters.html) and [LibreOffice Getting Started 25.2, ch. 10](https://books.libreoffice.org/en/GS252/GS25210-FileFormatsSecurityExporting.html) (Calc opens and saves `.fods`, `.slk`, Excel 2003 XML and CSV).
- Excel: [File formats that are supported in Excel](https://support.microsoft.com/en-us/office/file-formats-that-are-supported-in-excel-0943ff2c-6014-4e8d-aaea-b83d51d46247) — lists `.ods` but not `.fods`, says SYLK saves only the active sheet and text formats lose formatting; [XML Spreadsheet (XMLSS) format](https://learn.microsoft.com/en-us/previous-versions/office/developer/office-2003/aa203722(v=office.11)) — what XMLSS persists and omits; [Excel specifications and limits](https://support.microsoft.com/en-us/office/excel-specifications-and-limits-1672b34d-7043-467e-8e27-269d656771c3) — 1,048,576 rows by 16,384 columns.
- Numbers: [Import an Excel or text file into Numbers](https://support.apple.com/guide/numbers/import-an-excel-or-text-file-tan9f3c54bdc/mac) and [Convert Pages, Numbers, or Keynote files](https://support.apple.com/en-us/105050) — opens Numbers files, XLSX, CSV, tab-delimited and fixed-width text; exports XLSX/CSV/TSV/PDF/Numbers '09.
- sc-im: [Readme](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/Readme.md) (features, 65,536 rows/702 columns), [help text](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/src/doc) (supported formats, `:format`, rows from A0, cross-sheet formula example), [`src/file.c`](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/src/file.c) (`write_fd`), [`src/gram.y`](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/src/gram.y) (error rule), [`tests/test3.sc`](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/tests/test3.sc) (A0/JSON-sheet formula), [matrix limits](https://github.com/andmarti1424/sc-im/blob/8cd391b19d4e17ca9a4cdb5e412f67ac587f2257/src/sc.h); BSD-3-Clause licence.
- Org: [Tables](https://orgmode.org/manual/Tables.html) and [The Spreadsheet](https://orgmode.org/manual/The-Spreadsheet.html) — table editor plus Calc formulas, `#+TBLFM`, relative and absolute field references.
- SYLK: [Microsoft Symbolic Link (SYLK) File, PRONOM](https://www.nationalarchives.gov.uk/PRONOM/x-fmt/106); [Symbolic Link (Microsoft)](https://en.wikipedia.org/wiki/Symbolic_Link_(Microsoft)) (record overview; Microsoft never published a specification; ANSI codepage and 260-character line caveats); Microsoft Excel support page above for active-sheet-only saving.
- Markdown: [CommonMark fenced code blocks](https://spec.commonmark.org/0.31.2/#fenced-code-blocks) and [GFM tables](https://github.github.com/gfm/#tables-extension-).
- JSON: [RFC 8259](https://www.rfc-editor.org/rfc/rfc8259).

## What I could not verify

- I did not open any of these files in LibreOffice, Excel, Numbers, sc-im's GUI or another spreadsheet app. App support statements above come from the linked official documentation; only sc-im's headless load/export and the ODF Relax NG validation were actually run. Frozen panes in particular were not round-tripped in any app, and ODF's way of storing frozen views was not verified (the core ODF 1.4 schema has no frozen-pane element; it appears to be producer view configuration, likely in `<office:settings>`).
- I did not test LibreOffice's or Excel's own save output for `.fods`/`.slk`/`.xml`; whitespace and unknown-node preservation when those apps rewrite a file remain untested.
- The `.sheet` format is only a sketch. Its escaping rules for tabs/newlines/quotes, formula/filter persistence, unknown-directive handling and column/row limits still need a spec, and it has no implementation or app support yet.
- Sparse sizes are one fixed benchmark, not a model of typical sheets. `.sc` and `.fods` writers can compress runs differently; CSV/TSV numbers assume rectangular rows (ragged rows would be smaller but still pay for leading empties).
- Org-mode, SYLK and XML Spreadsheet 2003 were assessed from documentation and structure, not run; their exact behaviour for formatting round-trips, formulas crossing sheets (where supported) and malformed files was not tested.
