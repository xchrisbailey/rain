//! Bounded Back/Forward navigation history for the Rain desktop shell.

use rain_core::{FolderPath, PagePath, SpreadsheetPath};

/// Maximum number of remembered navigation locations.
pub const MAX_NAV_HISTORY: usize = 100;

/// A navigable top-level location or open Vault Item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavLocation {
    Home,
    Page(PagePath),
    Spreadsheet(SpreadsheetPath),
    Todos,
    Calendar,
    Trash,
    Graph,
    Views,
}

/// Linear navigation stack with a cursor pointing at the active location.
#[derive(Clone, Debug, Default)]
pub struct NavHistory {
    pub entries: Vec<NavLocation>,
    pub cursor: Option<usize>,
}

impl NavHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the location currently under the cursor.
    #[must_use]
    pub fn current(&self) -> Option<&NavLocation> {
        self.cursor.and_then(|index| self.entries.get(index))
    }

    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.cursor.is_some_and(|index| index > 0)
    }

    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.cursor
            .is_some_and(|index| index + 1 < self.entries.len())
    }

    /// Records a newly visited location, dropping forward entries and enforcing the cap.
    pub fn push(&mut self, loc: NavLocation) {
        if self.current() == Some(&loc) {
            return;
        }
        let keep = self
            .cursor
            .map_or(0, |index| (index + 1).min(self.entries.len()));
        self.entries.truncate(keep);
        self.entries.push(loc);
        if self.entries.len() > MAX_NAV_HISTORY {
            let excess = self.entries.len() - MAX_NAV_HISTORY;
            self.entries.drain(0..excess);
        }
        self.cursor = self.entries.len().checked_sub(1);
    }

    /// Steps one location back, returning the newly active location.
    pub fn go_back(&mut self) -> Option<NavLocation> {
        let index = self.cursor?;
        if index == 0 {
            return None;
        }
        let next = index - 1;
        self.cursor = Some(next);
        self.entries.get(next).cloned()
    }

    /// Steps one location forward, returning the newly active location.
    pub fn go_forward(&mut self) -> Option<NavLocation> {
        let index = self.cursor?;
        let next = index + 1;
        if next >= self.entries.len() {
            return None;
        }
        self.cursor = Some(next);
        self.entries.get(next).cloned()
    }

    /// Updates history entries when a Page is renamed or moved.
    pub fn remap_page(&mut self, from: &PagePath, to: &PagePath) {
        self.transform(|loc| {
            Some(match loc {
                NavLocation::Page(path) if path == *from => NavLocation::Page(to.clone()),
                other => other,
            })
        });
    }

    /// Updates history entries when a Spreadsheet is renamed or moved.
    pub fn remap_spreadsheet(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        self.transform(|loc| {
            Some(match loc {
                NavLocation::Spreadsheet(path) if path == *from => {
                    NavLocation::Spreadsheet(to.clone())
                }
                other => other,
            })
        });
    }

    /// Removes every entry pointing at a deleted Page, collapsing adjacent duplicates.
    pub fn remove_page(&mut self, path: &PagePath) {
        self.transform(|loc| match loc {
            NavLocation::Page(existing) if existing == *path => None,
            other => Some(other),
        });
    }

    /// Removes every entry pointing at a deleted Spreadsheet, collapsing adjacent duplicates.
    pub fn remove_spreadsheet(&mut self, path: &SpreadsheetPath) {
        self.transform(|loc| match loc {
            NavLocation::Spreadsheet(existing) if existing == *path => None,
            other => Some(other),
        });
    }

    /// Rewrites Page and Spreadsheet paths nested under a renamed Folder.
    pub fn remap_folder(&mut self, from: &FolderPath, to: &FolderPath) {
        let from_prefix = format!("{}/", from.as_str());
        let to_prefix = format!("{}/", to.as_str());
        self.transform(|loc| {
            Some(match loc {
                NavLocation::Page(path) => {
                    let mapped = path
                        .as_str()
                        .strip_prefix(&from_prefix)
                        .and_then(|rest| PagePath::new(format!("{to_prefix}{rest}")).ok());
                    NavLocation::Page(mapped.unwrap_or(path))
                }
                NavLocation::Spreadsheet(path) => {
                    let mapped = path
                        .as_str()
                        .strip_prefix(&from_prefix)
                        .and_then(|rest| SpreadsheetPath::new(format!("{to_prefix}{rest}")).ok());
                    NavLocation::Spreadsheet(mapped.unwrap_or(path))
                }
                other => other,
            })
        });
    }

    /// Rebuilds entries while preserving the active location or its nearest predecessor.
    fn transform(&mut self, mut map: impl FnMut(NavLocation) -> Option<NavLocation>) {
        let old_cursor = self.cursor;
        let old_entries = std::mem::take(&mut self.entries);
        let mut entries = Vec::with_capacity(old_entries.len());
        let mut cursor = None;
        for (index, loc) in old_entries.into_iter().enumerate() {
            let Some(mapped) = map(loc) else {
                continue;
            };
            if entries.last() == Some(&mapped) {
                if old_cursor == Some(index) {
                    cursor = entries.len().checked_sub(1);
                }
                continue;
            }
            entries.push(mapped);
            if old_cursor.is_some_and(|active| index <= active) {
                cursor = Some(entries.len() - 1);
            }
        }
        if !entries.is_empty() && cursor.is_none() {
            cursor = Some(0);
        }
        self.entries = entries;
        self.cursor = cursor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str) -> PagePath {
        PagePath::new(name).unwrap()
    }

    fn sheet(name: &str) -> SpreadsheetPath {
        SpreadsheetPath::new(name).unwrap()
    }

    fn folder(name: &str) -> FolderPath {
        FolderPath::new(name).unwrap()
    }

    #[test]
    fn push_dedupes_consecutive_and_steps_back_and_forward() {
        let a = page("A.md");
        let mut history = NavHistory::new();
        history.push(NavLocation::Home);
        history.push(NavLocation::Home);
        assert_eq!(history.entries, vec![NavLocation::Home]);
        history.push(NavLocation::Page(a.clone()));
        history.push(NavLocation::Todos);
        assert_eq!(history.cursor, Some(2));
        assert!(history.can_go_back());
        assert!(!history.can_go_forward());

        assert_eq!(history.go_back(), Some(NavLocation::Page(a.clone())));
        assert_eq!(history.cursor, Some(1));
        assert!(history.can_go_forward());
        assert_eq!(history.go_back(), Some(NavLocation::Home));
        assert_eq!(history.go_back(), None);
        assert!(!history.can_go_back());
        assert_eq!(history.go_forward(), Some(NavLocation::Page(a)));
        assert_eq!(history.go_forward(), Some(NavLocation::Todos));
        assert_eq!(history.go_forward(), None);
    }

    #[test]
    fn push_truncates_forward_entries() {
        let mut history = NavHistory::new();
        history.push(NavLocation::Home);
        history.push(NavLocation::Page(page("A.md")));
        history.push(NavLocation::Calendar);
        assert_eq!(history.go_back(), Some(NavLocation::Page(page("A.md"))));
        history.push(NavLocation::Trash);
        assert_eq!(
            history.entries,
            vec![
                NavLocation::Home,
                NavLocation::Page(page("A.md")),
                NavLocation::Trash,
            ]
        );
        assert_eq!(history.cursor, Some(2));
        assert!(!history.can_go_forward());
    }

    #[test]
    fn push_enforces_bounded_capacity() {
        let mut history = NavHistory::new();
        for index in 0..MAX_NAV_HISTORY + 20 {
            history.push(NavLocation::Page(page(&format!("P{index}.md"))));
        }
        assert_eq!(history.entries.len(), MAX_NAV_HISTORY);
        assert_eq!(
            history.entries.first(),
            Some(&NavLocation::Page(page("P20.md")))
        );
        assert_eq!(
            history.entries.last(),
            Some(&NavLocation::Page(page(&format!(
                "P{}.md",
                MAX_NAV_HISTORY + 19
            ))))
        );
        assert_eq!(history.cursor, Some(MAX_NAV_HISTORY - 1));
    }

    #[test]
    fn rename_remapping_follows_pages_sheets_and_folders() {
        let a = page("Notes/A.md");
        let a2 = page("Archive/Renamed.md");
        let s = sheet("Notes/Budget.sheet");
        let s2 = sheet("Archive/Renamed.sheet");
        let mut history = NavHistory::new();
        history.push(NavLocation::Home);
        history.push(NavLocation::Page(a.clone()));
        history.push(NavLocation::Spreadsheet(s.clone()));
        assert_eq!(history.go_back(), Some(NavLocation::Page(a.clone())));

        history.remap_page(&a, &a2);
        assert_eq!(
            history.entries,
            vec![
                NavLocation::Home,
                NavLocation::Page(a2.clone()),
                NavLocation::Spreadsheet(s.clone()),
            ]
        );
        // Cursor stays on the renamed Page and Forward still targets the Sheet.
        assert_eq!(history.current(), Some(&NavLocation::Page(a2)));
        assert!(history.can_go_forward());
        assert_eq!(
            history.go_forward(),
            Some(NavLocation::Spreadsheet(s.clone()))
        );

        history.remap_spreadsheet(&s, &s2);
        assert_eq!(history.current(), Some(&NavLocation::Spreadsheet(s2)));
        history.remap_folder(&folder("Notes"), &folder("Archive"));
        history.push(NavLocation::Page(page("Notes/Other.md")));
        history.remap_folder(&folder("Notes"), &folder("Archive"));
        assert_eq!(
            history.entries.last(),
            Some(&NavLocation::Page(page("Archive/Other.md")))
        );
    }

    #[test]
    fn remove_deleted_entries_collapses_duplicates_and_keeps_cursor_valid() {
        let a = page("A.md");
        let b = page("B.md");
        let mut history = NavHistory::new();
        history.push(NavLocation::Page(a.clone()));
        history.push(NavLocation::Page(b.clone()));
        history.push(NavLocation::Page(a.clone()));
        assert_eq!(history.cursor, Some(2));

        history.remove_page(&b);
        assert_eq!(history.entries, vec![NavLocation::Page(a.clone())],);
        assert_eq!(history.cursor, Some(0));
        assert!(!history.can_go_back());

        let c = page("C.md");
        let d = page("D.md");
        let mut history = NavHistory::new();
        history.push(NavLocation::Home);
        history.push(NavLocation::Page(c.clone()));
        history.push(NavLocation::Page(d.clone()));
        // Removing the active last entry snaps the cursor to its predecessor.
        history.remove_page(&d);
        assert_eq!(
            history.entries,
            vec![NavLocation::Home, NavLocation::Page(c.clone())]
        );
        assert_eq!(history.cursor, Some(1));
        assert_eq!(history.current(), Some(&NavLocation::Page(c.clone())));
        // Removing everything leaves a valid empty history.
        history.remove_page(&c);
        assert_eq!(history.entries, vec![NavLocation::Home]);
        assert_eq!(history.cursor, Some(0));
        history.remove_page(&c);

        let only = page("Only.md");
        let mut history = NavHistory::new();
        history.push(NavLocation::Page(only.clone()));
        history.remove_page(&only);
        assert!(history.entries.is_empty());
        assert_eq!(history.cursor, None);
        assert!(!history.can_go_back());
        assert!(!history.can_go_forward());
    }

    #[test]
    fn remove_spreadsheet_drops_matches_and_preserves_active_location() {
        let s = sheet("S.sheet");
        let mut history = NavHistory::new();
        history.push(NavLocation::Home);
        history.push(NavLocation::Spreadsheet(s.clone()));
        history.push(NavLocation::Todos);
        assert_eq!(history.go_back(), Some(NavLocation::Spreadsheet(s.clone())));
        history.remove_spreadsheet(&s);
        assert_eq!(history.entries, vec![NavLocation::Home, NavLocation::Todos]);
        assert_eq!(history.cursor, Some(0));
        assert_eq!(history.current(), Some(&NavLocation::Home));
        assert_eq!(history.go_forward(), Some(NavLocation::Todos));
    }
}
