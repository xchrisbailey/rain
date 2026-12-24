//! Persisted UI and connection settings stored outside the vault.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::vault::VaultError;

static SETTINGS_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Pending asynchronous settings/recent file saves keyed by destination path.
fn pending_saves() -> &'static (Mutex<HashMap<PathBuf, usize>>, Condvar) {
    static PENDING: OnceLock<(Mutex<HashMap<PathBuf, usize>>, Condvar)> = OnceLock::new();
    PENDING.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

/// Marks that an asynchronous save for `path` has been queued.
pub fn begin_pending_save(path: &Path) {
    let (lock, _) = pending_saves();
    let mut map = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *map.entry(path.to_path_buf()).or_insert(0) += 1;
}

/// Marks that a queued asynchronous save for `path` finished.
pub fn finish_pending_save(path: &Path) {
    let (lock, cv) = pending_saves();
    let mut map = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(count) = map.get_mut(path) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            map.remove(path);
        }
    }
    cv.notify_all();
}

/// Waits until all queued asynchronous saves for `path` have finished.
pub fn wait_for_pending_saves(path: &Path) {
    let (lock, cv) = pending_saves();
    let mut map = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while map.get(path).copied().unwrap_or(0) > 0 {
        map = cv
            .wait(map)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// Waits until every queued asynchronous settings/recents save has finished.
pub fn wait_for_all_pending_saves() {
    let (lock, cv) = pending_saves();
    let mut map = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !map.is_empty() {
        map = cv
            .wait(map)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// Color theme preference for the desktop client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow OS appearance.
    #[default]
    System,
    /// Warm paper light theme.
    Light,
    /// Crisp neutral dark theme.
    Dark,
}

/// Visual aesthetic preset for the desktop client, orthogonal to [`ThemeMode`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    /// Default studio / industrial warm paper and crisp dark theme.
    #[default]
    Atelier,
    /// Dreamy frosted glass over pastel sky/peach/lavender/mint orbs.
    Sunshower,
    /// Tactile frosted acrylic with glossy jelly accents and pillowy shadows.
    Cloudberry,
    /// Botanical conservatory glass over soft sage/honey/rose watercolor washes.
    Greenhouse,
}

impl ThemePreset {
    /// Ordered list of all built-in theme presets.
    pub const ALL: &'static [Self] = &[
        Self::Atelier,
        Self::Sunshower,
        Self::Cloudberry,
        Self::Greenhouse,
    ];

    /// Short compact label for sidebar chrome.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Atelier => "Atelier",
            Self::Sunshower => "Sunshower",
            Self::Cloudberry => "Cloudberry",
            Self::Greenhouse => "Greenhouse",
        }
    }

    /// Descriptive display name for menus and command palette entries.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Atelier => "Atelier (Studio)",
            Self::Sunshower => "Sunshower Glass",
            Self::Cloudberry => "Cloudberry Plush",
            Self::Greenhouse => "Prism Greenhouse",
        }
    }

    /// Advances to the next preset in [`Self::ALL`], wrapping around.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Atelier => Self::Sunshower,
            Self::Sunshower => Self::Cloudberry,
            Self::Cloudberry => Self::Greenhouse,
            Self::Greenhouse => Self::Atelier,
        }
    }
}

/// Server connection mode for `rain-app`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    /// Connect to local `rain serve` or auto-embed `RainServer` on `127.0.0.1`.
    #[default]
    Local,
    /// Connect to a paired remote `rain-server` over Tailscale or HTTP.
    Remote,
}

/// Persisted Rain client settings (`settings.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Optional explicit default vault directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_path: Option<PathBuf>,
    /// Selected color theme mode.
    pub theme: ThemeMode,
    /// Selected visual aesthetic preset.
    #[serde(default)]
    pub theme_preset: ThemePreset,
    /// Whether the left sidebar is open.
    pub sidebar_open: bool,
    /// Whether the right backlinks panel is open.
    pub backlinks_open: bool,
    /// Active server connection mode.
    pub connection_mode: ConnectionMode,
    /// Optional remote server URL when in remote mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// Optional remote bearer token when paired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_token: Option<String>,
    /// Optional paired device ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_device_id: Option<String>,
    /// Last opened vault-relative page path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_open_page: Option<String>,
    /// Collapsed sidebar folder paths persisted across launches.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed_folders: BTreeSet<String>,
    /// Vault-relative page paths pinned to the Home dashboard.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_pages: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            vault_path: None,
            theme: ThemeMode::System,
            theme_preset: ThemePreset::Atelier,
            sidebar_open: true,
            backlinks_open: false,
            connection_mode: ConnectionMode::Local,
            remote_url: None,
            remote_token: None,
            remote_device_id: None,
            last_open_page: None,
            collapsed_folders: BTreeSet::new(),
            pinned_pages: Vec::new(),
        }
    }
}

impl AppSettings {
    /// Loads settings from `path`, returning defaults when the file does not exist.
    pub fn load(path: &Path) -> Result<Self, VaultError> {
        wait_for_pending_saves(path);
        wait_for_all_pending_saves();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let parsed = serde_json::from_str(&raw)?;
        Ok(parsed)
    }

    /// Saves settings atomically to `path` with `0600` permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<(), VaultError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self)?;
        let seq = SETTINGS_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".settings-tmp-{}-{seq}", std::process::id());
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
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }
}
