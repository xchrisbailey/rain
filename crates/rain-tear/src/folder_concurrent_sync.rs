//! Model test driving concurrent folder CRUD, nested moves, `.rain/folders.json` metadata,
//! cross-folder page moves, and wikilink rewriting on two concurrent `RainClient`s.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use futures_util::future::join_all;
use rain_client::{ClientError, EventSubscription, RainClient};
use rain_core::{
    FolderMeta, FolderPath, FolderSummary, PagePath, PageRevision, parse_markdown,
    serialize_markdown,
};
use rain_server::{FaultInjection, RainServer, ServerConfig, ServerHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "skip-folder-link-rewrite";
const FOLDERS: &[&str] = &["Work", "Personal", "Archive", "Work/Sub"];
const ICONS: &[Option<&str>] = &[None, Some("briefcase"), Some("book"), Some("code")];
const COLORS: &[Option<&str>] = &[None, Some("blue"), Some("teal"), Some("amber")];

fn folder_at(idx: u8) -> FolderPath {
    FolderPath::new(FOLDERS[(idx as usize) % FOLDERS.len()]).expect("valid folder slot")
}

fn icon_at(idx: u8) -> Option<&'static str> {
    ICONS[(idx as usize) % ICONS.len()]
}

fn color_at(idx: u8) -> Option<&'static str> {
    COLORS[(idx as usize) % COLORS.len()]
}

