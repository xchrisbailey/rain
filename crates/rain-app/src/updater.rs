//! Pure GitHub Releases update checker for the desktop client.

use std::cmp::Ordering;
use std::fmt;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// GitHub Releases endpoint listing recent Rain releases, newest first.
pub const RELEASES_API_URL: &str =
    "https://api.github.com/repos/xchrisbailey/rain/releases?per_page=10";

/// Version baked into this build from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Apple Developer Team ID that packaged Rain builds must be signed with.
pub const EXPECTED_APPLE_TEAM_ID: &str = "5U2B7W5F39";

const GITHUB_REPO_PREFIX: &str = "/xchrisbailey/rain/";
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_CHUNK_BYTES: u64 = 256 * 1024;

/// Parsed semantic version (`major.minor.patch[-pre]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    /// Parses a semantic version, accepting an optional leading `v`.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        if stripped.is_empty() {
            return None;
        }

        // Build metadata is ignored for precedence and parsing.
        let without_build = stripped.split('+').next().unwrap_or(stripped);
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => {
                if pre.is_empty() || pre.split('.').any(|id| id.is_empty()) {
                    return None;
                }
                if !pre
                    .split('.')
                    .all(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
                {
                    return None;
                }
                (core, Some(pre.to_owned()))
            }
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parse_numeric(parts.next()?)?;
        let minor = parse_numeric(parts.next()?)?;
        let patch = parse_numeric(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn parse_numeric(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn cmp_prerelease(left: &Option<String>, right: &Option<String>) -> Ordering {
    match (left.as_deref(), right.as_deref()) {
        (None, None) => Ordering::Equal,
        // A stable release has higher precedence than any prerelease of the same core.
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut left_ids = a.split('.');
            let mut right_ids = b.split('.');
            loop {
                match (left_ids.next(), right_ids.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(x), Some(y)) => {
                        let x_num = x.bytes().all(|byte| byte.is_ascii_digit());
                        let y_num = y.bytes().all(|byte| byte.is_ascii_digit());
                        let ordering = match (x_num, y_num) {
                            (true, true) => cmp_numeric_ident(x, y),
                            // Numeric identifiers always have lower precedence than alphanumeric.
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            (false, false) => x.cmp(y),
                        };
                        if ordering != Ordering::Equal {
                            return ordering;
                        }
                    }
                }
            }
        }
    }
}

fn cmp_numeric_ident(left: &str, right: &str) -> Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| cmp_prerelease(&self.pre, &other.pre))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = self.pre.as_deref() {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// A newer GitHub release with validated `rain` URLs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub tag_name: String,
    pub release_url: String,
    pub dmg_url: Option<String>,
    /// Verified 64-character lowercase hex SHA-256 of the DMG, when provided directly.
    pub sha256: Option<String>,
    /// Validated GitHub asset URL to the DMG sidecar or `latest.json` checksum manifest.
    pub sha256_url: Option<String>,
    pub published_at: Option<String>,
    pub is_prerelease: bool,
}

/// Validates that `raw` is an HTTPS GitHub URL inside the `xchrisbailey/rain` repository.
fn is_allowed_github_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str() == Some("github.com")
        && url.path().starts_with(GITHUB_REPO_PREFIX)
}

/// Parses a GitHub Releases API response and returns the highest valid release newer than
/// `current_version`.
///
/// Drafts and releases whose URLs are not trusted `https://github.com/xchrisbailey/rain/`
/// URLs are rejected; malformed or untrusted candidate metadata returns an error.
pub fn parse_github_releases_json(
    raw_json: &str,
    current_version: &str,
) -> Result<Option<AvailableUpdate>, String> {
    let current = SemVer::parse(current_version)
        .ok_or_else(|| format!("invalid current version: {current_version}"))?;
    let releases: Vec<serde_json::Value> = serde_json::from_str(raw_json)
        .map_err(|error| format!("invalid releases JSON: {error}"))?;

    let mut best: Option<(SemVer, AvailableUpdate)> = None;
    for release in releases {
        if release
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(tag_name) = release
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        let Some(version) = SemVer::parse(tag_name) else {
            continue;
        };
        if version <= current {
            continue;
        }
        if best
            .as_ref()
            .is_some_and(|(existing, _)| version <= *existing)
        {
            continue;
        }

        let Some(release_url) = release.get("html_url").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !is_allowed_github_url(release_url) {
            return Err(format!(
                "untrusted release URL for {tag_name}: {release_url}"
            ));
        }

        let mut dmg_url: Option<String> = None;
        let mut dmg_name: Option<String> = None;
        let mut dmg_is_arm64 = false;
        let mut sidecars: Vec<(String, String)> = Vec::new();
        let mut latest_json_url: Option<String> = None;
        if let Some(assets) = release.get("assets").and_then(serde_json::Value::as_array) {
            for asset in assets {
                let Some(name) = asset.get("name").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let Some(url) = asset
                    .get("browser_download_url")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".dmg") {
                    if !is_allowed_github_url(url) {
                        return Err(format!("untrusted DMG URL for {tag_name}: {url}"));
                    }
                    let arm64 = lower.contains("arm64");
                    if dmg_url.is_none() || (arm64 && !dmg_is_arm64) {
                        dmg_url = Some(url.to_owned());
                        dmg_name = Some(name.to_owned());
                        dmg_is_arm64 = arm64;
                    }
                } else if lower.ends_with(".sha256") {
                    if !is_allowed_github_url(url) {
                        return Err(format!("untrusted checksum URL for {tag_name}: {url}"));
                    }
                    sidecars.push((name.to_owned(), url.to_owned()));
                } else if lower == "latest.json" {
                    if !is_allowed_github_url(url) {
                        return Err(format!("untrusted checksum URL for {tag_name}: {url}"));
                    }
                    latest_json_url = Some(url.to_owned());
                }
            }
        }

        let sha256_url = dmg_name
            .as_ref()
            .and_then(|name| {
                let expected_sidecar = format!("{name}.sha256");
                sidecars
                    .iter()
                    .find(|(sidecar, _)| sidecar.eq_ignore_ascii_case(&expected_sidecar))
                    .map(|(_, url)| url.clone())
            })
            .or(latest_json_url);

        let update = AvailableUpdate {
            version: version.to_string(),
            tag_name: tag_name.to_owned(),
            release_url: release_url.to_owned(),
            dmg_url,
            sha256: None,
            sha256_url,
            published_at: release
                .get("published_at")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            is_prerelease: release
                .get("prerelease")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        };
        best = Some((version, update));
    }

    Ok(best.map(|(_, update)| update))
}

