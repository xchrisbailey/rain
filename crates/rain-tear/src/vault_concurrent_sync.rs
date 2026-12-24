//! Model test driving a real `RainServer`, two concurrent `RainClient`s, and external `.md` writes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use rain_client::{ClientError, EventSubscription, RainClient};
use rain_core::{
    BlockKind, Frontmatter, PagePath, PageRevision, TodoFilter, parse_markdown, serialize_markdown,
};
use rain_server::{FaultInjection, RainServer, ServerConfig, ServerHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "skip-rev-check";
const SLOT_COUNT: u8 = 3;

fn slot_path(slot: u8) -> PagePath {
    PagePath::new(format!("note-{slot}.md")).expect("valid slot path")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultAction {
    Create {
        client: u8,
        slot: u8,
    },
    EditCurrent {
        client: u8,
        slot: u8,
    },
    EditStale {
        client: u8,
        slot: u8,
    },
    Append {
        client: u8,
        slot: u8,
    },
    AddTodo {
        client: u8,
        slot: u8,
    },
    ToggleTodo {
        client: u8,
        slot: u8,
    },
    Rename {
        client: u8,
        from_slot: u8,
        to_slot: u8,
    },
    Delete {
        client: u8,
        slot: u8,
    },
    ExternalWrite {
        slot: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpOutcome {
    Ok { new_rev: Option<u64> },
    Conflict { current_rev: u64 },
    NotFound,
    AlreadyExists,
    Skipped,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultActionReply {
    pub action: VaultAction,
    pub sent_base_rev: Option<u64>,
    pub outcome: OpOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSnap {
    pub path: String,
    pub rev: u64,
    pub disk_matches_c0: bool,
    pub disk_matches_c1: bool,
    pub c0_c1_rev_eq: bool,
    pub c0_c1_content_eq: bool,
    pub latest_marker_indexed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSnapshot {
    pub disk_pages: Vec<String>,
    pub c0_pages: Vec<String>,
    pub c1_pages: Vec<String>,
    pub pages: Vec<PageSnap>,
    pub todos_match_disk: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultOracle {
    pub last_round_replies: Vec<VaultActionReply>,
}

pub struct VaultSyncApp {
    rt: Runtime,
    _tmp: TempDir,
    server: Option<ServerHandle>,
    clients: [RainClient; 2],
    subs: [Option<EventSubscription>; 2],
    /// Each client's cached revision view per slot (updated after each round settles).
    client_known_rev: [BTreeMap<u8, u64>; 2],
    /// Latest marker written per slot for FTS5 check.
    latest_marker: BTreeMap<u8, String>,
    seq: u64,
}

impl VaultSyncApp {
    fn client(&self, idx: u8) -> &RainClient {
        &self.clients[(idx & 1) as usize]
    }

    fn next_marker(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}tok{}", self.seq)
    }

    fn snapshot(&self) -> Result<VaultSnapshot, String> {
        let vault_root = self
            .server
            .as_ref()
            .expect("server running")
            .vault_path()
            .clone();

        let disk_paths = collect_disk_pages(&vault_root).map_err(|e| e.to_string())?;
        let disk_pages: Vec<String> = disk_paths.iter().map(PagePath::to_string).collect();

        let (c0_pages, c1_pages, page_snaps, todos_match_disk) = self.rt.block_on(async {
            let c0_summaries = self.clients[0]
                .list_pages(None)
                .await
                .map_err(|e| e.to_string())?;
            let c1_summaries = self.clients[1]
                .list_pages(None)
                .await
                .map_err(|e| e.to_string())?;
            let c0_pages: Vec<String> = c0_summaries.iter().map(|p| p.path.to_string()).collect();
            let c1_pages: Vec<String> = c1_summaries.iter().map(|p| p.path.to_string()).collect();

            let mut page_snaps = Vec::new();
            let mut disk_todos: BTreeSet<(String, usize, bool, String)> = BTreeSet::new();

            for path in &disk_paths {
                let raw = fs::read_to_string(vault_root.join(path.to_relative_path()))
                    .map_err(|e| e.to_string())?;
                let disk_parsed = parse_markdown(path.clone(), PageRevision::new(1), &raw);
                for (idx, block) in disk_parsed.blocks.iter().enumerate() {
                    if let BlockKind::Todo { checked, text } = &block.kind {
                        disk_todos.insert((path.to_string(), idx, *checked, text.clone()));
                    }
                }
                let disk_canonical =
                    serialize_markdown(&disk_parsed.frontmatter, &disk_parsed.blocks);

                let p0 = self.clients[0]
                    .read_page(path.as_str())
                    .await
                    .map_err(|e| e.to_string())?;
                let p1 = self.clients[1]
                    .read_page(path.as_str())
                    .await
                    .map_err(|e| e.to_string())?;
                let p0_ser = serialize_markdown(&p0.frontmatter, &p0.blocks);
                let p1_ser = serialize_markdown(&p1.frontmatter, &p1.blocks);

                let slot_num = path
                    .file_stem()
                    .strip_prefix("note-")
                    .and_then(|s| s.parse::<u8>().ok());
                let latest_marker_indexed = if let Some(s) = slot_num
                    && let Some(marker) = self.latest_marker.get(&s)
                {
                    if disk_canonical.contains(marker) {
                        let hits = self.clients[0]
                            .search(marker, 10)
                            .await
                            .map_err(|e| e.to_string())?;
                        hits.iter().any(
                            |h| matches!(h, rain_core::SearchHit::Page(hit) if hit.path == *path),
                        )
                    } else {
                        true
                    }
                } else {
                    true
                };

                page_snaps.push(PageSnap {
                    path: path.to_string(),
                    rev: p0.rev.value(),
                    disk_matches_c0: p0_ser == disk_canonical,
                    disk_matches_c1: p1_ser == disk_canonical,
                    c0_c1_rev_eq: p0.rev == p1.rev,
                    c0_c1_content_eq: p0_ser == p1_ser,
                    latest_marker_indexed,
                });
            }

            let indexed_todos_vec = self.clients[0]
                .list_todos(TodoFilter::All, None)
                .await
                .map_err(|e| e.to_string())?;
            let indexed_todos: BTreeSet<(String, usize, bool, String)> = indexed_todos_vec
                .into_iter()
                .map(|t| (t.page_path.to_string(), t.block_index, t.checked, t.text))
                .collect();

            Ok::<_, String>((c0_pages, c1_pages, page_snaps, disk_todos == indexed_todos))
        })?;

        Ok(VaultSnapshot {
            disk_pages,
            c0_pages,
            c1_pages,
            pages: page_snaps,
            todos_match_disk,
        })
    }

    fn sync_known_revs(&mut self) {
        self.rt.block_on(async {
            for client_idx in 0..2 {
                if let Ok(pages) = self.clients[client_idx].list_pages(None).await {
                    let mut map = BTreeMap::new();
                    for p in pages {
                        if let Some(slot) = p
                            .path
                            .file_stem()
                            .strip_prefix("note-")
                            .and_then(|s| s.parse::<u8>().ok())
                        {
                            map.insert(slot, p.rev.value());
                        }
                    }
                    self.client_known_rev[client_idx] = map;
                }
            }
        });
    }

    fn drain_subs(&mut self) {
        for sub in self.subs.iter_mut().flatten() {
            while sub.try_recv().is_some() {}
        }
    }

    fn run_round(&mut self, actions: Vec<VaultAction>) -> Result<Vec<VaultActionReply>, Failure> {
        let vault_root = self
            .server
            .as_ref()
            .expect("server running")
            .vault_path()
            .clone();

        // Capture each action's inputs synchronously BEFORE firing concurrent futures
        // so racing edits on the same slot submit the exact same `base_rev`.
        struct Prepared {
            action: VaultAction,
            client: RainClient,
            sent_base_rev: Option<u64>,
            marker: String,
        }

        let mut prepared = Vec::with_capacity(actions.len());
        for action in actions {
            let (client_idx, sent_base_rev, marker) = match &action {
                VaultAction::Create { client, .. } => (*client, None, self.next_marker("cr")),
                VaultAction::EditCurrent { client, slot } => {
                    let base = self.client_known_rev[(*client & 1) as usize]
                        .get(slot)
                        .copied();
                    (*client, base, self.next_marker("ed"))
                }
                VaultAction::EditStale { client, slot } => {
                    let known = self.client_known_rev[(*client & 1) as usize]
                        .get(slot)
                        .copied()
                        .unwrap_or(0);
                    let base = if known > 1 { Some(1) } else { None };
                    (*client, base, self.next_marker("st"))
                }
                VaultAction::Append { client, slot } => {
                    let base = self.client_known_rev[(*client & 1) as usize]
                        .get(slot)
                        .copied();
                    (*client, base, self.next_marker("ap"))
                }
                VaultAction::AddTodo { client, .. } => (*client, None, self.next_marker("td")),
                VaultAction::ToggleTodo { client, slot } => {
                    let base = self.client_known_rev[(*client & 1) as usize]
                        .get(slot)
                        .copied();
                    (*client, base, String::new())
                }
                VaultAction::Rename {
                    client, from_slot, ..
                } => {
                    let base = self.client_known_rev[(*client & 1) as usize]
                        .get(from_slot)
                        .copied();
                    (*client, base, String::new())
                }
                VaultAction::Delete { client, .. } => (*client, None, String::new()),
                VaultAction::ExternalWrite { .. } => (0, None, self.next_marker("ex")),
            };

            let client = self.client(client_idx).clone();
            prepared.push(Prepared {
                action,
                client,
                sent_base_rev,
                marker,
            });
        }

        let replies = self.rt.block_on(async {
            let futs = prepared.into_iter().map(|p| {
                let root = vault_root.clone();
                async move {
                    let outcome =
                        exec_action(&root, &p.client, &p.action, p.sent_base_rev, &p.marker).await;
                    (p.action, p.sent_base_rev, p.marker, outcome)
                }
            });
            join_all(futs).await
        });

        let mut out = Vec::with_capacity(replies.len());
        for (action, sent_base_rev, marker, outcome) in replies {
            if matches!(outcome, OpOutcome::Ok { .. }) && !marker.is_empty() {
                match &action {
                    VaultAction::Create { slot, .. }
                    | VaultAction::EditCurrent { slot, .. }
                    | VaultAction::EditStale { slot, .. }
                    | VaultAction::Append { slot, .. }
                    | VaultAction::AddTodo { slot, .. }
                    | VaultAction::ExternalWrite { slot } => {
                        self.latest_marker.insert(*slot, marker);
                    }
                    _ => {}
                }
            }
            out.push(VaultActionReply {
                action,
                sent_base_rev,
                outcome,
            });
        }

        self.drain_subs();
        self.sync_known_revs();
        Ok(out)
    }
}

async fn exec_action(
    vault_root: &Path,
    client: &RainClient,
    action: &VaultAction,
    sent_base_rev: Option<u64>,
    marker: &str,
) -> OpOutcome {
    let base_rev = sent_base_rev.map(PageRevision::new);
    match action {
        VaultAction::Create { slot, .. } => {
            let path = slot_path(*slot);
            let res = client
                .create_page(&path, Some(&format!("Note {slot}")), Some(marker))
                .await;
            map_page_result(res)
        }
        VaultAction::EditCurrent { slot, .. } => {
            let Some(rev) = base_rev else {
                return OpOutcome::Skipped;
            };
            let path = slot_path(*slot);
            let md = format!("# Note {slot}\n\n{marker}\n");
            map_page_result(client.update_page_markdown(&path, &md, Some(rev)).await)
        }
        VaultAction::EditStale { slot, .. } => {
            let Some(rev) = base_rev else {
                return OpOutcome::Skipped;
            };
            let path = slot_path(*slot);
            let md = format!("# Note {slot}\n\n{marker}\n");
            map_page_result(client.update_page_markdown(&path, &md, Some(rev)).await)
        }
        VaultAction::Append { slot, .. } => {
            let path = slot_path(*slot);
            map_page_result(client.append_markdown(&path, marker, base_rev).await)
        }
        VaultAction::AddTodo { slot, .. } => {
            let path = slot_path(*slot);
            match client.add_todo(marker, Some(&path)).await {
                Ok(res) => OpOutcome::Ok {
                    new_rev: Some(res.page.rev.value()),
                },
                Err(e) => map_client_err(e),
            }
        }
        VaultAction::ToggleTodo { slot, .. } => {
            let path = slot_path(*slot);
            let todos = match client.list_todos(TodoFilter::All, Some(&path)).await {
                Ok(t) => t,
                Err(e) => return map_client_err(e),
            };
            let Some(first) = todos.first() else {
                return OpOutcome::Skipped;
            };
            map_page_result(
                client
                    .toggle_todo(&path, first.block_index, None, base_rev)
                    .await,
            )
        }
        VaultAction::Rename {
            from_slot, to_slot, ..
        } => {
            if from_slot == to_slot {
                return OpOutcome::Skipped;
            }
            let from = slot_path(*from_slot);
            let to = slot_path(*to_slot);
            map_page_result(client.rename_page(&from, &to, true, base_rev).await)
        }
        VaultAction::Delete { slot, .. } => {
            let path = slot_path(*slot);
            match client.delete_page(&path, false).await {
                Ok(()) => OpOutcome::Ok { new_rev: None },
                Err(e) => map_client_err(e),
            }
        }
        VaultAction::ExternalWrite { slot } => {
            let path = slot_path(*slot);
            let abs = vault_root.join(path.to_relative_path());
            let md = format!("# Note {slot}\n\n{marker}\n");
            let initial_rev = client
                .read_page(path.as_str())
                .await
                .ok()
                .map(|p| p.rev.value());
            if let Err(e) = fs::write(&abs, md) {
                return OpOutcome::Error(e.to_string());
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if !abs.exists() {
                    // Concurrent delete or rename removed the file during this round.
                    return OpOutcome::Skipped;
                }
                if let Ok(page) = client.read_page(path.as_str()).await {
                    let body = serialize_markdown(&Frontmatter::default(), &page.blocks);
                    if body.contains(marker) {
                        if let Ok(hits) = client.search(marker, 5).await
                            && hits.iter().any(
                                |h| matches!(h, rain_core::SearchHit::Page(hit) if hit.path == path),
                            )
                        {
                            return OpOutcome::Ok {
                                new_rev: Some(page.rev.value()),
                            };
                        }
                    } else if let Some(prev) = initial_rev
                        && page.rev.value() > prev
                    {
                        // Concurrent server write superseded the external edit.
                        return OpOutcome::Skipped;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            OpOutcome::Error("external write did not propagate via FSEvents".to_owned())
        }
    }
}

fn map_page_result(res: Result<rain_core::Page, ClientError>) -> OpOutcome {
    match res {
        Ok(page) => OpOutcome::Ok {
            new_rev: Some(page.rev.value()),
        },
        Err(e) => map_client_err(e),
    }
}

fn map_client_err(err: ClientError) -> OpOutcome {
    match err {
        ClientError::Conflict { current_rev, .. } => OpOutcome::Conflict {
            current_rev: current_rev.value(),
        },
        ClientError::NotFound(_) => OpOutcome::NotFound,
        ClientError::Server { status: 409, .. } => OpOutcome::AlreadyExists,
        other => OpOutcome::Error(other.to_string()),
    }
}

fn collect_disk_pages(root: &Path) -> Result<Vec<PagePath>, std::io::Error> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.eq_ignore_ascii_case(".rain") || s == ".git" || s.starts_with(".rain-tmp-") {
            continue;
        }
        if entry.file_type()?.is_file()
            && s.ends_with(".md")
            && let Ok(p) = PagePath::new(s.as_ref())
        {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

pub struct VaultSyncHost;

impl Host for VaultSyncHost {
    type App = VaultSyncApp;
    type Action = VaultAction;
    type Reply = VaultActionReply;
    type Snap = VaultSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<Self::App, Failure> {
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;

        let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
        cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        cfg.enable_watcher = true;
        cfg.fault_injection = FaultInjection {
            skip_rev_check: ctx.bug.as_deref() == Some(BUG),
            ..FaultInjection::default()
        };

        let (server, c0, c1, sub0, sub1) = rt
            .block_on(async {
                let server = RainServer::start(cfg).await.map_err(|e| e.to_string())?;
                // Brief settle so macOS FSEvents is active before external writes.
                tokio::time::sleep(Duration::from_millis(120)).await;
                let c0 = RainClient::new(server.base_url(), server.local_token());
                let c1 = RainClient::new(server.base_url(), server.local_token());
                let mut sub0 = c0.subscribe_events().map_err(|e| e.to_string())?;
                let mut sub1 = c1.subscribe_events().map_err(|e| e.to_string())?;
                sub0.wait_connected(Duration::from_secs(2)).await;
                sub1.wait_connected(Duration::from_secs(2)).await;
                Ok::<_, String>((server, c0, c1, sub0, sub1))
            })
            .map_err(|e| Failure::assert("open-vault-server", e))?;

        Ok(VaultSyncApp {
            rt,
            _tmp: tmp,
            server: Some(server),
            clients: [c0, c1],
            subs: [Some(sub0), Some(sub1)],
            client_known_rev: [BTreeMap::new(), BTreeMap::new()],
            latest_marker: BTreeMap::new(),
            seq: 0,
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
        app.snapshot().ok()
    }

    fn close(&self, mut app: Self::App, _ctx: &HostCtx) {
        let subs = [app.subs[0].take(), app.subs[1].take()];
        let server = app.server.take();
        app.rt.block_on(async move {
            for s in subs.into_iter().flatten() {
                s.close().await;
            }
            if let Some(srv) = server {
                srv.shutdown().await;
            }
        });
    }
}

pub struct VaultConcurrentSyncTest;

impl Test for VaultConcurrentSyncTest {
    type State = VaultOracle;
    type Action = VaultAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "vault-concurrent-sync".to_owned(),
            description: Some(
                "Concurrent RainClients + external .md writes preserve base_rev, index, todos, and FTS5 parity".to_owned(),
            ),
            max_steps: Some(14),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["vault".to_owned()],
            concurrency: Some(2),
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("vault", VaultSyncHost)
    }

    fn state(&self) -> VaultOracle {
        VaultOracle::default()
    }

    fn choices(&self, w: &World<'_, VaultOracle>) -> Vec<Choice<VaultAction>> {
        let app = w.app::<VaultSyncApp>("vault");
        let known = &app.client_known_rev[0];
        let mut out = Vec::new();

        for slot in 0..SLOT_COUNT {
            if let Some(&rev) = known.get(&slot) {
                out.push(Choice::exact(VaultAction::EditCurrent { client: 0, slot }).weight(3));
                out.push(Choice::exact(VaultAction::EditCurrent { client: 1, slot }).weight(3));
                if rev > 1 {
                    out.push(Choice::exact(VaultAction::EditStale { client: 0, slot }).weight(3));
                }
                out.push(Choice::exact(VaultAction::Append { client: 0, slot }));
                out.push(Choice::exact(VaultAction::AddTodo { client: 1, slot }));
                out.push(Choice::exact(VaultAction::ToggleTodo { client: 0, slot }));
                out.push(Choice::exact(VaultAction::ExternalWrite { slot }));
                let to_slot = (slot + 1) % SLOT_COUNT;
                if !known.contains_key(&to_slot) {
                    out.push(Choice::exact(VaultAction::Rename {
                        client: 0,
                        from_slot: slot,
                        to_slot,
                    }));
                }
                out.push(Choice::exact(VaultAction::Delete { client: 1, slot }));
            } else {
                out.push(Choice::exact(VaultAction::Create { client: 0, slot }).weight(2));
            }
        }
        out
    }

    fn act(&self, w: &mut World<'_, VaultOracle>, action: VaultAction) -> Result<(), Failure> {
        w.state.last_round_replies.clear();
        w.send("vault", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, VaultOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: VaultActionReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-vault-reply", e.to_string()))?;

        if let VaultAction::EditStale { slot, .. } = rep.action
            && rep.sent_base_rev.is_some()
            && matches!(rep.outcome, OpOutcome::Ok { .. })
        {
            return Err(Failure::assert(
                "stale-write-must-conflict",
                format!(
                    "stale edit to slot {slot} with base_rev {:?} unexpectedly succeeded",
                    rep.sent_base_rev
                ),
            ));
        }

        if let OpOutcome::Error(msg) = &rep.outcome {
            return Err(Failure::assert("unexpected-client-error", msg.clone()));
        }

        w.state.last_round_replies.push(rep);
        Ok(())
    }

    fn check(&self, w: &World<'_, VaultOracle>) -> Result<(), Failure> {
        // Check concurrent same-base-rev edits: at most one winner per (slot, base_rev).
        let mut edit_winners: BTreeMap<(u8, u64), usize> = BTreeMap::new();
        for rep in &w.state.last_round_replies {
            if let VaultAction::EditCurrent { slot, .. } = rep.action
                && let Some(base_rev) = rep.sent_base_rev
                && matches!(rep.outcome, OpOutcome::Ok { .. })
            {
                let count = edit_winners.entry((slot, base_rev)).or_default();
                *count += 1;
                if *count > 1 {
                    return Err(Failure::assert(
                        "concurrent-same-base-rev-single-winner",
                        format!(
                            "two concurrent edits to slot {slot} with base_rev {base_rev} both succeeded"
                        ),
                    ));
                }
            }
        }

        let Some(snap_val) = w.snapshot("vault") else {
            return Err(Failure::assert(
                "missing-snapshot",
                "missing vault snapshot",
            ));
        };
        let snap: VaultSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-vault-snapshot", e.to_string()))?;

        if snap.disk_pages != snap.c0_pages || snap.disk_pages != snap.c1_pages {
            return Err(Failure::assert(
                "disk-matches-index-pages",
                format!(
                    "disk {:?}, c0 {:?}, c1 {:?}",
                    snap.disk_pages, snap.c0_pages, snap.c1_pages
                ),
            ));
        }

        for page in &snap.pages {
            if !page.c0_c1_rev_eq
                || !page.c0_c1_content_eq
                || !page.disk_matches_c0
                || !page.disk_matches_c1
            {
                return Err(Failure::assert(
                    "clients-converge-rev-and-content",
                    format!("page divergence: {page:?}"),
                ));
            }
            if !page.latest_marker_indexed {
                return Err(Failure::assert(
                    "fts-search-finds-live-marker",
                    format!("FTS5 missed latest marker for {}", page.path),
                ));
            }
        }

        if !snap.todos_match_disk {
            return Err(Failure::assert(
                "todos-match-disk",
                "indexed todos differ from todos parsed from disk .md files",
            ));
        }

        Ok(())
    }
}
