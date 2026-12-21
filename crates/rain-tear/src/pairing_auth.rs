//! Model test verifying single-use pairing codes, expiry, auth, and immediate revocation.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use futures_util::future::join_all;
use rain_client::{ClientError, RainClient};
use rain_server::{FaultInjection, RainServer, ServerConfig, ServerHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "reuse-pairing-code";
const PAIRING_TTL: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingAction {
    StartPair,
    ClaimCode { code_slot: usize, worker: u8 },
    ClaimInvalid,
    WaitExpiry,
    AuthCheck { device_slot: usize },
    RevokeDevice { device_slot: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingOutcome {
    Started { code_slot: usize },
    Claimed { device_slot: usize },
    Unauthorized,
    Authorized,
    Revoked,
    Waited,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingReply {
    pub action: PairingAction,
    pub outcome: PairingOutcome,
    /// Whether the target code slot was already expired before this round started.
    #[serde(default)]
    pub code_expired_before_round: bool,
    /// Whether the target device slot was already revoked before this round started.
    #[serde(default)]
    pub device_revoked_before_round: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingSnapshot {
    pub code_count: usize,
    pub device_count: usize,
    pub revoked_devices: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingOracle {
    pub code_claims: BTreeMap<usize, usize>,
    pub expired_codes: Vec<usize>,
    pub active_codes: Vec<usize>,
    pub active_devices: Vec<usize>,
    pub revoked_devices: Vec<usize>,
}

pub struct PairingApp {
    rt: Runtime,
    _tmp: TempDir,
    server: Option<ServerHandle>,
    admin: RainClient,
    /// Deterministic slot -> pairing code string (never exposed in snapshots/replies).
    codes: Vec<String>,
    /// Slots whose TTL has elapsed in a previous step.
    expired_codes: Vec<usize>,
    /// Deterministic slot -> (device_id, RainClient).
    devices: Vec<(String, RainClient)>,
    revoked: Vec<usize>,
}

impl PairingApp {
    fn snapshot(&self) -> PairingSnapshot {
        PairingSnapshot {
            code_count: self.codes.len(),
            device_count: self.devices.len(),
            revoked_devices: self.revoked.clone(),
        }
    }

    fn run_round(&mut self, actions: Vec<PairingAction>) -> Result<Vec<PairingReply>, Failure> {
        let base_url = self.admin.base_url().to_owned();
        let admin = self.admin.clone();

        let pre_round_expired = self.expired_codes.clone();
        let pre_round_revoked = self.revoked.clone();
        let round_has_wait_expiry = actions
            .iter()
            .any(|a| matches!(a, PairingAction::WaitExpiry));
        let round_revoking: Vec<usize> = actions
            .iter()
            .filter_map(|a| match a {
                PairingAction::RevokeDevice { device_slot } => Some(*device_slot),
                _ => None,
            })
            .collect();

        // Snapshot strings before concurrent execution so racing claims hit the exact same code.
        let mut prepared = Vec::with_capacity(actions.len());
        for action in actions {
            match &action {
                PairingAction::StartPair => {
                    let slot = self.codes.len();
                    let resp = self
                        .rt
                        .block_on(admin.pair_start(Some("127.0.0.1")))
                        .map_err(|e| Failure::assert("pair-start", e.to_string()))?;
                    self.codes.push(resp.code);
                    prepared.push((action, None, Some((slot, String::new())), None));
                }
                PairingAction::ClaimCode { code_slot, .. } => {
                    let code = self.codes.get(*code_slot).cloned();
                    prepared.push((action, code, None, None));
                }
                PairingAction::ClaimInvalid => {
                    prepared.push((
                        action,
                        Some("0000000000000000deadbeef".to_owned()),
                        None,
                        None,
                    ));
                }
                PairingAction::WaitExpiry => {
                    prepared.push((action, None, None, None));
                }
                PairingAction::AuthCheck { device_slot } => {
                    let dev = self.devices.get(*device_slot).map(|(_, c)| c.clone());
                    prepared.push((action, None, None, dev));
                }
                PairingAction::RevokeDevice { device_slot } => {
                    let id = self.devices.get(*device_slot).map(|(id, _)| id.clone());
                    prepared.push((
                        action,
                        None,
                        None,
                        id.map(|i| RainClient::new(&base_url, i)),
                    ));
                }
            }
        }

        // Execute ClaimCode / ClaimInvalid / WaitExpiry / AuthCheck / Revoke concurrently.
        let results = self.rt.block_on(async {
            let futs = prepared
                .into_iter()
                .map(|(action, code, started, dev_or_id)| {
                    let url = base_url.clone();
                    let adm = admin.clone();
                    async move {
                        match action {
                            PairingAction::StartPair => {
                                let slot = started.expect("slot").0;
                                (action, PairingOutcome::Started { code_slot: slot }, None)
                            }
                            PairingAction::ClaimCode { code_slot, worker } => {
                                let Some(code) = code else {
                                    return (
                                        PairingAction::ClaimCode { code_slot, worker },
                                        PairingOutcome::Error("missing code slot".to_owned()),
                                        None,
                                    );
                                };
                                match RainClient::pair_claim_raw(
                                    &url,
                                    &code,
                                    format!("worker-{worker}"),
                                )
                                .await
                                {
                                    Ok(info) => (
                                        PairingAction::ClaimCode { code_slot, worker },
                                        PairingOutcome::Authorized,
                                        Some((info.device_id, RainClient::new(&url, info.token))),
                                    ),
                                    Err(ClientError::Unauthorized(_)) => (
                                        PairingAction::ClaimCode { code_slot, worker },
                                        PairingOutcome::Unauthorized,
                                        None,
                                    ),
                                    Err(e) => (
                                        PairingAction::ClaimCode { code_slot, worker },
                                        PairingOutcome::Error(e.to_string()),
                                        None,
                                    ),
                                }
                            }
                            PairingAction::ClaimInvalid => {
                                let code = code.expect("invalid code");
                                match RainClient::pair_claim_raw(&url, &code, "attacker").await {
                                    Ok(info) => (
                                        PairingAction::ClaimInvalid,
                                        PairingOutcome::Authorized,
                                        Some((info.device_id, RainClient::new(&url, info.token))),
                                    ),
                                    Err(ClientError::Unauthorized(_)) => (
                                        PairingAction::ClaimInvalid,
                                        PairingOutcome::Unauthorized,
                                        None,
                                    ),
                                    Err(e) => (
                                        PairingAction::ClaimInvalid,
                                        PairingOutcome::Error(e.to_string()),
                                        None,
                                    ),
                                }
                            }
                            PairingAction::WaitExpiry => {
                                tokio::time::sleep(PAIRING_TTL + Duration::from_millis(40)).await;
                                (PairingAction::WaitExpiry, PairingOutcome::Waited, None)
                            }
                            PairingAction::AuthCheck { device_slot } => {
                                let Some(client) = dev_or_id else {
                                    return (
                                        PairingAction::AuthCheck { device_slot },
                                        PairingOutcome::Error("missing device slot".to_owned()),
                                        None,
                                    );
                                };
                                match client.list_pages(None).await {
                                    Ok(_) => (
                                        PairingAction::AuthCheck { device_slot },
                                        PairingOutcome::Authorized,
                                        None,
                                    ),
                                    Err(ClientError::Unauthorized(_)) => (
                                        PairingAction::AuthCheck { device_slot },
                                        PairingOutcome::Unauthorized,
                                        None,
                                    ),
                                    Err(e) => (
                                        PairingAction::AuthCheck { device_slot },
                                        PairingOutcome::Error(e.to_string()),
                                        None,
                                    ),
                                }
                            }
                            PairingAction::RevokeDevice { device_slot } => {
                                let Some(holder) = dev_or_id else {
                                    return (
                                        PairingAction::RevokeDevice { device_slot },
                                        PairingOutcome::Error("missing device slot".to_owned()),
                                        None,
                                    );
                                };
                                let device_id = holder.token().to_owned();
                                match adm.revoke_device(&device_id).await {
                                    Ok(()) => (
                                        PairingAction::RevokeDevice { device_slot },
                                        PairingOutcome::Revoked,
                                        None,
                                    ),
                                    Err(e) => (
                                        PairingAction::RevokeDevice { device_slot },
                                        PairingOutcome::Error(e.to_string()),
                                        None,
                                    ),
                                }
                            }
                        }
                    }
                });
            join_all(futs).await
        });

        let mut replies = Vec::with_capacity(results.len());
        for (action, mut outcome, new_device) in results {
            if let Some(dev) = new_device {
                let device_slot = self.devices.len();
                self.devices.push(dev);
                outcome = PairingOutcome::Claimed { device_slot };
            }
            if let PairingAction::RevokeDevice { device_slot } = action
                && outcome == PairingOutcome::Revoked
                && !self.revoked.contains(&device_slot)
            {
                self.revoked.push(device_slot);
                self.revoked.sort_unstable();
            }
            let code_expired_before_round = match action {
                PairingAction::ClaimCode { code_slot, .. } => {
                    pre_round_expired.contains(&code_slot) && !round_has_wait_expiry
                }
                _ => false,
            };
            let device_revoked_before_round = match action {
                PairingAction::AuthCheck { device_slot } => {
                    pre_round_revoked.contains(&device_slot)
                        || round_revoking.contains(&device_slot)
                }
                _ => false,
            };
            replies.push(PairingReply {
                action,
                outcome,
                code_expired_before_round,
                device_revoked_before_round,
            });
        }
        if round_has_wait_expiry {
            for idx in 0..self.codes.len() {
                if !self.expired_codes.contains(&idx) {
                    self.expired_codes.push(idx);
                }
            }
        }
        Ok(replies)
    }
}

pub struct PairingHost;

impl Host for PairingHost {
    type App = PairingApp;
    type Action = PairingAction;
    type Reply = PairingReply;
    type Snap = PairingSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<Self::App, Failure> {
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;

        let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
        cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        cfg.enable_watcher = false;
        cfg.pairing_ttl = PAIRING_TTL;
        cfg.claim_rate_limit_per_min = 500;
        cfg.fault_injection = FaultInjection {
            reuse_pairing_code: ctx.bug.as_deref() == Some(BUG),
            ..FaultInjection::default()
        };

        let server = rt
            .block_on(RainServer::start(cfg))
            .map_err(|e| Failure::assert("open-pairing-server", e.to_string()))?;
        let admin = RainClient::new(server.base_url(), server.local_token());

        Ok(PairingApp {
            rt,
            _tmp: tmp,
            server: Some(server),
            admin,
            codes: Vec::new(),
            expired_codes: Vec::new(),
            devices: Vec::new(),
            revoked: Vec::new(),
        })
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: Self::Action,
        ctx: &HostCtx,
    ) -> Result<Self::Reply, Failure> {
        let mut replies = self.round(app, vec![action], ctx)?;
        Ok(replies.pop().expect("single reply"))
    }

    fn round(
        &self,
        app: &mut Self::App,
        actions: Vec<Self::Action>,
        _ctx: &HostCtx,
    ) -> Result<Vec<Self::Reply>, Failure> {
        app.run_round(actions)
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<Self::Snap> {
        Some(app.snapshot())
    }

    fn close(&self, mut app: Self::App, _ctx: &HostCtx) {
        if let Some(server) = app.server.take() {
            app.rt.block_on(server.shutdown());
        }
    }
}

pub struct PairingAuthTest;

impl Test for PairingAuthTest {
    type State = PairingOracle;
    type Action = PairingAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "pairing-auth".to_owned(),
            description: Some(
                "Single-use pairing codes, racing claims, TTL expiry, and immediate device revocation".to_owned(),
            ),
            max_steps: Some(16),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["pairing".to_owned()],
            concurrency: Some(2),
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pairing", PairingHost)
    }

    fn state(&self) -> PairingOracle {
        PairingOracle::default()
    }

    fn choices(&self, w: &World<'_, PairingOracle>) -> Vec<Choice<PairingAction>> {
        let app = w.app::<PairingApp>("pairing");
        let mut out = vec![
            Choice::exact(PairingAction::StartPair).weight(2),
            Choice::exact(PairingAction::ClaimInvalid),
        ];

        let code_count = app.codes.len();
        if code_count > 0 {
            let latest = code_count - 1;
            // Offer two racing claim choices on the latest code so concurrent rounds hit it.
            out.push(
                Choice::exact(PairingAction::ClaimCode {
                    code_slot: latest,
                    worker: 0,
                })
                .weight(3),
            );
            out.push(
                Choice::exact(PairingAction::ClaimCode {
                    code_slot: latest,
                    worker: 1,
                })
                .weight(3),
            );
            if !w.state.active_codes.is_empty() {
                out.push(Choice::exact(PairingAction::WaitExpiry));
            }
        }

        for device_slot in 0..app.devices.len() {
            out.push(Choice::exact(PairingAction::AuthCheck { device_slot }));
            if !app.revoked.contains(&device_slot) {
                out.push(Choice::exact(PairingAction::RevokeDevice { device_slot }));
            }
        }
        out
    }

    fn act(&self, w: &mut World<'_, PairingOracle>, action: PairingAction) -> Result<(), Failure> {
        w.send("pairing", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, PairingOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: PairingReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-pairing-reply", e.to_string()))?;

        match (&rep.action, &rep.outcome) {
            (_, PairingOutcome::Error(msg)) => {
                return Err(Failure::assert("unexpected-pairing-error", msg.clone()));
            }
            (PairingAction::StartPair, PairingOutcome::Started { code_slot }) => {
                w.state.active_codes.push(*code_slot);
            }
            (PairingAction::WaitExpiry, PairingOutcome::Waited) => {
                let expired = std::mem::take(&mut w.state.active_codes);
                w.state.expired_codes.extend(expired);
            }
            (PairingAction::ClaimInvalid, PairingOutcome::Claimed { .. }) => {
                return Err(Failure::assert(
                    "invalid-code-rejected",
                    "invalid pairing code was accepted",
                ));
            }
            (
                PairingAction::ClaimCode { code_slot, .. },
                PairingOutcome::Claimed { device_slot },
            ) => {
                if rep.code_expired_before_round {
                    return Err(Failure::assert(
                        "expired-code-rejected",
                        format!("expired code slot {code_slot} was accepted"),
                    ));
                }
                let claims = w.state.code_claims.entry(*code_slot).or_default();
                *claims += 1;
                if *claims > 1 {
                    return Err(Failure::assert(
                        "pairing-code-claimed-at-most-once",
                        format!("code slot {code_slot} was claimed {claims} times"),
                    ));
                }
                w.state.active_codes.retain(|c| c != code_slot);
                w.state.active_devices.push(*device_slot);
            }
            (PairingAction::RevokeDevice { device_slot }, PairingOutcome::Revoked) => {
                w.state.active_devices.retain(|d| d != device_slot);
                if !w.state.revoked_devices.contains(device_slot) {
                    w.state.revoked_devices.push(*device_slot);
                }
            }
            (PairingAction::AuthCheck { device_slot }, PairingOutcome::Authorized) => {
                if w.state.revoked_devices.contains(device_slot) {
                    return Err(Failure::assert(
                        "revoked-device-rejected",
                        format!("revoked device slot {device_slot} was still authorized"),
                    ));
                }
            }
            (PairingAction::AuthCheck { device_slot }, PairingOutcome::Unauthorized)
                if w.state.active_devices.contains(device_slot)
                    && !w.state.revoked_devices.contains(device_slot)
                    && !rep.device_revoked_before_round =>
            {
                return Err(Failure::assert(
                    "active-device-authorized",
                    format!("active device slot {device_slot} was rejected"),
                ));
            }
            _ => {}
        }

        Ok(())
    }

    fn check(&self, _w: &World<'_, PairingOracle>) -> Result<(), Failure> {
        Ok(())
    }
}