/// Fetches `endpoint` and parses the latest available update for `current_version`.
pub async fn fetch_latest_update(
    endpoint: &str,
    current_version: &str,
) -> Result<Option<AvailableUpdate>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(format!("rain-app/{current_version}"))
        .build()
        .map_err(|error| format!("could not create HTTP client: {error}"))?;
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| format!("request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("GitHub returned {}", response.status()));
    }
    let body = response
        .text()
        .await
        .map_err(|error| format!("could not read response: {error}"))?;
    parse_github_releases_json(&body, current_version)
}

/// Validates and normalizes a 64-character hexadecimal SHA-256 digest.
fn normalize_sha256_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let preview: String = trimmed.chars().take(80).collect();
        return Err(format!("invalid SHA-256 digest: {preview}"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn hex_digest(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Computes the lowercase hex SHA-256 digest of `bytes`.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes).as_slice())
}

/// Streams `path` through SHA-256 and compares it against a 64-character hex digest.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let expected = normalize_sha256_hex(expected_hex)?;
    let mut file =
        File::open(path).map_err(|error| format!("could not open downloaded update: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("could not read downloaded update: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = hex_digest(hasher.finalize().as_slice());
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "Checksum mismatch: expected {expected}, got {actual}"
        ))
    }
}

/// Extracts a validated SHA-256 digest from a `latest.json` release manifest.
pub fn parse_latest_json_sha256(raw: &str, expected_version: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid latest.json: {error}"))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "latest.json is missing its version".to_owned())?;
    let normalize = |version: &str| version.trim().trim_start_matches(['v', 'V']).to_owned();
    if normalize(version) != normalize(expected_version) {
        return Err(format!(
            "latest.json version {version} does not match expected {expected_version}"
        ));
    }
    let digest = value
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            let platforms = value.get("platforms")?.as_object()?;
            ["darwin-aarch64", "darwin-arm64", "macos-arm64"]
                .into_iter()
                .find_map(|key| {
                    platforms
                        .get(key)
                        .and_then(|platform| platform.get("sha256"))
                        .and_then(serde_json::Value::as_str)
                })
        })
        .ok_or_else(|| "latest.json is missing a SHA-256 digest".to_owned())?;
    normalize_sha256_hex(digest)
}

/// Parses a `.dmg.sha256` sidecar (`<hex>  <file>`) and validates its digest.
pub fn parse_sha256_sidecar(raw: &str) -> Result<String, String> {
    let token = raw
        .split_whitespace()
        .next()
        .ok_or_else(|| "checksum sidecar is empty".to_owned())?;
    normalize_sha256_hex(token)
}

/// Progress phase of the verified DMG self-updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateInstallPhase {
    Idle,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    VerifyingChecksum,
    MountingAndVerifyingSignature,
    StagingBundle,
    ReadyToRelaunch {
        summary: String,
    },
    OpenedDmgFallback {
        dmg_path: PathBuf,
        message: String,
    },
    Failed(String),
}

