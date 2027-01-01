//! Vault-item operations shared by Pages and Spreadsheets: pins, recents, deletes, moves,
//! live opens, and palette refresh scheduling.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rain_core::{
    CellRef, ConnectionMode, FolderPath, FolderSummary, MAX_COLUMNS, MAX_ROWS, PagePath,
    SpreadsheetPath, SpreadsheetRevision, VaultItemPath,
};
use rune::Tracked;

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::tabs::TabTarget;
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
    /// Starts a numbered Pages list request, capturing the current mutation epoch.
    pub(crate) fn begin_pages_list_request(&mut self) -> (u64, u64) {
        self.pages_list_next_request = self.pages_list_next_request.wrapping_add(1);
        (self.pages_list_next_request, self.pages_mutation_epoch)
    }

    /// Starts a numbered Folders list request.
    pub(crate) fn begin_folders_list_request(&mut self) -> u64 {
        self.folders_list_next_request = self.folders_list_next_request.wrapping_add(1);
        self.folders_list_next_request
    }

    /// Starts a numbered Spreadsheets list request, capturing the current mutation epoch.
    pub(crate) fn begin_spreadsheets_list_request(&mut self) -> (u64, u64) {
        self.spreadsheets_list_next_request = self.spreadsheets_list_next_request.wrapping_add(1);
        (
            self.spreadsheets_list_next_request,
            self.spreadsheets_mutation_epoch,
        )
    }

    /// Records a local or live Page create/rename/delete or Folder change.
    pub(crate) fn bump_pages_mutation(&mut self) {
        self.pages_mutation_epoch = self.pages_mutation_epoch.wrapping_add(1);
    }

    /// Records a local or live Spreadsheet create/rename/delete or Folder change.
    pub(crate) fn bump_spreadsheets_mutation(&mut self) {
        self.spreadsheets_mutation_epoch = self.spreadsheets_mutation_epoch.wrapping_add(1);
    }

    /// Records a change that moves or removes both Pages and Spreadsheets.
    pub(crate) fn bump_folder_mutation(&mut self) {
        self.bump_pages_mutation();
        self.bump_spreadsheets_mutation();
    }

    /// Applies a response to the cached Folder list, dropping stale out-of-order replies.
    pub(crate) fn apply_folders_loaded(
        &mut self,
        request_id: u64,
        folders: Vec<FolderSummary>,
    ) -> bool {
        if request_id <= self.folders_list_applied_request {
            return false;
        }
        self.folders_list_applied_request = request_id;
        Tracked::set(&mut self.folders, folders);
        true
    }

    /// Applies a response to the cached Page list, dropping stale replies and refusing to
    /// infer moves from a snapshot requested before a later create/rename/delete.
    pub(crate) fn apply_pages_loaded(
        &mut self,
        request_id: u64,
        mutation_epoch: u64,
        list: Vec<rain_core::PageSummary>,
    ) -> bool {
        if request_id <= self.pages_list_applied_request
            || mutation_epoch < self.pages_mutation_epoch
        {
            return false;
        }
        self.pages_list_applied_request = request_id;
        // Autosave reloads this list several times a second while someone types, mostly with the
        // same paths, and then no Page can have moved.
        let same_paths = self.pages.len() == list.len()
            && self.pages.iter().zip(&list).all(|(a, b)| a.path == b.path);
        if same_paths {
            Tracked::set(&mut self.pages, list);
            return true;
        }
        let old_list = std::mem::replace(&mut *self.pages, list);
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
                    self.reload_page_if_clean(new_path.as_str());
                } else if let Some(doc) = self.doc.as_mut() {
                    doc.path = new_path;
                }
            }
        }
        true
    }

    /// Applies a response to the cached Spreadsheet list, dropping stale replies and
    /// refusing to infer moves for a snapshot requested before a later mutation.
    pub(crate) fn apply_spreadsheets_loaded(
        &mut self,
        request_id: u64,
        mutation_epoch: u64,
        list: Vec<rain_core::SpreadsheetSummary>,
    ) -> bool {
        if request_id <= self.spreadsheets_list_applied_request
            || mutation_epoch < self.spreadsheets_mutation_epoch
        {
            return false;
        }
        self.spreadsheets_list_applied_request = request_id;
        let old_list = std::mem::replace(&mut *self.spreadsheets, list);
        let old_paths: std::collections::HashSet<String> = old_list
            .iter()
            .map(|s| s.path.as_str().to_owned())
            .collect();
        let has = |path: &str, sheets: &[rain_core::SpreadsheetSummary]| {
            sheets.iter().any(|s| s.path.as_str() == path)
        };
        let find_moved = |old_path: &str,
                          old_list: &[rain_core::SpreadsheetSummary],
                          new_list: &[rain_core::SpreadsheetSummary]| {
            let old = old_list.iter().find(|s| s.path.as_str() == old_path)?;
            let candidates: Vec<&rain_core::SpreadsheetSummary> = new_list
                .iter()
                .filter(|s| {
                    s.path.file_name() == old.path.file_name()
                        && s.rev == old.rev
                        && !old_paths.contains(s.path.as_str())
                })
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
        let recents: Vec<String> = (*self.recent_items).clone();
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
                self.handle_spreadsheet_deleted(&old_path);
            }
        }
        true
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
            self.spreadsheet.missing_notice =
                Some("This Spreadsheet's Folder was deleted elsewhere.".to_owned());
            self.spreadsheet.pending_edge = None;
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
        if !open {
            self.sidebar_menu = None;
        }
        if self.sidebar_open == open && self.settings.sidebar_open == open {
            return;
        }
        self.sidebar_open = open;
        self.settings.sidebar_open = open;
        self.persist_settings();
    }

    /// Captures the starting sidebar width at the start of a resize drag.
    pub fn begin_sidebar_resize(&mut self) {
        self.sidebar_resize_start_width = Some(self.sidebar_width);
    }

    /// Updates the live sidebar width during a resize drag, clamped to safe bounds.
    pub fn update_sidebar_resize(&mut self, dx: f32) {
        if let Some(start) = self.sidebar_resize_start_width {
            self.sidebar_width = (start + dx).clamp(
                crate::ui::sidebar::MIN_SIDEBAR_WIDTH,
                crate::ui::sidebar::MAX_SIDEBAR_WIDTH,
            );
        }
    }

    /// Completes or cancels a sidebar resize drag and persists the final width.
    pub fn finish_sidebar_resize(&mut self, dx: f32, cancelled: bool) {
        let Some(start) = self.sidebar_resize_start_width.take() else {
            return;
        };
        if cancelled {
            self.sidebar_width = start;
            return;
        }
        let next = (start + dx)
            .clamp(
                crate::ui::sidebar::MIN_SIDEBAR_WIDTH,
                crate::ui::sidebar::MAX_SIDEBAR_WIDTH,
            )
            .round();
        self.sidebar_width = next;
        let stored = next as u16;
        if self.settings.sidebar_width != Some(stored) {
            self.settings.sidebar_width = Some(stored);
            self.persist_settings();
        }
    }

    /// Resets the sidebar width back to the default and persists it.
    pub fn reset_sidebar_width(&mut self) {
        self.sidebar_resize_start_width = None;
        self.sidebar_width = crate::ui::sidebar::DEFAULT_SIDEBAR_WIDTH;
        if self.settings.sidebar_width.is_some() {
            self.settings.sidebar_width = None;
            self.persist_settings();
        }
    }

    /// Persists the Backlinks panel visibility immediately.
    pub fn set_backlinks_open(&mut self, open: bool) {
        if self.backlinks_open == open && self.settings.backlinks_open == open {
            return;
        }
        self.backlinks_open = open;
        self.settings.backlinks_open = open;
        self.persist_settings();
    }

    /// Updates and persists the last opened Vault Item path.
    pub fn set_last_open(&mut self, path: &str) {
        if self.settings.last_open_page.as_deref() == Some(path) {
            return;
        }
        self.settings.last_open_page = Some(path.to_owned());
        self.persist_settings();
    }

    /// Moves an item to the front of the saved recents list.
    pub fn record_recent(&mut self, path: &str) {
        self.recent_items.retain(|p| p != path);
        self.recent_items.insert(0, path.to_owned());
        self.recent_items.truncate(MAX_RECENT_ITEMS);
        self.persist_recent();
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
        self.persist_settings();
    }

    fn save_pins_if_changed(&mut self, before: usize) -> bool {
        if self.pinned_pages.len() != before {
            self.settings.pinned_pages = self.pinned_pages.clone();
            self.persist_settings();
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
            self.persist_settings();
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
            self.persist_settings();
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
            self.persist_recent();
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
            self.persist_recent();
        }
    }

    /// Removes a deleted item from saved recents.
    pub fn remove_recent_exact(&mut self, path: &str) {
        let before = self.recent_items.len();
        self.recent_items.retain(|p| p != path);
        if self.recent_items.len() != before {
            self.persist_recent();
        }
    }

    /// Removes every deleted folder item from saved recents.
    pub fn remove_recent_folder(&mut self, folder: &FolderPath) {
        let prefix = format!("{}/", folder.as_str());
        let before = self.recent_items.len();
        self.recent_items
            .retain(|p| p != folder.as_str() && !p.starts_with(&prefix));
        if self.recent_items.len() != before {
            self.persist_recent();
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
        self.spreadsheet.sheet_notice = None;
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
        if self.spreadsheet.overview.is_some()
            && (self.sheet_has_pending_saves_for(&pending.path)
                || !self.spreadsheet.overview_is_current())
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
                self.spreadsheet.sheet_notice = Some(format!(
                    "Sheet \"{target_sheet}\" was not found in this Spreadsheet."
                ));
                self.spreadsheet.focus_pending = true;
                return true;
            };
            if self.spreadsheet.active_sheet != index {
                self.spreadsheet.set_active_sheet(index);
                changed = true;
            }
            self.spreadsheet.sheet_notice = None;
        }
        if let Some(cell) = pending.cell {
            let row = (cell.row.saturating_sub(1) as usize).min(MAX_ROWS as usize - 1);
            let col = (cell.column.saturating_sub(1) as usize).min(MAX_COLUMNS as usize - 1);
            if self.spreadsheet.row_is_hidden(row) {
                self.spreadsheet.edit.notice = Some(format!(
                    "Row {} is hidden by the filter; clear the filter to see it.",
                    row + 1
                ));
            } else {
                self.spreadsheet
                    .set_selection(GridSelection::single(row, col));
                self.spreadsheet.reveal_pending = true;
            }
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
        self.capture_modal = None;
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

    /// Deletes a Spreadsheet to Trash after confirmation, after its earlier edits save.
    pub fn delete_spreadsheet(&mut self, path: SpreadsheetPath) {
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            let _ = self.msg_tx.send(AppMsg::DeleteFailed {
                target: DeleteTarget::Spreadsheet(path),
                message: reason,
            });
            return;
        }
        if self.sheet_has_pending_saves_for(&path) {
            if !self.spreadsheet.pending_deletes.contains(&path) {
                self.spreadsheet.pending_deletes.push(path);
            }
            return;
        }
        self.spawn_delete_spreadsheet(path);
    }

    pub(crate) fn tick_pending_spreadsheet_deletes(&mut self) -> bool {
        if self.spreadsheet.pending_deletes.is_empty() {
            return false;
        }
        let pending = std::mem::take(&mut self.spreadsheet.pending_deletes);
        let mut kept = Vec::new();
        for path in pending {
            if let Some(reason) = self.sheet_save_failure_for(&path) {
                let _ = self.msg_tx.send(AppMsg::DeleteFailed {
                    target: DeleteTarget::Spreadsheet(path),
                    message: reason,
                });
                continue;
            }
            if self.sheet_has_pending_saves_for(&path) {
                kept.push(path);
                continue;
            }
            self.spawn_delete_spreadsheet(path);
        }
        self.spreadsheet.pending_deletes = kept;
        true
    }

    fn spawn_delete_spreadsheet(&mut self, path: SpreadsheetPath) {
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
        let _ = self.note_vault_revision(rev);
        self.remap_pins_exact(from.as_str(), to.as_str());
        self.remap_recent_exact(from.as_str(), to.as_str());
        self.nav_history.remap_spreadsheet(&from, &to);
        self.workspace_tabs.remap_spreadsheet(&from, &to);
        self.remap_split_spreadsheet(&from, &to);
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
        self.nav_history.remove_spreadsheet(path);
        self.workspace_tabs.remove_spreadsheet(path);
        if matches!(
            self.split_pane.target.as_ref(),
            Some(TabTarget::Spreadsheet(target)) if target == path
        ) {
            self.split_pane = crate::tabs::SplitPaneState::default();
            self.split_request = self.split_request.wrapping_add(1);
        }
        self.handle_spreadsheet_deleted(path);
        if self.settings.last_open_page.as_deref() == Some(path.as_str()) {
            self.settings.last_open_page = None;
            self.persist_settings();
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
        self.capture_modal = None;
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
        self.palette.hits = crate::ui::palette::dedupe_hits(hits);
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

impl RainApp {
    /// Starts saving pending Page and Spreadsheet changes, then switches servers.
    pub(crate) fn start_remote_switch(
        &mut self,
        url: String,
        token: String,
        device_id: Option<String>,
    ) {
        if self.pending_leave.is_some() || self.quit_confirm.is_some() {
            return;
        }
        if self.spreadsheet.edit.kept_warning.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || !self.spreadsheet.edit.failed_edits.is_empty()
        {
            self.show_quit_confirm(
                crate::ui::quit_modal::QuitConfirmAction::Switch {
                    url,
                    token,
                    device_id,
                },
                Some("Some Spreadsheet edits could not be saved.".to_owned()),
            );
            return;
        }
        let page_busy = self
            .doc
            .as_ref()
            .is_some_and(|doc| doc.dirty || doc.save_in_flight);
        if !self.has_unsaved_sheet_edits() && !page_busy && self.persistence.is_idle() {
            self.apply_remote_switch(url, token, device_id);
            return;
        }
        self.begin_leave(crate::app::LeaveIntent::Switch {
            url,
            token,
            device_id,
        });
    }

    /// Switches to the new server after the old Page save finished, clearing old-vault UI state.
    pub(crate) fn apply_remote_switch(
        &mut self,
        url: String,
        token: String,
        device_id: Option<String>,
    ) {
        let (new_tx, new_rx) = mpsc::channel();
        self.msg_tx = new_tx;
        self.msg_rx = new_rx;
        self.client = rain_client::RainClient::new(&url, &token);
        self.connection.mode = ConnectionMode::Remote;
        self.connection.server_url = url.clone();
        self.connection.embedded_server = None;
        self.settings.connection_mode = ConnectionMode::Remote;
        self.settings.remote_url = Some(url);
        self.settings.remote_token = Some(token);
        self.settings.remote_device_id = device_id;
        self.persist_settings();

        self.pages.clear();
        self.spreadsheets.clear();
        self.folders.clear();
        self.doc = None;
        self.workspace_tabs.clear();
        self.split_pane = crate::tabs::SplitPaneState::default();
        self.split_request = self.split_request.wrapping_add(1);
        self.active_view = ActiveView::Home;
        *self.spreadsheet = crate::spreadsheet::SpreadsheetState::default();
        self.pending_sheet_target = None;
        self.pending_focus_block = None;
        self.delete_modal = None;
        self.move_modal = None;
        self.folder_modal = None;
        self.renaming_item = None;
        self.home.open_todos.clear();
        self.todos.items.clear();
        self.palette_open = false;
        self.palette.hits.clear();
        self.palette.indexing = false;
        self.palette.search_pending = false;
        self.palette.next_refresh = None;
        self.palette.selected = 0;
        self.palette.search_generation = self.palette.search_generation.wrapping_add(1);
        self.backlinks = crate::ui::backlinks::BacklinksState::default();
        self.pair_modal_open = false;
        self.pair_modal.status_msg = None;
        self.reset_file_transfer_for_switch();

        self.pages_list_next_request = 0;
        self.pages_list_applied_request = 0;
        self.pages_mutation_epoch = 0;
        self.spreadsheets_list_next_request = 0;
        self.spreadsheets_list_applied_request = 0;
        self.spreadsheets_mutation_epoch = 0;
        self.folders_list_next_request = 0;
        self.folders_list_applied_request = 0;

        self.start_ws_forwarder();
        self.refresh_pages();
        self.refresh_folders();
        self.refresh_spreadsheets();
        self.refresh_home_todos();
    }
}

impl RainApp {
    /// Queues the current settings snapshot for the background writer.
    pub(crate) fn persist_settings(&self) {
        self.persistence
            .save_settings(&self.settings_path, &self.settings);
    }

    /// Queues the current recent-items snapshot for the background writer.
    pub(crate) fn persist_recent(&self) {
        self.persistence
            .save_recent(&self.settings_path, &self.recent_items);
    }

    /// Waits until previously queued settings and recents writes have completed.
    pub fn flush_persistence(&self) {
        self.persistence.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use rain_core::{
        AppSettings, ConnectionMode, PagePath, PageRevision, PageSummary, SpreadsheetRevision,
        SpreadsheetSummary,
    };
    use rain_server::{RainServer, ServerConfig};
    use tempfile::TempDir;
    use tokio::runtime::Builder;

    fn make_app(tmp: &TempDir) -> RainApp {
        let rt = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        );
        let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
        cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        cfg.advertise_host = Some("127.0.0.1".into());
        cfg.seed_if_empty = false;
        cfg.enable_watcher = false;
        cfg.enable_calendar = false;
        let handle = rt.block_on(RainServer::start(cfg)).unwrap();
        let client = rain_client::RainClient::new(handle.base_url(), handle.local_token());
        let conn = crate::app::ConnectionInfo {
            mode: ConnectionMode::Local,
            server_url: handle.base_url().to_owned(),
            ws_connected: false,
            embedded_server: Some(handle),
        };
        RainApp::from_existing_client(
            rt,
            client,
            conn,
            AppSettings::default(),
            tmp.path().join(".rain/settings.json"),
        )
        .unwrap()
    }

    fn page(path: &str, title: &str, rev: u64) -> PageSummary {
        PageSummary {
            path: PagePath::new(path).unwrap(),
            title: title.to_owned(),
            rev: PageRevision::new(rev),
            updated_at: None,
            open_todos: 0,
            total_todos: 0,
        }
    }

    fn sheet(path: &str, rev: u64) -> SpreadsheetSummary {
        SpreadsheetSummary {
            path: SpreadsheetPath::new(path).unwrap(),
            rev: SpreadsheetRevision::new(rev),
            sheets: vec!["Sheet1".to_owned()],
            problem: None,
        }
    }

    #[test]
    fn out_of_order_and_pre_mutation_list_replies_keep_the_new_state() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app(&tmp);
        let old_sheet = sheet("Budget.sheet", 5);
        let new_sheet = sheet("Spending.sheet", 6);
        *app.spreadsheets = vec![old_sheet.clone()];
        app.active_view = ActiveView::Spreadsheet;
        app.spreadsheet.begin_open(old_sheet.path.clone());
        app.pinned_pages = vec!["Budget.sheet".to_owned()];
        app.settings.pinned_pages = app.pinned_pages.clone();
        *app.recent_items = vec!["Budget.sheet".to_owned()];

        // A list request started before the rename.
        let (old_request, old_epoch) = app.begin_spreadsheets_list_request();
        app.bump_spreadsheets_mutation();
        app.apply_spreadsheet_renamed(
            old_sheet.path.clone(),
            new_sheet.path.clone(),
            new_sheet.rev,
        );
        assert_eq!(app.spreadsheet.path.as_ref(), Some(&new_sheet.path));
        assert!(app.pinned_pages.iter().any(|p| p == "Spending.sheet"));

        // The old snapshot arrives late; it must not follow the sheet back or move pins.
        app.msg_tx
            .send(AppMsg::SpreadsheetsLoaded {
                request_id: old_request,
                mutation_epoch: old_epoch,
                list: vec![old_sheet.clone()],
            })
            .unwrap();
        app.drain_messages();
        assert_eq!(app.spreadsheet.path.as_ref(), Some(&new_sheet.path));
        assert!(app.pinned_pages.iter().any(|p| p == "Spending.sheet"));
        assert!(!app.pinned_pages.iter().any(|p| p == "Budget.sheet"));
        assert!(app.recent_items.iter().any(|p| p == "Spending.sheet"));

        // A reply older than the newest applied reply is dropped.
        let (first_request, first_epoch) = app.begin_spreadsheets_list_request();
        let (second_request, second_epoch) = app.begin_spreadsheets_list_request();
        let newest = vec![new_sheet.clone()];
        let older = vec![sheet("Stale.sheet", 9)];
        app.msg_tx
            .send(AppMsg::SpreadsheetsLoaded {
                request_id: second_request,
                mutation_epoch: second_epoch,
                list: newest.clone(),
            })
            .unwrap();
        app.msg_tx
            .send(AppMsg::SpreadsheetsLoaded {
                request_id: first_request,
                mutation_epoch: first_epoch,
                list: older,
            })
            .unwrap();
        app.drain_messages();
        assert_eq!(app.spreadsheets, newest);
    }

    #[test]
    fn pre_mutation_page_list_replies_do_not_follow_old_paths() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app(&tmp);
        let old_page = page("Old.md", "Note", 3);
        let new_page = page("New.md", "Note", 4);
        *app.pages = vec![old_page.clone()];
        app.active_view = ActiveView::Editor;
        app.doc = Some(crate::editor::model::EditorDoc::from_page(
            rain_core::Page {
                path: old_page.path.clone(),
                title: "Note".into(),
                rev: PageRevision::new(3),
                frontmatter: rain_core::Frontmatter::default(),
                blocks: Vec::new(),
            },
        ));
        app.pinned_pages = vec!["Old.md".to_owned()];
        *app.recent_items = vec!["Old.md".to_owned()];
        let (request, epoch) = app.begin_pages_list_request();
        app.bump_pages_mutation();
        app.remap_pins_exact("Old.md", "New.md");
        app.remap_recent_exact("Old.md", "New.md");
        if let Some(doc) = app.doc.as_mut() {
            doc.path = new_page.path.clone();
        }
        app.msg_tx
            .send(AppMsg::PagesLoaded {
                request_id: request,
                mutation_epoch: epoch,
                pages: vec![old_page],
            })
            .unwrap();
        app.drain_messages();
        assert!(app.pinned_pages.iter().any(|p| p == "New.md"));
        assert!(!app.pinned_pages.iter().any(|p| p == "Old.md"));
        assert_eq!(app.doc.as_ref().map(|d| d.path.as_str()), Some("New.md"));
    }

    #[test]
    fn absence_from_a_list_does_not_remove_pins_or_recents() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app(&tmp);
        *app.pages = vec![page("Keep.md", "Keep", 1)];
        app.pinned_pages = vec!["Keep.md".to_owned()];
        *app.recent_items = vec!["Keep.md".to_owned()];
        let (request, epoch) = app.begin_pages_list_request();
        app.msg_tx
            .send(AppMsg::PagesLoaded {
                request_id: request,
                mutation_epoch: epoch,
                pages: Vec::new(),
            })
            .unwrap();
        app.drain_messages();
        assert!(app.pinned_pages.iter().any(|p| p == "Keep.md"));
        assert!(app.recent_items.iter().any(|p| p == "Keep.md"));

        let kept_sheet = sheet("Keep.sheet", 2);
        *app.spreadsheets = vec![kept_sheet.clone()];
        app.active_view = ActiveView::Spreadsheet;
        app.spreadsheet.begin_open(kept_sheet.path.clone());
        app.pinned_pages.push("Keep.sheet".to_owned());
        app.recent_items.insert(0, "Keep.sheet".to_owned());
        let (request, epoch) = app.begin_spreadsheets_list_request();
        app.msg_tx
            .send(AppMsg::SpreadsheetsLoaded {
                request_id: request,
                mutation_epoch: epoch,
                list: Vec::new(),
            })
            .unwrap();
        app.drain_messages();
        assert!(app.pinned_pages.iter().any(|p| p == "Keep.sheet"));
        assert!(app.recent_items.iter().any(|p| p == "Keep.sheet"));
    }

    #[test]
    fn find_moved_requires_the_candidate_to_be_new() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app(&tmp);
        let fin = sheet("Fin/Budget.sheet", 42);
        let copy = sheet("Copy/Budget.sheet", 42);
        *app.spreadsheets = vec![fin.clone(), copy.clone()];
        app.active_view = ActiveView::Spreadsheet;
        app.spreadsheet.begin_open(fin.path.clone());
        app.pinned_pages = vec![fin.path.as_str().to_owned()];
        app.settings.pinned_pages = app.pinned_pages.clone();
        *app.recent_items = vec![fin.path.as_str().to_owned()];
        let (request, epoch) = app.begin_spreadsheets_list_request();
        app.msg_tx
            .send(AppMsg::SpreadsheetsLoaded {
                request_id: request,
                mutation_epoch: epoch,
                list: vec![copy.clone()],
            })
            .unwrap();
        app.drain_messages();
        assert_eq!(app.spreadsheet.path.as_ref(), Some(&fin.path));
        assert!(app.pinned_pages.iter().any(|p| p == "Fin/Budget.sheet"));
        assert!(!app.pinned_pages.iter().any(|p| p == "Copy/Budget.sheet"));
    }

    #[test]
    fn an_overview_ahead_of_its_event_does_not_hide_moved_rows() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app(&tmp);
        let path = SpreadsheetPath::new("Budget.sheet").unwrap();
        let (before, after) = (SpreadsheetRevision::new(10), SpreadsheetRevision::new(11));
        let range = |a1: &str| rain_core::CellRange::parse_a1(a1).unwrap();
        let row_inserted = rain_core::StructureChange {
            rows_or_columns_moved: vec!["Sheet1".to_owned()],
            moves: vec![rain_core::StructureMove::InsertRows {
                sheet: "Sheet1".to_owned(),
                row: 1,
                count: 1,
            }],
            ..Default::default()
        };

        app.spreadsheet.edit.set_events_connected(true);
        app.spreadsheet.edit.observe_rev_idle(&path, before, false);
        app.spreadsheet.clipboard.pending_copy = Some(crate::sheet_clipboard::PendingCopy {
            path: path.clone(),
            sheet: "Sheet1".to_owned(),
            range: range("A1:A2"),
            cut: false,
        });

        // The refreshed overview has the new row already; the event is still on its way.
        app.spreadsheet.edit.observe_rev_idle(&path, after, false);
        assert_eq!(app.sheet_base_rev(&path), Some(before));

        app.apply_sheet_revision(&path, after, &[], Some(&row_inserted));
        assert_eq!(app.sheet_base_rev(&path), Some(after));
        let copy = app.spreadsheet.clipboard.pending_copy.as_ref().unwrap();
        assert_eq!(copy.range, range("A2:A3"));

        // Events may have been missed while disconnected, so the overview counts again.
        app.spreadsheet.edit.set_events_connected(false);
        app.spreadsheet.edit.set_events_connected(true);
        let later = SpreadsheetRevision::new(15);
        app.spreadsheet.edit.observe_rev_idle(&path, later, false);
        assert_eq!(app.sheet_base_rev(&path), Some(later));
    }
}
