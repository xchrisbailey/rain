//! Vault-item operations shared by Pages and Spreadsheets: pins, recents, deletes, moves,
//! live opens, and palette refresh scheduling.

use std::time::{Duration, Instant};

use rain_core::{
    CellRef, FolderPath, MAX_COLUMNS, MAX_ROWS, PagePath, SpreadsheetPath, SpreadsheetRevision,
    VaultItemPath,
};

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::recent;
use crate::ui::delete_modal::{DeleteModalState, DeleteTarget};
use crate::ui::folder_modal::MovePageModalState;
use crate::ui::grid::GridSelection;

/// Target Sheet/cell to apply once a Spreadsheet overview has loaded.
#[derive(Clone, Debug)]
pub struct PendingSheetTarget {
    pub path: SpreadsheetPath,
    pub sheet: Option<String>,
    pub cell: Option<CellRef>,
}

const MAX_RECENT_ITEMS: usize = 16;
const PALETTE_INDEX_REFRESH: Duration = Duration::from_millis(180);

impl RainApp {
    /// Replaces the cached Page list and follows Pages moved by an external Folder rename.
    pub(crate) fn apply_pages_loaded(&mut self, list: Vec<rain_core::PageSummary>) {
        let old_list = std::mem::replace(&mut self.pages, list);
        let old_paths: std::collections::HashSet<String> = old_list
            .iter()
            .map(|p| p.path.as_str().to_owned())
            .collect();
        let new_paths: std::collections::HashSet<String> = self
            .pages
            .iter()
            .map(|p| p.path.as_str().to_owned())
            .collect();
        for old in &old_list {
            if new_paths.contains(old.path.as_str()) {
                continue;
            }
            let candidates: Vec<PagePath> = self
                .pages
                .iter()
                .filter(|p| {
                    p.path.file_name() == old.path.file_name()
                        && p.title == old.title
                        && !old_paths.contains(p.path.as_str())
                })
                .map(|p| p.path.clone())
                .collect();
            if candidates.len() != 1 {
                continue;
            }
            let new_path = candidates[0].clone();
            self.remap_pins_exact(old.path.as_str(), new_path.as_str());
            self.remap_recent_exact(old.path.as_str(), new_path.as_str());
            if self.doc.as_ref().is_some_and(|d| d.path == old.path) {
                self.set_last_open(new_path.as_str());
                if self
                    .doc
                    .as_ref()
                    .is_some_and(|d| !d.dirty && !d.save_in_flight)
                {
                    if let Some(modal) = self.delete_modal.as_ref()
                        && modal.target == DeleteTarget::Page(new_path.clone())
                    {
                        self.delete_modal = None;
                    }
                    self.reload_page_if_clean(new_path.as_str());
                } else if let Some(doc) = self.doc.as_mut() {
                    doc.path = new_path;
                }
            }
        }
    }

    /// Replaces the cached Spreadsheet list and follows an open Spreadsheet that moved
    /// (for example when its Folder was renamed elsewhere).
    pub(crate) fn apply_spreadsheets_loaded(&mut self, list: Vec<rain_core::SpreadsheetSummary>) {
        let old_list = std::mem::replace(&mut self.spreadsheets, list);
        let has = |path: &str, sheets: &[rain_core::SpreadsheetSummary]| {
            sheets.iter().any(|s| s.path.as_str() == path)
        };
        let find_moved = |old_path: &str,
                          old_list: &[rain_core::SpreadsheetSummary],
                          new_list: &[rain_core::SpreadsheetSummary]| {
            let old = old_list.iter().find(|s| s.path.as_str() == old_path)?;
            let candidates: Vec<&rain_core::SpreadsheetSummary> = new_list
                .iter()
                .filter(|s| s.path.file_name() == old.path.file_name() && s.rev == old.rev)
                .collect();
            if candidates.len() == 1 {
                Some(candidates[0].path.clone())
            } else {
                None
            }
        };
        let pins: Vec<String> = self.pinned_pages.clone();
        for raw in pins {
            if raw.ends_with(".sheet")
                && !has(&raw, &self.spreadsheets)
                && let Some(new_path) = find_moved(&raw, &old_list, &self.spreadsheets)
            {
                self.remap_pins_exact(&raw, new_path.as_str());
            }
        }
        let recents: Vec<String> = self.recent_items.clone();
        for raw in recents {
            if raw.ends_with(".sheet")
                && !has(&raw, &self.spreadsheets)
                && let Some(new_path) = find_moved(&raw, &old_list, &self.spreadsheets)
            {
                self.remap_recent_exact(&raw, new_path.as_str());
            }
        }
        if self.active_view == ActiveView::Spreadsheet
            && let Some(old_path) = self.spreadsheet.path.clone()
            && !has(old_path.as_str(), &self.spreadsheets)
        {
            if let Some(new_path) = find_moved(old_path.as_str(), &old_list, &self.spreadsheets)
                && let Some(found) = self
                    .spreadsheets
                    .iter()
                    .find(|s| s.path == new_path)
                    .cloned()
            {
                self.apply_spreadsheet_renamed(old_path, found.path, found.rev);
            } else {
                self.apply_spreadsheet_deleted(&old_path);
            }
        }
        if let Some(modal) = self.delete_modal.as_ref()
            && let Some(item) = modal.target.item()
            && item.is_spreadsheet()
            && !has(item.as_str(), &self.spreadsheets)
        {
            self.delete_modal = None;
        }
    }

