//! Repeatable performance measurements over synthetic vaults in a temporary folder.
//!
//! `cargo run --release -p rain-app --example perf -- <core|server|app|cli|all> [options]`
//! See `docs/agents/performance.md`.

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::editor::model::EditorDoc;
use rain_client::RainClient;
use rain_core::{
    AppSettings, CellRange, ConnectionMode, PagePath, PageQuery, PageRevision, SpreadsheetPath,
    TodoFilter, Vault, parse_markdown, serialize_markdown,
};
use rain_server::{RainServer, ServerConfig, ServerHandle};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const DT: f64 = 1.0 / 120.0;
const BURST: usize = 200;

struct Options {
    suite: String,
    pages: Vec<usize>,
    samples: usize,
    filter: Option<String>,
    rain_bin: Option<PathBuf>,
}

struct Bench {
    pages: usize,
    samples: usize,
    filter: Option<String>,
}

impl Bench {
    fn wants(&self, name: &str) -> bool {
        self.filter
            .as_deref()
            .is_none_or(|f| f.split(',').any(|part| name.contains(part)))
    }

    fn report(&self, name: &str, mut ms: Vec<f64>) {
        ms.sort_by(f64::total_cmp);
        let at = |p: f64| ms[((ms.len() - 1) as f64 * p).round() as usize];
        println!(
            "{:>6}  {name:<34} median {:>10.3} ms  min {:>10.3}  p95 {:>10.3}  n={}",
            self.pages,
            at(0.5),
            ms[0],
            at(0.95),
            ms.len()
        );
    }

    /// Times `run` after one untimed call; `run` returns the elapsed time so setup can be excluded.
    fn timed(&self, name: &str, samples: usize, mut run: impl FnMut() -> Res<Duration>) -> Res<()> {
        if !self.wants(name) {
            return Ok(());
        }
        run()?;
        let mut ms = Vec::with_capacity(samples);
        for _ in 0..samples {
            ms.push(run()?.as_secs_f64() * 1000.0);
        }
        self.report(name, ms);
        Ok(())
    }

    fn call<T>(&self, name: &str, samples: usize, mut run: impl FnMut() -> Res<T>) -> Res<()> {
        self.timed(name, samples, || {
            let start = Instant::now();
            let out = std::hint::black_box(run()?);
            let elapsed = start.elapsed();
            drop(out);
            Ok(elapsed)
        })
    }
}

const WORDS: [&str; 24] = [
    "river", "garden", "signal", "winter", "copper", "ledger", "harbor", "meadow", "lantern",
    "archive", "thread", "canvas", "orbit", "pepper", "silver", "timber", "violet", "willow",
    "anchor", "breeze", "cinder", "dapple", "ember", "fathom",
];

/// Small deterministic generator, so every run builds the same vault.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % below
    }

    fn sentence(&mut self, words: usize, out: &mut String) {
        for i in 0..words {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(WORDS[self.next(WORDS.len())]);
        }
    }
}

fn page_rel(index: usize) -> String {
    if index.is_multiple_of(10) {
        format!("Note {index}.md")
    } else {
        format!("Area {}/Note {index}.md", index % 40)
    }
}

fn page_text(index: usize, pages: usize, blocks: usize) -> String {
    let mut rng = Lcg(index as u64 + 1);
    let mut out = String::new();
    if index.is_multiple_of(2) {
        let _ = write!(
            out,
            "---\nid: {index:016x}\ntitle: Note {index}\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\nstatus: open\n---\n\n"
        );
    }
    let _ = writeln!(out, "# Note {index}\n");
    for block in 0..blocks {
        match block % 8 {
            0 => {
                out.push_str("## ");
                rng.sentence(4, &mut out);
            }
            1 | 5 => {
                rng.sentence(30, &mut out);
                let _ = write!(out, " **bold** and `code` [[Note {}]] ", rng.next(pages));
                rng.sentence(12, &mut out);
            }
            2 => {
                out.push_str("- [ ] ");
                rng.sentence(6, &mut out);
            }
            3 => {
                out.push_str("- ");
                rng.sentence(9, &mut out);
                let _ = write!(out, " [[Note {}|alias]]", rng.next(pages));
            }
            4 => {
                let _ = write!(
                    out,
                    "Tagged #area{} and [[Missing {}]] ",
                    index % 15,
                    index % 50
                );
                rng.sentence(10, &mut out);
            }
            6 => out.push_str("```rust\nfn main() { println!(\"hi\"); }\n```"),
            _ => {
                out.push_str("> ");
                rng.sentence(14, &mut out);
            }
        }
        out.push_str("\n\n");
    }
    out
}

