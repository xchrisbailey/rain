//! Platform config and vault path resolution.

use std::path::{Path, PathBuf};

use crate::config::AppSettings;

/// Returns the user's home directory from `HOME` (falling back to `.`).
#[must_use]
fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Returns the platform default configuration directory for Rain.
///
/// - macOS: `~/Library/Application Support/rain`
/// - Other Unix: `$XDG_CONFIG_HOME/rain` or `~/.config/rain`
#[must_use]
pub fn default_config_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("rain")
    } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg).join("rain")
    } else {
        home_dir().join(".config").join("rain")
    }
}

/// Returns the default path to `settings.json`.
#[must_use]
pub fn default_settings_path() -> PathBuf {
    default_config_dir().join("settings.json")
}

/// Returns the default vault directory (`~/Documents/Rain`).
#[must_use]
pub fn default_vault_dir() -> PathBuf {
    home_dir().join("Documents").join("Rain")
}

/// Resolves the active vault path using strict precedence:
/// `--vault` > `RAIN_VAULT` > `settings.vault_path` > `~/Documents/Rain`.
#[must_use]
pub fn resolve_vault_path(
    cli_override: Option<&Path>,
    env_override: Option<&str>,
    settings: &AppSettings,
) -> PathBuf {
    if let Some(p) = cli_override {
        return p.to_path_buf();
    }
    if let Some(env) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(env);
    }
    if let Some(ref saved) = settings.vault_path {
        return saved.clone();
    }
    default_vault_dir()
}

/// Convenience helper reading `RAIN_VAULT` and `settings.json` from the environment.
#[must_use]
pub fn resolve_vault_path_from_env(cli_override: Option<&Path>) -> PathBuf {
    let env_val = std::env::var("RAIN_VAULT").ok();
    let settings = AppSettings::load(&default_settings_path()).unwrap_or_default();
    resolve_vault_path(cli_override, env_val.as_deref(), &settings)
}
