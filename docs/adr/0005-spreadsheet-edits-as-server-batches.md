# 0005: Spreadsheet Edits Are Batches Applied by the Server

Pages are saved by sending the whole file with a `base_rev`. Spreadsheets instead send small batches of changes, which the Rain Server applies, recalculates and saves. Whole-file saves would make a person and an agent working in different cells conflict constantly, and one changed input can affect results anywhere in the file.

A batch from an older revision is still accepted unless someone changed the same cells, or rows or columns have moved since. Only the server runs the calculation engine, so every client sees the same results.

## Consequences

- The server must remember which cells recent revisions touched. After a restart, older batches are refused and the client reloads.
- Remote clients wait for a round trip to see results, though typed text shows at once.
- Undo is a reversing batch supplied by the server, so it covers only the user's own changes.