    /// Follows an open Spreadsheet when its enclosing Folder is renamed locally.
    pub(crate) fn follow_folder_renamed(&mut self, from: &FolderPath, to: &FolderPath) {
        let prefix = format!("{}/", from.as_str());
        if self.active_view == ActiveView::Spreadsheet
            && let Some(old) = self.spreadsheet.path.clone()
            && let Some(rel) = old.as_str().strip_prefix(&prefix)
            && let Ok(new_path) = SpreadsheetPath::new(format!("{}/{rel}", to.as_str()))
        {
            let rev = self.spreadsheet.rev.unwrap_or_default();
            self.apply_spreadsheet_renamed(old, new_path, rev);
        }
        self.remap_pins_folder(from, to);
        self.remap_recent_folder(from, to);
        if let Some(cur) = self.settings.last_open_page.as_deref()
            && let Some(rel) = cur.strip_prefix(&prefix)
        {
            self.set_last_open(&format!("{}/{rel}", to.as_str()));
        }
    }

    /// Cleans an open Spreadsheet and pins/recents when its Folder is deleted locally.
    pub(crate) fn follow_folder_deleted(&mut self, path: &FolderPath) {
        let prefix = format!("{}/", path.as_str());
        self.spreadsheets
            .retain(|s| !s.path.as_str().starts_with(&prefix));
        self.remove_pins_folder(path);
        self.remove_recent_folder(path);
        if self.active_view == ActiveView::Spreadsheet
            && self
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str().starts_with(&prefix))
        {
            let next_sheet = self.spreadsheets.first().map(|s| s.path.clone());
            if let Some(sheet) = next_sheet {
                self.open_spreadsheet(sheet);
            } else {
                self.spreadsheet.path = None;
                self.spreadsheet.overview = None;
                self.active_view = ActiveView::Home;
            }
        }
        if let Some(modal) = self.delete_modal.as_ref()
            && modal.target == DeleteTarget::Folder(path.clone())
        {
            self.delete_modal = None;
        }
    }
    /// Folder of the currently open Page or Spreadsheet, used for new-item placement.
    #[must_use]
    pub fn context_folder(&self) -> Option<FolderPath> {
        let folder: Option<String> = match self.active_view {
            ActiveView::Editor => self
                .doc
                .as_ref()
                .and_then(|d| d.path.folder())
                .map(str::to_owned),
            ActiveView::Spreadsheet => self
                .spreadsheet
                .path
                .as_ref()
                .and_then(|p| p.folder())
                .map(str::to_owned),
            _ => None,
        };
        FolderPath::new(folder?).ok()
    }

    /// Persists the sidebar visibility immediately.
    pub fn set_sidebar_open(&mut self, open: bool) {
        if self.sidebar_open == open && self.settings.sidebar_open == open {
            return;
        }
        self.sidebar_open = open;
        self.settings.sidebar_open = open;
        let _ = self.settings.save(&self.settings_path);
    }

    /// Persists the Backlinks panel visibility immediately.
    pub fn set_backlinks_open(&mut self, open: bool) {
        if self.backlinks_open == open && self.settings.backlinks_open == open {
            return;
        }
        self.backlinks_open = open;
        self.settings.backlinks_open = open;
        let _ = self.settings.save(&self.settings_path);
    }

    /// Updates and persists the last opened Vault Item path.
    pub fn set_last_open(&mut self, path: &str) {
        if self.settings.last_open_page.as_deref() == Some(path) {
            return;
        }
        self.settings.last_open_page = Some(path.to_owned());
        let _ = self.settings.save(&self.settings_path);
    }

    /// Moves an item to the front of the saved recents list.
    pub fn record_recent(&mut self, path: &str) {
        self.recent_items.retain(|p| p != path);
        self.recent_items.insert(0, path.to_owned());
        self.recent_items.truncate(MAX_RECENT_ITEMS);
        recent::save_recent(&self.settings_path, &self.recent_items);
    }

    /// Returns true when the raw vault path is pinned.
    #[must_use]
    pub fn is_item_path_pinned(&self, path: &str) -> bool {
        self.pinned_pages.iter().any(|p| p == path)
    }

    /// Returns true when a Page or Spreadsheet is pinned to Home.
    #[must_use]
    pub fn is_item_pinned(&self, item: &VaultItemPath) -> bool {
        self.is_item_path_pinned(item.as_str())
    }

    /// Toggles a Page or Spreadsheet pin and persists the raw path list in settings.
    pub fn toggle_pin_item(&mut self, item: &VaultItemPath) {
        let target = item.as_str();
        if let Some(pos) = self.pinned_pages.iter().position(|p| p == target) {
            self.pinned_pages.remove(pos);
        } else {
            self.pinned_pages.push(target.to_owned());
        }
        self.settings.pinned_pages = self.pinned_pages.clone();
        let _ = self.settings.save(&self.settings_path);
    }

    fn save_pins_if_changed(&mut self, before: usize) -> bool {
        if self.pinned_pages.len() != before {
            self.settings.pinned_pages = self.pinned_pages.clone();
            let _ = self.settings.save(&self.settings_path);
            true
        } else {
            false
        }
    }

    /// Remaps pins after an item rename or move.
    pub fn remap_pins_exact(&mut self, from: &str, to: &str) {
        let mut changed = false;
        let mut next = Vec::with_capacity(self.pinned_pages.len());
        for p in &self.pinned_pages {
            let mapped = if p == from {
                changed = true;
                to.to_owned()
            } else {
                p.clone()
            };
            if !next.contains(&mapped) {
                next.push(mapped);
            }
        }
        if changed {
            self.pinned_pages = next;
            self.settings.pinned_pages = self.pinned_pages.clone();
            let _ = self.settings.save(&self.settings_path);
        }
    }

    /// Remaps pins under a renamed or moved folder.
    pub fn remap_pins_folder(&mut self, from: &FolderPath, to: &FolderPath) {
        let prefix = format!("{}/", from.as_str());
        let mut changed = false;
        let mut next = Vec::with_capacity(self.pinned_pages.len());
        for p in &self.pinned_pages {
            let mapped = if let Some(rel) = p.strip_prefix(&prefix) {
                changed = true;
                format!("{}/{rel}", to.as_str())
            } else if p == from.as_str() {
                changed = true;
                to.as_str().to_owned()
            } else {
                p.clone()
            };
            if !next.contains(&mapped) {
                next.push(mapped);
            }
        }
        if changed {
            self.pinned_pages = next;
            self.settings.pinned_pages = self.pinned_pages.clone();
            let _ = self.settings.save(&self.settings_path);
        }
    }

    /// Removes a pin for a deleted item.
    pub fn remove_pin_exact(&mut self, path: &str) {
        let before = self.pinned_pages.len();
        self.pinned_pages.retain(|p| p != path);
        self.save_pins_if_changed(before);
    }

    /// Removes pins for every item inside a deleted folder.
    pub fn remove_pins_folder(&mut self, folder: &FolderPath) {
        let prefix = format!("{}/", folder.as_str());
        let before = self.pinned_pages.len();
        self.pinned_pages
            .retain(|p| p != folder.as_str() && !p.starts_with(&prefix));
        self.save_pins_if_changed(before);
    }

    /// Remaps saved recents after an item rename or move.
    pub fn remap_recent_exact(&mut self, from: &str, to: &str) {
        let mut changed = false;
        for p in &mut self.recent_items {
            if p == from {
                *p = to.to_owned();
                changed = true;
            }
        }
        if changed {
            recent::save_recent(&self.settings_path, &self.recent_items);
        }
    }

    /// Remaps saved recents under a renamed or moved folder.
    pub fn remap_recent_folder(&mut self, from: &FolderPath, to: &FolderPath) {
        let prefix = format!("{}/", from.as_str());
        let mut changed = false;
        for p in &mut self.recent_items {
            if let Some(rel) = p.strip_prefix(&prefix) {
                *p = format!("{}/{rel}", to.as_str());
                changed = true;
            } else if p == from.as_str() {
                *p = to.as_str().to_owned();
                changed = true;
            }
        }
        if changed {
            recent::save_recent(&self.settings_path, &self.recent_items);
        }
    }

    /// Removes a deleted item from saved recents.
    pub fn remove_recent_exact(&mut self, path: &str) {
        let before = self.recent_items.len();
        self.recent_items.retain(|p| p != path);
        if self.recent_items.len() != before {
            recent::save_recent(&self.settings_path, &self.recent_items);
        }
    }

    /// Removes every deleted folder item from saved recents.
    pub fn remove_recent_folder(&mut self, folder: &FolderPath) {
        let prefix = format!("{}/", folder.as_str());
        let before = self.recent_items.len();
        self.recent_items
            .retain(|p| p != folder.as_str() && !p.starts_with(&prefix));
        if self.recent_items.len() != before {
            recent::save_recent(&self.settings_path, &self.recent_items);
        }
    }

    /// Opens a Page or Spreadsheet by its typed path.
    pub fn open_item(&mut self, item: &VaultItemPath) {
        match item {
            VaultItemPath::Page(path) => self.open_page(path.as_str()),
            VaultItemPath::Spreadsheet(path) => self.open_spreadsheet(path.clone()),
        }
    }

    /// Opens a Spreadsheet at a specific Sheet and cell (used by Cmd+K hits).
    pub fn open_spreadsheet_at(
        &mut self,
        path: SpreadsheetPath,
        sheet: Option<&str>,
        cell: Option<CellRef>,
    ) {
        if self.active_view != ActiveView::Spreadsheet
            || self.spreadsheet.path.as_ref() != Some(&path)
        {
            self.open_spreadsheet(path.clone());
        } else {
            self.spreadsheet.missing_notice = None;
        }
        if sheet.is_some() || cell.is_some() {
            self.pending_sheet_target = Some(PendingSheetTarget {
                path,
                sheet: sheet.map(str::to_owned),
                cell,
            });
        }
    }

    /// Applies a pending Sheet/cell locator once its overview is available.
    pub fn resolve_pending_spreadsheet_target(&mut self) -> bool {
        let Some(pending) = self.pending_sheet_target.clone() else {
            return false;
        };
        if self.active_view != ActiveView::Spreadsheet
            || self.spreadsheet.path.as_ref() != Some(&pending.path)
        {
            return false;
        }
        if self.spreadsheet.overview.is_none() || self.spreadsheet.damaged_problem.is_some() {
            return false;
        }
        let Some(overview) = self.spreadsheet.overview.as_ref() else {
            return false;
        };
        let mut changed = false;
        if let Some(target_sheet) = pending.sheet.as_deref() {
            let index = overview
                .sheets
                .iter()
                .position(|s| s.name == target_sheet)
                .or_else(|| {
                    overview
                        .sheets
                        .iter()
                        .position(|s| s.name.eq_ignore_ascii_case(target_sheet))
                });
            let Some(index) = index else {
                self.pending_sheet_target = None;
                return false;
            };
            if self.spreadsheet.active_sheet != index {
                self.spreadsheet.set_active_sheet(index);
                changed = true;
            }
        }
        if let Some(cell) = pending.cell {
            let row = (cell.row.saturating_sub(1) as usize).min(MAX_ROWS as usize - 1);
            let col = (cell.column.saturating_sub(1) as usize).min(MAX_COLUMNS as usize - 1);
            self.spreadsheet
                .set_selection(GridSelection::single(row, col));
            self.spreadsheet.reveal_pending = true;
            changed = true;
        }
        self.spreadsheet.focus_pending = true;
        self.pending_sheet_target = None;
        changed
    }

    /// Moves a Page or Spreadsheet into a folder (or the vault root when `None`).
    pub fn move_item_to_folder(&mut self, from: VaultItemPath, dest_folder: Option<&FolderPath>) {
        let file_name = from.file_name().to_owned();
        let target_str = match dest_folder {
            Some(f) => format!("{}/{file_name}", f.as_str()),
            None => file_name,
        };
        match from {
            VaultItemPath::Page(path) => {
                let Ok(to) = PagePath::new(target_str) else {
                    return;
                };
                if to == path {
                    return;
                }
                if let Some(f) = dest_folder {
                    self.collapsed_folders.remove(f.as_str());
                }
                self.rename_page(path, to);
            }
            VaultItemPath::Spreadsheet(path) => {
                let Ok(to) = SpreadsheetPath::new(target_str) else {
                    return;
                };
                if to == path {
                    return;
                }
                if let Some(f) = dest_folder {
                    self.collapsed_folders.remove(f.as_str());
                }
                self.rename_spreadsheet(path, to);
            }
        }
    }

    /// Opens the Move picker modal for a Page or Spreadsheet.
    pub fn open_move_item_modal(&mut self, item: VaultItemPath) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = Some(MovePageModalState { item });
    }

    /// Creates a new Spreadsheet in the current Folder and opens it ready to type.
    pub fn create_untitled_spreadsheet(&mut self) {
        let folder = self.context_folder();
        self.create_untitled_spreadsheet_in_folder(folder.as_ref());
    }

    /// Creates a new Spreadsheet in a specific folder (or vault root) and opens it.
    pub fn create_untitled_spreadsheet_in_folder(&mut self, folder: Option<&FolderPath>) {
        let make_path = |seq: u64| match folder {
            Some(f) => format!("{}/Untitled {seq}.sheet", f.as_str()),
            None => format!("Untitled {seq}.sheet"),
        };
        let taken = |app: &Self, candidate: &str| {
            app.pages
                .iter()
                .any(|p| p.path.as_str().eq_ignore_ascii_case(candidate))
                || app
                    .spreadsheets
                    .iter()
                    .any(|s| s.path.as_str().eq_ignore_ascii_case(candidate))
        };
        let mut candidate = make_path(self.new_page_seq);
        self.new_page_seq += 1;
        while taken(self, &candidate) {
            candidate = make_path(self.new_page_seq);
            self.new_page_seq += 1;
        }
        if let Ok(path) = SpreadsheetPath::new(&candidate) {
            if let Some(f) = folder {
                self.collapsed_folders.remove(f.as_str());
            }
            self.create_spreadsheet(path);
        }
    }

    /// Creates a Spreadsheet at an exact path on the server.
    pub fn create_spreadsheet(&mut self, path: SpreadsheetPath) {
        self.flush_save_if_dirty();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.create_spreadsheet(&path, None).await {
                Ok(created) => {
                    let _ = tx.send(AppMsg::SpreadsheetCreated { path: created.path });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("create spreadsheet failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Renames or moves a Spreadsheet, keeping an open view intact.
    pub fn rename_spreadsheet(&mut self, from: SpreadsheetPath, to: SpreadsheetPath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.rename_spreadsheet(&from, &to, None).await {
                Ok(summary) => {
                    let _ = tx.send(AppMsg::SpreadsheetRenamed {
                        from: from.clone(),
                        to: to.clone(),
                        rev: summary.rev,
                    });
                    let _ = tx.send(AppMsg::WsEvent(rain_core::VaultEvent::SpreadsheetRenamed {
                        from,
                        to,
                        rev: summary.rev,
                    }));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("rename failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Deletes a Spreadsheet to Trash after confirmation.
    pub fn delete_spreadsheet(&mut self, path: SpreadsheetPath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.delete_spreadsheet(&path, false).await {
                Ok(()) => {
                    let _ = tx.send(AppMsg::SpreadsheetDeleted(path));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::DeleteFailed {
                        target: DeleteTarget::Spreadsheet(path),
                        message: e.to_string(),
                    });
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Applies a confirmed Spreadsheet rename to pins, recents and an open view without reloading.
    pub(crate) fn apply_spreadsheet_renamed(
        &mut self,
        from: SpreadsheetPath,
        to: SpreadsheetPath,
        rev: SpreadsheetRevision,
    ) {
        self.remap_pins_exact(from.as_str(), to.as_str());
        self.remap_recent_exact(from.as_str(), to.as_str());
        let active = self.spreadsheet.path.as_ref() == Some(&from);
        if active {
            self.set_last_open(to.as_str());
        }
        self.handle_spreadsheet_renamed(&from, &to, rev);
        if active && self.backlinks_open {
            self.refresh_backlinks();
        }
    }

    /// Cleans pins/recents after a Spreadsheet delete and flags an open view.
    pub(crate) fn apply_spreadsheet_deleted(&mut self, path: &SpreadsheetPath) {
        self.remove_pin_exact(path.as_str());
        self.remove_recent_exact(path.as_str());
        self.handle_spreadsheet_deleted(path);
        if self.settings.last_open_page.as_deref() == Some(path.as_str()) {
            self.settings.last_open_page = None;
            let _ = self.settings.save(&self.settings_path);
        }
        if self.backlinks_open {
            self.refresh_backlinks();
        }
    }

    /// Opens the delete confirmation modal for a Page, Spreadsheet, or Folder.
    pub fn open_delete_modal(&mut self, target: DeleteTarget) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.delete_modal = Some(DeleteModalState {
            target,
            error: None,
            in_flight: false,
        });
    }

    /// Confirms the current delete modal and sends the matching delete request.
    pub fn confirm_delete_modal(&mut self) {
        let Some(mut modal) = self.delete_modal.take() else {
            return;
        };
        if modal.in_flight {
            self.delete_modal = Some(modal);
            return;
        }
        modal.in_flight = true;
        modal.error = None;
        let target = modal.target.clone();
        self.delete_modal = Some(modal);
        match target {
            DeleteTarget::Page(path) => self.delete_page(path),
            DeleteTarget::Spreadsheet(path) => self.delete_spreadsheet(path),
            DeleteTarget::Folder(path) => self.delete_folder(path),
        }
    }

    /// Displays a failed delete inside the open modal (or falls back to a notice).
    pub(crate) fn apply_delete_failed(&mut self, target: DeleteTarget, message: String) {
        if let Some(modal) = self.delete_modal.as_mut()
            && modal.target == target
        {
            modal.in_flight = false;
            modal.error = Some(message);
        } else {
            self.status_notice = Some(format!("delete failed: {message}"));
        }
    }

    /// Processes a palette search reply, preserving the current choice when results refresh.
    pub(crate) fn apply_search_results(
        &mut self,
        query: String,
        generation: u64,
        hits: Vec<rain_core::SearchHit>,
        indexing: bool,
    ) -> bool {
        if generation != self.palette.search_generation || self.palette.query.text.trim() != query {
            return false;
        }
        let old_entries = crate::ui::palette::build_entries(self);
        let old_choice = if old_entries.is_empty() {
            None
        } else {
            Some(old_entries[self.palette.selected.min(old_entries.len() - 1)].clone())
        };
        let old_selected = self.palette.selected;
        self.palette.hits = hits;
        self.palette.indexing = indexing;
        self.palette.search_pending = false;
        self.palette.next_refresh = if indexing {
            Some(Instant::now() + PALETTE_INDEX_REFRESH)
        } else {
            None
        };
        let new_entries = crate::ui::palette::build_entries(self);
        if let Some(choice) = old_choice
            && let Some(index) = new_entries.iter().position(|entry| *entry == choice)
        {
            self.palette.selected = index;
        } else if new_entries.is_empty() {
            self.palette.selected = 0;
        } else {
            self.palette.selected = old_selected.min(new_entries.len() - 1);
        }
        true
    }

    /// Clears a failed palette search and lets the next input refresh.
    pub(crate) fn apply_search_failed(&mut self, generation: u64) -> bool {
        if generation != self.palette.search_generation {
            return false;
        }
        self.palette.search_pending = false;
        self.palette.next_refresh = None;
        true
    }

    /// Schedules and issues refreshes while Spreadsheet indexing is still running.
    pub(crate) fn tick_palette(&mut self) -> bool {
        if !self.palette_open {
            self.palette.next_refresh = None;
            return false;
        }
        if !self.palette.search_pending
            && self
                .palette
                .next_refresh
                .is_some_and(|at| Instant::now() >= at)
        {
            self.refresh_palette_search();
            return true;
        }
        false
    }
}
