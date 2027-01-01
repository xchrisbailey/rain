# Performance

`crates/rain-app/examples/perf.rs` measures the core, server, app and CLI over synthetic vaults in temporary folders. It never opens your own vault or settings.

```sh
cargo build --release -p rain-cli
cargo run --release -p rain-app --example perf -- all --rain-bin target/release/rain
cargo run --release -p rain-app --example perf -- core --pages 1000,10000 --filter save,search
```

| Option | Meaning |
| --- | --- |
| `core`, `server`, `app`, `cli`, `all` | Which layer to measure |
| `--pages 100,1000,10000` | Vault sizes. Each vault also has a 2,000-block page, a 50,000-cell Spreadsheet and a page of Mermaid diagrams |
| `--samples N` | Runs per measurement (slow ones are capped lower) |
| `--filter a,b` | Only measurements whose name contains one of these |
| `--rain-bin PATH` | The `rain` binary for the `cli` suite |

Every line gives the median, minimum and 95th percentile. Copy the example binary before a change and run the old and new copies one after the other, with no builds running. Saves include three `fsync` calls and vary by several milliseconds, so ignore small differences there.

The `app` suite runs the real view code without a window, so it covers layout and scene building but not GPU time.

## Rules worth keeping

- `pages_fts.rowid` equals `pages.id`. Finding a search row by `path` scans the whole table.
- Resolve many links through `LinkCandidates` and a few through indexed queries. Both follow the one rule in `resolve_link_with`.
- Collect changes from a burst of files, then resolve links and write the activity log once.
- Call `snippet()` only for hits that are returned. It is slow on long pages.
- Lists that grow with the vault use Rune's `virtual_rows`. A plain column lays out every row on every keystroke, on screen or not.
- The sidebar's rows come from `sidebar_tree`, which flattens again only when one of the `Tracked` fields it reads is written. Borrowing one mutably counts as a write, so check first on paths that run after every save.

## Build settings

Measured on an Apple M4 Max with Rust 1.101, clean builds of `rain-app` and `rain` without a compiler cache:

| Release profile | Build | `rain-app` | Binary as a compressed DMG |
| --- | --- | --- | --- |
| Cargo default | 123 s | 85.9 MB | 37.4 MB |
| `lto = "thin"` | 122 s | 85.7 MB | |
| `codegen-units = 1` | 225 s | 67.3 MB | 31.8 MB |
| `lto = "thin"`, `codegen-units = 1` | 244 s | 66.8 MB | |
| `lto = "fat"` | 368 s | 66.0 MB | |
| `lto = "fat"`, `codegen-units = 1` | 391 s | 61.4 MB | 30.7 MB |
| `opt-level = "s"` | 101 s | 89.6 MB | |

None was faster than the default beyond noise, and `opt-level = "s"` was slower. The release workflow sets `codegen-units = 1` for the smaller download; local builds keep the default. `panic = "abort"` is not an option, because Spreadsheet parsing and calculation recover from panics. Symbols stay in the binary so that crash reports remain readable.