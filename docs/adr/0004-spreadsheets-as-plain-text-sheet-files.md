# 0004: Spreadsheets as Plain-Text `.sheet` Files

Rain stores each Spreadsheet as one UTF-8 `.sheet` text file in its own format: tab-separated rows with readable formulas, plus `@` lines for layout and formatting. This extends [0002](0002-markdown-vault-with-sqlite-index.md): `.md` and `.sheet` files together are the source of truth, and the index stays disposable. Editing `.xlsx` in place was rejected because the calculation engine silently drops what it does not support; `.xlsx` is for import and export only.

## Considered Options

- **Flat ODS:** a standard that LibreOffice opens directly, but the same small budget was about eleven times larger, and formulas and number formats would need translating.
- **sc-im's `.sc`:** compact, but uses its own formula syntax, cannot hold sorting or filters, and rejects lines it does not know.
- **Relative formula references (`=RC[-2]*RC[-1]`):** inserting a row above 1,000 formulas changes 1 line instead of 992, but people and agents would find the files much harder to read.

## Consequences

- No other spreadsheet app opens the vault file; it has to be exported first.
- Inserting or deleting rows above many formulas makes a large Git diff.
- Results are not in the file, so reading them needs Rain. Saving them would change many lines on every edit.