fn sheet_text(rows: usize, cols: usize) -> String {
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n");
    for row in 1..=rows {
        for col in 0..cols {
            if col > 0 {
                text.push('\t');
            }
            if col + 1 == cols {
                let _ = write!(text, "=A{row}*2");
            } else {
                let _ = write!(text, "{}", row * 10 + col);
            }
        }
        text.push('\n');
    }
    text
}

const LARGE: &str = "Large.md";
const DIAGRAMS: &str = "Diagrams.md";
const BIG_SHEET: &str = "Big.sheet";

/// `pages` notes, one 2,000-block page, one diagram page, small sheets and one 50,000-cell sheet.
fn write_vault(root: &Path, pages: usize) -> Res<()> {
    for folder in 0..40 {
        fs::create_dir_all(root.join(format!("Area {folder}")))?;
    }
    for index in 0..pages {
        fs::write(root.join(page_rel(index)), page_text(index, pages, 12))?;
    }
    fs::write(root.join(LARGE), page_text(pages, pages, 2_000))?;
    let mut diagrams = String::from("# Diagrams\n\n");
    for d in 0..10 {
        diagrams.push_str("```mermaid\nflowchart TD\n");
        for n in 0..15 {
            let _ = writeln!(
                diagrams,
                "  N{n}[Step {d} {n}] --> N{}[Step {d} {}]",
                n + 1,
                n + 1
            );
        }
        diagrams.push_str("```\n\n");
    }
    fs::write(root.join(DIAGRAMS), diagrams)?;
    for index in 0..(pages / 100).max(1) {
        fs::write(
            root.join(format!("Area {}/Sheet {index}.sheet", index % 40)),
            sheet_text(40, 8),
        )?;
    }
    fs::write(root.join(BIG_SHEET), sheet_text(1_000, 50))?;
    Ok(())
}

fn remove_index(root: &Path) {
    for name in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(root.join(".rain").join(name));
    }
}

