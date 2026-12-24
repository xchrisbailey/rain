//! Small persisted list of recently opened Vault Items kept beside settings.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use rain_core::config::wait_for_pending_saves;

static RECENT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    let seq = RECENT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".recents-tmp-{}-{seq}", std::process::id());
    let tmp_path = path.parent().unwrap_or(Path::new(".")).join(tmp_name);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
}
