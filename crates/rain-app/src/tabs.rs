//! Pure open-tab and Split View state model for the Rain desktop workspace.

use rain_core::{
    FolderPath, Page, PagePath, PageSummary, SpreadsheetPath, SpreadsheetSummary, VaultItemPath,
};

/// Maximum number of open tabs kept in the workspace tab strip.
pub const MAX_OPEN_TABS: usize = 16;

/// A Vault Item that can be open in a workspace tab or the secondary Split pane.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabTarget {
    Page(PagePath),
    Spreadsheet(SpreadsheetPath),
}

impl TabTarget {
    /// Human-readable title using the cached Vault listing, falling back to the file stem.
    #[must_use]
    pub fn title(&self, pages: &[PageSummary], spreadsheets: &[SpreadsheetSummary]) -> String {
        match self {
            Self::Page(path) => pages
                .iter()
                .find(|page| page.path == *path)
                .map(|page| page.title.clone())
                .unwrap_or_else(|| path.file_stem().to_owned()),
            Self::Spreadsheet(path) => spreadsheets
                .iter()
                .find(|sheet| sheet.path == *path)
                .map_or_else(
                    || path.file_stem().to_owned(),
                    |sheet| sheet.path.file_stem().to_owned(),
                ),
        }
    }

    /// Stable, unique Rune element-key slug for this tab target.
    #[must_use]
    pub fn key_slug(&self) -> String {
        let (prefix, raw) = match self {
            Self::Page(path) => ("page", path.as_str()),
            Self::Spreadsheet(path) => ("sheet", path.as_str()),
        };
        let mut slug = String::with_capacity(prefix.len() + 1 + raw.len() * 2);
        slug.push_str(prefix);
        slug.push('-');
        for byte in raw.bytes() {
            use std::fmt::Write as _;
            let _ = write!(slug, "{byte:02x}");
        }
        slug
    }

    /// Converts this target into a Vault Item path.
    #[must_use]
    pub fn as_vault_item(&self) -> VaultItemPath {
        match self {
            Self::Page(path) => VaultItemPath::Page(path.clone()),
            Self::Spreadsheet(path) => VaultItemPath::Spreadsheet(path.clone()),
        }
    }
}

/// Deduplicated, capped set of open workspace tabs with an active index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceTabs {
    pub tabs: Vec<TabTarget>,
    pub active: Option<usize>,
}

impl WorkspaceTabs {
    /// Opens or focuses `target`, inserting a new tab immediately after the active tab.
    pub fn open(&mut self, target: TabTarget) -> usize {
        if let Some(index) = self.tabs.iter().position(|tab| tab == &target) {
            self.active = Some(index);
            return index;
        }
        if self.tabs.len() >= MAX_OPEN_TABS {
            self.tabs.remove(0);
            if let Some(active) = self.active.as_mut() {
                *active = active.saturating_sub(1);
            }
        }
        let insert_at = match self.active {
            Some(active) if active < self.tabs.len() => active + 1,
            _ => self.tabs.len(),
        };
        self.tabs.insert(insert_at, target);
        self.active = Some(insert_at);
        insert_at
    }

    /// Closes the tab at `index`, returning the newly active neighbor when tabs remain.
    pub fn close(&mut self, index: usize) -> Option<TabTarget> {
        if index >= self.tabs.len() {
            return None;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active = None;
            return None;
        }
        let active = match self.active {
            Some(active) if active == index => index.min(self.tabs.len() - 1),
            Some(active) if active > index => active - 1,
            Some(active) => active.min(self.tabs.len() - 1),
            None => index.min(self.tabs.len() - 1),
        };
        self.active = Some(active);
        self.tabs.get(active).cloned()
    }

    /// Closes the currently active tab.
    pub fn close_active(&mut self) -> Option<TabTarget> {
        let index = self.active?;
        self.close(index)
    }

    /// Selects the tab at `index` when it exists.
    pub fn select(&mut self, index: usize) -> Option<TabTarget> {
        let target = self.tabs.get(index)?.clone();
        self.active = Some(index);
        Some(target)
    }

    /// The currently active tab target, if any.
    #[must_use]
    pub fn active_target(&self) -> Option<TabTarget> {
        self.active.and_then(|index| self.tabs.get(index)).cloned()
    }

    /// Rewrites a Page tab when that Page is renamed or moved.
    pub fn remap_page(&mut self, from: &PagePath, to: &PagePath) {
        self.remap(|target| match target {
            TabTarget::Page(path) if path == from => TabTarget::Page(to.clone()),
            other => other.clone(),
        });
    }