fn core_suite(b: &Bench) -> Res<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    write_vault(root, b.pages)?;
    let n = b.samples;

    let small = fs::read_to_string(root.join(page_rel(2)))?;
    let large = fs::read_to_string(root.join(LARGE))?;
    let path = PagePath::new(LARGE)?;
    let rev = PageRevision::new(1);
    let parsed = parse_markdown(path.clone(), rev, &large);
    b.call("core/markdown parse small x100", n, || {
        for _ in 0..100 {
            std::hint::black_box(parse_markdown(path.clone(), rev, &small));
        }
        Ok(())
    })?;
    b.call("core/markdown parse large", n, || {
        Ok(parse_markdown(path.clone(), rev, &large))
    })?;
    b.call("core/markdown serialize large", n, || {
        Ok(serialize_markdown(&parsed.frontmatter, &parsed.blocks))
    })?;
    let sheet = fs::read_to_string(root.join(BIG_SHEET))?;
    b.call("core/sheet parse 50k cells", n, || {
        Ok(rain_core::Spreadsheet::parse(&sheet)?)
    })?;
    b.call("core/write_atomic 4 KiB", n, || {
        rain_core::atomic::write_atomic(
            &root.join("scratch.bin"),
            &[7; 4096],
            ".rain-tmp-b",
            None,
        )?;
        Ok(())
    })?;

    b.timed(
        "core/index cold",
        if b.pages > 2_000 { 3 } else { 5 },
        || {
            remove_index(root);
            let start = Instant::now();
            let vault = Vault::open_deferred_spreadsheets(root)?;
            let elapsed = start.elapsed();
            drop(vault);
            Ok(elapsed)
        },
    )?;
    b.call("core/index warm open", n.min(10), || {
        Ok(Vault::open_deferred_spreadsheets(root)?)
    })?;

    let mut vault = Vault::open(root)?;
    let target = PagePath::new(page_rel(3))?;
    let target_text = page_text(3, b.pages, 12);
    let mut edit = 0usize;
    b.call("core/page save small", n, || {
        edit += 1;
        let text = format!("{target_text}\nedit {edit}\n");
        Ok(vault.write_raw_markdown(&target, &text, None)?)
    })?;
    b.call("core/page save large", n, || {
        edit += 1;
        Ok(vault.write_raw_markdown(&path, &format!("{large}\nedit {edit}\n"), None)?)
    })?;
    b.call("core/create page", n.min(5), || {
        edit += 1;
        let page = PagePath::new(format!("Created {edit}.md"))?;
        Ok(vault.create_page(page, None, Some("Hello".to_owned()))?)
    })?;
    b.timed("core/resync 1 external page", n, || {
        edit += 1;
        let page = PagePath::new(page_rel(4))?;
        let text = page_text(4, b.pages, 12);
        fs::write(root.join(page.as_str()), format!("{text}\nouter {edit}\n"))?;
        let start = Instant::now();
        vault.resync_paths(&[page])?;
        Ok(start.elapsed())
    })?;
    let burst: Vec<PagePath> = (0..BURST.min(b.pages))
        .map(|i| PagePath::new(page_rel(i)))
        .collect::<Result<_, _>>()?;
    b.timed("core/resync burst (max 200)", 3, || {
        edit += 1;
        for (index, page) in burst.iter().enumerate() {
            let text = page_text(index, b.pages, 12);
            fs::write(root.join(page.as_str()), format!("{text}\nburst {edit}\n"))?;
        }
        let start = Instant::now();
        vault.resync_paths(&burst)?;
        Ok(start.elapsed())
    })?;

    for (name, query) in [
        ("core/search common word", "river"),
        ("core/search two words", "river garden"),
        ("core/search 1-letter prefix", "r"),
        ("core/search title", "Note 42"),
    ] {
        b.call(name, n, || Ok(vault.search(query, 20)?))?;
    }
    b.call("core/list pages", n, || Ok(vault.list_pages(None)?))?;
    b.call("core/list folders", n, || Ok(vault.list_folders()?))?;
    b.call("core/list spreadsheets", n, || {
        Ok(vault.list_spreadsheets()?)
    })?;
    b.call("core/list tags", n, || Ok(vault.list_tags()?))?;
    b.call("core/list open todos", n, || {
        Ok(vault.list_todos(TodoFilter::Open, None)?)
    })?;
    b.call("core/graph", n, || Ok(vault.build_graph()?))?;
    b.call("core/backlinks", n, || Ok(vault.backlinks(&target)?))?;
    b.call("core/resolve wikilink", n, || {
        Ok(vault.resolve_link("Note 7")?)
    })?;
    b.call("core/query pages by tag", n, || {
        Ok(vault.query_pages(&PageQuery {
            tag: Some("area3".into()),
            ..PageQuery::default()
        })?)
    })?;
    let big = SpreadsheetPath::new(BIG_SHEET)?;
    let range = CellRange::parse_a1("A1:Z100")?;
    b.call("core/sheet read A1:Z100", n, || {
        Ok(vault.read_spreadsheet_cells(&big, None, Some(range), None, 10_000)?)
    })?;
    Ok(())
}

fn tokio_runtime() -> Res<Arc<tokio::runtime::Runtime>> {
    Ok(Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?,
    ))
}

