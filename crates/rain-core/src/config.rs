//! Persisted UI and connection settings stored outside the vault.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::domain::{DomainError, PagePath};
use crate::vault::VaultError;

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

    /// Stable lowercase key used for theme preset controls and tests.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Atelier => "atelier",
            Self::Sunshower => "sunshower",
            Self::Cloudberry => "cloudberry",
            Self::Greenhouse => "greenhouse",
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

/// Prose font family preference for reading views and exports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProseFont {
    /// Follow the active theme's UI font family.
    #[default]
    Sans,
    /// Editorial serif face for long-form reading.
    Serif,
}

impl ProseFont {
    /// Ordered list of all prose font choices.
    pub const ALL: &'static [Self] = &[Self::Sans, Self::Serif];

    /// Stable lowercase key used for persistence and tests.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sans => "sans",
            Self::Serif => "serif",
        }
    }

    /// Human-readable label for settings controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sans => "Sans",
            Self::Serif => "Serif",
        }
    }
}

/// Prose text size preference for reading views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProseSize {
    /// Tighter reading scale for dense screens.
    Compact,
    /// Balanced default reading scale.
    #[default]
    Comfortable,
    /// Larger reading scale for relaxed reading.
    Large,
}

impl ProseSize {
    /// Ordered list of all prose size choices.
    pub const ALL: &'static [Self] = &[Self::Compact, Self::Comfortable, Self::Large];

    /// Stable lowercase key used for persistence and tests.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
            Self::Large => "large",
        }
    }

    /// Human-readable label for settings controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
            Self::Large => "Large",
        }
    }

    /// Multiplier applied to the editorial typography scale.
    #[must_use]
    pub const fn scale(self) -> f32 {
        match self {
            Self::Compact => 0.92,
            Self::Comfortable => 1.0,
            Self::Large => 1.12,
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

fn default_true() -> bool {
    true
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
    /// Preferred prose font family for reading views.
    #[serde(default)]
    pub prose_font: ProseFont,
    /// Preferred prose text size for reading views.
    #[serde(default)]
    pub prose_size: ProseSize,
    /// Whether the left sidebar is open.
    pub sidebar_open: bool,
    /// Persisted left sidebar width in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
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
    /// Most-recently-opened vault directories, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_vaults: Vec<PathBuf>,
    /// Optional default Inbox Page path (defaults to `Inbox.md` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_page: Option<String>,
    /// Whether Rain checks GitHub Releases for updates on launch.
    #[serde(default = "default_true")]
    pub check_for_updates: bool,
    /// Version tag the person dismissed from the update banner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_update_version: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            vault_path: None,
            theme: ThemeMode::System,
            theme_preset: ThemePreset::Atelier,
            prose_font: ProseFont::Sans,
            prose_size: ProseSize::Comfortable,
            sidebar_open: true,
            sidebar_width: None,
            backlinks_open: false,
            connection_mode: ConnectionMode::Local,
            remote_url: None,
            remote_token: None,
            remote_device_id: None,
            last_open_page: None,
            collapsed_folders: BTreeSet::new(),
            pinned_pages: Vec::new(),
            recent_vaults: Vec::new(),
            inbox_page: None,
            check_for_updates: true,
            dismissed_update_version: None,
        }
    }
}

impl AppSettings {
    /// Maximum number of recent vault directories remembered.
    pub const MAX_RECENT_VAULTS: usize = 8;

    /// Default Inbox Page path used when [`Self::inbox_page`] is unset.
    pub const DEFAULT_INBOX_PAGE: &'static str = "Inbox.md";

    /// Moves `path` to the front of the recent-vaults MRU list, deduplicating and capping it.
    pub fn record_recent_vault(&mut self, path: PathBuf) {
        self.recent_vaults.retain(|existing| existing != &path);
        self.recent_vaults.insert(0, path);
        self.recent_vaults.truncate(Self::MAX_RECENT_VAULTS);
    }

