//! Flattened sidebar rows, rebuilt only when the vault listing or folder state changes.
//!
//! The sidebar mounts just the rows near its viewport, so it needs the row order and count
//! without building any elements. Rows hold indices into the listings they were built from;
//! [`SidebarStamp`] changes whenever any of those listings is written.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use rain_core::{FolderPath, FolderSummary, PageSummary, SpreadsheetSummary};
use rune::Tracked;

use crate::app::RainApp;

/// Write stamps of every field the flattened rows are derived from.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct SidebarStamp([(u64, u64); 6]);

impl SidebarStamp {
    fn of(state: &RainApp) -> Self {
        fn stamp<T>(field: &Tracked<T>) -> (u64, u64) {
            (Tracked::id(field), Tracked::version(field))
        }
        Self([
            stamp(&state.pages),
            stamp(&state.spreadsheets),
            stamp(&state.folders),
            stamp(&state.collapsed_folders),
            stamp(&state.active_tag_filter),
            stamp(&state.tag_filtered_pages),
        ])
    }
}

/// Tree guides drawn in front of a nested row.
#[derive(Clone, Debug)]
pub struct Guides {
    /// For each ancestor level, whether its stem continues below this row.
    pub ancestors: Rc<[bool]>,
    pub is_last: bool,
}

#[derive(Debug)]
pub struct FolderRow {
    pub summary: FolderSummary,
    pub collapsed: bool,
    /// Empty for a top-level Folder; the last entry is the Folder's own connector.
    pub ancestors: Rc<[bool]>,
}

/// One row of the scrolling tree, in display order.
#[derive(Debug)]
pub enum TreeRow {
    /// Index into [`visible_pages`].
    Page {
        index: usize,
        guides: Option<Guides>,
    },
    /// Index into `RainApp::spreadsheets`.
    Spreadsheet {
        index: usize,
        guides: Option<Guides>,
    },
    SpreadsheetsHeader {
        count: usize,
    },
    FoldersHeader,
    EmptyFolders,
    Folder(Box<FolderRow>),
}

/// Flattened rows plus the vault totals shown around them.
#[derive(Debug)]
pub struct SidebarTree {
    pub stamp: SidebarStamp,
    pub rows: Vec<TreeRow>,
    pub root_page_count: usize,
    pub inbox_open_todos: usize,
    pub open_todos: usize,
    pub total_todos: usize,
}

#[derive(Default)]
pub struct SidebarTreeCache(RefCell<Option<Rc<SidebarTree>>>);

impl SidebarTreeCache {
    /// Returns the current rows, flattening again only after a listing was written.
    pub fn get(&self, state: &RainApp) -> Rc<SidebarTree> {
        let stamp = SidebarStamp::of(state);
        let mut cached = self.0.borrow_mut();
        if let Some(tree) = cached.as_ref()
            && tree.stamp == stamp
        {
            return Rc::clone(tree);
        }
        let tree = Rc::new(flatten(state, stamp));
        *cached = Some(Rc::clone(&tree));
        tree
    }
}

/// Pages the tree lists: all of them, or those matching the active tag filter.
#[must_use]
pub fn visible_pages(state: &RainApp) -> &[PageSummary] {
    if state.active_tag_filter.is_some() {
        &state.tag_filtered_pages
    } else {
        &state.pages
    }
}

#[derive(Default)]
struct FolderNode {
    path: Option<FolderPath>,
    icon: Option<String>,
    color: Option<String>,
    pages: Vec<usize>,
    spreadsheets: Vec<usize>,
    children: BTreeMap<String, FolderNode>,
}

impl FolderNode {
    fn totals(&self) -> (usize, usize) {
        self.children.values().map(Self::totals).fold(
            (self.pages.len(), self.spreadsheets.len()),
            |(pages, sheets), (p, s)| (pages + p, sheets + s),
        )
    }

    /// Finds or creates the node at `path`, creating missing parents on the way.
    fn descend(&mut self, path: &FolderPath) -> &mut FolderNode {
        let full = path.as_str();
        let mut node = self;
        let mut end = 0;
        for part in full.split('/') {
            end += part.len();
            let prefix = &full[..end];
            end += 1;
            // Looked up first so an existing Folder costs no allocation per listed Page.
            if !node.children.contains_key(part) {
                node.children.insert(
                    part.to_owned(),
                    FolderNode {
                        path: FolderPath::new(prefix).ok(),
                        ..FolderNode::default()
                    },
                );
            }
            node = node.children.get_mut(part).expect("inserted above");
        }
        node
    }

