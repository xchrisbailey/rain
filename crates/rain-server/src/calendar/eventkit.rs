//! Safe Rust wrapper around the macOS Swift EventKit helper binary.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rain_core::{CalendarEvent, CalendarPermission, CalendarProviderKind, CalendarSource};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::{BoxFuture, CalendarFetchResult, CalendarProvider};

const HELPER_BINARY_NAME: &str = "rain-eventkit-helper";
const HELPER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rain-eventkit-helper"));
const HELPER_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct HelperStatus {
    permission: CalendarPermission,
}

#[derive(Deserialize)]
struct HelperFetch {
    permission: CalendarPermission,
    calendars: Vec<CalendarSource>,
    events: Vec<CalendarEvent>,
}

/// macOS EventKit provider backed by the embedded safe-Swift helper subprocess.
pub struct EventKitProvider {
    helper_path: Result<PathBuf, String>,
}

impl Default for EventKitProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl EventKitProvider {
    /// Resolves the bundled helper binary when running from `Rain.app`, or materializes
    /// the embedded helper for unbundled dev and CLI server runs.
    #[must_use]
    pub fn new() -> Self {
        Self {
            helper_path: resolve_helper_path(),
        }
    }

    async fn run_helper(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
        let path = self.helper_path.as_ref().map_err(Clone::clone)?;
        let fut = Command::new(path).args(args).output();
        let output = tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| "eventkit helper timed out".to_owned())?
            .map_err(|e| format!("failed to launch eventkit helper: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(if stderr.is_empty() {
                format!("eventkit helper exited with {}", output.status)
            } else {
                format!("eventkit helper failed: {stderr}")
            });
        }
        Ok(output.stdout)
    }
}

impl CalendarProvider for EventKitProvider {
    fn kind(&self) -> CalendarProviderKind {
        CalendarProviderKind::AppleEventKit
    }

    fn permission_status(&self) -> BoxFuture<'_, CalendarPermission> {
        Box::pin(async move {
            match self.run_helper(&["status"], HELPER_TIMEOUT).await {
                Ok(out) => serde_json::from_slice::<HelperStatus>(&out)
                    .map(|s| s.permission)
                    .unwrap_or(CalendarPermission::Unavailable),
                Err(_) => CalendarPermission::Unavailable,
            }
        })
    }

    fn request_access(&self) -> BoxFuture<'_, Result<CalendarPermission, String>> {
        Box::pin(async move {
            // Allow extra time for the user to interact with the macOS TCC prompt.
            let out = self
                .run_helper(&["request"], Duration::from_secs(65))
                .await?;
            let parsed: HelperStatus = serde_json::from_slice(&out)
                .map_err(|e| format!("invalid helper status response: {e}"))?;
            Ok(parsed.permission)
        })
    }

    fn fetch(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<CalendarFetchResult, String>> {
        Box::pin(async move {
            let from_s = from.to_rfc3339();
            let to_s = to.to_rfc3339();
            let out = self
                .run_helper(&["fetch", &from_s, &to_s], HELPER_TIMEOUT)
                .await?;
            let parsed: HelperFetch = serde_json::from_slice(&out)
                .map_err(|e| format!("invalid helper fetch response: {e}"))?;
            Ok(CalendarFetchResult {
                permission: parsed.permission,
                calendars: parsed.calendars,
                events: parsed.events,
            })
        })
    }
}

fn resolve_helper_path() -> Result<PathBuf, String> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(bundled) = bundled_helper_for_exe(&exe)
    {
        return Ok(bundled);
    }
    materialize_helper()
}

// Packaged Rain.app ships a Developer ID-signed helper beside rain-app so notarized runs
// never execute an unsigned binary extracted to /tmp.
fn bundled_helper_for_exe(exe: &Path) -> Option<PathBuf> {
    let candidate = exe.parent()?.join(HELPER_BINARY_NAME);
    candidate.is_file().then_some(candidate)
}

fn materialize_helper() -> Result<PathBuf, String> {
    let mut hasher = Sha256::new();
    hasher.update(HELPER_BYTES);
    let digest = hex::encode(hasher.finalize());
    let dest = std::env::temp_dir().join(format!("rain-eventkit-helper-{}", &digest[..16]));
    if dest.is_file() {
        return Ok(dest);
    }
    let tmp = std::env::temp_dir().join(format!(
        ".rain-eventkit-tmp-{}-{}",
        std::process::id(),
        &digest[..8]
    ));
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(HELPER_BYTES)?;
        f.set_permissions(fs::Permissions::from_mode(0o755))?;
        f.sync_all()?;
        drop(f);
        match fs::rename(&tmp, &dest) {
            Ok(()) => Ok(()),
            Err(_) if dest.is_file() => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(e) => Err(e),
        }
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("failed to materialize eventkit helper: {e}"))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_helper_prefers_sibling_executable_when_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_exe = dir.path().join("rain-app");
        assert_eq!(bundled_helper_for_exe(&fake_exe), None);

        let helper = dir.path().join(HELPER_BINARY_NAME);
        fs::write(&helper, b"helper").expect("write helper");
        assert_eq!(bundled_helper_for_exe(&fake_exe), Some(helper));
    }
}
