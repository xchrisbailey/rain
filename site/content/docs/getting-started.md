---
title: Getting Started
order: 1
chapter: "01"
summary: Install Rain on Apple Silicon, build from source, set up your vault, import Obsidian notes, and run the verification suite.
next_path: /docs/pages-and-vault/
next_title: Pages, Links & Organizing
---

## Requirements

- **macOS on Apple Silicon (`arm64`)** for `Rain.app` and EventKit calendar sync.
- Optional: **Tailscale** if you want to pair other Macs or devices to your vault remotely.
- Building from source additionally requires **Rust (edition 2024, `resolver = "3"`)** and **Xcode Command Line Tools** (`swiftc`, `codesign`, `ditto`).

## Install from GitHub Releases

Prebuilt `Rain-<version>-arm64.dmg` images are published on [GitHub Releases](https://github.com/xchrisbailey/rain/releases). Every release DMG is built on CI, signed with Developer ID Application (hardened runtime + EventKit calendar entitlement), notarized, and stapled.

1. Download the latest `Rain-<version>-arm64.dmg` from GitHub Releases.
2. Open the DMG and drag **Rain.app** into `/Applications`.
3. Launch Rain—it automatically creates or opens `~/Documents/Rain` and embeds its own local `RainServer` on `127.0.0.1` so there is nothing to configure.

> [!NOTE]
> `Rain.app` includes a pure-Rust GitHub Releases update checker (`crates/rain-app/src/updater.rs`) that lets you see when newer versions are available.

## Build from Source

To build and bundle `Rain.app` locally (including the Swift `rain-eventkit-helper` binary inside `Contents/MacOS/`):

```sh
git clone https://github.com/xchrisbailey/rain
cd rain
RAIN_BUILD_PROFILE=release scripts/build-app-bundle.sh
```

The bundle lands at `target/release/Rain.app` (ad-hoc signed by default when `RAIN_CODESIGN_IDENTITY` is unset). To also package a local DMG at `dist/Rain-<version>-arm64.dmg`:

```sh
scripts/package-dmg.sh
```

To install the single `rain` CLI binary (used for scripting, `rain serve`, `rain pair`, `rain git`, and `rain mcp`):

```sh
cargo install --path crates/rain-cli
rain --version
```

## Vault & Config Locations

Rain keeps your notes strictly plain-text inside your vault and keeps app preferences outside it.

| Location | Purpose |
| --- | --- |
| `~/Documents/Rain` | Default **Vault** directory containing your `.md` Pages, `.sheet` Spreadsheets, and `attachments/` |
| `~/Documents/Rain/.rain/` | Internal runtime state (disposable `index.db`, `local.token`, `devices.json`, `trash/`, `folders.json`, `views.json`) |
| `~/Library/Application Support/rain/settings.json` | macOS desktop & CLI preferences (active vault path, theme preset, appearance mode) |
| `$XDG_CONFIG_HOME/rain/settings.json` | Config location on non-macOS Unix systems (falls back to `~/.config/rain/settings.json`) |

When resolving which vault to open, the `rain` CLI follows strict precedence:

```text
--vault <path>  >  RAIN_VAULT  >  settings.json  >  ~/Documents/Rain
```

## Bring Over an Existing Obsidian or Markdown Folder

Rain imports standard Markdown folders and Obsidian vaults cleanly without mutating your original folder:

```sh
# Preview the plan without writing anything
rain import-vault ~/Notes/OldVault --dry-run

# Import into a folder inside your Rain vault
rain import-vault ~/Notes/OldVault --dest-folder Archive --on-conflict rename
```

During import, Rain:

- preserves YAML frontmatter and fenced code blocks,
- rewrites `![[file]]` embeds into standard `attachments/` links and copies referenced files,
- lowercases Obsidian callout tags so they render cleanly as GFM callouts, and
- skips hidden folders (`.obsidian/`, `.git/`, `.trash/`, `.rain/`).

You can also run this inside `Rain.app` via **File → Import Markdown / Obsidian Folder...**.

## Run the Verification Gate

If you are hacking on Rain itself, the full workspace verification gate is:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p rain-tear
cargo run -p rain-app -- --smoke
```

`rain-app --smoke` runs the real app through `rune::Runtime` headlessly to catch layout regressions, while `rain-tear` runs model-based concurrency and protocol tests across simultaneous writers.