impl UpdateInstallPhase {
    /// Whether the installer is actively working and the UI should show progress.
    #[must_use]
    pub fn is_in_progress(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. }
                | Self::VerifyingChecksum
                | Self::MountingAndVerifyingSignature
                | Self::StagingBundle
        )
    }

    /// Human-readable status line for the banner and Settings card.
    #[must_use]
    pub fn status_line(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::Downloading {
                downloaded_bytes,
                total_bytes,
            } => match total_bytes {
                Some(total) if *total > 0 => {
                    let percent = (*downloaded_bytes as f64 / *total as f64 * 100.0)
                        .round()
                        .clamp(0.0, 100.0) as u32;
                    format!("Downloading {percent}%...")
                }
                _ => format!("Downloading {}...", format_bytes(*downloaded_bytes)),
            },
            Self::VerifyingChecksum => "Verifying SHA-256...".to_owned(),
            Self::MountingAndVerifyingSignature => "Verifying Apple signature...".to_owned(),
            Self::StagingBundle => "Installing & restarting...".to_owned(),
            Self::ReadyToRelaunch { summary } => summary.clone(),
            Self::OpenedDmgFallback { message, .. } => message.clone(),
            Self::Failed(message) => message.clone(),
        }
    }

    /// Progress fraction for the progress bar, when determinate progress is known.
    #[must_use]
    pub fn progress_fraction(&self) -> Option<f32> {
        match self {
            Self::Downloading {
                downloaded_bytes,
                total_bytes: Some(total),
            } if *total > 0 => Some((*downloaded_bytes as f32 / *total as f32).clamp(0.0, 1.0)),
            Self::Downloading { .. } => Some(0.35),
            Self::VerifyingChecksum | Self::MountingAndVerifyingSignature | Self::StagingBundle => {
                Some(0.75)
            }
            Self::ReadyToRelaunch { .. } | Self::OpenedDmgFallback { .. } => Some(1.0),
            Self::Idle | Self::Failed(_) => None,
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let value = bytes as f64;
    if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Detects the enclosing `.app` bundle for an executable path.
///
/// Returns `Some("/Applications/Rain.app")` for
/// `/Applications/Rain.app/Contents/MacOS/rain-app`, and `None` for development binaries
/// such as `target/debug/rain-app`.
pub fn detect_running_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension()? != "app" {
        return None;
    }
    Some(app_dir.to_path_buf())
}

/// Extracts the Apple Team ID from `codesign -dv --verbose=4` output.
pub fn parse_codesign_team_id(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("TeamIdentifier=") {
            let value = value.trim();
            if !value.is_empty() && value != "not set" {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell_quote_path(path: &Path) -> String {
    shell_single_quote(&path.to_string_lossy())
}

/// Builds the detached POSIX shell helper that swaps the staged bundle and relaunches Rain.
///
/// Every path is single-quoted so spaces or shell metacharacters cannot break or inject.
pub fn build_swap_helper_script(
    pid: u32,
    staged_app: &Path,
    target_app: &Path,
    mount_point: &Path,
    temp_dir: &Path,
) -> String {
    let staged = shell_quote_path(staged_app);
    let target = shell_quote_path(target_app);
    let mount = shell_quote_path(mount_point);
    let temp = shell_quote_path(temp_dir);
    format!(
        "#!/bin/sh\n\
pid={pid}\n\
attempts=0\n\
while kill -0 \"$pid\" 2>/dev/null; do\n\
  if [ \"$attempts\" -ge 300 ]; then break; fi\n\
  sleep 0.1\n\
  attempts=$((attempts + 1))\n\
done\n\
target={target}\n\
staged={staged}\n\
old=\"${{target}}.rain-old\"\n\
rm -rf \"$old\"\n\
if ! mv \"$target\" \"$old\"; then\n\
  hdiutil detach -quiet {mount} >/dev/null 2>&1 || true\n\
  rm -rf {temp}\n\
  exit 1\n\
fi\n\
if ! mv \"$staged\" \"$target\"; then\n\
  mv \"$old\" \"$target\" >/dev/null 2>&1 || true\n\
  hdiutil detach -quiet {mount} >/dev/null 2>&1 || true\n\
  rm -rf {temp}\n\
  exit 1\n\
fi\n\
rm -rf \"$old\"\n\
hdiutil detach -quiet {mount} >/dev/null 2>&1 || true\n\
rm -rf {temp}\n\
open -n \"$target\"\n"
    )
}

fn validate_asset_url(raw: &str, allow_local_test_urls: bool) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw).map_err(|error| format!("invalid URL {raw}: {error}"))?;
    if allow_local_test_urls
        && matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        )
        && matches!(parsed.scheme(), "http" | "https")
        && parsed.username().is_empty()
        && parsed.password().is_none()
    {
        return Ok(parsed);
    }
    if is_allowed_github_url(raw) {
        Ok(parsed)
    } else {
        Err(format!("untrusted update URL: {raw}"))
    }
}

fn update_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(format!("rain-app/{CURRENT_VERSION}"))
        .build()
        .map_err(|error| format!("could not create HTTP client: {error}"))
}

fn unique_stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