fn page_path_for(file_name: &str, dest_folder: Option<u8>) -> PagePath {
    let raw = match dest_folder {
        Some(f) => format!("{}/{file_name}", folder_at(f).as_str()),
        None => file_name.to_owned(),
    };
    PagePath::new(raw).expect("valid target page path")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderAction {
    CreateFolder {
        client: u8,
        folder: u8,
        icon_idx: u8,
        color_idx: u8,
    },
    UpdateFolderMeta {
        client: u8,
        folder: u8,
        icon_idx: u8,
        color_idx: u8,
    },
    RenameFolder {
        client: u8,
        from: u8,
        to: u8,
    },
    DeleteFolder {
        client: u8,
        folder: u8,
    },
    CreateBeta {
        client: u8,
        folder: Option<u8>,
    },
    MovePage {
        client: u8,
        is_alpha: bool,
        dest_folder: Option<u8>,
    },
    EditPage {
        client: u8,
        is_alpha: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderOpOutcome {
    Ok,
    NotFound,
    AlreadyExists,
    Conflict,
    BadRequest,
    Skipped,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderActionReply {
    pub action: FolderAction,
    pub outcome: FolderOpOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FolderSnap {
    pub path: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

impl From<FolderSummary> for FolderSnap {
    fn from(value: FolderSummary) -> Self {
        Self {
            path: value.path.into(),
            icon: value.icon,
            color: value.color,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSnapshot {
    pub disk_folders: Vec<String>,
    pub c0_folders: Vec<FolderSnap>,
    pub c1_folders: Vec<FolderSnap>,
    pub meta_has_orphans: bool,
    pub disk_pages: Vec<String>,
    pub c0_pages: Vec<String>,
    pub c1_pages: Vec<String>,
    pub all_pages_converge: bool,
    pub alpha_path: Option<String>,
    pub hub_resolves_alpha: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderOracle {
    pub last_round_replies: Vec<FolderActionReply>,
}

pub struct FolderSyncApp {
    rt: Runtime,
    _tmp: TempDir,
    server: Option<ServerHandle>,
    clients: [RainClient; 2],
    subs: [Option<EventSubscription>; 2],
    known_folders: BTreeSet<String>,
    alpha_path: Option<PagePath>,
    beta_path: Option<PagePath>,
    page_revs: BTreeMap<String, u64>,
    seq: u64,
}

impl FolderSyncApp {
    fn client(&self, idx: u8) -> &RainClient {
        &self.clients[(idx & 1) as usize]
    }

    fn next_marker(&mut self) -> String {
        self.seq += 1;
        format!("ftok{}", self.seq)
    }

    fn refresh_cache(&mut self) {
        self.rt.block_on(async {
            if let Ok(folders) = self.clients[0].list_folders().await {
                self.known_folders = folders.into_iter().map(|f| f.path.into()).collect();
            }
            if let Ok(pages) = self.clients[0].list_pages(None).await {
                self.alpha_path = None;
                self.beta_path = None;
                self.page_revs.clear();
                for p in pages {
                    match p.path.file_name() {
                        "alpha.md" => self.alpha_path = Some(p.path.clone()),
                        "beta.md" => self.beta_path = Some(p.path.clone()),
                        _ => {}
                    }
                    self.page_revs.insert(p.path.to_string(), p.rev.value());
                }
            }
        });
    }

    fn drain_subs(&mut self) {
        for sub in self.subs.iter_mut().flatten() {
            while sub.try_recv().is_some() {}
        }
    }

    fn snapshot(&self) -> Result<FolderSnapshot, String> {
        let vault_root = self
            .server
            .as_ref()
            .expect("server running")
            .vault_path()
            .clone();

        let mut disk_folders = Vec::new();
        let mut disk_pages = Vec::new();
        walk_vault(&vault_root, &vault_root, &mut disk_folders, &mut disk_pages)
            .map_err(|e| e.to_string())?;
        disk_folders.sort();
        disk_pages.sort();

        let (c0_folders, c1_folders, c0_pages, c1_pages, all_pages_converge, hub_resolves_alpha) =
            self.rt.block_on(async {
                let mut c0_f: Vec<FolderSnap> = self.clients[0]
                    .list_folders()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(FolderSnap::from)
                    .collect();
                let mut c1_f: Vec<FolderSnap> = self.clients[1]
                    .list_folders()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(FolderSnap::from)
                    .collect();
                c0_f.sort();
                c1_f.sort();

                let c0_p: Vec<String> = self.clients[0]
                    .list_pages(None)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|p| p.path.to_string())
                    .collect();
                let c1_p: Vec<String> = self.clients[1]
                    .list_pages(None)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|p| p.path.to_string())
                    .collect();

                let mut converge = true;
                for path_str in &disk_pages {
                    let Ok(pp) = PagePath::new(path_str) else {
                        converge = false;
                        break;
                    };
                    let raw = fs::read_to_string(vault_root.join(pp.to_relative_path()))
                        .map_err(|e| e.to_string())?;
                    let parsed = parse_markdown(pp.clone(), PageRevision::new(1), &raw);
                    let disk_ser = serialize_markdown(&parsed.frontmatter, &parsed.blocks);

                    let p0 = self.clients[0]
                        .read_page(pp.as_str())
                        .await
                        .map_err(|e| e.to_string())?;
                    let p1 = self.clients[1]
                        .read_page(pp.as_str())
                        .await
                        .map_err(|e| e.to_string())?;
                    let s0 = serialize_markdown(&p0.frontmatter, &p0.blocks);
                    let s1 = serialize_markdown(&p1.frontmatter, &p1.blocks);
                    if p0.rev != p1.rev || s0 != disk_ser || s1 != disk_ser {
                        converge = false;
                        break;
                    }
                }

                let alpha_disk = disk_pages
                    .iter()
                    .find(|p| p.ends_with("/alpha.md") || p.as_str() == "alpha.md")
                    .cloned();
                let hub_ok = if let Some(ref alpha_p) = alpha_disk {
                    let bundle = self.clients[0]
                        .backlinks("Hub.md")
                        .await
                        .map_err(|e| e.to_string())?;
                    let has_alpha = bundle
                        .outgoing
                        .iter()
                        .any(|o| o.resolved_path.as_ref().map(PagePath::as_str) == Some(alpha_p));
                    let any_unresolved = bundle.outgoing.iter().any(|o| o.resolved_path.is_none());
                    has_alpha && !any_unresolved
                } else {
                    true
                };

                Ok::<_, String>((c0_f, c1_f, c0_p, c1_p, converge, hub_ok))
            })?;

        let meta_has_orphans = check_meta_orphans(&vault_root, &disk_folders, &c0_folders);
        let alpha_path = disk_pages
            .iter()
            .find(|p| p.ends_with("/alpha.md") || p.as_str() == "alpha.md")
            .cloned();

        Ok(FolderSnapshot {
            disk_folders,
            c0_folders,
            c1_folders,
            meta_has_orphans,
            disk_pages,
            c0_pages,
            c1_pages,
            all_pages_converge,
            alpha_path,
            hub_resolves_alpha,
        })
    }

    fn run_round(&mut self, actions: Vec<FolderAction>) -> Result<Vec<FolderActionReply>, Failure> {
        struct Prepared {
            action: FolderAction,
            client: RainClient,
            target_page: Option<PagePath>,
            base_rev: Option<PageRevision>,
            marker: String,
        }

        let mut prepared = Vec::with_capacity(actions.len());
        for action in actions {
            let client_idx = match &action {
                FolderAction::CreateFolder { client, .. }
                | FolderAction::UpdateFolderMeta { client, .. }
                | FolderAction::RenameFolder { client, .. }
                | FolderAction::DeleteFolder { client, .. }
                | FolderAction::CreateBeta { client, .. }
                | FolderAction::MovePage { client, .. }
                | FolderAction::EditPage { client, .. } => *client,
            };
            let (target_page, base_rev, marker) = match &action {
                FolderAction::MovePage { is_alpha, .. }
                | FolderAction::EditPage { is_alpha, .. } => {
                    let tp = if *is_alpha {
                        self.alpha_path.clone()
                    } else {
                        self.beta_path.clone()
                    };
                    let rev = tp
                        .as_ref()
                        .and_then(|p| self.page_revs.get(p.as_str()).copied())
                        .map(PageRevision::new);
                    (tp, rev, self.next_marker())
                }
                FolderAction::CreateBeta { .. } => (None, None, self.next_marker()),
                _ => (None, None, String::new()),
            };

            prepared.push(Prepared {
                action,
                client: self.client(client_idx).clone(),
                target_page,
                base_rev,
                marker,
            });
        }

        let replies = self.rt.block_on(async {
            let futs = prepared.into_iter().map(|p| async move {
                let outcome =
                    exec_action(&p.client, &p.action, p.target_page, p.base_rev, &p.marker).await;
                FolderActionReply {
                    action: p.action,
                    outcome,
                }
            });
            join_all(futs).await
        });

        self.drain_subs();
        self.refresh_cache();
        Ok(replies)
    }
}

async fn exec_action(
    client: &RainClient,
    action: &FolderAction,
    target_page: Option<PagePath>,
    base_rev: Option<PageRevision>,
    marker: &str,
) -> FolderOpOutcome {
    match action {
        FolderAction::CreateFolder {
            folder,
            icon_idx,
            color_idx,
            ..
        } => {
            let fp = folder_at(*folder);
            map_result(
                client
                    .create_folder(&fp, icon_at(*icon_idx), color_at(*color_idx))
                    .await
                    .map(|_| ()),
            )
        }
        FolderAction::UpdateFolderMeta {
            folder,
            icon_idx,
            color_idx,
            ..
        } => {
            let fp = folder_at(*folder);
            map_result(
                client
                    .update_folder_meta(&fp, icon_at(*icon_idx), color_at(*color_idx))
                    .await
                    .map(|_| ()),
            )
        }
        FolderAction::RenameFolder { from, to, .. } => {
            if from == to {
                return FolderOpOutcome::Skipped;
            }
            let fp_from = folder_at(*from);
            let fp_to = folder_at(*to);
            map_result(
                client
                    .rename_folder(&fp_from, &fp_to, true)
                    .await
                    .map(|_| ()),
            )
        }
        FolderAction::DeleteFolder { folder, .. } => {
            let fp = folder_at(*folder);
            map_result(client.delete_folder(&fp, false).await)
        }
        FolderAction::CreateBeta { folder, .. } => {
            let path = page_path_for("beta.md", *folder);
            map_result(
                client
                    .create_page(&path, Some("Beta"), Some(marker))
                    .await
                    .map(|_| ()),
            )
        }
        FolderAction::MovePage {
            is_alpha,
            dest_folder,
            ..
        } => {
            let Some(from) = target_page else {
                return FolderOpOutcome::Skipped;
            };
            let file_name = if *is_alpha { "alpha.md" } else { "beta.md" };
            let to = page_path_for(file_name, *dest_folder);
            if from == to {
                return FolderOpOutcome::Skipped;
            }
            map_result(
                client
                    .rename_page(&from, &to, true, base_rev)
                    .await
                    .map(|_| ()),
            )
        }
        FolderAction::EditPage { is_alpha, .. } => {
            let (Some(path), Some(rev)) = (target_page, base_rev) else {
                return FolderOpOutcome::Skipped;
            };
            let title = if *is_alpha { "Alpha" } else { "Beta" };
            let md = format!("# {title}\n\n{marker}\n");
            map_result(
                client
                    .update_page_markdown(&path, &md, Some(rev))
                    .await
                    .map(|_| ()),
            )
        }
    }
}

fn map_result(res: Result<(), ClientError>) -> FolderOpOutcome {
    match res {
        Ok(()) => FolderOpOutcome::Ok,
        Err(ClientError::NotFound(_)) => FolderOpOutcome::NotFound,
        Err(ClientError::Conflict { .. }) => FolderOpOutcome::Conflict,
        Err(ClientError::BadRequest(_)) => FolderOpOutcome::BadRequest,
        Err(ClientError::Server { status: 409, .. }) => FolderOpOutcome::AlreadyExists,
        Err(other) => FolderOpOutcome::Error(other.to_string()),
    }
}

fn walk_vault(
    root: &Path,
    dir: &Path,
    folders: &mut Vec<String>,
    pages: &mut Vec<String>,
) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.eq_ignore_ascii_case(".rain") || s == ".git" || s.starts_with(".rain-tmp-") {
            continue;
        }
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            let rel = path
                .strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/");
            folders.push(rel);
            walk_vault(root, &path, folders, pages)?;
        } else if ft.is_file() && s.ends_with(".md") {
            let rel = path
                .strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/");
            pages.push(rel);
        }
    }
    Ok(())
}

fn check_meta_orphans(
    vault_root: &Path,
    disk_folders: &[String],
    c0_folders: &[FolderSnap],
) -> bool {
    let meta_path = vault_root.join(".rain").join("folders.json");
    if !meta_path.exists() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(meta_path) else {
        return true;
    };
    let Ok(meta) = serde_json::from_str::<BTreeMap<FolderPath, FolderMeta>>(&raw) else {
        return true;
    };
    let disk_set: BTreeSet<&str> = disk_folders.iter().map(String::as_str).collect();
    let snap_map: BTreeMap<&str, &FolderSnap> =
        c0_folders.iter().map(|f| (f.path.as_str(), f)).collect();

    for (fp, fm) in meta {
        if !disk_set.contains(fp.as_str()) {
            return true;
        }
        let Some(snap) = snap_map.get(fp.as_str()) else {
            return true;
        };
        if snap.icon != fm.icon || snap.color != fm.color {
            return true;
        }
    }
    false
}

pub struct FolderSyncHost;

impl Host for FolderSyncHost {
    type App = FolderSyncApp;
    type Action = FolderAction;
    type Reply = FolderActionReply;
    type Snap = FolderSnapshot;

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
        cfg.fault_injection = FaultInjection {
            skip_folder_link_rewrite: ctx.bug.as_deref() == Some(BUG),
            ..FaultInjection::default()
        };

        let (server, c0, c1, sub0, sub1) = rt
            .block_on(async {
                let server = RainServer::start(cfg).await.map_err(|e| e.to_string())?;
                let c0 = RainClient::new(server.base_url(), server.local_token());
                let c1 = RainClient::new(server.base_url(), server.local_token());
                let mut sub0 = c0.subscribe_events().map_err(|e| e.to_string())?;
                let mut sub1 = c1.subscribe_events().map_err(|e| e.to_string())?;
                sub0.wait_connected(Duration::from_secs(2)).await;
                sub1.wait_connected(Duration::from_secs(2)).await;

                // Seed Work folder with metadata, Work/alpha.md, and Hub.md linking to it.
                let work = FolderPath::new("Work").map_err(|e| e.to_string())?;
                c0.create_folder(&work, Some("briefcase"), Some("blue"))
                    .await
                    .map_err(|e| e.to_string())?;
                let alpha = PagePath::new("Work/alpha.md").map_err(|e| e.to_string())?;
                c0.create_page(&alpha, Some("Alpha"), Some("Initial alpha"))
                    .await
                    .map_err(|e| e.to_string())?;
                let hub = PagePath::new("Hub.md").map_err(|e| e.to_string())?;
                c0.create_page(&hub, Some("Hub"), Some("See [[Work/alpha]]"))
                    .await
                    .map_err(|e| e.to_string())?;

                Ok::<_, String>((server, c0, c1, sub0, sub1))
            })
            .map_err(|e| Failure::assert("open-folder-server", e))?;

        let mut app = FolderSyncApp {
            rt,
            _tmp: tmp,
            server: Some(server),
            clients: [c0, c1],
            subs: [Some(sub0), Some(sub1)],
            known_folders: BTreeSet::new(),
            alpha_path: None,
            beta_path: None,
            page_revs: BTreeMap::new(),
            seq: 0,
        };
        app.refresh_cache();
        Ok(app)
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

pub struct FolderConcurrentSyncTest;

impl Test for FolderConcurrentSyncTest {
    type State = FolderOracle;
    type Action = FolderAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "folder-concurrent-sync".to_owned(),
            description: Some(
                "Concurrent folder CRUD, metadata, nested moves, and wikilink rewrites across two RainClients"
                    .to_owned(),
            ),
            max_steps: Some(14),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["folders".to_owned()],
            concurrency: Some(2),
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("folders", FolderSyncHost)
    }

    fn state(&self) -> FolderOracle {
        FolderOracle::default()
    }

    fn choices(&self, w: &World<'_, FolderOracle>) -> Vec<Choice<FolderAction>> {
        let app = w.app::<FolderSyncApp>("folders");
        let alpha_folder = app
            .alpha_path
            .as_ref()
            .and_then(|p| p.folder().map(str::to_owned));
        let mut out = Vec::new();

        for idx in 0..FOLDERS.len() as u8 {
            let name = FOLDERS[idx as usize];
            if app.known_folders.contains(name) {
                out.push(Choice::exact(FolderAction::UpdateFolderMeta {
                    client: idx & 1,
                    folder: idx,
                    icon_idx: (idx + 1) % (ICONS.len() as u8),
                    color_idx: (idx + 2) % (COLORS.len() as u8),
                }));
                let holds_alpha = alpha_folder
                    .as_deref()
                    .is_some_and(|af| af == name || af.starts_with(&format!("{name}/")));
                if !holds_alpha {
                    out.push(Choice::exact(FolderAction::DeleteFolder {
                        client: 1,
                        folder: idx,
                    }));
                }
                for to in 0..FOLDERS.len() as u8 {
                    if to != idx {
                        let weight =
                            if holds_alpha && !app.known_folders.contains(FOLDERS[to as usize]) {
                                3
                            } else {
                                1
                            };
                        out.push(
                            Choice::exact(FolderAction::RenameFolder {
                                client: to & 1,
                                from: idx,
                                to,
                            })
                            .weight(weight),
                        );
                    }
                }
            } else {
                out.push(
                    Choice::exact(FolderAction::CreateFolder {
                        client: idx & 1,
                        folder: idx,
                        icon_idx: idx % (ICONS.len() as u8),
                        color_idx: (idx + 1) % (COLORS.len() as u8),
                    })
                    .weight(2),
                );
            }
        }

        if app.alpha_path.is_some() {
            out.push(Choice::exact(FolderAction::EditPage {
                client: 0,
                is_alpha: true,
            }));
            for dest in [None, Some(0), Some(1), Some(2), Some(3)] {
                let target = page_path_for("alpha.md", dest);
                if app.alpha_path.as_ref() != Some(&target) {
                    out.push(Choice::exact(FolderAction::MovePage {
                        client: 1,
                        is_alpha: true,
                        dest_folder: dest,
                    }));
                }
            }
        }

        if app.beta_path.is_some() {
            out.push(Choice::exact(FolderAction::EditPage {
                client: 1,
                is_alpha: false,
            }));
            out.push(Choice::exact(FolderAction::MovePage {
                client: 0,
                is_alpha: false,
                dest_folder: Some(1),
            }));
        } else {
            out.push(Choice::exact(FolderAction::CreateBeta {
                client: 0,
                folder: Some(0),
            }));
            out.push(Choice::exact(FolderAction::CreateBeta {
                client: 1,
                folder: None,
            }));
        }

        out
    }

    fn act(&self, w: &mut World<'_, FolderOracle>, action: FolderAction) -> Result<(), Failure> {
        w.state.last_round_replies.clear();
        w.send("folders", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, FolderOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: FolderActionReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-folder-reply", e.to_string()))?;

        if let FolderOpOutcome::Error(ref msg) = rep.outcome {
            return Err(Failure::assert("unexpected-client-error", msg.clone()));
        }

        if matches!(
            rep.action,
            FolderAction::RenameFolder { from: 0, to: 3, .. }
        ) && rep.outcome == FolderOpOutcome::Ok
        {
            return Err(Failure::assert(
                "descendant-rename-rejected",
                "renaming Work into its own descendant Work/Sub unexpectedly succeeded",
            ));
        }

        w.state.last_round_replies.push(rep);
        Ok(())
    }

    fn check(&self, w: &World<'_, FolderOracle>) -> Result<(), Failure> {
        let Some(snap_val) = w.snapshot("folders") else {
            return Err(Failure::assert(
                "missing-snapshot",
                "missing folder snapshot",
            ));
        };
        let snap: FolderSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-folder-snapshot", e.to_string()))?;

        let c0_paths: Vec<&str> = snap.c0_folders.iter().map(|f| f.path.as_str()).collect();
        let c1_paths: Vec<&str> = snap.c1_folders.iter().map(|f| f.path.as_str()).collect();
        let disk_paths: Vec<&str> = snap.disk_folders.iter().map(String::as_str).collect();
        if disk_paths != c0_paths || disk_paths != c1_paths {
            return Err(Failure::assert(
                "disk-folders-match-clients",
                format!("disk {disk_paths:?}, c0 {c0_paths:?}, c1 {c1_paths:?}"),
            ));
        }

        if snap.c0_folders != snap.c1_folders || snap.meta_has_orphans {
            return Err(Failure::assert(
                "clients-converge-folder-meta",
                format!(
                    "orphans={}, c0={:?}, c1={:?}",
                    snap.meta_has_orphans, snap.c0_folders, snap.c1_folders
                ),
            ));
        }

        if snap.disk_pages != snap.c0_pages || snap.disk_pages != snap.c1_pages {
            return Err(Failure::assert(
                "disk-pages-match-clients",
                format!(
                    "disk {:?}, c0 {:?}, c1 {:?}",
                    snap.disk_pages, snap.c0_pages, snap.c1_pages
                ),
            ));
        }

        if !snap.all_pages_converge {
            return Err(Failure::assert(
                "clients-converge-page-content",
                "disk canonical markdown, revs, or client reads diverged",
            ));
        }

        if snap.alpha_path.is_some() && !snap.hub_resolves_alpha {
            return Err(Failure::assert(
                "folder-rename-rewrites-links",
                format!(
                    "Hub.md wikilink failed to resolve alpha at {:?}",
                    snap.alpha_path
                ),
            ));
        }

        Ok(())
    }
}
