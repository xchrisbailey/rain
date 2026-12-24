//! Small persisted list of recently opened Vault Items kept beside settings.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct RecentFile {
    #[serde(default)]
    items: Vec<String>,
}

/// Path of the recent-items store that lives next to the client settings file.
#[must_use]
pub fn recent_store_path(settings_path: &Path) -> PathBuf {
    settings_path.with_file_name("recents.json")
}

/// Loads saved recent item paths, newest first.
#[must_use]
pub fn load_recent(settings_path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(recent_store_path(settings_path)) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<RecentFile>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in file.items {
        if !item.is_empty() && !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Persists recent item paths atomically-ish; failures are non-fatal to the UI.
pub fn save_recent(settings_path: &Path, items: &[String]) {
    let path = recent_store_path(settings_path);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = RecentFile {
        items: items.to_vec(),
    };
    if let Ok(json) = serde_json::to_vec_pretty(&file) {
        let _ = fs::write(path, json);
    }
}