    /// Returns the validated default Inbox Page path, falling back to `Inbox.md`.
    pub fn inbox_page_path(&self) -> Result<PagePath, DomainError> {
        match self
            .inbox_page
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => PagePath::normalize_with_extension(raw),
            None => PagePath::normalize_with_extension(Self::DEFAULT_INBOX_PAGE),
        }
    }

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
        let _ = self.inbox_page_path()?;
        let json = serde_json::to_vec_pretty(self)?;
        crate::atomic::write_atomic(path, &json, ".settings-tmp", Some(0o600))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_vaults_dedupes_moves_to_front_and_caps() {
        let mut settings = AppSettings::default();
        for index in 0..10 {
            settings.record_recent_vault(PathBuf::from(format!("/vault-{index}")));
        }
        assert_eq!(settings.recent_vaults.len(), AppSettings::MAX_RECENT_VAULTS);
        assert_eq!(settings.recent_vaults[0], PathBuf::from("/vault-9"));
        assert_eq!(settings.recent_vaults[7], PathBuf::from("/vault-2"));

        settings.record_recent_vault(PathBuf::from("/vault-5"));
        assert_eq!(settings.recent_vaults.len(), AppSettings::MAX_RECENT_VAULTS);
        assert_eq!(settings.recent_vaults[0], PathBuf::from("/vault-5"));
        assert_eq!(
            settings
                .recent_vaults
                .iter()
                .filter(|path| path.as_path() == Path::new("/vault-5"))
                .count(),
            1
        );
        assert_eq!(settings.recent_vaults[1], PathBuf::from("/vault-9"));
    }

    #[test]
    fn inbox_page_validates_and_round_trips_atomically() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("settings.json");
        let mut settings = AppSettings {
            inbox_page: Some("Capture/Inbox".to_owned()),
            ..AppSettings::default()
        };
        settings.record_recent_vault(PathBuf::from("/vault-a"));
        settings.record_recent_vault(PathBuf::from("/vault-b"));
        settings.save(&path).unwrap();

        let loaded = AppSettings::load(&path).unwrap();
        assert_eq!(loaded.inbox_page, Some("Capture/Inbox".to_owned()));
        assert_eq!(
            loaded.inbox_page_path().unwrap().as_str(),
            "Capture/Inbox.md"
        );
        assert_eq!(
            loaded.recent_vaults,
            vec![PathBuf::from("/vault-b"), PathBuf::from("/vault-a")]
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let invalid = AppSettings {
            inbox_page: Some("../escape.md".to_owned()),
            ..AppSettings::default()
        };
        assert!(invalid.save(&tmp.path().join("bad.json")).is_err());
    }

    #[test]
    fn default_inbox_and_legacy_settings_deserialize() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("legacy.json");
        fs::write(
            &path,
            r#"{"theme":"dark","sidebar_open":false,"pinned_pages":["Inbox.md"]}"#,
        )
        .unwrap();
        let loaded = AppSettings::load(&path).unwrap();
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert!(!loaded.sidebar_open);
        assert_eq!(loaded.inbox_page, None);
        assert!(loaded.recent_vaults.is_empty());
        assert_eq!(loaded.inbox_page_path().unwrap().as_str(), "Inbox.md");
        assert!(loaded.check_for_updates);
        assert_eq!(loaded.dismissed_update_version, None);

        let dismissed = AppSettings {
            dismissed_update_version: Some("0.5.0".to_owned()),
            check_for_updates: false,
            ..AppSettings::default()
        };
        dismissed.save(&path).unwrap();
        let reloaded = AppSettings::load(&path).unwrap();
        assert!(!reloaded.check_for_updates);
        assert_eq!(reloaded.dismissed_update_version.as_deref(), Some("0.5.0"));

        // Older settings files without the update fields keep checking enabled.
        fs::write(&path, r#"{"theme":"light"}"#).unwrap();
        let legacy = AppSettings::load(&path).unwrap();
        assert!(legacy.check_for_updates);
        assert_eq!(legacy.dismissed_update_version, None);
        assert_eq!(legacy.prose_font, ProseFont::Sans);
        assert_eq!(legacy.prose_size, ProseSize::Comfortable);
    }

    #[test]
    fn prose_font_and_size_defaults_round_trip_and_scale() {
        assert_eq!(ProseFont::default(), ProseFont::Sans);
        assert_eq!(ProseSize::default(), ProseSize::Comfortable);
        assert_eq!(
            ProseFont::ALL
                .iter()
                .map(|f| f.as_str())
                .collect::<Vec<_>>(),
            vec!["sans", "serif"]
        );
        assert_eq!(
            ProseSize::ALL
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
            vec!["compact", "comfortable", "large"]
        );
        assert_eq!(ProseFont::Sans.label(), "Sans");
        assert_eq!(ProseFont::Serif.label(), "Serif");
        assert_eq!(ProseSize::Compact.label(), "Compact");
        assert_eq!(ProseSize::Comfortable.label(), "Comfortable");
        assert_eq!(ProseSize::Large.label(), "Large");
        assert!(ProseSize::Compact.scale() < ProseSize::Comfortable.scale());
        assert!(ProseSize::Comfortable.scale() < ProseSize::Large.scale());

        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("settings.json");
        let settings = AppSettings {
            prose_font: ProseFont::Serif,
            prose_size: ProseSize::Large,
            ..AppSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = AppSettings::load(&path).unwrap();
        assert_eq!(loaded.prose_font, ProseFont::Serif);
        assert_eq!(loaded.prose_size, ProseSize::Large);

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains(r#""prose_font": "serif""#), "{raw}");
        assert!(raw.contains(r#""prose_size": "large""#), "{raw}");
    }

    #[test]
    fn legacy_settings_without_typography_fields_use_editorial_defaults() {
        let legacy: AppSettings =
            serde_json::from_str(r#"{"theme":"dark","sidebar_open":false}"#).unwrap();
        assert_eq!(legacy.theme, ThemeMode::Dark);
        assert!(!legacy.sidebar_open);
        assert_eq!(legacy.prose_font, ProseFont::Sans);
        assert_eq!(legacy.prose_size, ProseSize::Comfortable);
    }
}
