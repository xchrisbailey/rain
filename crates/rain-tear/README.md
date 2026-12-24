# rain-tear

`tear-host` model-based test binary and `tear-run` integration suite for Rain, complementing `tear-pbt` property tests in `rain-core`.

## Models

| Test ID | Target | Planted Bug (`--plant-bug`) |
| --- | --- | --- |
| `vault-concurrent-sync` | Real `RainServer`, two concurrent `RainClient`s, direct external `.md` edits, optimistic `base_rev` concurrency, FTS5/todo/index consistency | `skip-rev-check` |
| `pairing-auth` | Single-use 128-bit pairing codes, racing `pair/claim` calls, TTL expiry, device auth, immediate revocation | `reuse-pairing-code` |
| `spreadsheet-concurrent-edit` | Real `RainServer`, three concurrent `RainClient`s, Edit Batches, structure/Sheet changes, external `.sheet` writes, search/events/Trash and server restarts against an independent model | `skip-spreadsheet-conflict`, also `skip-spreadsheet-outside-resync` |

## Commands

Run inside Cargo (no external `tear` CLI required):

```sh
cargo test -p rain-tear
```

With the `tear` CLI installed:

```sh
tear test crates/rain-tear/Cargo.toml --test vault-concurrent-sync --runs 50
tear test crates/rain-tear/Cargo.toml --test vault-concurrent-sync --plant-bug
tear test crates/rain-tear/Cargo.toml --test pairing-auth --runs 50
tear test crates/rain-tear/Cargo.toml --test pairing-auth --plant-bug
tear test crates/rain-tear/Cargo.toml --test pairing-auth --replay <tpbt1_token>
```

## Notes

- **macOS `ring2_only`:** Integration tests use `HostCommand::new(...).ring2_only()` to avoid `DYLD_INSERT_LIBRARIES` preload friction under SIP/Tokio sockets.
- **Rust 2024 `gen` keyword:** In `rain-core` `tear-pbt` tests, import `use tear_pbt::r#gen as pbt_gen;`.
- **Determinism:** Random hex codes, device IDs, bearer tokens, and wall-clock timestamps are mapped to deterministic integer slot indices so `tpbt1_` replay tokens reproduce failures reliably.
