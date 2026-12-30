//! Pure GitHub Releases update checker for the desktop client.

use std::cmp::Ordering;
use std::fmt;
use std::time::Duration;

/// GitHub Releases endpoint listing recent Rain releases, newest first.
pub const RELEASES_API_URL: &str =
    "https://api.github.com/repos/xchrisbailey/rain/releases?per_page=10";

/// Version baked into this build from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const GITHUB_REPO_PREFIX: &str = "/xchrisbailey/rain/";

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
        let mut dmg_is_arm64 = false;
        if let Some(assets) = release.get("assets").and_then(serde_json::Value::as_array) {
            for asset in assets {
                let Some(name) = asset.get("name").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if !name.to_ascii_lowercase().ends_with(".dmg") {
                    continue;
                }
                let Some(url) = asset
                    .get("browser_download_url")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                if !is_allowed_github_url(url) {
                    return Err(format!("untrusted DMG URL for {tag_name}: {url}"));
                }
                let arm64 = name.to_ascii_lowercase().contains("arm64");
                if dmg_url.is_none() || (arm64 && !dmg_is_arm64) {
                    dmg_url = Some(url.to_owned());
                    dmg_is_arm64 = arm64;
                }
            }
        }

        let update = AvailableUpdate {
            version: version.to_string(),
            tag_name: tag_name.to_owned(),
            release_url: release_url.to_owned(),
            dmg_url,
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
}