    /// Rewrites a Spreadsheet tab when that Spreadsheet is renamed or moved.
    pub fn remap_spreadsheet(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        self.remap(|target| match target {
            TabTarget::Spreadsheet(path) if path == from => TabTarget::Spreadsheet(to.clone()),
            other => other.clone(),
        });
    }

    /// Rewrites Page and Spreadsheet tabs nested under a renamed Folder.
    pub fn remap_folder(&mut self, from: &FolderPath, to: &FolderPath) {
        let from_prefix = format!("{}/", from.as_str());
        let to_prefix = format!("{}/", to.as_str());
        self.remap(|target| match target {
            TabTarget::Page(path) => path
                .as_str()
                .strip_prefix(&from_prefix)
                .and_then(|rest| PagePath::new(format!("{to_prefix}{rest}")).ok())
                .map_or_else(|| target.clone(), TabTarget::Page),
            TabTarget::Spreadsheet(path) => path
                .as_str()
                .strip_prefix(&from_prefix)
                .and_then(|rest| SpreadsheetPath::new(format!("{to_prefix}{rest}")).ok())
                .map_or_else(|| target.clone(), TabTarget::Spreadsheet),
        });
    }

    /// Removes a deleted Page tab, returning `true` when the active tab was removed.
    pub fn remove_page(&mut self, path: &PagePath) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, TabTarget::Page(existing) if existing == path))
        else {
            return false;
        };
        let was_active = self.active == Some(index);
        self.close(index);
        was_active
    }

    /// Removes a deleted Spreadsheet tab, returning `true` when the active tab was removed.
    pub fn remove_spreadsheet(&mut self, path: &SpreadsheetPath) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, TabTarget::Spreadsheet(existing) if existing == path))
        else {
            return false;
        };
        let was_active = self.active == Some(index);
        self.close(index);
        was_active
    }

    /// Closes every open tab.
    pub fn clear(&mut self) {
        self.tabs.clear();
        self.active = None;
    }

    fn remap(&mut self, mut map: impl FnMut(&TabTarget) -> TabTarget) {
        if self.tabs.is_empty() {
            self.active = None;
            return;
        }
        let old_active = self.active;
        let mut tabs: Vec<TabTarget> = Vec::with_capacity(self.tabs.len());
        let mut active = old_active.map(|index| index.min(self.tabs.len() - 1));
        for (index, tab) in self.tabs.iter().enumerate() {
            let mapped = map(tab);
            let mapped_index = match tabs.iter().position(|existing| existing == &mapped) {
                Some(existing) => existing,
                None => {
                    tabs.push(mapped);
                    tabs.len() - 1
                }
            };
            if old_active == Some(index) {
                active = Some(mapped_index);
            }
        }
        self.tabs = tabs;
        self.active = active.or_else(|| self.active.map(|_| 0));
    }
}

/// Live content shown in the secondary Split pane.
#[derive(Clone, Debug)]
pub enum SplitContent {
    Loading(TabTarget),
    Page(Box<Page>),
    Spreadsheet {
        path: SpreadsheetPath,
        sheet_name: String,
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Error {
        target: TabTarget,
        message: String,
    },
}

/// State for the secondary Split View pane.
#[derive(Clone, Debug, Default)]
pub struct SplitPaneState {
    pub open: bool,
    pub target: Option<TabTarget>,
    pub content: Option<SplitContent>,
    pub focused: bool,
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
    fn open_focuses_existing_and_inserts_after_active() {
        let a = TabTarget::Page(page("A.md"));
        let b = TabTarget::Page(page("B.md"));
        let c = TabTarget::Page(page("C.md"));
        let mut tabs = WorkspaceTabs::default();
        assert_eq!(tabs.open(a.clone()), 0);
        assert_eq!(tabs.active, Some(0));
        assert_eq!(tabs.open(b.clone()), 1);
        assert_eq!(tabs.open(a.clone()), 0);
        assert_eq!(tabs.tabs, vec![a.clone(), b.clone()]);
        // Inserting after active (index 0) places C between A and B.
        assert_eq!(tabs.open(c.clone()), 1);
        assert_eq!(tabs.tabs, vec![a, c, b]);
        assert_eq!(tabs.active, Some(1));
    }

