//! Single-use 128-bit pairing codes, QR matrix generation, and Tailscale host discovery.

use std::collections::{HashMap, VecDeque};
use std::process::Command;
use std::time::{Duration, Instant};

use chrono::Utc;
use qrcode::{Color, QrCode};
use serde::Deserialize;

use crate::ServerError;
use crate::auth::random_hex;
use crate::protocol::PairStartResponse;

struct PendingCode {
    expires_at: Instant,
    server_url: String,
}

/// Reason a pairing claim request was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingClaimError {
    /// Code was never minted, already consumed, or expired.
    InvalidOrExpired,
    /// Too many claim attempts within the sliding one-minute window.
    RateLimited,
}

/// In-memory store for single-use short-lived device pairing codes.
pub struct PairingStore {
    pending: HashMap<String, PendingCode>,
    claim_timestamps: VecDeque<Instant>,
    max_claims_per_min: usize,
}

impl PairingStore {
    /// Creates a new [`PairingStore`] with the given per-minute claim rate limit.
    #[must_use]
    pub fn new(max_claims_per_min: usize) -> Self {
        Self {
            pending: HashMap::new(),
            claim_timestamps: VecDeque::new(),
            max_claims_per_min: max_claims_per_min.max(1),
        }
    }

    /// Mints a single-use 128-bit pairing code and builds the QR matrix for `rain://pair?...`.
    pub fn start(
        &mut self,
        server_url: String,
        ttl: Duration,
    ) -> Result<PairStartResponse, ServerError> {
        self.prune_expired();
        let code = random_hex(16)?;
        let normalized_url = server_url.trim_end_matches('/').to_owned();
        let uri = format!("rain://pair?url={normalized_url}&code={code}");

        let qr = QrCode::new(uri.as_bytes())
            .map_err(|e| ServerError::Internal(format!("qr generation failed: {e}")))?;
        let width = qr.width();
        let mut qr_modules = Vec::with_capacity(width);
        for y in 0..width {
            let mut row = Vec::with_capacity(width);
            for x in 0..width {
                row.push(qr[(x, y)] == Color::Dark);
            }
            qr_modules.push(row);
        }

        let expires_at_instant = Instant::now() + ttl;
        let chrono_ttl =
            chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::seconds(120));
        let expires_at = (Utc::now() + chrono_ttl).to_rfc3339();

        self.pending.insert(
            code.clone(),
            PendingCode {
                expires_at: expires_at_instant,
                server_url: normalized_url.clone(),
            },
        );

        Ok(PairStartResponse {
            code,
            expires_at,
            ttl_seconds: ttl.as_secs(),
            uri,
            qr_modules,
            server_url: normalized_url,
        })
    }

    /// Atomically validates and consumes a single-use pairing code.
    ///
    /// When `reuse_bug` is `true` (used exclusively by the `rain-tear` planted-bug check),
    /// the code is intentionally left in the map instead of consumed.
    pub fn claim(&mut self, code: &str, reuse_bug: bool) -> Result<String, PairingClaimError> {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        while let Some(&front) = self.claim_timestamps.front() {
            if now.saturating_duration_since(front) >= window {
                self.claim_timestamps.pop_front();
            } else {
                break;
            }
        }
        if self.claim_timestamps.len() >= self.max_claims_per_min {
            return Err(PairingClaimError::RateLimited);
        }
        self.claim_timestamps.push_back(now);

        self.prune_expired();
        let trimmed = code.trim();
        let Some(entry) = self.pending.get(trimmed) else {
            return Err(PairingClaimError::InvalidOrExpired);
        };
        if now >= entry.expires_at {
            self.pending.remove(trimmed);
            return Err(PairingClaimError::InvalidOrExpired);
        }
        let server_url = entry.server_url.clone();
        if !reuse_bug {
            self.pending.remove(trimmed);
        }
        Ok(server_url)
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        self.pending.retain(|_, entry| now < entry.expires_at);
    }
}

#[derive(Deserialize)]
struct TailscaleStatus {
    #[serde(rename = "Self")]
    self_node: Option<TailscaleSelf>,
}

#[derive(Deserialize)]
struct TailscaleSelf {
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
}

/// Attempts to detect this machine's Tailscale MagicDNS name or IP via `tailscale status --json`.
#[must_use]
pub fn detect_tailscale_host() -> Option<String> {
    let output = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let status: TailscaleStatus = serde_json::from_slice(&output.stdout).ok()?;
    let node = status.self_node?;
    if let Some(dns) = node.dns_name {
        let trimmed = dns.trim().trim_end_matches('.');
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(ips) = node.tailscale_ips {
        for ip in ips {
            let trimmed = ip.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}