fn start_server(rt: &tokio::runtime::Runtime, root: &Path) -> Res<ServerHandle> {
    let mut cfg = ServerConfig::new(root.to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    Ok(rt.block_on(RainServer::start(cfg))?)
}

fn server_suite(b: &Bench) -> Res<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    write_vault(root, b.pages)?;
    drop(Vault::open(root)?);
    let rt = tokio_runtime()?;
    b.timed("server/start warm", b.samples.min(10), || {
        let start = Instant::now();
        let handle = start_server(&rt, root)?;
        let elapsed = start.elapsed();
        rt.block_on(handle.shutdown());
        Ok(elapsed)
    })?;
    let handle = start_server(&rt, root)?;
    let client = RainClient::new(handle.base_url(), handle.local_token());
    // The display index of the big sheet otherwise runs during the first measurements.
    std::thread::sleep(Duration::from_secs(3));

    let http = reqwest::Client::new();
    for (name, url) in [
        ("server/health", "/v1/health"),
        ("server/vault info", "/v1/vault"),
        ("server/list pages", "/v1/pages"),
        ("server/list folders", "/v1/folders"),
        ("server/list spreadsheets", "/v1/spreadsheets"),
        ("server/list open todos", "/v1/todos"),
        ("server/graph", "/v1/graph"),
        ("server/read small page", "/v1/pages/Note%200"),
        ("server/read large page", "/v1/pages/Large"),
        ("server/search", "/v1/search?q=river&limit=20"),
        (
            "server/sheet read A1:Z100",
            "/v1/spreadsheets/Big.sheet/read?range=A1:Z100",
        ),
    ] {
        let full = format!("{}{url}", handle.base_url());
        let mut bytes = 0;
        b.call(name, b.samples, || {
            let body = rt.block_on(async {
                let response = http
                    .get(&full)
                    .bearer_auth(handle.local_token())
                    .send()
                    .await?
                    .error_for_status()?;
                response.bytes().await
            })?;
            bytes = body.len();
            Ok(())
        })?;
        if b.wants(name) {
            println!("        {name:<34} payload {bytes} bytes");
        }
    }

    let target = PagePath::new(page_rel(5))?;
    let mut edit = 0;
    b.call("server/save small page", b.samples, || {
        edit += 1;
        let body = format!("# Note 5\n\nedit {edit}\n");
        Ok(rt.block_on(client.update_page_markdown(&target, &body, None))?)
    })?;

    let concurrent = |readers: usize, hammer: &'static str| -> Res<Duration> {
        let start = Instant::now();
        rt.block_on(async {
            let mut tasks = tokio::task::JoinSet::new();
            for worker in 0..readers {
                let client = client.clone();
                tasks.spawn(async move {
                    for i in 0..20 {
                        let page = format!("Note {}", (worker * 20 + i) % 100);
                        client.read_page(&page).await?;
                    }
                    Ok::<_, rain_client::ClientError>(())
                });
            }
            if hammer == "graph" {
                let client = client.clone();
                tasks.spawn(async move {
                    for _ in 0..5 {
                        client.get_graph().await?;
                    }
                    Ok(())
                });
            }
            while let Some(joined) = tasks.join_next().await {
                joined
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
            }
            Ok::<_, String>(())
        })?;
        Ok(start.elapsed())
    };
    b.timed("server/16 readers x20 pages", 10, || concurrent(16, ""))?;
    b.timed("server/16 readers + 5 graphs", 5, || {
        concurrent(16, "graph")
    })?;

    let fan_out = "server/event to 20 subscribers";
    if b.wants(fan_out) {
        let mut subs = Vec::new();
        for _ in 0..20 {
            let guard = rt.enter();
            let mut sub = client.subscribe_events()?;
            drop(guard);
            if !rt.block_on(sub.wait_connected(Duration::from_secs(5))) {
                return Err("subscriber did not connect".into());
            }
            subs.push(sub);
        }
        b.call(fan_out, b.samples, || {
            edit += 1;
            let body = format!("# Note 5\n\nedit {edit}\n");
            rt.block_on(async {
                client.update_page_markdown(&target, &body, None).await?;
                for sub in &mut subs {
                    sub.recv()
                        .await
                        .ok_or(rain_client::ClientError::InvalidUrl(
                            "subscription ended".into(),
                        ))?;
                }
                Ok::<_, rain_client::ClientError>(())
            })?;
            Ok(())
        })?;
    }

    let burst = "server/watcher burst (max 200)";
    if b.wants(burst) {
        let mut rx = handle.subscribe_events();
        b.timed(burst, 3, || {
            edit += 1;
            let start = Instant::now();
            for i in 0..BURST.min(b.pages) {
                fs::write(
                    root.join(page_rel(i)),
                    format!("# Note {i}\n\nburst {edit}\n"),
                )?;
            }
            let mut seen = 0;
            while seen < BURST.min(b.pages) {
                let event = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(120), rx.recv()).await
                })?;
                match event {
                    Ok(_) => seen += 1,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => seen += n as usize,
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(start.elapsed())
        })?;
    }
    rt.block_on(handle.shutdown());
    Ok(())
}

