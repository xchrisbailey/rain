//! Small persisted list of recently opened Vault Items kept beside settings.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use rain_core::config::wait_for_pending_saves;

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
    let path = recent_store_path(settings_path);
    wait_for_pending_saves(&path);
    let Ok(raw) = fs::read_to_string(path) else {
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

/// Persists recent item paths atomically with `0600` permissions on Unix.
pub fn save_recent(settings_path: &Path, items: &[String]) {
    let path = recent_store_path(settings_path);
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let Ok(json) = serde_json::to_vec_pretty(&RecentFile {
        items: items.to_vec(),
    }) else {
        return;
    };
    let _ = rain_core::atomic::write_atomic(&path, &json, ".recents-tmp", Some(0o600));
}