    fn node_for(&mut self, folder: Option<&str>) -> &mut FolderNode {
        match folder.and_then(|f| FolderPath::new(f).ok()) {
            Some(path) => self.descend(&path),
            None => self,
        }
    }
}

fn flatten(state: &RainApp, stamp: SidebarStamp) -> SidebarTree {
    let spreadsheets: &[SpreadsheetSummary] = if state.active_tag_filter.is_some() {
        &[]
    } else {
        &state.spreadsheets
    };
    let mut root = FolderNode::default();
    for folder in state.folders.iter() {
        let node = root.descend(&folder.path);
        node.icon.clone_from(&folder.icon);
        node.color.clone_from(&folder.color);
    }
    let suppress_root_inbox = state.active_tag_filter.is_none();
    for (index, page) in visible_pages(state).iter().enumerate() {
        // Smart Nav Inbox opens root `Inbox.md` directly; suppress only that exact root file.
        if suppress_root_inbox
            && page.path.folder().is_none()
            && page.path.as_str().eq_ignore_ascii_case("inbox.md")
        {
            continue;
        }
        root.node_for(page.path.folder()).pages.push(index);
    }
    for (index, sheet) in spreadsheets.iter().enumerate() {
        root.node_for(sheet.path.folder()).spreadsheets.push(index);
    }

    let mut rows = Vec::new();
    rows.extend(root.pages.iter().map(|&index| TreeRow::Page {
        index,
        guides: None,
    }));
    if !root.spreadsheets.is_empty() {
        rows.push(TreeRow::SpreadsheetsHeader {
            count: root.spreadsheets.len(),
        });
        rows.extend(root.spreadsheets.iter().map(|&index| TreeRow::Spreadsheet {
            index,
            guides: None,
        }));
    }
    rows.push(TreeRow::FoldersHeader);
    if root.children.is_empty() {
        rows.push(TreeRow::EmptyFolders);
    }
    for node in root.children.values() {
        push_folder(&mut rows, node, state, Rc::from([]));
    }

    SidebarTree {
        stamp,
        rows,
        root_page_count: root.pages.len(),
        inbox_open_todos: state
            .pages
            .iter()
            .find(|p| p.path.folder().is_none() && p.path.as_str().eq_ignore_ascii_case("inbox.md"))
            .map_or(0, |p| p.open_todos),
        open_todos: state.pages.iter().map(|p| p.open_todos).sum(),
        total_todos: state.pages.iter().map(|p| p.total_todos).sum(),
    }
}

fn push_folder(rows: &mut Vec<TreeRow>, node: &FolderNode, state: &RainApp, ancestors: Rc<[bool]>) {
    let Some(path) = node.path.clone() else {
        return;
    };
    let collapsed = state.collapsed_folders.contains(path.as_str());
    let (page_count, spreadsheet_count) = node.totals();
    rows.push(TreeRow::Folder(Box::new(FolderRow {
        summary: FolderSummary {
            path,
            icon: node.icon.clone(),
            color: node.color.clone(),
            page_count,
            spreadsheet_count,
        },
        collapsed,
        ancestors: Rc::clone(&ancestors),
    })));
    if collapsed {
        return;
    }

    let mut remaining = node.children.len() + node.pages.len() + node.spreadsheets.len();
    for child in node.children.values() {
        remaining -= 1;
        let child_ancestors = ancestors
            .iter()
            .copied()
            .chain([remaining > 0])
            .collect::<Rc<[bool]>>();
        push_folder(rows, child, state, child_ancestors);
    }
    let mut guides = || {
        remaining -= 1;
        Some(Guides {
            ancestors: Rc::clone(&ancestors),
            is_last: remaining == 0,
        })
    };
    rows.extend(node.pages.iter().map(|&index| TreeRow::Page {
        index,
        guides: guides(),
    }));
    rows.extend(node.spreadsheets.iter().map(|&index| TreeRow::Spreadsheet {
        index,
        guides: guides(),
    }));
}