fn start_app(
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    handle: &ServerHandle,
    root: &Path,
) -> Res<Runtime<RainApp>> {
    let connection = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: false,
        embedded_server: None,
    };
    let settings = AppSettings {
        check_for_updates: false,
        ..AppSettings::default()
    };
    let mut state = RainApp::from_existing_client(
        Arc::clone(tokio_rt),
        RainClient::new(handle.base_url(), handle.local_token()),
        connection,
        settings,
        root.join(".rain/settings.json"),
    )?;
    state.suppress_external_open = true;
    Ok(
        App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
            .with_state(state)
            .titlebar(app_titlebar())
            .headless_runtime((1280.0, 820.0), Env::new(true, 2.0)),
    )
}

fn stop_app(mut rt: Runtime<RainApp>) {
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
}

fn open_page(rt: &mut Runtime<RainApp>, target: &str) -> Res<Duration> {
    let start = Instant::now();
    rt.update(|app, _tx| app.open_page(target));
    loop {
        rt.frame(DT);
        let open = rt.state.active_view == ActiveView::Editor
            && rt
                .state
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == target);
        if open {
            return Ok(start.elapsed());
        }
        if start.elapsed() > Duration::from_secs(30) {
            return Err(format!("timed out opening {target}").into());
        }
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// Runs frames until background replies from startup have been applied.
fn settle(rt: &mut Runtime<RainApp>) {
    for _ in 0..40 {
        rt.frame(DT);
        std::thread::sleep(Duration::from_millis(10));
    }
    rt.settle_all();
}

fn frame_cost(rt: &mut Runtime<RainApp>, prepare: impl FnOnce(&mut Runtime<RainApp>)) -> Duration {
    let start = Instant::now();
    prepare(rt);
    rt.frame(DT);
    start.elapsed()
}

fn app_suite(b: &Bench) -> Res<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    write_vault(root, b.pages)?;
    drop(Vault::open(root)?);
    let tokio_rt = tokio_runtime()?;
    let handle = start_server(&tokio_rt, root)?;
    std::thread::sleep(Duration::from_secs(3));

    b.timed("app/connect", b.samples.min(10), || {
        let start = Instant::now();
        let rt = start_app(&tokio_rt, &handle, root)?;
        let elapsed = start.elapsed();
        stop_app(rt);
        Ok(elapsed)
    })?;
    b.timed("app/first frame", b.samples.min(10), || {
        let mut rt = start_app(&tokio_rt, &handle, root)?;
        let elapsed = frame_cost(&mut rt, |_| ());
        stop_app(rt);
        Ok(elapsed)
    })?;

    let mut rt = start_app(&tokio_rt, &handle, root)?;
    settle(&mut rt);
    b.timed("app/idle frame", b.samples, || {
        Ok(frame_cost(&mut rt, |_| ()))
    })?;
    b.timed("app/rebuild home + sidebar", b.samples, || {
        Ok(frame_cost(&mut rt, |rt| rt.update(|_, _| ())))
    })?;
    b.timed("app/sidebar scroll frame", b.samples, || {
        Ok(frame_cost(&mut rt, |rt| {
            rt.wheel_xy(130.0, 600.0, 0.0, -40.0);
        }))
    })?;
    // A save or an outside edit replaces the page list, so the sidebar's rows are derived again.
    b.timed("app/sidebar after page change", b.samples, || {
        Ok(frame_cost(&mut rt, |rt| {
            rt.update(|app, _| app.pages[0].open_todos ^= 1);
        }))
    })?;
    let small = page_rel(20);
    let mut flip = false;
    b.timed("app/open small page", b.samples, || {
        flip = !flip;
        let target = if flip { small.clone() } else { page_rel(30) };
        let elapsed = open_page(&mut rt, &target)?;
        settle(&mut rt);
        Ok(elapsed)
    })?;
    b.timed("app/open large page", b.samples.min(10), || {
        open_page(&mut rt, &small)?;
        settle(&mut rt);
        let elapsed = open_page(&mut rt, LARGE)?;
        settle(&mut rt);
        Ok(elapsed)
    })?;
    open_page(&mut rt, LARGE)?;
    settle(&mut rt);
    b.timed("app/large page scroll frame", b.samples, || {
        Ok(frame_cost(&mut rt, |rt| {
            rt.wheel_xy(760.0, 500.0, 0.0, -40.0);
        }))
    })?;
    let type_key = |rt: &mut Runtime<RainApp>| {
        rt.key(KeyEvent {
            key: Key::Text("x".to_owned()),
            mods: Mods::default(),
        });
    };
    for (name, page) in [
        ("app/type in large page", LARGE),
        ("app/type in small page", small.as_str()),
    ] {
        if !b.wants(name) {
            continue;
        }
        open_page(&mut rt, page)?;
        settle(&mut rt);
        rt.update(|app, tx| {
            if let Some(block) = app.doc.as_ref().and_then(|doc| doc.blocks.get(2)) {
                tx.focus(EditorDoc::block_key(&block.id), false);
            }
        });
        settle(&mut rt);
        b.timed(name, b.samples, || Ok(frame_cost(&mut rt, type_key)))?;
        if !rt
            .state
            .doc
            .as_ref()
            .is_some_and(|doc| doc.dirty || doc.save_in_flight)
        {
            return Err("typing did not reach the page".into());
        }
        settle(&mut rt);
    }
    if b.wants("app/mermaid page frame") {
        open_page(&mut rt, DIAGRAMS)?;
        settle(&mut rt);
        b.timed("app/mermaid page frame", b.samples, || {
            Ok(frame_cost(&mut rt, |rt| rt.update(|_, _| ())))
        })?;
    }
    stop_app(rt);
    tokio_rt.block_on(handle.shutdown());
    Ok(())
}

