//! Starter vault seeding for brand-new empty vaults and `--smoke` runs.

use std::fs;
use std::path::Path;

use crate::vault::VaultError;

const WELCOME_MD: &str = "\
---
id: welcome
title: Welcome
---

# Welcome to Rain

Your notes are plain Markdown files inside this vault. Search, todos, and backlinks live in a disposable SQLite index that rebuilds anytime from disk.

Start exploring:

- Check your [[Inbox]] for quick-captured tasks.
- Read the [[Rain Guide]] for shortcuts and workflows.

- [ ] Open the quick switcher with Cmd+K
- [ ] Try writing a [[wikilink]] to connect two pages
";

const INBOX_MD: &str = "\
---
id: inbox
title: Inbox
---

# Inbox

Quick-captured todos and fleeting notes land here by default.

- [ ] Review starter notes in [[Welcome]]
- [x] Create your local Rain vault
";

const RAIN_GUIDE_MD: &str = "\
---
id: rain-guide
title: Rain Guide
---

# Rain Guide

Rain treats every `.md` file as the source of truth with zero proprietary wrappers.

## Tips

- Type `# `, `- [ ] `, `- `, `1. `, or `> ` at the start of a line to switch block types.
- Use `[[Page Title]]` to link pages together; visit [[Welcome]] to see incoming backlinks.
- Use `/` to open the slash command menu.

- [ ] Pair a second device over Tailscale from Connect Device
";

/// Seeds a clean 3-page starter vault (`Welcome.md`, `Inbox.md`, `Rain Guide.md`)
/// only when `root` contains zero `.md` files (ignoring `.rain/` and `.git/`).
///
/// Returns `true` if starter pages were written, or `false` if the vault already had notes.
pub fn seed_starter_vault(root: &Path) -> Result<bool, VaultError> {
    fs::create_dir_all(root)?;
    if has_any_markdown_file(root)? {
        return Ok(false);
    }

    fs::write(root.join("Welcome.md"), WELCOME_MD)?;
    fs::write(root.join("Inbox.md"), INBOX_MD)?;
    fs::write(root.join("Rain Guide.md"), RAIN_GUIDE_MD)?;
    Ok(true)
}

fn has_any_markdown_file(dir: &Path) -> Result<bool, VaultError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if name_str.eq_ignore_ascii_case(".rain") || name_str == ".git" {
                continue;
            }
            if has_any_markdown_file(&entry.path())? {
                return Ok(true);
            }
        } else if ft.is_file() && name_str.ends_with(".md") {
            return Ok(true);
        }
    }
    Ok(false)
}