fn unique_temp_dir(temp_root: Option<&Path>) -> Result<PathBuf, String> {
    let base = temp_root
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    fs::create_dir_all(&base)
        .map_err(|error| format!("could not create update temp directory: {error}"))?;
    let dir = base.join(format!(
        "rain-update-{}-{}",
        std::process::id(),
        unique_stamp()
    ));
    fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create update temp directory: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

fn fail_phase<F: Fn(UpdateInstallPhase)>(on_progress: &F, message: String) -> UpdateInstallPhase {
    let phase = UpdateInstallPhase::Failed(message);
    on_progress(phase.clone());
    phase
}

fn sanitize_version_for_filename(version: &str) -> String {
    version
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

async fn detach_mount_point(mount_point: &Path) {
    let _ = tokio::process::Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(mount_point)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

async fn cleanup_mounted_update(mount_point: &Path, temp_dir: &Path) {
    detach_mount_point(mount_point).await;
    let _ = fs::remove_dir_all(temp_dir);
}

/// Downloads, verifies, and (when running from a packaged `.app`) stages an update for relaunch.
///
/// The DMG is always verified against a 64-character SHA-256 digest before anything is mounted
/// or opened. Packaged builds additionally verify the Apple code signature, Team ID, and
/// Gatekeeper assessment before staging an atomic bundle swap.
#[allow(clippy::too_many_arguments)]
pub async fn download_and_stage_update(
    update: AvailableUpdate,
    allow_local_test_urls: bool,
    running_bundle: Option<PathBuf>,
    skip_os_install: bool,
    suppress_open: bool,
    temp_root: Option<PathBuf>,
    on_progress: impl Fn(UpdateInstallPhase) + Send + Sync + 'static,
) -> UpdateInstallPhase {
    let client = match update_http_client() {
        Ok(client) => client,
        Err(message) => return fail_phase(&on_progress, message),
    };

    let expected_sha = if let Some(inline) = update.sha256.as_deref() {
        match normalize_sha256_hex(inline) {
            Ok(digest) => digest,
            Err(message) => return fail_phase(&on_progress, message),
        }
    } else if let Some(raw_url) = update.sha256_url.as_deref() {
        let checksum_url = match validate_asset_url(raw_url, allow_local_test_urls) {
            Ok(url) => url,
            Err(message) => return fail_phase(&on_progress, message),
        };
        let is_json = checksum_url.path().to_ascii_lowercase().ends_with(".json");
        let response = match client
            .get(checksum_url)
            .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
            .timeout(Duration::from_secs(30))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return fail_phase(&on_progress, format!("could not fetch checksum: {error}"));
            }
        };
        if !response.status().is_success() {
            return fail_phase(
                &on_progress,
                format!("checksum download returned {}", response.status()),
            );
        }
        let body = match response.text().await {
            Ok(body) => body,
            Err(error) => {
                return fail_phase(
                    &on_progress,
                    format!("could not read checksum response: {error}"),
                );
            }
        };
        if body.len() > 64 * 1024 {
            return fail_phase(&on_progress, "checksum response is too large".to_owned());
        }
        let parsed = if is_json || body.trim_start().starts_with('{') {
            parse_latest_json_sha256(&body, &update.version)
        } else {
            parse_sha256_sidecar(&body)
        };
        match parsed {
            Ok(digest) => digest,
            Err(message) => return fail_phase(&on_progress, message),
        }
    } else {
        return fail_phase(
            &on_progress,
            "No SHA-256 checksum is available for this update".to_owned(),
        );
    };

    let Some(dmg_raw) = update.dmg_url.as_deref() else {
        return fail_phase(
            &on_progress,
            "No DMG download is available for this update".to_owned(),
        );
    };
    let dmg_url = match validate_asset_url(dmg_raw, allow_local_test_urls) {
        Ok(url) => url,
        Err(message) => return fail_phase(&on_progress, message),
    };

    let temp_dir = match unique_temp_dir(temp_root.as_deref()) {
        Ok(dir) => dir,
        Err(message) => return fail_phase(&on_progress, message),
    };
    let dmg_name = format!(
        "Rain-{}.dmg",
        sanitize_version_for_filename(&update.version)
    );
    let dmg_path = temp_dir.join(&dmg_name);

    let mut response = match client
        .get(dmg_url)
        .timeout(Duration::from_secs(600))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let _ = fs::remove_dir_all(&temp_dir);
            return fail_phase(&on_progress, format!("download failed: {error}"));
        }
    };
    if !response.status().is_success() {
        let _ = fs::remove_dir_all(&temp_dir);
        return fail_phase(
            &on_progress,
            format!("download returned {}", response.status()),
        );
    }
    let total_bytes = response.content_length();
    if let Some(total) = total_bytes
        && total > MAX_DOWNLOAD_BYTES
    {
        let _ = fs::remove_dir_all(&temp_dir);
        return fail_phase(
            &on_progress,
            "download exceeds the maximum update size (512 MB)".to_owned(),
        );
    }

    let mut file = match File::create(&dmg_path) {
        Ok(file) => file,
        Err(error) => {
            let _ = fs::remove_dir_all(&temp_dir);
            return fail_phase(
                &on_progress,
                format!("could not create update download: {error}"),
            );
        }
    };

    on_progress(UpdateInstallPhase::Downloading {
        downloaded_bytes: 0,
        total_bytes,
    });
    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;
    let mut last_percent: u64 = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > MAX_DOWNLOAD_BYTES {
                    drop(file);
                    let _ = fs::remove_dir_all(&temp_dir);
                    return fail_phase(
                        &on_progress,
                        "download exceeds the maximum update size (512 MB)".to_owned(),
                    );
                }
                if let Err(error) = file.write_all(&chunk) {
                    drop(file);
                    let _ = fs::remove_dir_all(&temp_dir);
                    return fail_phase(
                        &on_progress,
                        format!("could not write update download: {error}"),
                    );
                }
                let percent = total_bytes
                    .filter(|total| *total > 0)
                    .map(|total| downloaded * 100 / total)
                    .unwrap_or(0);
                let should_report = last_reported == 0
                    || downloaded.saturating_sub(last_reported) >= PROGRESS_CHUNK_BYTES
                    || (total_bytes.is_some() && percent >= last_percent + 2);
                if should_report {
                    last_reported = downloaded;
                    last_percent = percent;
                    on_progress(UpdateInstallPhase::Downloading {
                        downloaded_bytes: downloaded,
                        total_bytes,
                    });
                }
            }
            Ok(None) => break,
            Err(error) => {
                drop(file);
                let _ = fs::remove_dir_all(&temp_dir);
                return fail_phase(&on_progress, format!("download failed: {error}"));
            }
        }
    }
    let _ = file.flush();
    drop(file);

    on_progress(UpdateInstallPhase::VerifyingChecksum);
    if let Err(message) = verify_file_sha256(&dmg_path, &expected_sha) {
        let _ = fs::remove_dir_all(&temp_dir);
        return fail_phase(&on_progress, message);
    }

    if skip_os_install {
        let phase = UpdateInstallPhase::ReadyToRelaunch {
            summary: format!("Rain v{} verified — ready to install", update.version),
        };
        on_progress(phase.clone());
        return phase;
    }

    let Some(target_app) = running_bundle else {
        if !suppress_open && cfg!(target_os = "macos") {
            let _ = std::process::Command::new("open")
                .arg(&dmg_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        let phase = UpdateInstallPhase::OpenedDmgFallback {
            dmg_path,
            message: "Verified update downloaded — drag Rain.app to Applications".to_owned(),
        };
        on_progress(phase.clone());
        return phase;
    };

    on_progress(UpdateInstallPhase::MountingAndVerifyingSignature);
    let mount_point = temp_dir.join("mnt");
    if let Err(error) = fs::create_dir_all(&mount_point) {
        let _ = fs::remove_dir_all(&temp_dir);
        return fail_phase(
            &on_progress,
            format!("could not create mount point: {error}"),
        );
    }
    let attach = tokio::process::Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-quiet", "-mountpoint"])
        .arg(&mount_point)
        .arg(&dmg_path)
        .stdin(Stdio::null())
        .output()
        .await;
    match attach {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                if detail.is_empty() {
                    "could not mount update DMG".to_owned()
                } else {
                    format!("could not mount update DMG: {detail}")
                },
            );
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&temp_dir);
            return fail_phase(&on_progress, format!("could not run hdiutil: {error}"));
        }
    }

    let mounted_app = mount_point.join("Rain.app");
    if !mounted_app.is_dir() {
        cleanup_mounted_update(&mount_point, &temp_dir).await;
        return fail_phase(
            &on_progress,
            "update DMG does not contain Rain.app".to_owned(),
        );
    }

    let verify = tokio::process::Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&mounted_app)
        .stdin(Stdio::null())
        .output()
        .await;
    match verify {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                if detail.is_empty() {
                    "update failed Apple code signature verification".to_owned()
                } else {
                    format!("update failed Apple code signature verification: {detail}")
                },
            );
        }
        Err(error) => {
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(&on_progress, format!("could not run codesign: {error}"));
        }
    }

    let details = tokio::process::Command::new("codesign")
        .args(["-dv", "--verbose=4"])
        .arg(&mounted_app)
        .stdin(Stdio::null())
        .output()
        .await;
    match details {
        Ok(output) if output.status.success() => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            match parse_codesign_team_id(&combined) {
                Some(team_id) if team_id == EXPECTED_APPLE_TEAM_ID => {}
                Some(team_id) => {
                    cleanup_mounted_update(&mount_point, &temp_dir).await;
                    return fail_phase(
                        &on_progress,
                        format!(
                            "Apple Team ID mismatch: expected {EXPECTED_APPLE_TEAM_ID}, got {team_id}"
                        ),
                    );
                }
                None => {
                    cleanup_mounted_update(&mount_point, &temp_dir).await;
                    return fail_phase(
                        &on_progress,
                        "could not read Apple Team ID from update signature".to_owned(),
                    );
                }
            }
        }
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                if detail.is_empty() {
                    "could not read update code signature".to_owned()
                } else {
                    format!("could not read update code signature: {detail}")
                },
            );
        }
        Err(error) => {
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(&on_progress, format!("could not run codesign: {error}"));
        }
    }

    let gatekeeper = tokio::process::Command::new("spctl")
        .args(["-a", "-t", "exec", "-vv"])
        .arg(&mounted_app)
        .stdin(Stdio::null())
        .output()
        .await;
    match gatekeeper {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                if detail.is_empty() {
                    "update failed Gatekeeper verification".to_owned()
                } else {
                    format!("update failed Gatekeeper verification: {detail}")
                },
            );
        }
        Err(error) => {
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(&on_progress, format!("could not run spctl: {error}"));
        }
    }

    on_progress(UpdateInstallPhase::StagingBundle);
    let stamp = unique_stamp();
    let parent_dir = target_app
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| temp_dir.clone());
    let candidate = parent_dir.join(format!(
        ".rain-update-staging-{}-{stamp}",
        std::process::id()
    ));
    let staging_dir = if fs::create_dir_all(&candidate).is_ok() {
        candidate
    } else {
        let fallback = temp_dir.join("staging");
        if let Err(error) = fs::create_dir_all(&fallback) {
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                format!("could not create staging folder: {error}"),
            );
        }
        fallback
    };
    let staged_app = staging_dir.join("Rain.app");
    let ditto = tokio::process::Command::new("ditto")
        .arg(&mounted_app)
        .arg(&staged_app)
        .stdin(Stdio::null())
        .output()
        .await;
    match ditto {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let _ = fs::remove_dir_all(&staging_dir);
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(
                &on_progress,
                if detail.is_empty() {
                    "could not stage the verified update".to_owned()
                } else {
                    format!("could not stage the verified update: {detail}")
                },
            );
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_dir);
            cleanup_mounted_update(&mount_point, &temp_dir).await;
            return fail_phase(&on_progress, format!("could not run ditto: {error}"));
        }
    }

    let script = build_swap_helper_script(
        std::process::id(),
        &staged_app,
        &target_app,
        &mount_point,
        &temp_dir,
    );
    let script_path = temp_dir.join("swap.sh");
    if let Err(error) = fs::write(&script_path, script) {
        let _ = fs::remove_dir_all(&staging_dir);
        cleanup_mounted_update(&mount_point, &temp_dir).await;
        return fail_phase(
            &on_progress,
            format!("could not write update installer script: {error}"),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700));
    }

    let spawn = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(error) = spawn {
        let _ = fs::remove_dir_all(&staging_dir);
        cleanup_mounted_update(&mount_point, &temp_dir).await;
        return fail_phase(
            &on_progress,
            format!("could not start update installer: {error}"),
        );
    }

    let phase = UpdateInstallPhase::ReadyToRelaunch {
        summary: format!("Rain v{} verified — restarting…", update.version),
    };
    on_progress(phase.clone());
    phase
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_and_orders_by_precedence() {
        let stable = SemVer::parse("0.5.0").unwrap();
        let older = SemVer::parse("0.4.0").unwrap();
        let beta = SemVer::parse("v0.5.0-beta.1").unwrap();
        let rc = SemVer::parse("0.5.0-rc.1").unwrap();
        let ten = SemVer::parse("v0.10.0").unwrap();
        let nine = SemVer::parse("v0.9.0").unwrap();

        assert_eq!(stable.pre, None);
        assert_eq!(beta.pre.as_deref(), Some("beta.1"));
        assert!(older < stable);
        assert!(beta < stable);
        assert!(beta < rc);
        assert!(rc < stable);
        assert!(nine < ten);
        assert_eq!(SemVer::parse("v0.5.0").unwrap(), stable);
        assert_eq!(SemVer::parse("0.5"), None);
        assert!(SemVer::parse("0.5.0-").is_none());
    }

    #[test]
    fn parse_releases_skips_drafts_picks_highest_and_prefers_arm64_dmg() {
        let json = r#"[
            {
                "tag_name": "v0.5.0",
                "draft": false,
                "prerelease": false,
                "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.5.0",
                "published_at": "2026-01-02T00:00:00Z",
                "assets": [
                    { "name": "Rain-0.5.0-x64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.5.0/Rain-0.5.0-x64.dmg" },
                    { "name": "Rain-0.5.0-arm64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.5.0/Rain-0.5.0-arm64.dmg" }
                ]
            },
            {
                "tag_name": "v0.6.0",
                "draft": true,
                "prerelease": true,
                "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.6.0",
                "assets": []
            },
            {
                "tag_name": "v0.4.0",
                "draft": false,
                "prerelease": false,
                "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.4.0",
                "assets": []
            }
        ]"#;

        let update = parse_github_releases_json(json, "0.3.0")
            .unwrap()
            .expect("newer release");
        assert_eq!(update.version, "0.5.0");
        assert_eq!(update.tag_name, "v0.5.0");
        assert_eq!(
            update.release_url,
            "https://github.com/xchrisbailey/rain/releases/tag/v0.5.0"
        );
        assert_eq!(
            update.dmg_url.as_deref(),
            Some(
                "https://github.com/xchrisbailey/rain/releases/download/v0.5.0/Rain-0.5.0-arm64.dmg"
            )
        );
        assert_eq!(update.published_at.as_deref(), Some("2026-01-02T00:00:00Z"));
        assert!(!update.is_prerelease);

        assert_eq!(parse_github_releases_json(json, "0.5.0").unwrap(), None);
        assert_eq!(parse_github_releases_json(json, "0.6.0").unwrap(), None);
    }

    #[test]
    fn parse_releases_rejects_spoofed_and_non_https_urls() {
        let spoofed_release = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://evil.example/rain/releases/tag/v0.9.0",
            "assets": []
        }]"#;
        assert!(parse_github_releases_json(spoofed_release, "0.3.0").is_err());

        let spoofed_dmg = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0",
            "assets": [
                { "name": "Rain-0.9.0-arm64.dmg", "browser_download_url": "https://evil.example/Rain.dmg" }
            ]
        }]"#;
        assert!(parse_github_releases_json(spoofed_dmg, "0.3.0").is_err());

        let http_dmg = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0",
            "assets": [
                { "name": "Rain-0.9.0-arm64.dmg", "browser_download_url": "http://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg" }
            ]
        }]"#;
        assert!(parse_github_releases_json(http_dmg, "0.3.0").is_err());

        let foreign_repo = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/someone-else/rain/releases/tag/v0.9.0",
            "assets": []
        }]"#;
        assert!(parse_github_releases_json(foreign_repo, "0.3.0").is_err());
    }

    #[test]
    fn parse_releases_reports_invalid_json() {
        assert!(parse_github_releases_json("not json", "0.3.0").is_err());
        assert!(parse_github_releases_json("[]", "nope").is_err());
    }

    #[test]
    fn sha256_helpers_detect_tampering() {
        assert_eq!(
            compute_sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Rain.dmg");
        let payload = b"rain update payload bytes";
        std::fs::write(&path, payload).unwrap();
        let digest = compute_sha256_hex(payload);
        verify_file_sha256(&path, &digest).unwrap();
        verify_file_sha256(&path, &digest.to_ascii_uppercase()).unwrap();

        let mut tampered = payload.to_vec();
        tampered[0] ^= 0x01;
        std::fs::write(&path, tampered).unwrap();
        let error = verify_file_sha256(&path, &digest).unwrap_err();
        assert!(error.starts_with("Checksum mismatch"), "{error}");
        assert!(verify_file_sha256(&path, "not-a-digest").is_err());
    }

    #[test]
    fn checksum_parsers_validate_manifest_version_and_hex() {
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sidecar = format!("{digest}  Rain-0.6.0-arm64.dmg\n");
        assert_eq!(parse_sha256_sidecar(&sidecar).unwrap(), digest);
        assert_eq!(parse_sha256_sidecar(digest).unwrap(), digest);
        assert!(parse_sha256_sidecar("abc123 Rain.dmg").is_err());
        assert!(parse_sha256_sidecar("").is_err());
        let non_hex = format!("{}  Rain.dmg", "z".repeat(64));
        assert!(parse_sha256_sidecar(&non_hex).is_err());

        let manifest = format!(r#"{{"version": "0.6.0", "sha256": "{digest}"}}"#);
        assert_eq!(
            parse_latest_json_sha256(&manifest, "v0.6.0").unwrap(),
            digest
        );
        let platform_manifest = format!(
            r#"{{"version": "0.6.0", "platforms": {{"darwin-aarch64": {{"sha256": "{digest}"}}}}}}"#
        );
        assert_eq!(
            parse_latest_json_sha256(&platform_manifest, "0.6.0").unwrap(),
            digest
        );
        assert!(parse_latest_json_sha256(&manifest, "0.7.0").is_err());
        assert!(parse_latest_json_sha256("not json", "0.6.0").is_err());
        let missing = r#"{"version": "0.6.0"}"#;
        assert!(parse_latest_json_sha256(missing, "0.6.0").is_err());
    }

    #[test]
    fn parse_releases_extracts_checksum_asset_urls() {
        let sidecar_json = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0",
            "assets": [
                { "name": "Rain-0.9.0-arm64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg" },
                { "name": "Rain-0.9.0-arm64.dmg.sha256", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg.sha256" }
            ]
        }]"#;
        let update = parse_github_releases_json(sidecar_json, "0.3.0")
            .unwrap()
            .unwrap();
        assert_eq!(
            update.sha256_url.as_deref(),
            Some(
                "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg.sha256"
            )
        );
        assert!(update.sha256.is_none());

        let latest_json = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0",
            "assets": [
                { "name": "Rain-0.9.0-arm64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg" },
                { "name": "latest.json", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/latest.json" }
            ]
        }]"#;
        let update = parse_github_releases_json(latest_json, "0.3.0")
            .unwrap()
            .unwrap();
        assert_eq!(
            update.sha256_url.as_deref(),
            Some("https://github.com/xchrisbailey/rain/releases/download/v0.9.0/latest.json")
        );

        let untrusted_checksum = r#"[{
            "tag_name": "v0.9.0",
            "draft": false,
            "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0",
            "assets": [
                { "name": "Rain-0.9.0-arm64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg" },
                { "name": "Rain-0.9.0-arm64.dmg.sha256", "browser_download_url": "https://evil.example/Rain.sha256" }
            ]
        }]"#;
        assert!(parse_github_releases_json(untrusted_checksum, "0.3.0").is_err());
    }

    #[test]
    fn detect_running_bundle_and_codesign_team_id() {
        assert_eq!(
            detect_running_app_bundle(Path::new("/Applications/Rain.app/Contents/MacOS/rain-app")),
            Some(PathBuf::from("/Applications/Rain.app"))
        );
        assert_eq!(
            detect_running_app_bundle(Path::new("/Users/dev/rain/target/debug/rain-app")),
            None
        );
        assert_eq!(
            detect_running_app_bundle(Path::new("/Applications/Rain.app/Contents/rain-app")),
            None
        );
        assert_eq!(
            detect_running_app_bundle(Path::new("/Applications/Rain/Contents/MacOS/rain-app")),
            None
        );

        let output = "Executable=/Applications/Rain.app/Contents/MacOS/rain-app\nIdentifier=com.xchrisbailey.rain\nTeamIdentifier=5U2B7W5F39\nAuthority=Developer ID Application: Rain\n";
        assert_eq!(
            parse_codesign_team_id(output).as_deref(),
            Some("5U2B7W5F39")
        );
        assert_eq!(parse_codesign_team_id("TeamIdentifier=not set"), None);
        assert_eq!(parse_codesign_team_id("Identifier=foo"), None);
    }

    #[test]
    fn swap_helper_script_quotes_paths_and_includes_rollback_and_relaunch() {
        let script = build_swap_helper_script(
            4242,
            Path::new("/Users/me/Rain's Staging/Rain.app"),
            Path::new("/Applications/Rain's Rain.app"),
            Path::new("/tmp/rain mount"),
            Path::new("/tmp/rain temp"),
        );
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("pid=4242"));
        assert!(script.contains("kill -0 \"$pid\""));
        assert!(script.contains("sleep 0.1"));
        assert!(script.contains("'/Applications/Rain'\\''s Rain.app'"));
        assert!(script.contains("'/Users/me/Rain'\\''s Staging/Rain.app'"));
        assert!(script.contains("'/tmp/rain mount'"));
        assert!(script.contains("'/tmp/rain temp'"));
        assert!(script.contains(".rain-old"));
        assert!(script.contains("mv \"$target\" \"$old\""));
        assert!(script.contains("mv \"$staged\" \"$target\""));
        assert!(script.contains("mv \"$old\" \"$target\""));
        assert!(script.contains("hdiutil detach -quiet"));
        assert!(script.contains("open -n \"$target\""));
        assert!(script.trim_end().ends_with("open -n \"$target\""));
    }

    fn start_mock_update_server(
        checksum_body: String,
        dmg_body: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut request_line = String::new();
                {
                    let mut reader = BufReader::new(&mut stream);
                    let _ = reader.read_line(&mut request_line);
                    let mut header = String::new();
                    loop {
                        header.clear();
                        if reader.read_line(&mut header).is_err()
                            || header == "\r\n"
                            || header == "\n"
                            || header.is_empty()
                        {
                            break;
                        }
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                let (content_type, body): (&str, &[u8]) = if path.ends_with(".sha256") {
                    ("text/plain", checksum_body.as_bytes())
                } else if path.ends_with(".json") {
                    ("application/json", checksum_body.as_bytes())
                } else {
                    ("application/octet-stream", dmg_body.as_slice())
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn download_and_stage_verifies_checksum_and_reports_phases() {
        let dmg = vec![0x5au8; 600 * 1024];
        let digest = compute_sha256_hex(&dmg);
        let (base, server) =
            start_mock_update_server(format!("{digest}  Rain-0.9.0-arm64.dmg\n"), dmg.clone());
        let temp_root = tempfile::tempdir().unwrap();
        let update = AvailableUpdate {
            version: "0.9.0".to_owned(),
            tag_name: "v0.9.0".to_owned(),
            release_url: "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0".to_owned(),
            dmg_url: Some(format!("{base}/Rain-0.9.0-arm64.dmg")),
            sha256: None,
            sha256_url: Some(format!("{base}/Rain-0.9.0-arm64.dmg.sha256")),
            published_at: None,
            is_prerelease: false,
        };
        let phases = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&phases);
        let final_phase = download_and_stage_update(
            update,
            true,
            None,
            true,
            true,
            Some(temp_root.path().to_path_buf()),
            move |phase| recorded.lock().unwrap().push(phase),
        )
        .await;
        server.join().unwrap();
        assert!(
            matches!(final_phase, UpdateInstallPhase::ReadyToRelaunch { .. }),
            "{final_phase:?}"
        );
        let phases = phases.lock().unwrap();
        assert!(
            phases
                .iter()
                .filter(|phase| matches!(phase, UpdateInstallPhase::Downloading { .. }))
                .count()
                >= 2,
            "expected multiple download progress updates: {phases:?}"
        );
        assert!(phases.contains(&UpdateInstallPhase::VerifyingChecksum));
    }

    #[tokio::test]
    async fn download_and_stage_rejects_tampered_dmg_and_cleans_temp_dir() {
        let dmg = b"tampered dmg bytes".to_vec();
        let wrong_digest = compute_sha256_hex(b"different bytes");
        let (base, server) =
            start_mock_update_server(format!("{wrong_digest}  Rain-0.9.0-arm64.dmg\n"), dmg);
        let temp_root = tempfile::tempdir().unwrap();
        let update = AvailableUpdate {
            version: "0.9.0".to_owned(),
            tag_name: "v0.9.0".to_owned(),
            release_url: "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0".to_owned(),
            dmg_url: Some(format!("{base}/Rain-0.9.0-arm64.dmg")),
            sha256: None,
            sha256_url: Some(format!("{base}/Rain-0.9.0-arm64.dmg.sha256")),
            published_at: None,
            is_prerelease: false,
        };
        let final_phase = download_and_stage_update(
            update,
            true,
            None,
            true,
            true,
            Some(temp_root.path().to_path_buf()),
            |_| {},
        )
        .await;
        server.join().unwrap();
        match final_phase {
            UpdateInstallPhase::Failed(message) => {
                assert!(message.starts_with("Checksum mismatch"), "{message}");
            }
            other => panic!("expected checksum failure, got {other:?}"),
        }
        assert_eq!(std::fs::read_dir(temp_root.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn download_and_stage_requires_a_checksum_source() {
        let update = AvailableUpdate {
            version: "0.9.0".to_owned(),
            tag_name: "v0.9.0".to_owned(),
            release_url: "https://github.com/xchrisbailey/rain/releases/tag/v0.9.0".to_owned(),
            dmg_url: Some("https://github.com/xchrisbailey/rain/releases/download/v0.9.0/Rain-0.9.0-arm64.dmg".to_owned()),
            sha256: None,
            sha256_url: None,
            published_at: None,
            is_prerelease: false,
        };
        let phase = download_and_stage_update(update, false, None, true, true, None, |_| {}).await;
        match phase {
            UpdateInstallPhase::Failed(message) => {
                assert!(message.contains("SHA-256"), "{message}");
            }
            other => panic!("expected missing checksum failure, got {other:?}"),
        }
    }
}