    #[test]
    fn close_selects_neighbor_and_last_clears_active() {
        let a = TabTarget::Page(page("A.md"));
        let b = TabTarget::Page(page("B.md"));
        let c = TabTarget::Page(page("C.md"));
        let mut tabs = WorkspaceTabs::default();
        tabs.open(a.clone());
        tabs.open(b.clone());
        tabs.open(c.clone());
        assert_eq!(tabs.select(1), Some(b.clone()));
        assert_eq!(tabs.close(1), Some(c.clone()));
        assert_eq!(tabs.active, Some(1));
        assert_eq!(tabs.tabs, vec![a.clone(), c.clone()]);
        // Closing the last remaining tab returns None and clears active.
        assert_eq!(tabs.close(1), Some(a.clone()));
        assert_eq!(tabs.active, Some(0));
        assert_eq!(tabs.close_active(), None);
        assert!(tabs.tabs.is_empty());
        assert_eq!(tabs.active, None);
    }

    #[test]
    fn cap_evicts_oldest_tabs() {
        let mut tabs = WorkspaceTabs::default();
        for index in 0..MAX_OPEN_TABS + 4 {
            tabs.open(TabTarget::Page(page(&format!("P{index}.md"))));
        }
        assert_eq!(tabs.tabs.len(), MAX_OPEN_TABS);
        assert_eq!(tabs.tabs.first(), Some(&TabTarget::Page(page("P4.md"))));
        assert_eq!(
            tabs.tabs.last(),
            Some(&TabTarget::Page(page(&format!(
                "P{}.md",
                MAX_OPEN_TABS + 3
            ))))
        );
        assert_eq!(tabs.active, Some(MAX_OPEN_TABS - 1));
    }

    #[test]
    fn renames_and_folder_moves_remap_without_duplicates() {
        let mut tabs = WorkspaceTabs::default();
        tabs.open(TabTarget::Page(page("Work/A.md")));
        tabs.open(TabTarget::Spreadsheet(sheet("Work/Budget.sheet")));
        tabs.select(0);
        tabs.remap_folder(&folder("Work"), &folder("Projects"));
        assert_eq!(
            tabs.tabs,
            vec![
                TabTarget::Page(page("Projects/A.md")),
                TabTarget::Spreadsheet(sheet("Projects/Budget.sheet")),
            ]
        );
        assert_eq!(tabs.active, Some(0));

        // Renaming into an already-open path dedupes and keeps the active tab valid.
        let mut dup = WorkspaceTabs::default();
        let a = TabTarget::Page(page("A.md"));
        let b = TabTarget::Page(page("B.md"));
        dup.open(a.clone());
        dup.open(b.clone());
        dup.select(0);
        dup.remap_page(&page("A.md"), &page("B.md"));
        assert_eq!(dup.tabs, vec![b]);
        assert_eq!(dup.active, Some(0));
    }

    #[test]
    fn remove_page_and_spreadsheet_report_active_removal() {
        let mut tabs = WorkspaceTabs::default();
        let a = TabTarget::Page(page("A.md"));
        let s = TabTarget::Spreadsheet(sheet("Budget.sheet"));
        tabs.open(a.clone());
        tabs.open(s.clone());

        assert!(!tabs.remove_page(&page("A.md")));
        assert_eq!(tabs.tabs, vec![s.clone()]);
        assert_eq!(tabs.active, Some(0));

        tabs.open(a.clone());
        tabs.select(1);
        assert!(tabs.remove_page(&page("A.md")));
        assert_eq!(tabs.tabs, vec![s]);
        assert_eq!(tabs.active, Some(0));

        assert!(tabs.remove_spreadsheet(&sheet("Budget.sheet")));
        assert!(tabs.tabs.is_empty());
        assert_eq!(tabs.active, None);
        tabs.clear();
    }

    #[test]
    fn tab_target_helpers_are_stable_and_unique() {
        let pages = vec![PageSummary {
            path: page("Notes/Topic.md"),
            title: "My Topic".into(),
            rev: rain_core::PageRevision::new(1),
            updated_at: None,
            open_todos: 0,
            total_todos: 0,
        }];
        let page_tab = TabTarget::Page(page("Notes/Topic.md"));
        let sheet_tab = TabTarget::Spreadsheet(sheet("Topic.sheet"));
        assert_eq!(page_tab.title(&pages, &[]), "My Topic");
        assert_eq!(sheet_tab.title(&pages, &[]), "Topic");
        assert_ne!(page_tab.key_slug(), sheet_tab.key_slug());
        assert_eq!(page_tab.key_slug(), page_tab.clone().key_slug());
        assert_eq!(
            page_tab.as_vault_item(),
            VaultItemPath::Page(page("Notes/Topic.md"))
        );
        assert_eq!(
            sheet_tab.as_vault_item(),
            VaultItemPath::Spreadsheet(sheet("Topic.sheet"))
        );
    }
}