/// Spawns the `rain` binary with an isolated home folder.
fn cli_suite(b: &Bench, rain: &Path) -> Res<()> {
    let tmp = TempDir::new()?;
    let home = TempDir::new()?;
    write_vault(tmp.path(), b.pages)?;
    drop(Vault::open(tmp.path())?);
    let run = |args: &[&str]| -> Res<Duration> {
        let start = Instant::now();
        let status = Command::new(rain)
            .args(args)
            .arg("--vault")
            .arg(tmp.path())
            .env_clear()
            .env("HOME", home.path())
            .stdout(Stdio::null())
            .status()?;
        let elapsed = start.elapsed();
        if status.success() {
            Ok(elapsed)
        } else {
            Err(format!("rain {args:?} failed: {status}").into())
        }
    };
    // `help` parses arguments only; the rest open the vault without a server.
    b.timed("cli/help", b.samples, || run(&["page", "list", "--help"]))?;
    b.timed("cli/page read", b.samples.min(15), || {
        run(&["page", "read", "Note 20"])
    })?;
    b.timed("cli/page list --json", b.samples.min(15), || {
        run(&["page", "list", "--json"])
    })?;
    Ok(())
}

fn parse_options() -> Res<Options> {
    let mut args = std::env::args().skip(1);
    let mut options = Options {
        suite: args.next().unwrap_or_else(|| "all".to_owned()),
        pages: vec![100, 1_000, 10_000],
        samples: 30,
        filter: None,
        rain_bin: None,
    };
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--pages" => {
                options.pages = value.split(',').map(str::parse).collect::<Result<_, _>>()?;
            }
            "--samples" => options.samples = value.parse()?,
            "--filter" => options.filter = Some(value),
            "--rain-bin" => options.rain_bin = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}").into()),
        }
    }
    Ok(options)
}

fn main() -> Res<()> {
    let options = parse_options()?;
    if cfg!(debug_assertions) {
        eprintln!("warning: debug build; use --release for real numbers");
    }
    let all = options.suite == "all";
    for &pages in &options.pages {
        let b = Bench {
            pages,
            samples: options.samples.max(1),
            filter: options.filter.clone(),
        };
        if all || options.suite == "core" {
            core_suite(&b)?;
        }
        if all || options.suite == "server" {
            server_suite(&b)?;
        }
        if all || options.suite == "app" {
            app_suite(&b)?;
        }
        if all || options.suite == "cli" {
            match &options.rain_bin {
                Some(rain) => cli_suite(&b, rain)?,
                None => println!("skipping cli: pass --rain-bin target/release/rain"),
            }
        }
    }
    Ok(())
}
