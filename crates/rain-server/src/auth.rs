//! Bearer token authentication, constant-time comparison, and paired-device persistence.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ServerError;
use crate::protocol::DeviceInfo;

static AUTH_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Constant-time byte-slice comparison over equal- or different-length inputs.
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

/// Computes the lowercase hex SHA-256 digest of `input`.
#[must_use]
pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(digest)
}

/// Generates `num_bytes` of CSPRNG randomness encoded as lowercase hex.
pub fn random_hex(num_bytes: usize) -> Result<String, ServerError> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).map_err(|e| ServerError::Io(std::io::Error::other(e.to_string())))?;
    Ok(hex::encode(buf))
}

/// Loads `.rain/local.token` if non-empty, otherwise generates a 256-bit token
/// and writes it atomically with `0600` permissions on Unix.
pub fn load_or_create_local_token(vault_root: &Path) -> Result<String, ServerError> {
    let rain_dir = vault_root.join(".rain");
    fs::create_dir_all(&rain_dir)?;
    let token_path = rain_dir.join("local.token");
    if token_path.exists() {
        let existing = fs::read_to_string(&token_path)?.trim().to_owned();
        if !existing.is_empty() {
            return Ok(existing);
        }
    }
    let token = random_hex(32)?;
    write_secret_atomic(&token_path, token.as_bytes())?;
    Ok(token)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DeviceRecord {
    id: String,
    name: String,
    token_sha256: String,
    created_at: String,
    revoked: bool,
}

impl From<&DeviceRecord> for DeviceInfo {
    fn from(r: &DeviceRecord) -> Self {
        Self {
            id: r.id.clone(),
            name: r.name.clone(),
            created_at: r.created_at.clone(),
            revoked: r.revoked,
        }
    }
}

/// Persisted registry of paired devices storing only SHA-256 token hashes.
pub struct DeviceStore {
    path: PathBuf,
    records: Vec<DeviceRecord>,
}

impl DeviceStore {
    /// Loads paired devices from `<path>` (starts empty if the file does not exist).
    pub fn load(path: PathBuf) -> Result<Self, ServerError> {
        let records = if path.exists() {
            let raw = fs::read_to_string(&path)?;
            if raw.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str(&raw)?
            }
        } else {
            Vec::new()
        };
        Ok(Self { path, records })
    }

    /// Verifies a plaintext bearer token against the local loopback token hash
    /// and all non-revoked paired device token hashes in constant time.
    #[must_use]
    pub fn verify_token(&self, local_token_sha256: &str, bearer: &str) -> bool {
        if bearer.is_empty() {
            return false;
        }
        let candidate_hash = sha256_hex(bearer);
        let candidate_bytes = candidate_hash.as_bytes();
        let mut matched = ct_eq(candidate_bytes, local_token_sha256.as_bytes());
        for rec in &self.records {
            if !rec.revoked {
                let eq = ct_eq(candidate_bytes, rec.token_sha256.as_bytes());
                matched |= eq;
            }
        }
        matched
    }

    /// Registers a new paired device, persists its SHA-256 token hash atomically,
    /// and returns `(DeviceInfo, plaintext_token)`.
    pub fn register_device(&mut self, name: String) -> Result<(DeviceInfo, String), ServerError> {
        let id = random_hex(8)?;
        let token = random_hex(32)?;
        let record = DeviceRecord {
            id,
            name: if name.trim().is_empty() {
                "Unnamed Device".to_owned()
            } else {
                name.trim().to_owned()
            },
            token_sha256: sha256_hex(&token),
            created_at: Utc::now().to_rfc3339(),
            revoked: false,
        };
        let info = DeviceInfo::from(&record);
        self.records.push(record);
        self.save()?;
        Ok((info, token))
    }

    /// Returns metadata for all registered devices.
    #[must_use]
    pub fn list(&self) -> Vec<DeviceInfo> {
        self.records.iter().map(DeviceInfo::from).collect()
    }

    /// Marks the device with `id` as revoked and persists immediately.
    ///
    /// Returns `true` if a device with `id` was found.
    pub fn revoke(&mut self, id: &str) -> Result<bool, ServerError> {
        let Some(rec) = self.records.iter_mut().find(|r| r.id == id) else {
            return Ok(false);
        };
        rec.revoked = true;
        self.save()?;
        Ok(true)
    }

    fn save(&self) -> Result<(), ServerError> {
        let json = serde_json::to_vec_pretty(&self.records)?;
        write_secret_atomic(&self.path, &json)
    }
}

pub(crate) fn write_secret_atomic(path: &Path, bytes: &[u8]) -> Result<(), ServerError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = AUTH_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".auth-tmp-{}-{seq}", std::process::id());
    let tmp_path = path.parent().unwrap_or(Path::new(".")).join(tmp_name);

    let res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res?;
    Ok(())
}
