//! Resolves whether CLI commands talk to a live `rain-server` or local `rain-core`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rain_client::RainClient;
use rain_core::{
    ActivitySource, AppSettings, Vault, default_settings_path, resolve_vault_path_from_env,
};
use rain_server::protocol::ServerDiscoveryInfo;

/// Active vault backend selected for a CLI invocation.
pub enum Backend {
    Remote(RainClient),
    Local(Vault),
}

/// Resolves the vault directory path from CLI flag, `RAIN_VAULT`, settings, or default.
pub fn resolve_vault_dir(cli_vault: Option<&Path>) -> PathBuf {
    resolve_vault_path_from_env(cli_vault)
}

/// Connects to an explicit/running `rain-server`, or falls back to direct local `rain-core`.
pub async fn resolve_backend(
    cli_vault: Option<&Path>,
    cli_server: Option<&str>,
    cli_token: Option<&str>,
) -> Result<Backend, String> {
    let vault_path = resolve_vault_dir(cli_vault);
    let env_server = std::env::var("RAIN_SERVER")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let explicit_server = cli_server.or(env_server.as_deref());

    if let Some(url) = explicit_server {
        let token = resolve_token(&vault_path, cli_token)?;
        return Ok(Backend::Remote(
            RainClient::new(url, token).with_source(ActivitySource::Cli),
        ));
    }

    if let Some(client) = try_discover_local_server(&vault_path, cli_token).await {
        return Ok(Backend::Remote(client));
    }

    let vault = Vault::open(&vault_path).map_err(|e| e.to_string())?;
    vault.set_activity_source(ActivitySource::Cli);
    Ok(Backend::Local(vault))
}

/// Requires a reachable `rain-server` (used by `rain pair`).
pub async fn require_remote_client(
    cli_vault: Option<&Path>,
    cli_server: Option<&str>,
    cli_token: Option<&str>,
) -> Result<RainClient, String> {
    let vault_path = resolve_vault_dir(cli_vault);
    let env_server = std::env::var("RAIN_SERVER")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let explicit_server = cli_server.or(env_server.as_deref());

    if let Some(url) = explicit_server {
        let token = resolve_token(&vault_path, cli_token)?;
        return Ok(RainClient::new(url, token).with_source(ActivitySource::Cli));
    }

    if let Some(client) = try_discover_local_server(&vault_path, cli_token).await {
        return Ok(client);
    }

    Err("no running rain-server found (start with `rain serve` or pass --server)".to_owned())
}

/// Tries to connect to a running server without falling back to opening `Vault`.
pub async fn try_remote_client(
    cli_vault: Option<&Path>,
    cli_server: Option<&str>,
    cli_token: Option<&str>,
) -> Result<Option<RainClient>, String> {
    let vault_path = resolve_vault_dir(cli_vault);
    let env_server = std::env::var("RAIN_SERVER")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let explicit_server = cli_server.or(env_server.as_deref());

    if let Some(url) = explicit_server {
        let token = resolve_token(&vault_path, cli_token)?;
        return Ok(Some(
            RainClient::new(url, token).with_source(ActivitySource::Cli),
        ));
    }

    Ok(try_discover_local_server(&vault_path, cli_token).await)
}

async fn try_discover_local_server(
    vault_path: &Path,
    cli_token: Option<&str>,
) -> Option<RainClient> {
    let discovery_path = vault_path.join(".rain").join("server.json");
    let raw = fs::read_to_string(discovery_path).ok()?;
    let info: ServerDiscoveryInfo = serde_json::from_str(&raw).ok()?;
    let token = resolve_token(vault_path, cli_token).ok()?;
    let client = RainClient::new(info.url, token).with_source(ActivitySource::Cli);
    tokio::time::timeout(Duration::from_millis(500), client.health())
        .await
        .ok()?
        .ok()?;
    Some(client)
}

fn resolve_token(vault_path: &Path, cli_token: Option<&str>) -> Result<String, String> {
    if let Some(tok) = cli_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(tok.to_owned());
    }
    if let Ok(env) = std::env::var("RAIN_TOKEN") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let local_token_path = vault_path.join(".rain").join("local.token");
    if let Ok(raw) = fs::read_to_string(local_token_path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    if let Ok(settings) = AppSettings::load(&default_settings_path())
        && let Some(tok) = settings
            .remote_token
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    {
        return Ok(tok);
    }
    Err("missing bearer token (pass --token, set RAIN_TOKEN, or run against a vault with .rain/local.token)".to_owned())
}
