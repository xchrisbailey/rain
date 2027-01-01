//! End-to-end headless Rune UI smoke suite (`rain-app --smoke`).
//!
//! Spawns a real ephemeral [`RainServer`] over a seeded temporary vault, drives the
//! production [`RainApp`] through `rune::Runtime`, verifies zero layout overflow
//! warnings at every step, and exercises all 7 core desktop workflows.

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::{ClientError, RainClient};
use rain_core::{
    ActivitySource, AppSettings, BlockKind, CellAssignment, CellAssignments, CellRef, CellValue,
    CondFormatTone, ConnectionMode, EditBatch, EditOp, FolderPath, PagePath, ProseFont, ProseSize,
    SavedViewLayout, SearchHit, SpreadsheetPath, ThemePreset, TodoFilter,
};
use rain_server::{RainServer, ServerConfig};
use rune::{
    App, Chrome, ClipboardContent, Env, FileDialogKind, Ime, Key, KeyEvent, Mods, Runtime,
    SaveFileChoice, TextEdit,
};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{
    ActiveView, ConnectionInfo, QueryEmbedState, RainApp, RightPanelTab, SheetEmbedState, app_spec,
    titlebar_for_state,
};
use crate::editor::model::parse_callout_prefix;
use crate::editor::model::{EditorBlockKind, EditorDoc, SlashCommand};
use crate::editor::ops::{
    apply_slash_command, apply_wikilink_selection, backspace_at_start, check_live_prefix,
    indent_block, split_block_on_enter, sync_slash_menu, sync_wikilink_menu,
};
use crate::spreadsheet_edit::{
    DateOrder, DecimalMark, EditMode, SHEET_FORMULA_INPUT_KEY, SheetRegion,
};
use crate::tabs::{SplitContent, TabTarget};
use crate::ui::backlinks::extract_page_outline;
use crate::ui::palette::{self, PaletteAction, PaletteEntry};

const WINDOW_SIZE: (f32, f32) = (1280.0, 820.0);
const TIMEOUT: Duration = Duration::from_secs(4);

/// Runs all 7 end-to-end headless Rune smoke scenarios against an ephemeral `RainServer`.
pub fn run_smoke_suite() -> Result<(), String> {
    let tmp = TempDir::new().map_err(|e| format!("failed to create temp vault: {e}"))?;
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build tokio runtime: {e}"))?,
    );

    write_spreadsheet_fixtures(tmp.path())?;

    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
    cfg.enable_watcher = true;

    let handle = tokio_rt
        .block_on(RainServer::start(cfg))
        .map_err(|e| format!("failed to start ephemeral rain-server: {e}"))?;
    let server_url = handle.base_url().to_owned();
    let local_token = handle.local_token().to_owned();
    let client = RainClient::new(&server_url, &local_token);
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: server_url.clone(),
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client.clone(),
        conn,
        AppSettings::default(),
        settings_path,
    )
    .map_err(|e| format!("failed to initialize RainApp: {e}"))?;

    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(crate::app::app_titlebar())
        .headless_runtime(WINDOW_SIZE, Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.state.suppress_external_open = true;
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    // Give the WebSocket event forwarder a brief window to complete its handshake.
    std::thread::sleep(Duration::from_millis(120));

    // Scenario 1: Seeded vault loads, sidebar renders pages, zero overflow warnings.
    scenario_1_seeded_vault(&rt)?;

    // Toggle sidebar closed via Cmd+\ and verify traffic lights stay clear, then restore.
    send_cmd(&mut rt, '\\', false);
    if rt.state.sidebar_open {
        return Err("scenario 1: expected Cmd+\\ to collapse sidebar".into());
    }
    assert_no_overflows(&rt, "scenario 1 (sidebar collapsed)")?;
    send_cmd(&mut rt, '\\', false);
    if !rt.state.sidebar_open {
        return Err("scenario 1: expected Cmd+\\ to reopen sidebar".into());
    }

    // Scenario 2: Create page, live Markdown prefixes, Enter split, Backspace downgrade & merge,
    // Tab indent, `/` slash menu, save, and verify `.md` on disk.
    scenario_2_block_editing(&mut rt, tmp.path())?;

    // Scenario 3: Insert `[[wikilink]]`, navigate to target, verify Backlinks panel.
    scenario_3_wikilink_and_backlinks(&mut rt, tmp.path())?;

    // Scenario 4: Aggregated Todos view, toggle checkbox, verify disk + FTS/todo index.
    scenario_4_aggregated_todos(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 5: Cmd+K Quick Switcher, FTS5 search, jump to matched page.
    scenario_5_quick_switcher(&mut rt)?;

    // Scenario 6: Connect Device QR modal, pair a second client, verify access, revoke.
    scenario_6_device_pairing(&mut rt, &tokio_rt)?;

    // Scenario 7: External mutation while RainApp is open reloads live over WebSocket.
    scenario_7_live_websocket_reload(&mut rt, &tokio_rt, &client)?;

    // Scenario 8: Open a Spreadsheet, navigate and select, switch Sheets, live update, damaged file.
    scenario_8_spreadsheet(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 9: Create, link, find and move a Spreadsheet; long names and deep Folders fit.
    scenario_9_organise_spreadsheets(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 10: Type, edit, save, undo/redo, conflicts, regional dates and Kept Values.
    scenario_9_sheet_editing(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 11: Formatting toolbar, shortcuts, column resizing/fitting and freezing.
    scenario_10_sheet_formatting(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 12: Row insert above a formula, Sheet rename in place, and undo both.
    scenario_11_sheet_menus(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 13: Build a formula by clicking, dragging a range and picking on another Sheet.
    scenario_12_sheet_formula_picking(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 14: Import a workbook, cancel one, export and import the export back.
    scenario_11_import_export(&mut rt, tmp.path())?;

    // Scenario 15: Copy/fill/cut/paste and undo both through the memory clipboard.
    scenario_13_sheet_clipboard(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 16: Sort a table with formulas, undo it, filter it, and clear the filter.
    scenario_14_sheet_sort_filter(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 17: Daily Notes via Cmd+D / Today button and all theme presets.
    scenario_15_daily_notes(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 18: Delete to Trash, restore back to editor & sidebar, confirm permanent delete.
    scenario_16_trash(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 19: Tags (#tag + frontmatter), sidebar & Todos filtering.
    scenario_16_tags(&mut rt, &tokio_rt, &client)?;

    // Scenario 20: Images and attachments upload, GFM round-trip, and inline decode.
    scenario_17_attachments(&mut rt, tmp.path())?;

    // Scenario 21: In-page find across blocks, navigation, replace, replace all, and undo.
    scenario_18_find_replace(&mut rt, tmp.path())?;

    // Scenario 22: Code block language picker, copy button, and syntax highlighting.
    scenario_18_code_blocks(&mut rt, tmp.path(), &clipboard)?;

    // Scenario 23: Editable GFM table and RawExtension editing.
    scenario_19_tables_and_raw_blocks(&mut rt, tmp.path())?;

    // Scenario 24: External link insertion (Cmd+L), auto-link paste, and click-to-open.
    scenario_19_external_links(&mut rt, tmp.path())?;

    // Scenario 25: Multi-block Markdown paste and cross-block selection editing.
    scenario_20_multiblock_paste_and_selection(&mut rt, tmp.path(), &clipboard)?;

    // Scenario 26: Back/Forward navigation history via Cmd+[ / Cmd+] and topbar buttons.
    scenario_21_nav_history(&mut rt)?;

    // Scenario 27: rain:// URL scheme deep links (page, sheet, daily, pair confirmation, invalid).
    scenario_22_deep_links(&mut rt)?;

    // Scenario 28: New Page from Template modal, starter template, substitution, and themes.
    scenario_21_page_templates(&mut rt, tmp.path())?;

    // Scenario 29: Page Properties inspector, frontmatter-free preservation, and theme layout.
    scenario_23_properties(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 30: Settings modal tabs, folders, appearance and Vault switcher.
    scenario_23_settings_and_vault_switcher(&mut rt, tmp.path())?;

    // Scenario 31: Live rain-sheet and rain-query embedded blocks.
    scenario_24_live_embeds(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 32: In-app update banner and Settings Updates card without network access.
    scenario_30_update_banner_and_settings(&mut rt)?;

    // Scenario 33: Multi-tab workspace and Split View side-by-side Page + Spreadsheet.
    scenario_25_tabs_and_split_view(&mut rt)?;

    // Scenario 34: Export the open Page as standalone HTML and pure-Rust PDF.
    scenario_31_page_export(&mut rt, tmp.path())?;

    // Scenario 35: Knowledge Graph global/local views, filtering, inspector, and live refresh.
    scenario_34_knowledge_graph(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 36: Structured Database Views (Table inline edit, Board move, themes, open page).
    scenario_32_database_views(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 37: Plain-text @condfmt rules added in the Rules popover, undo/redo and themes.
    scenario_35_sheet_conditional_formatting(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 38: Plain-text @chart definitions and pure-Rust vector charts.
    let live_client = rt.state.client.clone();
    scenario_37_sheet_charts(&mut rt, tmp.path(), &tokio_rt, &live_client)?;

    // Scenario 39: Vault Activity Log and Page History diff + one-click restore.
    scenario_38_activity_history(&mut rt, tmp.path())?;

    // Scenario 40: Markdown Web Clipper modal, SSRF guard, clipping, and themes.
    scenario_38_web_clipper(&mut rt, tmp.path())?;

    // Scenario 41: Quick Capture overlay shortcut, Today/Inbox capture, deep link, themes.
    scenario_39_quick_capture(&mut rt, tmp.path())?;

    // Scenario 42: Obsidian / Markdown folder importer modal, preview, import, and themes.
    scenario_39_markdown_importer(&mut rt, tmp.path())?;

    // Scenario 43: Git Backups & Snapshots in Settings Vault tab.
    scenario_42_git_backups(&mut rt, tmp.path())?;

    // Scenario 44: Summary rollups and CSV/TSV paste into Markdown tables.
    scenario_43_rollups_and_tabular_paste(&mut rt, tmp.path(), &tokio_rt, &clipboard)?;

    // Scenario 45: Page Outline, GFM callout cards, and Board drag-and-drop across themes.
    scenario_44_editor_and_views_polish(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 46: Mermaid diagrams render natively, edit live, save plain GFM fences, and open in Split View.
    scenario_45_mermaid_diagrams(&mut rt, tmp.path(), &tokio_rt)?;

    // Scenario 47: Editorial prose typography across fonts, sizes, themes, Editor and Split View.
    scenario_46_prose_typography(&mut rt, &tokio_rt)?;

    // Cleanly shut down the embedded server if still held.
    let maybe_server = rt.state.connection.embedded_server.take();
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    if let Some(server) = maybe_server {
        tokio_rt.block_on(server.shutdown());
    }

    Ok(())
}

fn scenario_1_seeded_vault(rt: &Runtime<RainApp>) -> Result<(), String> {
    let names: Vec<&str> = rt.state.pages.iter().map(|p| p.path.as_str()).collect();
    for expected in ["Welcome.md", "Inbox.md", "Rain Guide.md"] {
        if !names.contains(&expected) {
            return Err(format!(
                "scenario 1: missing seeded page {expected}; got {names:?}"
            ));
        }
    }
    if !rt.state.sidebar_open {
        return Err("scenario 1: expected sidebar open by default".into());
    }
    if rt.state.active_view != ActiveView::Home {
        return Err(format!(
            "scenario 1: expected ActiveView::Home on boot, got {:?}",
            rt.state.active_view
        ));
    }
    assert_no_overflows(rt, "scenario 1 (seeded vault)")
}

fn scenario_2_block_editing(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    // Create page via Cmd+N.
    send_cmd(rt, 'n', false);
    pump_until(rt, "scenario 2: create Untitled 1.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Untitled 1.md")
    })?;

    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        doc.title_edit.replace_text("Smoke Notes");

        // Heading live prefix: `# `
        doc.blocks[0].edit = TextEdit::new("# Overview").rich();
        check_live_prefix(doc, 0);
        let b0 = &doc.blocks[0];
        assert!(
            matches!(b0.kind, EditorBlockKind::Heading { level: 1 }) && b0.edit.text == "Overview",
            "expected H1 Overview"
        );
        move_caret_to_end(&mut doc.blocks[0].edit);

        // Enter split -> block 1 paragraph
        let idx1 = split_block_on_enter(doc, 0);
        doc.blocks[idx1].edit = TextEdit::new("- [ ] First task").rich();
        check_live_prefix(doc, idx1);
        assert!(matches!(
            doc.blocks[idx1].kind,
            EditorBlockKind::Todo { checked: false }
        ));
        move_caret_to_end(&mut doc.blocks[idx1].edit);

        // Enter split -> empty todo -> Backspace downgrades to paragraph
        let idx2 = split_block_on_enter(doc, idx1);
        doc.blocks[idx2].edit.anchor = 0;
        doc.blocks[idx2].edit.focus = 0;
        backspace_at_start(doc, idx2);
        assert!(matches!(doc.blocks[idx2].kind, EditorBlockKind::Paragraph));

        // Bullet live prefix + Tab indent
        doc.blocks[idx2].edit = TextEdit::new("- Bullet item").rich();
        check_live_prefix(doc, idx2);
        assert!(matches!(doc.blocks[idx2].kind, EditorBlockKind::Bullet));
        let indented = indent_block(doc, idx2, 1);
        assert!(indented && doc.blocks[idx2].indent == 1);
        move_caret_to_end(&mut doc.blocks[idx2].edit);

        // Enter split -> empty bullet -> outdent -> downgrade -> paragraph for `/` slash menu
        let idx3 = split_block_on_enter(doc, idx2);
        doc.blocks[idx3].indent = 0;
        doc.blocks[idx3].kind = EditorBlockKind::Paragraph;
        doc.blocks[idx3].edit = TextEdit::new("/quo").rich();
        sync_slash_menu(doc, idx3);
        let applied = apply_slash_command(doc, SlashCommand::Quote);
        assert!(applied && matches!(doc.blocks[idx3].kind, EditorBlockKind::Quote));
        doc.blocks[idx3].edit = TextEdit::new("Quoted wisdom").rich();
        move_caret_to_end(&mut doc.blocks[idx3].edit);

        // Enter split + Backspace merge check across two paragraphs
        let idx4 = split_block_on_enter(doc, idx3);
        doc.blocks[idx4].edit = TextEdit::new("Alpha ").rich();
        move_caret_to_end(&mut doc.blocks[idx4].edit);
        let idx5 = split_block_on_enter(doc, idx4);
        doc.blocks[idx5].edit = TextEdit::new("Beta").rich();
        doc.blocks[idx5].edit.anchor = 0;
        doc.blocks[idx5].edit.focus = 0;
        let merged = backspace_at_start(doc, idx5);
        assert_eq!(merged, Some(idx4));
        assert_eq!(doc.blocks[idx4].edit.text, "Alpha Beta");
        doc.mark_dirty();
    });

    // Save via Cmd+S.
    send_cmd(rt, 's', false);
    pump_until(rt, "scenario 2: save completes", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| !d.dirty && !d.save_in_flight && d.rev.0 >= 2)
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 2: failed to read saved markdown: {e}"))?;
    for expected in [
        "# Overview",
        "- [ ] First task",
        "  - Bullet item",
        "> Quoted wisdom",
        "Alpha Beta",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 2: expected {expected:?} in saved markdown:\n{disk}"
            ));
        }
    }
    if disk.contains("<!--") {
        return Err(format!(
            "scenario 2: saved markdown must not contain HTML comments:\n{disk}"
        ));
    }

    assert_no_overflows(rt, "scenario 2 (block editing)")
}

fn scenario_3_wikilink_and_backlinks(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let rev_before = rt
        .state
        .doc
        .as_ref()
        .ok_or_else(|| "scenario 3: missing doc".to_owned())?
        .rev;
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        let last = doc.blocks.len() - 1;
        let next_idx = split_block_on_enter(doc, last);
        doc.blocks[next_idx].kind = EditorBlockKind::Paragraph;
        doc.blocks[next_idx].indent = 0;
        doc.blocks[next_idx].edit = TextEdit::new("See [[Rain").rich();
        let end = doc.blocks[next_idx].edit.text.len();
        doc.blocks[next_idx].edit.anchor = end;
        doc.blocks[next_idx].edit.focus = end;
        sync_wikilink_menu(doc, next_idx);
        let ok = apply_wikilink_selection(doc, "Rain Guide");
        assert!(ok, "wikilink selection should apply");
    });

    send_cmd(rt, 's', false);
    pump_until(rt, "scenario 3: save wikilink", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| !d.dirty && !d.save_in_flight && d.rev > rev_before)
    })
    .map_err(|e| {
        let d = rt.state.doc.as_ref();
        format!(
            "{e} (rev_before={}, rev_now={:?}, dirty={:?}, in_flight={:?}, conflict={:?}, notice={:?}, blocks={:?})",
            rev_before.0,
            d.map(|x| x.rev.0),
            d.map(|x| x.dirty),
            d.map(|x| x.save_in_flight),
            d.and_then(|x| x.conflict.as_ref().map(|c| c.current_rev.0)),
            rt.state.status_notice,
            d.map(|x| x.to_core_blocks()),
        )
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 3: read markdown failed: {e}"))?;
    if !disk.contains("[[Rain Guide]]") {
        let d = rt.state.doc.as_ref();
        return Err(format!(
            "scenario 3: expected [[Rain Guide]] on disk (rev_before={}, rev_after={:?}, dirty={:?}, in_flight={:?}, blocks={:?}):\n{disk}",
            rev_before.0,
            d.map(|x| x.rev.0),
            d.map(|x| x.dirty),
            d.map(|x| x.save_in_flight),
            d.map(|x| x.to_core_blocks()),
        ));
    }

    // Navigate to target page and toggle Backlinks panel via Cmd+Shift+B.
    rt.update(|app, _tx| {
        app.open_page("Rain Guide.md");
    });
    pump_until(rt, "scenario 3: open Rain Guide.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Rain Guide.md")
    })?;

    send_cmd(rt, 'b', true);
    pump_until(rt, "scenario 3: backlinks loaded", |app| {
        app.backlinks_open
            && app.backlinks.for_path.as_ref().map(PagePath::as_str) == Some("Rain Guide.md")
            && app
                .backlinks
                .backlinks
                .iter()
                .any(|b| b.source_path.as_str() == "Untitled 1.md")
    })?;

    assert_no_overflows(rt, "scenario 3 (wikilink & backlinks)")
}

fn scenario_4_aggregated_todos(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let open_before = rt.state.open_todo_count();

    // Open Aggregated Todos view (the dedicated shortcut yields to open tabs).
    rt.update(|app, _tx| app.open_todos_view());
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 4: todos loaded", |app| {
        app.active_view == ActiveView::Todos
            && app.todos.items.iter().any(|t| t.text == "First task")
    })?;
    assert_no_overflows(rt, "scenario 4 (todos view open)")?;

    let target = rt
        .state
        .todos
        .items
        .iter()
        .find(|t| t.text == "First task")
        .cloned()
        .ok_or_else(|| "scenario 4: missing 'First task' in todos".to_owned())?;

    rt.update(move |app, _tx| {
        app.toggle_aggregated_todo(target.page_path, target.block_index, true);
    });
    pump_until(rt, "scenario 4: sidebar badge decremented", |app| {
        app.open_todo_count() == open_before.saturating_sub(1)
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 4: failed to read Untitled 1.md: {e}"))?;
    if !disk.contains("- [x] First task") {
        return Err(format!(
            "scenario 4: expected '- [x] First task' on disk:\n{disk}"
        ));
    }

    let done_todos = tokio_rt
        .block_on(client.list_todos(TodoFilter::Done, None))
        .map_err(|e| format!("scenario 4: list_todos failed: {e}"))?;
    if !done_todos.iter().any(|t| t.text == "First task") {
        return Err("scenario 4: index did not report 'First task' as done".into());
    }

    assert_no_overflows(rt, "scenario 4 (todos toggled)")
}

fn scenario_5_quick_switcher(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    // Open Cmd+K quick switcher.
    send_cmd(rt, 'k', false);
    pump_until(rt, "scenario 5: palette opened", |app| app.palette_open)?;

    rt.update(|app, _tx| {
        app.palette.query.replace_text("Quoted wisdom");
        app.refresh_palette_search();
    });
    pump_until(rt, "scenario 5: FTS5 hit found", |app| {
        app.palette.hits.iter().any(
            |h| matches!(h, rain_core::SearchHit::Page(h) if h.path.as_str() == "Untitled 1.md"),
        )
    })?;
    assert_no_overflows(rt, "scenario 5 (palette open)")?;

    rt.update(|app, _tx| {
        let hit_idx = palette::build_entries(app)
            .iter()
            .position(|e| {
                matches!(
                    e,
                    palette::PaletteEntry::Hit(rain_core::SearchHit::Page(h))
                        if h.path.as_str() == "Untitled 1.md"
                )
            })
            .unwrap_or(0);
        app.palette.selected = hit_idx;
        let ok = palette::execute_selected(app);
        assert!(ok, "execute_selected should open matched page");
    });

    pump_until(rt, "scenario 5: jumped to Untitled 1.md", |app| {
        !app.palette_open
            && app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Untitled 1.md")
    })?;

    assert_no_overflows(rt, "scenario 5 (after palette jump)")
}

fn scenario_6_device_pairing(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
) -> Result<(), String> {
    // Open Connect Device modal via Cmd+Shift+P.
    send_cmd(rt, 'p', true);
    pump_until(rt, "scenario 6: pair modal ready", |app| {
        app.pair_modal_open && app.pair_modal.active_pair.is_some()
    })?;

    let pair = rt
        .state
        .pair_modal
        .active_pair
        .as_ref()
        .ok_or_else(|| "scenario 6: missing active pairing session".to_owned())?
        .clone();
    if pair.qr_modules.is_empty() {
        return Err("scenario 6: expected non-empty QR matrix".into());
    }
    if !pair.uri.starts_with("rain://pair?") {
        return Err(format!("scenario 6: unexpected pairing URI: {}", pair.uri));
    }
    assert_no_overflows(rt, "scenario 6 (pair modal with QR)")?;

    // Claim pairing with a second RainClient.
    let (paired, claim_info) = tokio_rt
        .block_on(RainClient::pair_claim(&pair.uri, "Smoke Companion"))
        .map_err(|e| format!("scenario 6: pair_claim failed: {e}"))?;
    let paired_pages = tokio_rt
        .block_on(paired.list_pages(None))
        .map_err(|e| format!("scenario 6: paired list_pages failed: {e}"))?;
    if paired_pages.len() < 3 {
        return Err(format!(
            "scenario 6: expected >=3 pages via paired client, got {}",
            paired_pages.len()
        ));
    }

    // Refresh device list, revoke paired device, confirm immediate rejection.
    rt.update(|app, _tx| {
        app.refresh_devices();
    });
    let dev_id = claim_info.device_id.clone();
    pump_until(rt, "scenario 6: paired device listed", |app| {
        app.pair_modal.devices.iter().any(|d| d.id == dev_id)
    })?;

    let revoke_id = claim_info.device_id.clone();
    rt.update(move |app, _tx| {
        app.revoke_paired_device(&revoke_id);
    });
    let check_id = claim_info.device_id;
    pump_until(rt, "scenario 6: device revoked", |app| {
        app.pair_modal
            .devices
            .iter()
            .any(|d| d.id == check_id && d.revoked)
    })?;

    match tokio_rt.block_on(paired.list_pages(None)) {
        Err(ClientError::Unauthorized(_)) => {}
        other => {
            return Err(format!(
                "scenario 6: expected Unauthorized after revoke, got {other:?}"
            ));
        }
    }

    // Dismiss modal with Escape.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    if rt.state.pair_modal_open {
        return Err("scenario 6: Escape did not dismiss pair modal".into());
    }

    assert_no_overflows(rt, "scenario 6 (after dismiss)")
}

fn scenario_7_live_websocket_reload(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    rt.update(|app, _tx| {
        app.open_page("Welcome.md");
    });
    pump_until(rt, "scenario 7: open Welcome.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Welcome.md" && !d.dirty)
    })?;

    let rev_before = rt
        .state
        .doc
        .as_ref()
        .ok_or_else(|| "scenario 7: missing doc".to_owned())?
        .rev;

    let welcome_path =
        PagePath::new("Welcome.md").map_err(|e| format!("scenario 7: bad path: {e}"))?;
    let marker = "Live websocket smoke ping";
    tokio_rt
        .block_on(client.append_markdown(&welcome_path, marker, None))
        .map_err(|e| format!("scenario 7: external append failed: {e}"))?;

    pump_until(rt, "scenario 7: live WebSocket reload", |app| {
        let Some(doc) = app.doc.as_ref() else {
            return false;
        };
        if doc.path.as_str() != "Welcome.md" || doc.rev <= rev_before {
            return false;
        }
        doc.to_core_blocks().iter().any(|b| match &b.kind {
            BlockKind::Paragraph { text } => text.contains(marker),
            _ => false,
        })
    })?;

    assert_no_overflows(rt, "scenario 7 (live WS reload)")
}

const EDIT_SHEET: &str = "\
# rain-spreadsheet 1

@sheet Data
@kept D2 =WEBSERVICE(\"https://example.test/edit\")
@rows 1
Name\tValue\tDouble\tKept
Alpha\t1\t=B2*2\tcached
Beta\t2\t=B3*2\t
Total\t=SUM(B2:B3)\t=SUM(C2:C3)\t

@sheet Other
@rows 1
Other

@sheet Spill
@rows 1
Spill\t=SEQUENCE(2,2)
";

const BUDGET_SHEET: &str = "\
# rain-spreadsheet 1

@sheet Budget
@columns A=130 B=96 G=50
@frozen rows=1 columns=1
@format A1:C1 bold
@format A5:C5 bold fill=blue
@format A6 fill=rose
@format B6 fill=amber
@format C6 fill=green
@format D6 fill=blue
@format E6 fill=violet
@format F6 fill=grey
@format B2:C4 \"$#,##0.00\"
@kept E2 =WEBSERVICE(\"https://example.test/a b\")
@kept E3 =FORECAST.ETS(1,2,3)
@rows 1
Category\tPlanned\tActual\tNotes\tKept\tError\tId
Rent\t1450\t1450\tA very long note that must be cut off at the cell edge\t42\t=1/0\t1234567890123
Groceries\t600\t512.4\tshort\t\t\t9
Total\t=SUM(B2:B3)\t=SUM(C2:C3)\t\t\t\t
Quoted\t'0123\t4\t5\t6\t7\t8
Rose\tAmber\tGreen\tBlue\tViolet\tGrey

@sheet Summary
@rows 1
Spent\t=Budget!C4
Other\t=Budget!B4
";

const CHART_SHEET: &str =
    "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nMonth\tSpent\nJan\t10\nFeb\t20\nMar\t30\n";

pub(crate) fn write_spreadsheet_fixtures(vault: &std::path::Path) -> Result<(), String> {
    fs::write(vault.join("Budget.sheet"), BUDGET_SHEET)
        .map_err(|e| format!("scenario 8: write Budget.sheet: {e}"))?;
    fs::write(vault.join("Charts.sheet"), CHART_SHEET)
        .map_err(|e| format!("scenario 37: write Charts.sheet: {e}"))?;
    fs::write(
        vault.join("Damaged.sheet"),
        "# rain-spreadsheet 2\n\n@sheet Future\n@rows 1\nnewer file\n",
    )
    .map_err(|e| format!("scenario 8: write Damaged.sheet: {e}"))?;
    let mut large = String::from("# rain-spreadsheet 1\n\n@sheet Big\n@rows 1\n");
    for row in 0..300 {
        for col in 0..30 {
            if col > 0 {
                large.push('\t');
            }
            let _ = write!(large, "r{}c{}", row + 1, col + 1);
        }
        large.push('\n');
    }
    fs::write(vault.join("Large.sheet"), large)
        .map_err(|e| format!("scenario 8: write Large.sheet: {e}"))?;
    fs::write(
        vault.join("Bottom.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bottom\n@columns A=160\n@rows 1048573\nRow one\nRow two\nRow three\nRow four\n@rows 1048576 B\nlast cell\n",
    )
    .map_err(|e| format!("scenario 8: write Bottom.sheet: {e}"))?;
    fs::write(vault.join("Edit.sheet"), EDIT_SHEET)
        .map_err(|e| format!("scenario 9: write Edit.sheet: {e}"))?;
    fs::write(vault.join("Menus.sheet"), MENUS_SHEET)
        .map_err(|e| format!("scenario 11: write Menus.sheet: {e}"))?;
    fs::write(vault.join("Picking.sheet"), PICK_SHEET)
        .map_err(|e| format!("scenario 13: write Picking.sheet: {e}"))?;
    fs::write(vault.join("Clipboard.sheet"), CLIPBOARD_SHEET)
        .map_err(|e| format!("scenario 13: write Clipboard.sheet: {e}"))?;
    fs::write(vault.join("SortFilter.sheet"), SORT_FILTER_SHEET)
        .map_err(|e| format!("scenario 14: write SortFilter.sheet: {e}"))?;
    Ok(())
}

const SORT_FILTER_SHEET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:D1 bold\n@rows 1\nName\tAmount\tWhen\tDouble\nBeta\t20\t2026-02-01\t=B2*2\nAlpha\t5\t2026-01-01\t=B3*2\nGamma\t10\t2026-03-01\t=B4*2\nDelta\t\t2026-04-01\t=B5*2\n";

const CLIPBOARD_SHEET: &str = "# rain-spreadsheet 1

@sheet Data
@format A1:C1 bold
@rows 1
1	10	=A1*B1	=SUM(A1:A2)
2	20
3	30
";

const MENUS_SHEET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=120 B=90 C=90\n@frozen rows=1\n@rows 1\nLabel\tTotal\tCheck\nItem 1\t10\t=B2*2\nItem 2\t20\t=B3*2\nSum\t=SUM(B2:B3)\t=B4*2\n\n@sheet Notes\n@rows 1\nHello\n";

const PICK_SHEET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t2\t3\n4\t5\t6\n7\t8\t9\n\n@sheet My Sheet\n@rows 1\n10\t20\n30\t40\n";

fn send_key(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn scenario_8_spreadsheet(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let budget = SpreadsheetPath::new("Budget.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.refresh_spreadsheets();
    });
    pump_until(rt, "scenario 8: spreadsheets listed", |app| {
        app.spreadsheets
            .iter()
            .any(|sheet| sheet.path.as_str() == "Budget.sheet")
    })?;
    // Opening from the sidebar row proves the Spreadsheet entry and own icon work.
    rt.click("sidebar-spreadsheet-Budget.sheet");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 8: open Budget and load A1", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Budget")
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (spreadsheet open)")?;

    // Sidebar row has its own spreadsheet icon.
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sidebar-spreadsheet-Budget.sheet"))
    {
        return Err("scenario 8: spreadsheet sidebar row missing".into());
    }

    if rt.state.spreadsheet.formula_contents() != "Category" {
        return Err(format!(
            "scenario 8: initial formula bar wrong: {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }
    // Mouse click selects a cell; drag extends; header clicks select whole rows/columns.
    let cell_rect = |rt: &Runtime<RainApp>, key: &str| -> Result<[f32; 4], String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .ok_or_else(|| format!("scenario 8: missing element {key}"))
    };
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(0, 0));
    });
    rt.frame(1.0 / 60.0);
    let c2 = cell_rect(rt, "sheet-grid-cell-1-2")?;
    rt.pointer_move(c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.pointer_down(c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.pointer_up(c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 2) {
        return Err(format!(
            "scenario 8: mouse click selected {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    let d2 = cell_rect(rt, "sheet-grid-cell-1-3")?;
    rt.pointer_move(c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.pointer_down(c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.pointer_move(d2[0] + d2[2] * 0.5, d2[1] + d2[3] * 0.5);
    rt.pointer_up(d2[0] + d2[2] * 0.5, d2[1] + d2[3] * 0.5);
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 2)
        || rt.state.spreadsheet.selection.focus != crate::ui::grid::GridCellPos::new(1, 3)
    {
        return Err(format!(
            "scenario 8: mouse drag selected {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    let col_head = cell_rect(rt, "sheet-grid-colhead-1")?;
    rt.pointer_move(
        col_head[0] + col_head[2] * 0.5,
        col_head[1] + col_head[3] * 0.5,
    );
    rt.pointer_down(
        col_head[0] + col_head[2] * 0.5,
        col_head[1] + col_head[3] * 0.5,
    );
    rt.pointer_up(
        col_head[0] + col_head[2] * 0.5,
        col_head[1] + col_head[3] * 0.5,
    );
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.selection.kind != crate::ui::grid::GridSelectionKind::Columns
        || rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(0, 1)
    {
        return Err(format!(
            "scenario 8: column header click selected {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    // Whole column stats come from the server (larger than loaded cells).
    pump_until(rt, "scenario 8: whole column stats", |app| {
        app.spreadsheet
            .stats
            .as_ref()
            .is_some_and(|stats| (stats.sum - 4100.0).abs() < 1e-6 && stats.count == 6)
    })?;
    let row_head = cell_rect(rt, "sheet-grid-rowhead-1")?;
    rt.pointer_move(
        row_head[0] + row_head[2] * 0.5,
        row_head[1] + row_head[3] * 0.5,
    );
    rt.pointer_down(
        row_head[0] + row_head[2] * 0.5,
        row_head[1] + row_head[3] * 0.5,
    );
    rt.pointer_up(
        row_head[0] + row_head[2] * 0.5,
        row_head[1] + row_head[3] * 0.5,
    );
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.selection.kind != crate::ui::grid::GridSelectionKind::Rows
        || rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 0)
    {
        return Err(format!(
            "scenario 8: row header click selected {:?}",
            rt.state.spreadsheet.selection
        ));
    }

    // Select via keyboard: B2 -> C2 extends the range with Shift, then stats over B2:C2.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(1, 1));
    });
    send_key(rt, Key::Right, Mods::SHIFT);
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 1)
        || rt.state.spreadsheet.selection.focus != crate::ui::grid::GridCellPos::new(1, 2)
    {
        return Err(format!(
            "scenario 8: shift-right selection wrong: {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    pump_until(rt, "scenario 8: selection stats", |app| {
        app.spreadsheet.stats.is_some()
    })?;
    let stats = rt
        .state
        .spreadsheet
        .stats
        .as_ref()
        .ok_or_else(|| "scenario 8: missing stats".to_owned())?;
    if (stats.sum - 2900.0).abs() > 1e-6 || stats.average != Some(1450.0) || stats.count != 2 {
        return Err(format!(
            "scenario 8: unexpected selection B2:C2 stats sum {} avg {:?} count {}",
            stats.sum, stats.average, stats.count
        ));
    }
    rt.frame(1.0 / 60.0);
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-stat-sum")
            && e.text.as_deref().is_some_and(|t| t.contains("2900"))
    }) {
        return Err("scenario 8: stats text missing".into());
    }

    // Keyboard navigation: arrows, Tab, Return, Home/End, Cmd+arrows, Cmd-A and paging.
    let pos = crate::ui::grid::GridCellPos::new;
    let set_sel = |rt: &mut Runtime<RainApp>, row: usize, col: usize| {
        rt.update(|app, _tx| {
            app.spreadsheet
                .set_selection(crate::ui::grid::GridSelection::single(row, col));
        });
        rt.frame(1.0 / 60.0);
    };
    let anchor = |rt: &Runtime<RainApp>| rt.state.spreadsheet.selection.anchor;
    set_sel(rt, 0, 0);
    send_key(rt, Key::Right, Mods::default());
    send_key(rt, Key::Tab, Mods::default());
    if anchor(rt) != pos(0, 2) {
        return Err(format!("scenario 8: Right+Tab moved to {:?}", anchor(rt)));
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Edit {
        return Err(format!(
            "scenario 8: Return started mode {:?}",
            rt.state.spreadsheet.edit.mode
        ));
    }
    send_key(rt, Key::Escape, Mods::default());
    set_sel(rt, 1, 2);
    send_key(rt, Key::Home, Mods::default());
    if anchor(rt) != pos(1, 0) {
        return Err(format!("scenario 8: Home moved to {:?}", anchor(rt)));
    }
    send_key(rt, Key::End, Mods::default());
    if anchor(rt) != pos(1, 6) {
        return Err(format!("scenario 8: End moved to {:?}", anchor(rt)));
    }
    send_key(rt, Key::Home, Mods::CMD);
    if anchor(rt) != pos(0, 0) {
        return Err(format!("scenario 8: Cmd+Home moved to {:?}", anchor(rt)));
    }
    send_key(rt, Key::End, Mods::CMD);
    if anchor(rt) != pos(5, 6) {
        return Err(format!("scenario 8: Cmd+End moved to {:?}", anchor(rt)));
    }
    set_sel(rt, 1, 1);
    send_key(rt, Key::Down, Mods::CMD);
    if anchor(rt) != pos(5, 1) {
        return Err(format!("scenario 8: Cmd+Down moved to {:?}", anchor(rt)));
    }
    set_sel(rt, 1, 1);
    send_key(rt, Key::Right, Mods::CMD);
    if anchor(rt) != pos(1, 6) {
        return Err(format!("scenario 8: Cmd+Right moved to {:?}", anchor(rt)));
    }
    send_key(rt, Key::Command('a'), Mods::CMD);
    if anchor(rt) != pos(0, 0)
        || rt.state.spreadsheet.selection.focus
            != pos(
                rain_core::MAX_ROWS as usize - 1,
                rain_core::MAX_COLUMNS as usize - 1,
            )
    {
        return Err(format!(
            "scenario 8: Cmd+A selected {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    set_sel(rt, 0, 0);
    send_key(rt, Key::PageDown, Mods::default());
    if anchor(rt).row == 0 {
        return Err("scenario 8: PageDown did not move selection".into());
    }
    let page_row = anchor(rt).row;
    pump_until(rt, "scenario 8: PageDown scrolled into view", |app| {
        app.spreadsheet.grid.scroll_offset().1 > 1.0
    })?;
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(&format!("sheet-grid-cell-{page_row}-0")))
    {
        return Err("scenario 8: PageDown target row not mounted".into());
    }
    send_key(rt, Key::PageUp, Mods::default());
    send_key(rt, Key::Home, Mods::CMD);
    if anchor(rt) != pos(0, 0) {
        return Err(format!("scenario 8: Cmd+Home moved to {:?}", anchor(rt)));
    }
    rt.update(|_, tx| {
        tx.scroll_to_instant("sheet-grid-viewport", 0.0, 0.0);
    });
    pump_until(rt, "scenario 8: scroll reset", |app| {
        app.spreadsheet.grid.scroll_offset().1 <= 0.5
    })?;
    // Kept Value, error, formula bar and marks.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(1, 4));
    });
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.formula_contents() != "=WEBSERVICE(\"https://example.test/a b\")" {
        return Err(format!(
            "scenario 8: kept formula bar wrong: {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }
    if !rt
        .state
        .spreadsheet
        .formula_reason()
        .is_some_and(|reason| reason.contains("Kept Value"))
    {
        return Err("scenario 8: kept value reason missing".into());
    }
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-grid-cell-1-4-mark") && e.text.as_deref() == Some("K")
    }) {
        return Err("scenario 8: kept value mark missing".into());
    }
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(1, 5));
    });
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .spreadsheet
        .formula_reason()
        .is_some_and(|reason| reason.contains("divides by zero"))
    {
        return Err("scenario 8: error reason missing".into());
    }
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-grid-cell-1-5-mark") && e.text.as_deref() == Some("▲")
    }) {
        return Err("scenario 8: error mark missing".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|e| e.text.as_deref() == Some("###"))
    {
        let g2 = rt
            .state
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("G2").unwrap())
            .map(|c| (c.displayed.clone(), c.value_type));
        return Err(format!(
            "scenario 8: wide number did not show ###; G2={g2:?} cell_text={:?}",
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref().is_some_and(|k| k.contains("cell-1-6")))
                .map(|e| (e.key.clone(), e.text.clone(), e.label.clone()))
                .collect::<Vec<_>>()
        ));
    }
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(4, 1));
    });
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.formula_contents() != "0123" {
        return Err(format!(
            "scenario 8: quoted text formula bar wrong: {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }

    // Accessibility: address, value and error state.
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-grid-cell-1-5")
            && e.label
                .as_deref()
                .is_some_and(|l| l.contains("F2") && l.contains("#DIV/0!") && l.contains("error"))
    }) {
        return Err("scenario 8: cell accessibility label missing address/value/error".into());
    }

    // Selection scrolls into view horizontally past the frozen panes.
    set_sel(rt, 1, 20);
    send_key(rt, Key::Right, Mods::default());
    pump_until(rt, "scenario 8: horizontal reveal", |app| {
        app.spreadsheet.grid.scroll_offset().0 > 1.0
    })?;
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-grid-cell-1-21") && e.visible[2] > 0.0 && e.visible[3] > 0.0
    }) {
        return Err("scenario 8: horizontally revealed cell missing".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-grid-cell-1-0") && e.visible[2] > 0.0)
    {
        return Err("scenario 8: frozen column cell not visible".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (scrolled past frozen panes)")?;

    // Switch Sheets and back.
    rt.update(|app, _tx| {
        app.spreadsheet.set_active_sheet(1);
    });
    pump_until(rt, "scenario 8: Summary sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Summary")
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (Summary sheet)")?;

    // Live edit from outside through the client while Budget is open (and selection kept).
    rt.update(|app, _tx| {
        app.spreadsheet.set_active_sheet(0);
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(1, 1));
    });
    pump_until(rt, "scenario 8: back on Budget", |app| {
        app.spreadsheet.active_sheet_name() == Some("Budget")
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("B2").unwrap())
    })?;
    let rev = rt
        .state
        .spreadsheet
        .overview
        .as_ref()
        .map(|overview| overview.rev)
        .ok_or_else(|| "scenario 8: missing revision".to_owned())?;
    let batch = EditBatch {
        base_rev: rev,
        ops: vec![EditOp::SetCells {
            sheet: "Budget".to_owned(),
            cells: CellAssignments(vec![rain_core::CellAssignment {
                cell: CellRef::parse_a1("B2").unwrap(),
                value: "2000".into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&budget, &batch))
        .map_err(|e| format!("scenario 8: live edit failed: {e}"))?;
    pump_until(rt, "scenario 8: live update appears", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed.contains("2,000"))
    })?;
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 1) {
        return Err("scenario 8: live update changed selection".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (live update)")?;

    // Fifty quick edits from a second client: the view moves during them and ends exact.
    let start_rev = rt
        .state
        .spreadsheet
        .rev
        .ok_or_else(|| "scenario 8: missing rev before rapid edits".to_owned())?;
    let second = RainClient::new(client.base_url(), client.token());
    let budget_for_task = budget.clone();
    let edit_task = tokio_rt.spawn(async move {
        let mut rev = start_rev;
        for value in 2001..=2050u32 {
            let batch = EditBatch {
                base_rev: rev,
                ops: vec![EditOp::SetCells {
                    sheet: "Budget".to_owned(),
                    cells: CellAssignments(vec![rain_core::CellAssignment {
                        cell: CellRef::parse_a1("B2").unwrap(),
                        value: value.to_string().into(),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            };
            let response = second
                .edit_spreadsheet(&budget_for_task, &batch)
                .await
                .map_err(|e| e.to_string())?;
            rev = response.rev;
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
        Ok::<_, String>(rev)
    });
    let mut seen_values = std::collections::BTreeSet::new();
    let rapid_deadline = Instant::now() + Duration::from_secs(8);
    while !edit_task.is_finished() {
        if Instant::now() >= rapid_deadline {
            return Err("scenario 8: rapid edits timed out".into());
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if let Some(cell) = rt
            .state
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
        {
            seen_values.insert(cell.displayed.clone());
        }
        std::thread::sleep(Duration::from_millis(6));
    }
    tokio_rt
        .block_on(edit_task)
        .map_err(|e| format!("scenario 8: rapid edit task: {e}"))?
        .map_err(|e| format!("scenario 8: rapid edit failed: {e}"))?;
    pump_until(rt, "scenario 8: rapid edits settle", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed.contains("2,050"))
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B4").unwrap())
                .is_some_and(|cell| cell.displayed.contains("2,650"))
    })?;
    if seen_values.len() < 2 {
        return Err(format!(
            "scenario 8: view did not move during rapid edits: {seen_values:?}"
        ));
    }
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 1) {
        return Err("scenario 8: rapid edits changed selection".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (rapid edits)")?;

    // Structural changes from another client keep the open Spreadsheet right:
    // contents, widths, frozen panes, Sheet tabs and the active Sheet.
    fs::write(vault.join("Structure.sheet"), BUDGET_SHEET)
        .map_err(|e| format!("scenario 8: write Structure.sheet: {e}"))?;
    let structure = SpreadsheetPath::new("Structure.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(structure.clone());
    });
    pump_until(rt, "scenario 8: open Structure.sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Budget")
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    let current_rev = tokio_rt
        .block_on(client.read_spreadsheet(&structure))
        .map_err(|e| format!("scenario 8: read rev before structural edit: {e}"))?
        .rev;
    tokio_rt
        .block_on(client.edit_spreadsheet(
            &structure,
            &EditBatch {
                base_rev: current_rev,
                ops: vec![EditOp::InsertColumns {
                    sheet: "Budget".into(),
                    column: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .map_err(|e| format!("scenario 8: insert column failed: {e}"))?;
    pump_until(rt, "scenario 8: inserted column applied", |app| {
        app.spreadsheet.active_sheet_name() == Some("Budget")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B1").unwrap())
                .is_some_and(|cell| cell.displayed == "Category")
            && app
                .spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| {
                    sheet.frozen.columns == 2
                        && sheet.frozen.rows == 1
                        && sheet.column_widths.get(&2) == Some(&130)
                        && sheet.column_widths.get(&3) == Some(&96)
                })
    })?;
    if (rt.state.spreadsheet.column_width(1) - 130.0).abs() > 0.1
        || (rt.state.spreadsheet.column_width(2) - 96.0).abs() > 0.1
    {
        return Err(format!(
            "scenario 8: widths did not move with inserted column: {} {}",
            rt.state.spreadsheet.column_width(1),
            rt.state.spreadsheet.column_width(2)
        ));
    }
    let rev_after_columns = tokio_rt
        .block_on(client.read_spreadsheet(&structure))
        .map_err(|e| format!("scenario 8: read rev after insert column: {e}"))?
        .rev;
    tokio_rt
        .block_on(client.edit_spreadsheet(
            &structure,
            &EditBatch {
                base_rev: rev_after_columns,
                ops: vec![EditOp::InsertRows {
                    sheet: "Budget".into(),
                    row: 2,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .map_err(|e| format!("scenario 8: insert row failed: {e}"))?;
    pump_until(rt, "scenario 8: inserted row applied", |app| {
        app.spreadsheet.active_sheet_name() == Some("Budget")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B3").unwrap())
                .is_some_and(|cell| cell.displayed == "Rent")
            && app
                .spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| sheet.frozen.columns == 2 && sheet.frozen.rows == 1)
    })?;
    let rev_after_rows = tokio_rt
        .block_on(client.read_spreadsheet(&structure))
        .map_err(|e| format!("scenario 8: read rev after insert row: {e}"))?
        .rev;
    tokio_rt
        .block_on(client.edit_spreadsheet(
            &structure,
            &EditBatch {
                base_rev: rev_after_rows,
                ops: vec![EditOp::RenameSheet {
                    sheet: "Budget".into(),
                    name: "Plan".into(),
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .map_err(|e| format!("scenario 8: rename sheet failed: {e}"))?;
    pump_until(rt, "scenario 8: active Sheet renamed and reloaded", |app| {
        app.spreadsheet.active_sheet_name() == Some("Plan")
            && app.spreadsheet.overview.as_ref().is_some_and(|overview| {
                overview
                    .sheets
                    .iter()
                    .map(|sheet| sheet.name.as_str())
                    .collect::<Vec<_>>()
                    == vec!["Plan", "Summary"]
            })
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B1").unwrap())
                .is_some_and(|cell| cell.displayed == "Category")
            && app
                .spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| {
                    sheet.frozen.columns == 2
                        && sheet.frozen.rows == 1
                        && sheet.column_widths.get(&2) == Some(&130)
                })
    })?;
    rt.frame(1.0 / 60.0);
    let tabs_ok = rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-tab-0") && e.label.as_deref() == Some("Plan"))
        && rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("sheet-tab-1") && e.label.as_deref() == Some("Summary")
        });
    if !tabs_ok {
        return Err("scenario 8: Sheet tabs did not update after rename".into());
    }
    let rev_after_rename = tokio_rt
        .block_on(client.read_spreadsheet(&structure))
        .map_err(|e| format!("scenario 8: read rev after rename: {e}"))?
        .rev;
    tokio_rt
        .block_on(client.edit_spreadsheet(
            &structure,
            &EditBatch {
                base_rev: rev_after_rename,
                ops: vec![EditOp::DeleteSheet {
                    sheet: "Plan".into(),
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .map_err(|e| format!("scenario 8: delete sheet failed: {e}"))?;
    pump_until(rt, "scenario 8: active Sheet deleted falls back", |app| {
        app.spreadsheet.active_sheet_name() == Some("Summary")
            && app.spreadsheet.overview.as_ref().is_some_and(|overview| {
                overview
                    .sheets
                    .iter()
                    .map(|sheet| sheet.name.as_str())
                    .collect::<Vec<_>>()
                    == vec!["Summary"]
            })
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| cell.displayed == "Spent")
            && app
                .spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| sheet.frozen.columns == 0 && sheet.frozen.rows == 0)
    })?;
    rt.frame(1.0 / 60.0);
    if rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-tab-1"))
    {
        return Err("scenario 8: stale Sheet tab after delete".into());
    }
    assert_no_overflows(rt, "scenario 8 (structural sheet changes)")?;

    // Large sheet loads only blocks around the visible part.
    let large = SpreadsheetPath::new("Large.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(large);
    });
    pump_until(rt, "scenario 8: Large.sheet visible cells", |app| {
        app.spreadsheet.active_sheet_name() == Some("Big")
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.cells.len() >= 6000
        || rt.state.spreadsheet.loaded_block_count() > crate::spreadsheet::MAX_LOADED_BLOCKS
    {
        return Err(format!(
            "scenario 8: Large.sheet loaded too much: {} cells, {} blocks",
            rt.state.spreadsheet.cells.len(),
            rt.state.spreadsheet.loaded_block_count()
        ));
    }
    // Cmd+Down past loaded blocks asks the server and moves selection when it answers.
    set_sel(rt, 0, 0);
    send_key(rt, Key::Down, Mods::CMD);
    pump_until(rt, "scenario 8: Cmd+Down server edge", |app| {
        app.spreadsheet.selection.anchor == crate::ui::grid::GridCellPos::new(299, 0)
    })?;
    set_sel(rt, 1, 0);
    send_key(rt, Key::Down, Mods::CMD | Mods::SHIFT);
    pump_until(rt, "scenario 8: Shift+Cmd+Down server edge", |app| {
        let selection = app.spreadsheet.selection;
        selection.anchor == crate::ui::grid::GridCellPos::new(1, 0)
            && selection.focus == crate::ui::grid::GridCellPos::new(299, 0)
    })?;
    assert_no_overflows(rt, "scenario 8 (large sheet edge)")?;

    // Last rows: seven-digit row heading fits and rows stay evenly spaced near 32-bit extents.
    let bottom = SpreadsheetPath::new("Bottom.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(bottom);
    });
    pump_until(rt, "scenario 8: Bottom.sheet open", |app| {
        app.spreadsheet.active_sheet_name() == Some("Bottom") && !app.spreadsheet.loading_overview
    })?;
    rt.frame(1.0 / 60.0);
    rt.update(|app, tx| {
        let (_, vh) = app.spreadsheet.grid.viewport_size();
        let total = f64::from(crate::spreadsheet::HEADING_HEIGHT)
            + f64::from(rain_core::MAX_ROWS) * f64::from(crate::spreadsheet::ROW_HEIGHT);
        let y = (total - f64::from(vh)).max(0.0);
        tx.scroll_to_instant_f64("sheet-grid-viewport", 0.0, y);
    });
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 8: last rows loaded", |app| {
        app.spreadsheet
            .cells
            .contains_key(&CellRef::parse_a1("A1048576").unwrap())
    })?;
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(
                rain_core::MAX_ROWS as usize - 1,
                0,
            ));
    });
    rt.frame(1.0 / 60.0);
    let mut row_positions: Vec<(usize, f32, f32)> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key.as_deref()?;
            let rest = key.strip_prefix("sheet-grid-row-")?;
            let row = rest.parse::<usize>().ok()?;
            Some((row, e.rect[1], e.rect[3]))
        })
        .collect();
    row_positions.sort_by_key(|item| item.0);
    if row_positions.len() < 3 {
        return Err(format!(
            "scenario 8: expected mounted bottom rows, got {:?}",
            row_positions
        ));
    }
    for window in row_positions.windows(2) {
        let (a, b) = (&window[0], &window[1]);
        if b.0 != a.0 + 1 {
            continue;
        }
        let gap = b.1 - a.1;
        if (gap - 26.0).abs() > 0.05 || (a.2 - 26.0).abs() > 0.05 {
            return Err(format!(
                "scenario 8: jitter/gap at bottom rows {a:?} {b:?} gap {gap}"
            ));
        }
    }
    let heading_ok = rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-grid-rowhead-1048575")
            && (e.label.as_deref() == Some("1048576")
                || e.accessible_name.as_deref() == Some("1048576"))
    }) || rt
        .elements()
        .iter()
        .any(|e| e.text.as_deref() == Some("1048576"));
    if !heading_ok {
        return Err("scenario 8: last row heading 1048576 missing".into());
    }
    assert_no_overflows(rt, "scenario 8 (last rows)")?;

    // Damaged / newer file opens as read-only text with an explanation.
    let damaged = SpreadsheetPath::new("Damaged.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(damaged);
    });
    pump_until(rt, "scenario 8: damaged notice", |app| {
        app.spreadsheet.damaged_problem.is_some()
    })?;
    rt.frame(1.0 / 60.0);
    let damaged_ok = rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-damaged-notice")
            && e.label.as_deref().is_some_and(|l| l.contains("read-only"))
    }) || rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-damaged-view"));
    if !damaged_ok {
        return Err("scenario 8: damaged view missing".into());
    }
    if !rt.state.spreadsheet.formula_reason().is_some() {
        return Err("scenario 8: damaged explanation missing".into());
    }
    assert_no_overflows(rt, "scenario 8 (damaged file)")?;

    // Deleted/renamed open Spreadsheet says so instead of failing.
    let budget_path = vault.join("Budget.sheet");
    rt.update(|app, _tx| {
        app.open_spreadsheet(budget.clone());
    });
    pump_until(rt, "scenario 8: reopen Budget", |app| {
        app.spreadsheet.active_sheet_name() == Some("Budget")
    })?;
    fs::remove_file(&budget_path).map_err(|e| format!("scenario 8: remove Budget.sheet: {e}"))?;
    pump_until(rt, "scenario 8: deleted notice", |app| {
        app.spreadsheet.missing_notice.is_some()
    })?;
    rt.frame(1.0 / 60.0);
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-missing-notice"))
    {
        return Err("scenario 8: missing notice not visible".into());
    }
    assert_no_overflows(rt, "scenario 8 (deleted sheet)")?;

    // Recreating at the same path loads it again.
    fs::write(&budget_path, BUDGET_SHEET)
        .map_err(|e| format!("scenario 8: recreate Budget.sheet: {e}"))?;
    pump_until(rt, "scenario 8: recreated sheet reloads", |app| {
        app.spreadsheet.missing_notice.is_none()
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 8 (recreated sheet)")?;

    // Renaming elsewhere follows the new path and keeps selection and scroll.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(1, 1));
    });
    rt.frame(1.0 / 60.0);
    let moved = SpreadsheetPath::new("Moved.sheet").map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.rename_spreadsheet(&budget, &moved, None))
        .map_err(|e| format!("scenario 8: rename failed: {e}"))?;
    pump_until(rt, "scenario 8: follow renamed sheet", |app| {
        app.spreadsheet.path.as_ref() == Some(&moved)
            && app.spreadsheet.active_sheet_name() == Some("Budget")
    })?;
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.title != "Moved" {
        return Err(format!(
            "scenario 8: renamed title wrong: {}",
            rt.state.spreadsheet.title
        ));
    }
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(1, 1) {
        return Err("scenario 8: rename lost selection".into());
    }
    pump_until(rt, "scenario 8: renamed sheet cells stay", |app| {
        app.spreadsheet
            .cells
            .contains_key(&CellRef::parse_a1("A1").unwrap())
    })?;
    assert_no_overflows(rt, "scenario 8 (renamed sheet)")?;

    Ok(())
}

fn scenario_9_sheet_editing(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let edit_path = SpreadsheetPath::new("Edit.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        app.open_spreadsheet(edit_path.clone());
    });
    pump_until(rt, "scenario 9: Edit open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app.spreadsheet.cell(0, 0).is_some()
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (open)")?;

    let select = |rt: &mut Runtime<RainApp>, row: usize, col: usize| {
        rt.update(|app, _tx| {
            app.spreadsheet
                .set_selection(crate::ui::grid::GridSelection::single(row, col));
        });
        rt.frame(1.0 / 60.0);
    };
    let type_text = |rt: &mut Runtime<RainApp>, text: &str| {
        for ch in text.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        }
    };
    // The selected grid cell announces the cell address and contents.
    let label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-cell-0-0"))
        .and_then(|e| e.label)
        .unwrap_or_default();
    if !label.contains("A1") || !label.contains("Name") {
        return Err(format!("scenario 9: cell label wrong: {label:?}"));
    }

    // Clicking the formula bar edits the same text and mirrors the cell editor.
    rt.click(SHEET_FORMULA_INPUT_KEY);
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.mode != EditMode::Edit {
        return Err(format!(
            "scenario 9: formula bar click mode {:?}",
            rt.state.spreadsheet.edit.mode
        ));
    }
    type_text(rt, "X");
    if rt.state.spreadsheet.edit.formula_buffer.text != "NameX"
        || rt.state.spreadsheet.edit.buffer.text != "NameX"
    {
        return Err("scenario 9: formula bar and cell editor text diverged".into());
    }
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.spreadsheet.formula_contents() != "Name" {
        return Err("scenario 9: formula bar Escape did not cancel".into());
    }

    // Double-clicking a cell edits its existing contents.
    let cell_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-cell-1-1"))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 9: missing B2 cell rect".to_owned())?;
    let cx = cell_rect[0] + cell_rect[2] * 0.5;
    let cy = cell_rect[1] + cell_rect[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.mode != EditMode::Edit
        || rt.state.spreadsheet.edit.buffer.text != "1"
    {
        return Err(format!(
            "scenario 9: double-click edit wrong mode={:?} text={:?}",
            rt.state.spreadsheet.edit.mode, rt.state.spreadsheet.edit.buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());

    // Typing replaces the selected cell, mirrors the formula bar, and Escape cancels.
    select(rt, 0, 0);
    type_text(rt, "Title");
    if rt.state.spreadsheet.edit.mode != EditMode::Replace
        || rt.state.spreadsheet.formula_contents() != "Title"
        || rt.state.spreadsheet.edit.formula_buffer.text != "Title"
    {
        return Err(format!(
            "scenario 9: replace typing wrong mode={:?} formula={:?} formula_buffer={:?}",
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.formula_contents(),
            rt.state.spreadsheet.edit.formula_buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.spreadsheet.edit.mode != EditMode::Select
        || rt.state.spreadsheet.formula_contents() != "Name"
    {
        return Err("scenario 9: Escape did not cancel replace typing".into());
    }

    // F2 edits contents and arrow keys move the caret.
    send_key(rt, Key::Function(2), Mods::default());
    if rt.state.spreadsheet.edit.mode != EditMode::Edit {
        return Err("scenario 9: F2 did not enter Edit mode".into());
    }
    send_key(rt, Key::Left, Mods::default());
    send_key(rt, Key::Left, Mods::default());
    type_text(rt, "X");
    if rt.state.spreadsheet.edit.buffer.text != "NaXme" {
        return Err(format!(
            "scenario 9: arrow keys moved caret wrong: {:?}",
            rt.state.spreadsheet.edit.buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.spreadsheet.formula_contents() != "Name" {
        return Err("scenario 9: Escape did not restore edited text".into());
    }

    // Enter edits existing content; Escape leaves the cell selected.
    select(rt, 1, 1);
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.spreadsheet.edit.mode != EditMode::Edit
        || rt.state.spreadsheet.edit.buffer.text != "1"
    {
        return Err(format!(
            "scenario 9: Enter edit wrong mode={:?} text={:?}",
            rt.state.spreadsheet.edit.mode, rt.state.spreadsheet.edit.buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());

    // Type down a column quickly: batches save in order and results follow.
    select(rt, 1, 1);
    type_text(rt, "10");
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(2, 1) {
        return Err(format!(
            "scenario 9: Enter did not move down: {:?}",
            rt.state.spreadsheet.selection
        ));
    }
    type_text(rt, "20");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: quick saves and results", |app| {
        let b2 = app
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|c| c.displayed == "10");
        let b3 = app
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("B3").unwrap())
            .is_some_and(|c| c.displayed == "20");
        let c2 = app
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("C2").unwrap())
            .is_some_and(|c| c.displayed == "20");
        let c4 = app
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("C4").unwrap())
            .is_some_and(|c| c.displayed == "60");
        let no_overlay = app
            .spreadsheet
            .edit
            .overlays
            .get(&edit_path)
            .is_none_or(|sheets| sheets.values().all(|cells| cells.is_empty()));
        b2 && b3 && c2 && c4 && no_overlay
    })?;
    let disk = fs::read_to_string(vault.join("Edit.sheet"))
        .map_err(|e| format!("scenario 9: read Edit.sheet: {e}"))?;
    if !disk.contains("Alpha\t10") || !disk.contains("Beta\t20") {
        return Err(format!("scenario 9: saved file missing values:\n{disk}"));
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (after edits)")?;

    // Undo and redo use the server's reversing batches for this window only.
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 9: undo B3", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B3").unwrap())
            .is_some_and(|c| c.displayed == "2")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B4").unwrap())
                .is_some_and(|c| c.displayed == "12")
    })?;
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 9: redo B3", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B3").unwrap())
            .is_some_and(|c| c.displayed == "20")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B4").unwrap())
                .is_some_and(|c| c.displayed == "30")
    })?;

    // Undoing two edits to the same cell works and redo returns the later one.
    select(rt, 11, 0);
    type_text(rt, "one");
    send_key(rt, Key::Enter, Mods::default());
    select(rt, 11, 0);
    type_text(rt, "two");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: repeated edits saved", |app| {
        app.spreadsheet
            .cell(11, 0)
            .is_some_and(|cell| cell.displayed == "two")
    })?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 9: undo same cell once", |app| {
        app.spreadsheet
            .cell(11, 0)
            .is_some_and(|cell| cell.displayed == "one")
    })?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 9: undo same cell twice", |app| {
        app.spreadsheet
            .cell(11, 0)
            .is_none_or(|cell| cell.displayed.is_empty())
    })?;
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 9: redo same cell once", |app| {
        app.spreadsheet
            .cell(11, 0)
            .is_some_and(|cell| cell.displayed == "one")
    })?;
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 9: redo same cell twice", |app| {
        app.spreadsheet
            .cell(11, 0)
            .is_some_and(|cell| cell.displayed == "two")
    })?;

    // Cmd-Z while editing text belongs to the text field.
    select(rt, 0, 0);
    send_key(rt, Key::Enter, Mods::default());
    type_text(rt, "X");
    send_cmd(rt, 'z', false);
    if rt.state.spreadsheet.edit.mode != EditMode::Edit
        || rt.state.spreadsheet.edit.buffer.text != "Name"
    {
        return Err(format!(
            "scenario 9: Cmd-Z in edit did not undo text: mode={:?} text={:?}",
            rt.state.spreadsheet.edit.mode, rt.state.spreadsheet.edit.buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());

    // Someone else changes B2 while our typed text is in the editor.
    select(rt, 1, 1);
    type_text(rt, "77");
    let overview = tokio_rt
        .block_on(client.read_spreadsheet(&edit_path))
        .map_err(|e| format!("scenario 9: read overview: {e}"))?;
    let external = EditBatch {
        base_rev: overview.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("B2").unwrap(),
                value: "999".into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&edit_path, &external))
        .map_err(|e| format!("scenario 9: external edit failed: {e}"))?;
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: conflict kept", |app| {
        app.spreadsheet.edit.conflicts.iter().any(|c| {
            c.path == edit_path && c.cell == CellRef::parse_a1("B2").unwrap() && c.raw == "77"
        })
    })?;
    pump_until(rt, "scenario 9: newer value loaded", |app| {
        app.spreadsheet
            .cell(1, 1)
            .is_some_and(|cell| cell.displayed == "999")
    })?;
    rt.frame(1.0 / 60.0);
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|c| c.path == edit_path)
        .map(|c| c.id)
        .ok_or_else(|| "scenario 9: missing conflict id".to_owned())?;
    if rt.state.spreadsheet.edit.buffer.text != "77" {
        return Err(format!(
            "scenario 9: conflict editor text lost: {:?}",
            rt.state.spreadsheet.edit.buffer.text
        ));
    }
    let conflict_ok = rt.elements().iter().any(|e| {
        e.key
            .as_deref()
            .is_some_and(|k| k == format!("sheet-conflict-text-{conflict_id}"))
            && e.text
                .as_deref()
                .is_some_and(|t| t.contains("77") && t.contains("999"))
    });
    if !conflict_ok {
        return Err("scenario 9: conflict banner missing typed and newer text".into());
    }
    rt.click(&format!("sheet-conflict-keep-{conflict_id}"));
    pump_until(rt, "scenario 9: keep mine saves", |app| {
        app.spreadsheet.edit.conflicts.is_empty()
            && app
                .spreadsheet
                .cell(1, 1)
                .is_some_and(|cell| cell.displayed == "77")
    })?;

    // A second conflict can be resolved with the newer value.
    select(rt, 1, 1);
    type_text(rt, "88");
    let overview = tokio_rt
        .block_on(client.read_spreadsheet(&edit_path))
        .map_err(|e| format!("scenario 9: read overview 2: {e}"))?;
    let external = EditBatch {
        base_rev: overview.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("B2").unwrap(),
                value: "555".into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&edit_path, &external))
        .map_err(|e| format!("scenario 9: external edit 2 failed: {e}"))?;
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: second conflict kept", |app| {
        app.spreadsheet.edit.conflicts.iter().any(|c| {
            c.path == edit_path && c.cell == CellRef::parse_a1("B2").unwrap() && c.raw == "88"
        })
    })?;
    pump_until(rt, "scenario 9: newer 555 loaded", |app| {
        app.spreadsheet
            .cell(1, 1)
            .is_some_and(|cell| cell.displayed == "555")
    })?;
    let conflict_id = rt
        .state
        .spreadsheet
        .edit
        .conflicts
        .iter()
        .find(|c| c.path == edit_path)
        .map(|c| c.id)
        .ok_or_else(|| "scenario 9: missing conflict id 2".to_owned())?;
    rt.click(&format!("sheet-conflict-theirs-{conflict_id}"));
    pump_until(rt, "scenario 9: use theirs restores newer", |app| {
        app.spreadsheet.edit.conflicts.is_empty()
            && app
                .spreadsheet
                .cell(1, 1)
                .is_some_and(|cell| cell.displayed == "555")
            && app.spreadsheet.formula_contents() == "555"
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (conflicts)")?;

    // Arrow keys while typing save and move; Delete clears the selection.
    select(rt, 5, 0);
    type_text(rt, "Arrow");
    send_key(rt, Key::Right, Mods::default());
    if rt.state.spreadsheet.selection.anchor != crate::ui::grid::GridCellPos::new(5, 1)
        || rt.state.spreadsheet.edit.mode != EditMode::Select
    {
        return Err(format!(
            "scenario 9: arrow in typing mode wrong sel={:?} mode={:?}",
            rt.state.spreadsheet.selection, rt.state.spreadsheet.edit.mode
        ));
    }
    pump_until(rt, "scenario 9: arrow saved", |app| {
        app.spreadsheet
            .cell(5, 0)
            .is_some_and(|cell| cell.displayed == "Arrow")
    })?;
    select(rt, 5, 0);
    send_key(rt, Key::Delete, Mods::default());
    pump_until(rt, "scenario 9: Delete cleared", |_| {
        !fs::read_to_string(vault.join("Edit.sheet"))
            .unwrap_or_default()
            .contains("Arrow")
    })?;

    // A composed first character from an input method is not lost.
    select(rt, 5, 2);
    rt.ime(Ime::Commit("é".into()));
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.mode != EditMode::Replace
        || rt.state.spreadsheet.edit.buffer.text != "é"
        || rt.state.spreadsheet.formula_contents() != "é"
    {
        return Err(format!(
            "scenario 9: IME first character wrong mode={:?} buffer={:?}",
            rt.state.spreadsheet.edit.mode, rt.state.spreadsheet.edit.buffer.text
        ));
    }
    send_key(rt, Key::Escape, Mods::default());

    // Switching Sheets commits typed text before leaving the Sheet.
    select(rt, 5, 0);
    type_text(rt, "switch");
    rt.click("sheet-tab-1");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 9: switch commits while leaving", |app| {
        app.spreadsheet.active_sheet_name() == Some("Other")
            && fs::read_to_string(vault.join("Edit.sheet"))
                .unwrap_or_default()
                .contains("switch")
    })?;
    rt.click("sheet-tab-0");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 9: switch back shows saved text", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cell(5, 0)
                .is_some_and(|cell| cell.displayed == "switch")
    })?;

    // A failed save keeps the typed text and can be retried.
    select(rt, 5, 4);
    let real_client = rt.state.client.clone();
    rt.update(|app, _tx| {
        app.client = RainClient::new("http://127.0.0.1:1", "bad");
    });
    type_text(rt, "kept");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: failed save kept", |app| {
        app.spreadsheet.edit.failure.is_some()
            && app
                .spreadsheet
                .edit
                .overlays
                .get(&edit_path)
                .and_then(|sheets| sheets.get("Data"))
                .and_then(|cells| cells.get(&CellRef::parse_a1("E6").unwrap()))
                .is_some_and(|overlay| overlay.raw == "kept")
    })?;
    rt.frame(1.0 / 60.0);
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-save-failure"))
    {
        return Err("scenario 9: failed save banner missing".into());
    }
    rt.update(|app, _tx| {
        app.client = real_client;
    });
    rt.click("sheet-save-retry");
    pump_until(rt, "scenario 9: retry saved", |app| {
        app.spreadsheet.edit.failure.is_none()
            && app
                .spreadsheet
                .cell(5, 4)
                .is_some_and(|cell| cell.displayed == "kept")
    })?;

    // Opening another file commits pending typing and saves it in the background.
    select(rt, 6, 0);
    type_text(rt, "across");
    let other = SpreadsheetPath::new("Moved.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(other.clone());
    });
    pump_until(rt, "scenario 9: old edit saved after open", |app| {
        app.spreadsheet.path.as_ref() == Some(&other)
            && fs::read_to_string(vault.join("Edit.sheet"))
                .unwrap_or_default()
                .contains("across")
    })?;
    rt.update(|app, _tx| {
        app.open_spreadsheet(edit_path.clone());
    });
    pump_until(rt, "scenario 9: Edit reopened", |app| {
        app.spreadsheet.path.as_ref() == Some(&edit_path)
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app.spreadsheet.cell(0, 0).is_some()
    })?;

    // Undo scrolls to the cell it changed.
    select(rt, 59, 0);
    type_text(rt, "far");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: far cell saved", |app| {
        app.spreadsheet
            .cell(59, 0)
            .is_some_and(|cell| cell.displayed == "far")
    })?;
    rt.update(|_, tx| {
        tx.scroll_to_instant("sheet-grid-viewport", 0.0, 0.0);
    });
    pump_until(rt, "scenario 9: scrolled top", |app| {
        app.spreadsheet.grid.scroll_offset().1 <= 0.5
    })?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 9: undo scrolls to change", |app| {
        app.spreadsheet.grid.scroll_offset().1 > 100.0
            && !fs::read_to_string(vault.join("Edit.sheet"))
                .unwrap_or_default()
                .contains("\tfar")
    })?;

    // Undo leaves a cell someone else changed alone and says so.
    select(rt, 9, 0);
    type_text(rt, "mine");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: undo target saved", |app| {
        app.spreadsheet
            .cell(9, 0)
            .is_some_and(|cell| cell.displayed == "mine")
    })?;
    let overview = tokio_rt
        .block_on(client.read_spreadsheet(&edit_path))
        .map_err(|e| format!("scenario 9: read overview undo: {e}"))?;
    let external = EditBatch {
        base_rev: overview.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A10").unwrap(),
                value: "theirs".into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&edit_path, &external))
        .map_err(|e| format!("scenario 9: external undo edit failed: {e}"))?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 9: undo conflict left alone", |app| {
        app.spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("left alone"))
            && app
                .spreadsheet
                .cell(9, 0)
                .is_some_and(|cell| cell.displayed == "theirs")
    })?;
    rt.frame(1.0 / 60.0);
    if !rt.elements().iter().any(|e| {
        e.key.as_deref() == Some("sheet-edit-notice-text")
            && e.text
                .as_deref()
                .is_some_and(|text| text.contains("left alone"))
    }) {
        return Err("scenario 9: undo conflict message not shown".into());
    }

    // Regional dates and decimal commas are converted before saving; formulas stay English.
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
    });
    select(rt, 8, 0);
    type_text(rt, "24.12.2026");
    send_key(rt, Key::Enter, Mods::default());
    select(rt, 8, 1);
    type_text(rt, "12,5");
    send_key(rt, Key::Enter, Mods::default());
    select(rt, 8, 2);
    type_text(rt, "1/2");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 9: regional input stored", |app| {
        let date_ok = matches!(
            app.spreadsheet.cell(8, 0).map(|c| &c.contents),
            Some(CellValue::Date(date)) if date.to_iso() == "2026-12-24"
        );
        let number_ok = matches!(
            app.spreadsheet.cell(8, 1).map(|c| &c.contents),
            Some(CellValue::Number(n)) if (n - 12.5).abs() < 1e-9
        );
        let text_ok = matches!(
            app.spreadsheet.cell(8, 2).map(|c| &c.contents),
            Some(CellValue::Text(text)) if text == "1/2"
        );
        date_ok && number_ok && text_ok
    })?;

    // Spilled cells cannot be edited by accident.
    rt.click("sheet-tab-2");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 9: Spill sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Spill")
            && app
                .spreadsheet
                .cell(1, 1)
                .is_some_and(|cell| cell.spilled && cell.displayed == "3")
    })?;
    select(rt, 1, 1);
    send_key(rt, Key::Enter, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.mode != EditMode::Select
        || !rt
            .state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("spilled result"))
    {
        return Err(format!(
            "scenario 9: spilled cell edit not refused: mode={:?} notice={:?}",
            rt.state.spreadsheet.edit.mode, rt.state.spreadsheet.edit.notice
        ));
    }
    rt.click("sheet-tab-0");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 9: back to Data", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data") && app.spreadsheet.cell(0, 0).is_some()
    })?;

    // Kept Values warn before editing replaces them.
    select(rt, 1, 3);
    send_key(rt, Key::Enter, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.kept_warning.is_none()
        || rt.state.spreadsheet.edit.mode != EditMode::Select
    {
        return Err("scenario 9: Kept Value did not warn before editing".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-kept-warning"))
    {
        return Err("scenario 9: Kept Value warning not visible".into());
    }
    rt.click("sheet-kept-cancel");
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.edit.kept_warning.is_some()
        || !rt
            .state
            .spreadsheet
            .formula_contents()
            .starts_with("=WEBSERVICE(")
    {
        return Err("scenario 9: Kept Value cancel did not restore".into());
    }
    // Starting a flush saves typed text without reading or awaiting the network on the UI thread.
    select(rt, 10, 0);
    type_text(rt, "flush");
    rt.update(|app, _tx| app.flush_sheet_edits_async());
    pump_until(rt, "scenario 9: flushed edit on disk", |_| {
        fs::read_to_string(vault.join("Edit.sheet"))
            .unwrap_or_default()
            .contains("flush")
    })?;
    assert_no_overflows(rt, "scenario 9 (done)")?;
    Ok(())
}

fn scenario_9_organise_spreadsheets(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    // Create a Spreadsheet from the sidebar in the current Folder (Inbox lives at root).
    rt.update(|app, _tx| app.open_page("Inbox.md"));
    pump_until(rt, "scenario 9: Inbox open", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Inbox.md")
    })?;
    rt.click("sidebar-create-btn");
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-create-new-spreadsheet");
    pump_until(rt, "scenario 9: sidebar-created sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.path.is_some()
    })?;
    let created = rt
        .state
        .spreadsheet
        .path
        .clone()
        .ok_or_else(|| "scenario 9: created sheet path missing".to_owned())?;
    if !vault.join(created.as_str()).is_file() {
        return Err(format!("scenario 9: created sheet file missing: {created}"));
    }
    assert_no_overflows(rt, "scenario 9 (sidebar-created sheet)")?;

    // Create another from Cmd+K; typing an unmatched .sheet name offers Create spreadsheet.
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Palette Sheet.sheet");
    });
    rt.frame(1.0 / 60.0);
    let mut created_from_palette = false;
    rt.update(|app, _tx| {
        let entries = palette::build_entries(app);
        if let Some(idx) = entries
            .iter()
            .position(|entry| matches!(entry, palette::PaletteEntry::CreateSpreadsheet(_)))
        {
            app.palette.selected = idx;
            created_from_palette = palette::execute_selected(app);
        }
    });
    if !created_from_palette {
        return Err("scenario 9: Cmd+K did not offer Create spreadsheet".into());
    }
    pump_until(rt, "scenario 9: palette-created sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Palette Sheet.sheet")
            && app.spreadsheet.overview.is_some()
    })?;
    if !vault.join("Palette Sheet.sheet").is_file() {
        return Err("scenario 9: palette-created sheet file missing".into());
    }
    assert_no_overflows(rt, "scenario 9 (palette-created sheet)")?;

    // Link to that Spreadsheet from a Page via the wikilink menu, save, and follow the link.
    rt.update(|app, _tx| {
        app.doc = None;
        app.open_page("Inbox.md");
    });
    pump_until(rt, "scenario 9: Inbox reopen", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Inbox.md")
    })?;
    let mut link_applied = false;
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("Inbox doc");
        let last = doc.blocks.len() - 1;
        let next = split_block_on_enter(doc, last);
        doc.blocks[next].kind = EditorBlockKind::Paragraph;
        doc.blocks[next].indent = 0;
        doc.blocks[next].edit = TextEdit::new("See [[Palette").rich();
        let end = doc.blocks[next].edit.text.len();
        doc.blocks[next].edit.anchor = end;
        doc.blocks[next].edit.focus = end;
        sync_wikilink_menu(doc, next);
        link_applied = apply_wikilink_selection(doc, "Palette Sheet.sheet");
        if link_applied {
            doc.mark_dirty();
        }
    });
    if !link_applied {
        return Err("scenario 9: spreadsheet suggestion missing from wikilink menu".into());
    }
    let rev_before = rt.state.doc.as_ref().map(|d| d.rev).unwrap_or_default();
    send_cmd(rt, 's', false);
    pump_until(rt, "scenario 9: save link", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| !d.dirty && !d.save_in_flight && d.rev > rev_before)
    })?;
    let inbox = fs::read_to_string(vault.join("Inbox.md"))
        .map_err(|e| format!("scenario 9: read Inbox.md: {e}"))?;
    if !inbox.contains("[[Palette Sheet.sheet]]") {
        return Err(format!(
            "scenario 9: expected spreadsheet wikilink saved in Inbox.md:\n{inbox}"
        ));
    }
    rt.update(|app, _tx| app.open_or_create_wikilink("Palette Sheet.sheet"));
    pump_until(rt, "scenario 9: link opens Spreadsheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Palette Sheet.sheet")
    })?;
    assert_no_overflows(rt, "scenario 9 (wikilink to Spreadsheet)")?;

    // Find the Spreadsheet by a cell's contents through Cmd+K and open at the matching cell.
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Groceries");
        app.refresh_palette_search();
    });
    pump_until(rt, "scenario 9: Cmd+K finds sheet cell", |app| {
        app.palette.hits.iter().any(|hit| {
            matches!(
                hit,
                SearchHit::Spreadsheet(hit) if hit.path.as_str() == "Moved.sheet"
            )
        })
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (Cmd+K mixed hits)")?;
    let mut opened_hit = false;
    rt.update(|app, _tx| {
        let entries = palette::build_entries(app);
        if let Some(idx) = entries.iter().position(|entry| {
            matches!(
                entry,
                palette::PaletteEntry::Hit(SearchHit::Spreadsheet(hit))
                    if hit.path.as_str() == "Moved.sheet"
            )
        }) {
            app.palette.selected = idx;
            opened_hit = palette::execute_selected(app);
        }
    });
    if !opened_hit {
        return Err("scenario 9: could not open Budget.sheet search hit".into());
    }
    pump_until(rt, "scenario 9: opened search hit cell", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Moved.sheet")
            && app.spreadsheet.selection.anchor.row >= 2
    })?;

    // Move Palette Sheet.sheet into a Folder using the row's Move modal.
    let folder = FolderPath::new("Smoke Folder").map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.create_folder(&folder, None, None))
        .map_err(|e| format!("scenario 9: create folder: {e}"))?;
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.open_spreadsheet(SpreadsheetPath::new("Palette Sheet.sheet").unwrap());
    });
    pump_until(rt, "scenario 9: folder and sheet ready to move", |app| {
        app.folders.iter().any(|f| f.path == folder)
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Palette Sheet.sheet")
    })?;
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant_f64("sidebar-scroll", 0.0, 360.0);
    });
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-item-more-Palette Sheet.sheet");
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-menu-item-move");
    rt.frame(1.0 / 60.0);
    rt.click("move-target-Smoke Folder");
    pump_until(rt, "scenario 9: moved Spreadsheet", |app| {
        app.spreadsheet
            .path
            .as_ref()
            .is_some_and(|p| p.as_str() == "Smoke Folder/Palette Sheet.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Smoke Folder/Palette Sheet.sheet")
    })?;
    let moved_path = vault.join("Smoke Folder/Palette Sheet.sheet");
    if !moved_path.is_file() || vault.join("Palette Sheet.sheet").exists() {
        return Err("scenario 9: Spreadsheet file was not moved into the Folder".into());
    }
    assert_no_overflows(rt, "scenario 9 (moved sheet)")?;

    // Long names inside deep Folders fit with zero overflow warnings on Sidebar and Home.
    let deep = "A Very Long Smoke Folder Name/Another Very Long Planning Folder/Deep Budgets and Reports Archive";
    let mut prefix = String::new();
    for part in deep.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let path = FolderPath::new(prefix.clone()).map_err(|e| e.to_string())?;
        let _ = tokio_rt.block_on(client.create_folder(&path, None, None));
    }
    let long_sheet = SpreadsheetPath::new(format!(
        "{deep}/An Extremely Long Spreadsheet Name For The Annual Household Budget.sheet"
    ))
    .map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.create_spreadsheet(&long_sheet, None))
        .map_err(|e| format!("scenario 9: long sheet: {e}"))?;
    let long_page = PagePath::new(format!(
        "{deep}/An Extremely Long Page Title That Must Truncate Gracefully.md"
    ))
    .map_err(|e| e.to_string())?;
    let _ = tokio_rt.block_on(client.create_page(&long_page, None, Some("Long page")));
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
        app.refresh_spreadsheets();
        app.open_home_view();
    });
    pump_until(rt, "scenario 9: deep Folder items listed", |app| {
        app.active_view == ActiveView::Home
            && app.folders.iter().any(|f| f.path.as_str() == deep)
            && app
                .pages
                .iter()
                .any(|p| p.path.as_str().contains("Extremely Long Page"))
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str().contains("Extremely Long Spreadsheet"))
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (long names and deep Folders)")?;
    rt.update(move |app, _tx| app.open_spreadsheet(long_sheet));
    pump_until(rt, "scenario 9: long sheet open", |app| {
        app.spreadsheet.overview.is_some()
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 9 (long sheet view)")?;
    Ok(())
}

fn scenario_10_sheet_formatting(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let path = SpreadsheetPath::new("Formatting.sheet").map_err(|e| e.to_string())?;
    let created = tokio_rt
        .block_on(client.create_spreadsheet(&path, Some("Data")))
        .map_err(|e| format!("scenario 10: create: {e}"))?;
    let cells = [
        ("A1", "Name"),
        ("B1", "Amount"),
        ("A2", "Rent"),
        ("B2", "1450"),
        ("A3", "Rate"),
        ("B3", "0.05"),
        ("A6", "2026-03-14"),
        ("A50", "A much wider hidden cell"),
    ];
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(
                cells
                    .iter()
                    .map(|(a1, value)| rain_core::CellAssignment {
                        cell: CellRef::parse_a1(a1).unwrap(),
                        value: (*value).into(),
                        kept: None,
                    })
                    .collect(),
            ),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .map_err(|e| format!("scenario 10: seed cells: {e}"))?;
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        app.open_spreadsheet(path.clone());
    });
    pump_until(rt, "scenario 10: Formatting open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| cell.displayed == "Name")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 10 (open)")?;
    let read_file = || {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .map_err(|e| format!("scenario 10: read file: {e}"))
    };
    let select = |rt: &mut Runtime<RainApp>, selection: crate::ui::grid::GridSelection| {
        rt.update(|app, _tx| {
            app.spreadsheet.set_selection(selection);
            app.spreadsheet.sync_edit_to_selection();
        });
        rt.frame(1.0 / 60.0);
    };
    let type_text = |rt: &mut Runtime<RainApp>, text: &str| {
        for ch in text.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        }
    };

    // Cmd+B toggles bold for the selection using the active cell's state.
    select(
        rt,
        crate::ui::grid::GridSelection::cells(
            crate::ui::grid::GridCellPos::new(0, 0),
            crate::ui::grid::GridCellPos::new(0, 1),
        ),
    );
    send_cmd(rt, 'b', false);
    if !crate::ui::spreadsheet_toolbar::active_format(&rt.state).bold {
        return Err("scenario 10: Cmd+B did not optimistically bold".into());
    }
    rt.frame(1.0 / 60.0);
    let bold_label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tool-bold"))
        .and_then(|e| e.label)
        .unwrap_or_default();
    if !bold_label.contains("on") {
        return Err(format!("scenario 10: bold toolbar label {bold_label:?}"));
    }
    pump_until(rt, "scenario 10: bold saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@format A1:B1 bold"))
    })?;
    send_cmd(rt, 'b', false);
    if crate::ui::spreadsheet_toolbar::active_format(&rt.state).bold {
        return Err("scenario 10: second Cmd+B did not remove bold".into());
    }
    pump_until(rt, "scenario 10: bold cleared", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| !text.contains("@format A1:B1 bold"))
    })?;
    send_cmd(rt, 'b', false);
    pump_until(rt, "scenario 10: bold restored", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@format A1:B1 bold"))
    })?;

    // Fill and text colours via the toolbar menus, with names exposed to accessibility.
    rt.click("sheet-tool-fill-color");
    rt.frame(1.0 / 60.0);
    let swatch = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tool-fill-blue"))
        .ok_or_else(|| "scenario 10: fill blue swatch missing".to_owned())?;
    if swatch.label.as_deref() != Some("Fill Blue") {
        return Err(format!("scenario 10: fill swatch label {:?}", swatch.label));
    }
    rt.click("sheet-tool-fill-blue");
    rt.frame(1.0 / 60.0);
    if crate::ui::spreadsheet_toolbar::active_format(&rt.state).fill
        != Some(rain_core::NamedColor::Blue)
    {
        return Err("scenario 10: fill colour not optimistic".into());
    }
    pump_until(rt, "scenario 10: fill saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("fill=blue"))
    })?;
    rt.click("sheet-tool-text-color");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-text-amber");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: text colour saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("text=amber"))
    })?;
    rt.click("sheet-tool-align");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-align-center");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: alignment saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("align=center"))
    })?;

    // Number formats: dates, currency, decimals, percentage, and typing 5 in a percent cell.
    select(rt, crate::ui::grid::GridSelection::single(5, 0));
    rt.click("sheet-tool-date");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-date-slash");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: date display", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("A6").unwrap())
            .is_some_and(|cell| cell.displayed == "2026/03/14")
    })?;
    select(rt, crate::ui::grid::GridSelection::single(1, 1));
    rt.click("sheet-tool-currency");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: currency display", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed == "$1,450.00")
    })?;
    rt.click("sheet-tool-decimals-more");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: more decimals", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed == "$1,450.000")
    })?;
    rt.click("sheet-tool-decimals-fewer");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: fewer decimals", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed == "$1,450.00")
    })?;
    select(rt, crate::ui::grid::GridSelection::single(2, 1));
    rt.click("sheet-tool-percent");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: percent display", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B3").unwrap())
            .is_some_and(|cell| cell.displayed == "5.0%")
    })?;
    select(rt, crate::ui::grid::GridSelection::single(3, 1));
    rt.click("sheet-tool-percent");
    rt.frame(1.0 / 60.0);
    type_text(rt, "5");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 10: typed percent", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B4").unwrap())
            .is_some_and(|cell| cell.displayed == "5.0%")
    })?;
    let text = read_file()?;
    if text.matches("0.05").count() < 2 {
        return Err(format!(
            "scenario 10: percent typing not stored as 0.05:\n{text}"
        ));
    }

    // Formatting while editing applies to the edited cell and keeps the typed text.
    select(rt, crate::ui::grid::GridSelection::single(4, 0));
    type_text(rt, "draft");
    if rt.state.spreadsheet.edit.mode != EditMode::Replace {
        return Err("scenario 10: typing did not enter Replace mode".into());
    }
    send_cmd(rt, 'b', false);
    if rt.state.spreadsheet.edit.mode != EditMode::Replace
        || rt.state.spreadsheet.edit.buffer.text != "draft"
    {
        return Err("scenario 10: formatting while editing lost typed text".into());
    }
    if !crate::ui::spreadsheet_toolbar::active_format(&rt.state).bold {
        return Err("scenario 10: formatting while editing did not apply to cell".into());
    }
    pump_until(rt, "scenario 10: editing format saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@format A5 bold"))
    })?;
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 10: draft saved", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("A5").unwrap())
            .is_some_and(|cell| cell.displayed == "draft")
    })?;

    // Cmd+B belongs to the grid, not to a Page.
    let before_page = read_file()?;
    rt.update(|app, _tx| app.open_page("Welcome"));
    pump_until(rt, "scenario 10: page open", |app| {
        app.active_view == ActiveView::Editor
    })?;
    send_cmd(rt, 'b', false);
    if read_file()? != before_page {
        return Err("scenario 10: Cmd+B on a Page changed the Spreadsheet".into());
    }
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 10: reopen sheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| cell.displayed == "Name")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 10 (reopened)")?;

    // Column resize by dragging the header edge, with a resize cursor.
    let handle_key = crate::ui::grid::column_resize_key(crate::spreadsheet::SHEET_GRID_KEY, 0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(handle_key.as_str()))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 10: column resize handle missing".to_owned())?;
    let hx = rect[0] + rect[2] * 0.5;
    let hy = rect[1] + rect[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    if rt.cursor() != rune::Cursor::ResizeColumn {
        return Err(format!("scenario 10: resize cursor {:?}", rt.cursor()));
    }
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx + 40.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx + 40.0, hy);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: drag resize saved", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .and_then(|sheet| sheet.column_widths.get(&1).copied())
            == Some(136)
    })?;
    // The grid shows the new width before the server has saved it.
    pump_until(rt, "scenario 10: dragged width in file", |_| {
        read_file().is_ok_and(|text| text.contains("@columns A=136"))
    })?;

    // Several selected columns all change together.
    select(
        rt,
        crate::ui::grid::GridSelection {
            anchor: crate::ui::grid::GridCellPos::new(0, 0),
            focus: crate::ui::grid::GridCellPos::new(0, 1),
            kind: crate::ui::grid::GridSelectionKind::Columns,
        },
    );
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(handle_key.as_str()))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 10: resize handle missing for columns".to_owned())?;
    let hx = rect[0] + rect[2] * 0.5;
    let hy = rect[1] + rect[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx + 20.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx + 20.0, hy);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: multi-column resize saved", |app| {
        let sheet = app.spreadsheet.active_sheet_overview();
        sheet.and_then(|s| s.column_widths.get(&1).copied()) == Some(156)
            && sheet.and_then(|s| s.column_widths.get(&2).copied()) == Some(116)
    })?;

    // Double-click fits all filled cells, including the hidden row 50.
    select(rt, crate::ui::grid::GridSelection::single(0, 0));
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(handle_key.as_str()))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 10: resize handle missing for fit".to_owned())?;
    let hx = rect[0] + rect[2] * 0.5;
    let hy = rect[1] + rect[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: fit hidden contents", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .and_then(|sheet| sheet.column_widths.get(&1).copied())
            .is_some_and(|width| width >= 150)
    })?;
    if rt.state.spreadsheet.edit.mode != EditMode::Select {
        return Err("scenario 10: double-click fit started cell editing".into());
    }

    // Freeze at selection, first row, and unfreeze; undo restores frozen panes too.
    select(rt, crate::ui::grid::GridSelection::single(1, 1));
    rt.click("sheet-tool-freeze");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-freeze-selection");
    rt.frame(1.0 / 60.0);
    if let Some(sheet) = rt.state.spreadsheet.active_sheet_overview()
        && (sheet.frozen.rows != 1 || sheet.frozen.columns != 1)
    {
        return Err(format!(
            "scenario 10: freeze not optimistic: {:?}",
            sheet.frozen
        ));
    }
    pump_until(rt, "scenario 10: freeze saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@frozen rows=1 columns=1"))
    })?;
    rt.click("sheet-tool-freeze");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-unfreeze");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: unfreeze saved", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| !text.contains("@frozen"))
    })?;
    rt.click("sheet-tool-freeze");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-tool-freeze-first-row");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 10: first row frozen", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@frozen rows=1"))
    })?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 10: undo freeze", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| !text.contains("@frozen"))
    })?;
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 10: redo freeze", |_| {
        fs::read_to_string(vault.join("Formatting.sheet"))
            .is_ok_and(|text| text.contains("@frozen rows=1"))
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 10 (formatted sheet)")?;
    Ok(())
}

const SMOKE_EXPORT_SHEET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130\n@format A1:B1 bold\n@format B2:B3 \"$#,##0.00\"\n@rows 1\nName\tAmount\nRent\t1450\nFood\t600\nTotal\t=SUM(B2:B3)\n";

fn smoke_vault_files(dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".rain" {
            continue;
        }
        if path.is_dir() {
            smoke_vault_files(&path, out);
        } else if let Ok(bytes) = fs::read(&path) {
            out.push((path.to_string_lossy().into_owned(), bytes));
        }
    }
}

fn scenario_11_import_export(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let incoming = TempDir::new().map_err(|e| format!("scenario 11: temp dir: {e}"))?;
    let out_dir = TempDir::new().map_err(|e| format!("scenario 11: out dir: {e}"))?;

    // Successful import of a workbook with every report group.
    let groups = incoming.path().join("import_groups.xlsx");
    fs::write(
        &groups,
        include_bytes!("../tests/fixtures/import_groups.xlsx"),
    )
    .map_err(|e| format!("scenario 11: fixture: {e}"))?;
    rt.update(|app, _tx| app.begin_import_path(groups.clone(), None));
    pump_until(rt, "scenario 11: import report", |app| {
        app.import_modal().is_some_and(|modal| modal.report_ready())
    })?;
    rt.frame(1.0 / 60.0);
    if rt
        .elements()
        .iter()
        .all(|e| e.key.as_deref() != Some("import-modal"))
    {
        return Err("scenario 11: import report dialog not mounted".into());
    }
    assert_no_overflows(rt, "scenario 11 (import report)")?;
    rt.click("import-confirm");
    pump_until(rt, "scenario 11: imported sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("import_groups.sheet")
            && app.spreadsheet.overview.is_some()
    })?;
    if !vault.join("import_groups.sheet").is_file() {
        return Err("scenario 11: successful import did not write a Spreadsheet".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 11 (imported sheet)")?;

    // Cancelled import leaves the vault as it was.
    let cancel_csv = incoming.path().join("cancel.csv");
    fs::write(&cancel_csv, b"Name,Amount\nRent,1450\n")
        .map_err(|e| format!("scenario 11: cancel csv: {e}"))?;
    let mut before = Vec::new();
    smoke_vault_files(vault, &mut before);
    before.sort();
    rt.update(|app, _tx| app.begin_import_path(cancel_csv.clone(), None));
    pump_until(rt, "scenario 11: cancel report", |app| {
        app.import_modal().is_some_and(|modal| modal.report_ready())
    })?;
    rt.frame(1.0 / 60.0);
    rt.click("import-cancel");
    pump_until(rt, "scenario 11: import cancelled", |app| {
        app.file_transfer.modal.is_none()
    })?;
    let mut after = Vec::new();
    smoke_vault_files(vault, &mut after);
    after.sort();
    if after != before {
        return Err("scenario 11: cancelled import changed the vault".into());
    }

    // Export a fresh Roundtrip.sheet to .xlsx, import it again, and check it equals the
    // original.
    fs::write(vault.join("Roundtrip.sheet"), SMOKE_EXPORT_SHEET)
        .map_err(|e| format!("scenario 11: write Roundtrip.sheet: {e}"))?;
    rt.update(|app, _tx| app.refresh_spreadsheets());
    pump_until(rt, "scenario 11: Roundtrip listed", |app| {
        app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Roundtrip.sheet")
    })?;
    let budget = SpreadsheetPath::new("Roundtrip.sheet").map_err(|e| e.to_string())?;
    let budget_clone = budget.clone();
    rt.update(move |app, _tx| app.open_spreadsheet(budget_clone));
    pump_until(rt, "scenario 11: Roundtrip open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&budget)
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.active_sheet_name().is_some()
    })?;
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'e', true);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        rt.frame(1.0 / 60.0);
        if let Some((kind, options)) = rt.file_dialog() {
            if kind != FileDialogKind::Save {
                return Err(format!("scenario 11: expected save dialog, got {kind:?}"));
            }
            if options.file_name.as_deref() != Some("Roundtrip.xlsx") {
                return Err(format!(
                    "scenario 11: save dialog suggested {:?}",
                    options.file_name
                ));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err("scenario 11: export save dialog did not open".into());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let exported = out_dir.path().join("Roundtrip.xlsx");
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: exported.clone(),
        filter_index: Some(0),
    }))
    .map_err(|e| format!("scenario 11: resolve save dialog: {e}"))?;
    pump_until(rt, "scenario 11: export done", |app| {
        app.export_done_modal().is_some()
    })?;
    rt.frame(1.0 / 60.0);
    if !exported.is_file() {
        return Err("scenario 11: export did not write a file".into());
    }
    if rt
        .elements()
        .iter()
        .all(|e| e.key.as_deref() != Some("export-show-in-finder"))
    {
        return Err("scenario 11: export message has no Show in Finder button".into());
    }
    assert_no_overflows(rt, "scenario 11 (export message)")?;
    rt.click("export-done");
    pump_until(rt, "scenario 11: export message closed", |app| {
        app.file_transfer.modal.is_none()
    })?;

    rt.update(|app, _tx| app.begin_import_path(exported.clone(), None));
    pump_until(rt, "scenario 11: reimport report", |app| {
        app.import_modal().is_some_and(|modal| modal.report_ready())
    })?;
    let original = rain_core::Spreadsheet::parse(SMOKE_EXPORT_SHEET)
        .map_err(|e| format!("scenario 11: parse original: {e}"))?;
    let planned = rt
        .state
        .import_modal()
        .and_then(|modal| modal.plan.as_ref())
        .map(|plan| plan.spreadsheet.clone())
        .ok_or_else(|| "scenario 11: reimport plan missing".to_owned())?;
    if planned != original {
        return Err(format!(
            "scenario 11: exported workbook did not import back to the original: {:?}",
            planned.sheet_names()
        ));
    }
    rt.click("import-confirm");
    pump_until(rt, "scenario 11: reimported sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Roundtrip (2).sheet")
            && app.spreadsheet.overview.is_some()
    })?;
    let saved = fs::read_to_string(vault.join("Roundtrip (2).sheet"))
        .map_err(|e| format!("scenario 11: read reimported file: {e}"))?;
    let reparsed = rain_core::Spreadsheet::parse(&saved)
        .map_err(|e| format!("scenario 11: parse reimported file: {e}"))?;
    if reparsed != original {
        return Err("scenario 11: saved reimport does not equal the original Spreadsheet".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 11 (reimported sheet)")?;
    Ok(())
}

fn scenario_11_sheet_menus(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let path = SpreadsheetPath::new("Menus.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 11: Menus sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("C2").unwrap())
                .is_some_and(|cell| cell.displayed == "20")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 11 (open Menus.sheet)")?;

    // Right-click row 1 and insert a row above it; the formula moves and still shows 20.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection {
                anchor: crate::ui::grid::GridCellPos::new(0, 0),
                focus: crate::ui::grid::GridCellPos::new(0, 0),
                kind: crate::ui::grid::GridSelectionKind::Rows,
            });
    });
    rt.frame(1.0 / 60.0);
    let rowhead = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-0"))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 11: row heading missing".to_owned())?;
    let rx = rowhead[0] + rowhead[2] * 0.5;
    let ry = rowhead[1] + rowhead[3] * 0.5;
    rt.pointer_move(rx, ry);
    rt.secondary_down(rx, ry);
    rt.secondary_up(rx, ry);
    rt.frame(1.0 / 60.0);
    let insert_label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-menu-row-insert-above"))
        .and_then(|e| e.label.or(e.text))
        .unwrap_or_default();
    if insert_label != "Insert 1 row above" {
        return Err(format!("scenario 11: row menu label {insert_label:?}"));
    }
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 11: row inserted above formula", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("C3").unwrap())
            .is_some_and(|cell| cell.displayed == "20")
            && std::fs::read_to_string(vault.join("Menus.sheet"))
                .is_ok_and(|text| text.contains("=B3*2"))
    })?;

    // Right-click the tab, Rename Sheet in place, type Ledger and commit with Return.
    let tab = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tab-0"))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 11: tab missing".to_owned())?;
    let txp = tab[0] + tab[2] * 0.5;
    let typ = tab[1] + tab[3] * 0.5;
    rt.pointer_move(txp, typ);
    rt.secondary_down(txp, typ);
    rt.secondary_up(txp, typ);
    rt.frame(1.0 / 60.0);
    rt.click("sheet-menu-sheet-rename");
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-tab-rename").is_none() {
        return Err("scenario 11: rename field did not open".into());
    }
    rt.update(|app, _tx| {
        if let Some(rename) = app.spreadsheet.chrome.rename.as_mut() {
            rename.edit.replace_text("Ledger");
        }
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 11: Sheet renamed", |app| {
        app.spreadsheet.active_sheet_name() == Some("Ledger")
            && std::fs::read_to_string(vault.join("Menus.sheet"))
                .is_ok_and(|text| text.contains("@sheet Ledger"))
    })?;

    // Undo the rename, then the inserted row; the file returns to its original bytes.
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 11: rename undone", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
            && std::fs::read_to_string(vault.join("Menus.sheet"))
                .is_ok_and(|text| text.contains("@sheet Data"))
    })?;
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 11: row undo restores file", |app| {
        std::fs::read_to_string(vault.join("Menus.sheet")).is_ok_and(|text| text == MENUS_SHEET)
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("C2").unwrap())
                .is_some_and(|cell| cell.displayed == "20")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 11 (undone)")?;
    let _ = (tokio_rt, client);
    Ok(())
}

fn scenario_12_sheet_formula_picking(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let path = SpreadsheetPath::new("Picking.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 13: Picking sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| cell.displayed == "1")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 13 (open Picking.sheet)")?;

    let cell_rect = |rt: &Runtime<RainApp>, key: &str| -> Result<[f32; 4], String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .ok_or_else(|| format!("scenario 13: missing element {key}"))
    };
    let click_cell = |rt: &mut Runtime<RainApp>, row: usize, col: usize| -> Result<(), String> {
        let rect = cell_rect(rt, &format!("sheet-grid-cell-{row}-{col}"))?;
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        Ok(())
    };

    // Start a blank cell by typing =, then pick cells by clicking and dragging.
    rt.update(|app, tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(4, 3));
        app.spreadsheet.sync_edit_to_selection();
        tx.focus(crate::spreadsheet::SHEET_GRID_KEY, false);
    });
    rt.frame(1.0 / 60.0);
    send_key(rt, Key::Text("=".into()), Mods::default());
    if rt.state.spreadsheet.formula_contents() != "=" {
        return Err(format!(
            "scenario 13: typing = gave {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }
    click_cell(rt, 0, 0)?; // A1
    if rt.state.spreadsheet.formula_contents() != "=A1" {
        return Err(format!(
            "scenario 13: clicking A1 gave {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }
    send_key(rt, Key::Text("+".into()), Mods::default());
    for ch in "SUM(".chars() {
        send_key(rt, Key::Text(ch.to_string()), Mods::default());
    }
    let b1 = cell_rect(rt, "sheet-grid-cell-0-1")?;
    let c2 = cell_rect(rt, "sheet-grid-cell-1-2")?;
    let (bx, by) = (b1[0] + b1[2] * 0.5, b1[1] + b1[3] * 0.5);
    let (cx, cy) = (c2[0] + c2[2] * 0.5, c2[1] + c2[3] * 0.5);
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_move((bx + cx) * 0.5, (by + cy) * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.formula_contents() != "=A1+SUM(B1:C2" {
        return Err(format!(
            "scenario 13: dragging a range gave {:?}",
            rt.state.spreadsheet.formula_contents()
        ));
    }
    for ch in ")+".chars() {
        send_key(rt, Key::Text(ch.to_string()), Mods::default());
    }
    rt.click("sheet-tab-1");
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.active_sheet_name() != Some("My Sheet")
        || rt.state.spreadsheet.formula_contents() != "=A1+SUM(B1:C2)+"
    {
        return Err(format!(
            "scenario 13: tab switch while picking active={:?} formula={:?}",
            rt.state.spreadsheet.active_sheet_name(),
            rt.state.spreadsheet.formula_contents()
        ));
    }
    click_cell(rt, 1, 1)?; // B2 on My Sheet
    let shown = rt.state.spreadsheet.formula_contents();
    if shown != "=A1+SUM(B1:C2)+'My Sheet'!B2" {
        return Err(format!("scenario 13: other-Sheet pick gave {shown:?}"));
    }
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    if rt
        .elements()
        .into_iter()
        .all(|e| e.key.as_deref() != Some("sheet-ref-outline-2-0"))
    {
        return Err("scenario 13: other-Sheet reference outline missing".into());
    }
    assert_no_overflows(rt, "scenario 13 (picking on another Sheet)")?;

    // Return saves to the original cell and comes back to its Sheet.
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 13: picked formula saved", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
            && app.spreadsheet.selection.anchor == crate::ui::grid::GridCellPos::new(4, 3)
            && std::fs::read_to_string(vault.join("Picking.sheet"))
                .is_ok_and(|text| text.contains(shown.as_str()))
    })?;
    pump_until(rt, "scenario 13: picked formula result", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("D5").unwrap())
            .is_some_and(|cell| cell.displayed == "57")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 13 (picked formula saved)")?;
    let _ = (tokio_rt, client);
    Ok(())
}

fn scenario_13_sheet_clipboard(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    _tokio_rt: &Arc<tokio::runtime::Runtime>,
    _client: &RainClient,
) -> Result<(), String> {
    let path = SpreadsheetPath::new("Clipboard.sheet").map_err(|e| e.to_string())?;
    let original = fs::read_to_string(vault.join("Clipboard.sheet")).map_err(|e| e.to_string())?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 13: Clipboard sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("C1").unwrap())
                .is_some_and(|cell| cell.displayed == "10")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 13 (open Clipboard.sheet)")?;

    // Fill the formula down with Cmd+D and undo.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::cells(
                crate::ui::grid::GridCellPos::new(0, 2),
                crate::ui::grid::GridCellPos::new(2, 2),
            ));
    });
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'd', false);
    pump_until(rt, "scenario 13: fill done", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("C3").unwrap())
                .is_some_and(|cell| cell.displayed == "90")
    })?;
    let after_fill =
        fs::read_to_string(vault.join("Clipboard.sheet")).map_err(|e| e.to_string())?;
    if !after_fill.contains("=A2*B2") || !after_fill.contains("=A3*B3") {
        return Err(format!("scenario 13: fill missing formulas:\n{after_fill}"));
    }
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 13: fill undone", |app| {
        app.spreadsheet.edit.in_flight.is_none() && app.spreadsheet.edit.queue.is_empty()
    })?;
    if fs::read_to_string(vault.join("Clipboard.sheet")).map_err(|e| e.to_string())? != original {
        return Err("scenario 13: undo fill did not restore bytes".into());
    }

    // Cut A1:B2 to E1; the formula in D1 follows the moved cells; undo restores.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::cells(
                crate::ui::grid::GridCellPos::new(0, 0),
                crate::ui::grid::GridCellPos::new(1, 1),
            ));
    });
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'x', false);
    pump_until(rt, "scenario 13: cut active", |app| {
        app.spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
            && app.spreadsheet.clipboard.copy_request.is_none()
    })?;
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(0, 4));
    });
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'v', false);
    pump_until(rt, "scenario 13: cut paste done", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("E1").unwrap())
                .is_some_and(|c| c.displayed == "1")
    })?;
    let after_cut = fs::read_to_string(vault.join("Clipboard.sheet")).map_err(|e| e.to_string())?;
    if !after_cut.contains("=SUM(E1:E2)") {
        return Err(format!(
            "scenario 13: cut formula did not follow:\n{after_cut}"
        ));
    }
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 13: cut undone", |app| {
        app.spreadsheet.edit.in_flight.is_none() && app.spreadsheet.edit.queue.is_empty()
    })?;
    if fs::read_to_string(vault.join("Clipboard.sheet")).map_err(|e| e.to_string())? != original {
        return Err("scenario 13: undo cut paste did not restore bytes".into());
    }
    assert_no_overflows(rt, "scenario 13 (after clipboard actions)")?;
    Ok(())
}

fn scenario_14_sheet_sort_filter(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    _tokio_rt: &Arc<tokio::runtime::Runtime>,
    _client: &RainClient,
) -> Result<(), String> {
    let path = SpreadsheetPath::new("SortFilter.sheet").map_err(|e| e.to_string())?;
    let original = fs::read_to_string(vault.join("SortFilter.sheet")).map_err(|e| e.to_string())?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 14: SortFilter open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B2").unwrap())
                .is_some_and(|cell| cell.displayed == "20")
            && app.spreadsheet.chrome.grid_rect.is_some()
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 14 (open SortFilter.sheet)")?;

    // Sort by Amount ascending through the column menu; the dialog outlines the range.
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 120.0], tx);
        app.run_sheet_menu_action(crate::sheet_actions::SheetMenuAction::SortAscending, tx);
    });
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.sort_dialog.is_none()
        || !rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-sort-outline"))
    {
        return Err("scenario 14: sort dialog or outline missing".into());
    }
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 14: sorted", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A2").unwrap())
                .is_some_and(|cell| cell.displayed == "Alpha")
    })?;
    let sorted = fs::read_to_string(vault.join("SortFilter.sheet")).map_err(|e| e.to_string())?;
    if !sorted.contains("Name\tAmount\tWhen\tDouble\nAlpha\t5\t2026-01-01\t=B2*2\nGamma\t10\t2026-03-01\t=B3*2\nBeta\t20\t2026-02-01\t=B4*2\nDelta\t\t2026-04-01\t=B5*2")
    {
        return Err(format!(
            "scenario 14: sorted rows or formulas wrong:\n{sorted}"
        ));
    }
    assert_no_overflows(rt, "scenario 14 (sorted)")?;

    // Undo restores the exact bytes.
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 14: undo sort", |app| {
        app.spreadsheet.edit.in_flight.is_none() && app.spreadsheet.edit.queue.is_empty()
    })?;
    if fs::read_to_string(vault.join("SortFilter.sheet")).map_err(|e| e.to_string())? != original {
        return Err("scenario 14: undo sort did not restore bytes".into());
    }

    // Filter Amount to the single value 5, check the status sign, then clear in one step.
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 120.0], tx);
        app.run_sheet_menu_action(crate::sheet_actions::SheetMenuAction::FilterColumn, tx);
    });
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 14: filter values", |app| {
        app.spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|panel| panel.selection_initialized)
    })?;
    rt.update(|app, tx| {
        if let Some(panel) = app.spreadsheet.filters.panel.as_mut() {
            // Sorted distinct amounts: 5, 10, 20.
            panel.set_all(false);
            if let Some(key) = app
                .spreadsheet
                .filters
                .sheets
                .get(&panel.sheet)
                .and_then(|entry| entry.caches.get(&panel.column))
                .and_then(|cache| cache.distinct.first())
                .map(|(key, _)| key.clone())
            {
                panel.selected_keys.insert(key);
            }
        }
        app.filter_panel_apply(tx);
    });
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 14: filter applied", |app| {
        app.spreadsheet
            .active_sheet_filter()
            .is_some_and(|filter| filter.shown_table_rows() == 1)
    })?;
    if fs::read_to_string(vault.join("SortFilter.sheet")).map_err(|e| e.to_string())? != original {
        return Err("scenario 14: filter changed the file".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("sheet-filter-status"))
    {
        return Err("scenario 14: filter status sign missing".into());
    }
    assert_no_overflows(rt, "scenario 14 (filtered)")?;
    rt.update(|app, _tx| app.clear_filter_all());
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.has_active_filter() {
        return Err("scenario 14: clear filter did not clear".into());
    }
    assert_no_overflows(rt, "scenario 14 (cleared)")?;
    Ok(())
}

fn scenario_15_daily_notes(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let today = chrono::Local::now().date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let expected = format!("Daily/{today_str}.md");

    // Home renders the Today actions across all four theme presets with zero overflows.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
            app.open_home_view();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        if rt.find("sidebar-today-btn").is_none() {
            return Err(format!(
                "scenario 15: sidebar Today action missing for {preset:?}"
            ));
        }
        if rt.find("home-topbar-today").is_some() {
            return Err(format!(
                "scenario 15: duplicate home-topbar-today should be hidden while sidebar is open ({preset:?})"
            ));
        }
        assert_no_overflows(rt, &format!("scenario 15 (Home {preset:?})"))?;
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);

    // Cmd+D creates and opens today's Daily Note.
    send_cmd(rt, 'd', false);
    pump_until(rt, "scenario 15: Cmd+D opens today's daily note", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    })?;
    if !vault.join(&expected).is_file() {
        return Err(format!("scenario 15: missing {expected} on disk"));
    }
    let disk = fs::read_to_string(vault.join(&expected)).map_err(|e| e.to_string())?;
    if !disk.contains(&format!("title: {today_str}")) {
        return Err(format!(
            "scenario 15: daily note frontmatter title wrong:\n{disk}"
        ));
    }
    if disk.contains("<!--") {
        return Err("scenario 15: daily note contains HTML comment block IDs".into());
    }
    if rt.state.doc.as_ref().map(|d| d.rev.value()) != Some(1) {
        return Err("scenario 15: new daily note did not start at revision 1".into());
    }
    assert_no_overflows(rt, "scenario 15 (Cmd+D daily note)")?;

    // Remove it and recreate through the sidebar Today button.
    let delete_path = PagePath::new(&expected).map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.delete_page(&delete_path, true))
        .map_err(|e| format!("scenario 15: delete daily note: {e}"))?;
    if vault.join(&expected).exists() {
        return Err("scenario 15: delete did not remove daily note".into());
    }
    rt.update(|app, _tx| {
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-today-btn");
    pump_until(
        rt,
        "scenario 15: Today button recreates daily note",
        |app| {
            app.active_view == ActiveView::Editor
                && app
                    .doc
                    .as_ref()
                    .is_some_and(|d| d.path.as_str() == expected && d.rev.value() == 1)
                && vault.join(&expected).is_file()
        },
    )?;
    assert_no_overflows(rt, "scenario 15 (Today button daily note)")?;

    // Home dashboard Today's Note topbar CTA appears when sidebar is closed and opens the same page.
    rt.update(|app, _tx| {
        app.open_home_view();
        app.set_sidebar_open(false);
    });
    rt.frame(1.0 / 60.0);
    rt.click("home-topbar-today");
    pump_until(rt, "scenario 15: Home Today's Note action", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    })?;
    rt.update(|app, _tx| {
        app.set_sidebar_open(true);
    });
    rt.frame(1.0 / 60.0);

    // Daily editor stays overflow-free under every theme preset too.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
            app.active_view = ActiveView::Editor;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 15 (Daily editor {preset:?})"))?;
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.frame(1.0 / 60.0);
    Ok(())
}

fn scenario_21_page_templates(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::NewFromTemplate));
    });
    pump_until(
        rt,
        "scenario 26: template modal opens with no templates",
        |app| {
            app.template_modal
                .as_ref()
                .is_some_and(|modal| !modal.loading)
        },
    )?;
    if !rt.state.templates.is_empty() {
        return Err("scenario 26: expected an empty templates folder on first run".into());
    }
    if rt.find("template-create-starter").is_none() {
        return Err("scenario 26: empty template modal missing Create Starter Template".into());
    }
    assert_no_overflows(rt, "scenario 26 (empty template modal)")?;

    rt.click("template-create-starter");
    pump_until(rt, "scenario 26: starter template appears", |app| {
        app.templates.iter().any(|t| t.name == "Meeting Note")
            && app
                .template_modal
                .as_ref()
                .is_some_and(|modal| !modal.loading)
    })?;
    if !vault.join("Templates/Meeting Note.md").is_file() {
        return Err("scenario 26: starter template was not written to Templates/".into());
    }

    // Modal with templates fits across every theme preset.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        if rt.find("template-option-0").is_none() || rt.find("template-dest-input").is_none() {
            return Err(format!(
                "scenario 26: template modal controls missing for {preset:?}"
            ));
        }
        assert_no_overflows(rt, &format!("scenario 26 (template modal {preset:?})"))?;
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| {
        app.template_modal
            .as_mut()
            .unwrap()
            .dest
            .replace_text("Meetings/Board Sync.md");
    });
    rt.frame(1.0 / 60.0);
    rt.click("template-modal-create");
    pump_until(rt, "scenario 26: template page opens", |app| {
        app.template_modal.is_none()
            && app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Meetings/Board Sync.md")
    })?;
    pump_until(rt, "scenario 26: template page listed", |app| {
        app.pages
            .iter()
            .any(|page| page.path.as_str() == "Meetings/Board Sync.md")
    })?;
    assert_no_overflows(rt, "scenario 26 (template page)")?;

    let disk = fs::read_to_string(vault.join("Meetings/Board Sync.md"))
        .map_err(|e| format!("scenario 26: read template page: {e}"))?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if !disk.contains("# Board Sync") {
        return Err(format!("scenario 26: title not substituted:\n{disk}"));
    }
    if !disk.contains(&today) {
        return Err(format!("scenario 26: date not substituted:\n{disk}"));
    }
    if disk.contains("{{") {
        return Err(format!("scenario 26: unresolved template marker:\n{disk}"));
    }
    if disk.contains("<!--") {
        return Err("scenario 26: template page contains HTML comment block IDs".into());
    }
    if rt.state.doc.as_ref().map(|doc| doc.path.as_str()) != Some("Meetings/Board Sync.md") {
        return Err("scenario 26: template page is not open in the editor".into());
    }
    Ok(())
}

fn scenario_23_settings_and_vault_switcher(
    rt: &mut Runtime<RainApp>,
    vault_a: &std::path::Path,
) -> Result<(), String> {
    send_cmd(rt, ',', false);
    pump_until(rt, "scenario 29: settings modal opens", |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    })?;
    if rt.find("settings-modal").is_none()
        || rt.find("settings-choose-vault-btn").is_none()
        || rt.find("settings-vault-path-input").is_none()
        || rt.find("settings-switch-vault-btn").is_none()
    {
        return Err("scenario 29: missing vault controls in Settings".into());
    }
    assert_no_overflows(rt, "scenario 29 (settings vault tab)")?;

    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
        });
        for tab in [
            "settings-tab-vault",
            "settings-tab-folders",
            "settings-tab-appearance",
            "settings-tab-connection",
        ] {
            rt.click(tab);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 29 ({tab}, {preset:?})"))?;
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });

    // Save default folders and verify the vault preference files.
    rt.click("settings-tab-folders");
    rt.frame(1.0 / 60.0);
    if rt.find("settings-inbox-input").is_none()
        || rt.find("settings-daily-folder-input").is_none()
        || rt.find("settings-calendar-folder-input").is_none()
        || rt.find("settings-templates-folder-input").is_none()
        || rt.find("settings-save-folders-btn").is_none()
    {
        return Err("scenario 29: missing folder controls in Settings".into());
    }
    rt.update(|app, _tx| {
        let modal = app.settings_modal.as_mut().expect("settings open");
        modal.inbox_input.replace_text("Capture.md");
        modal.daily_folder_input.replace_text("Journal");
        modal.calendar_folder_input.replace_text("Calendar/Events");
        modal.templates_folder_input.replace_text("Note Templates");
    });
    rt.click("settings-save-folders-btn");
    pump_until(rt, "scenario 29: folders saved", |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| modal.status_msg.as_deref() == Some("Settings saved"))
    })?;
    if rt.state.settings.inbox_page.as_deref() != Some("Capture.md") {
        return Err("scenario 29: inbox page preference was not updated".into());
    }
    let daily = fs::read_to_string(vault_a.join(".rain/daily.json"))
        .map_err(|e| format!("scenario 29: read daily prefs: {e}"))?;
    if !daily.contains("Journal") {
        return Err(format!(
            "scenario 29: daily prefs missing Journal:\n{daily}"
        ));
    }
    assert_no_overflows(rt, "scenario 29 (folders saved)")?;

    // Switch to a brand-new Vault B using the Settings Vault tab.
    let vault_b_tmp = TempDir::new().map_err(|e| format!("scenario 29: temp dir: {e}"))?;
    let vault_b = vault_b_tmp.path().join("Vault B");
    rt.click("settings-tab-vault");
    rt.frame(1.0 / 60.0);
    rt.update({
        let vault_b = vault_b.clone();
        move |app, _tx| {
            if let Some(modal) = app.settings_modal.as_mut() {
                modal
                    .vault_path_input
                    .replace_text(vault_b.to_string_lossy().into_owned());
            }
        }
    });
    rt.click("settings-switch-vault-btn");
    pump_until(rt, "scenario 29: Vault B boots", |app| {
        !app.vault_switch_in_flight
            && app.current_vault_path() == vault_b
            && app
                .pages
                .iter()
                .any(|page| page.path.as_str() == "Welcome.md")
    })?;
    if rt.state.doc.is_some() || rt.state.active_view != ActiveView::Home {
        return Err("scenario 29: Vault B did not reset to a clean Home view".into());
    }
    if rt
        .state
        .pages
        .iter()
        .any(|page| page.path.as_str() == "Untitled 1.md")
        || !rt.state.spreadsheets.is_empty()
    {
        return Err("scenario 29: Vault A pages leaked into Vault B".into());
    }
    let saved = AppSettings::load(&rt.state.settings_path)
        .map_err(|e| format!("scenario 29: load settings: {e}"))?;
    if saved.vault_path.as_ref() != Some(&vault_b)
        || saved.recent_vaults.first() != Some(&vault_b)
        || saved.recent_vaults.get(1) != Some(&vault_a.to_path_buf())
    {
        return Err(format!(
            "scenario 29: unexpected settings after switch: vault={:?} recent={:?}",
            saved.vault_path, saved.recent_vaults
        ));
    }
    assert_no_overflows(rt, "scenario 29 (Vault B)")?;

    // Switch back to Vault A through the Recent Vaults list.
    rt.frame(1.0 / 60.0);
    rt.click("settings-recent-vault-1");
    pump_until(rt, "scenario 29: Vault A reopens", |app| {
        !app.vault_switch_in_flight
            && app.current_vault_path() == vault_a
            && app
                .pages
                .iter()
                .any(|page| page.path.as_str() == "Untitled 1.md")
            && !app.spreadsheets.is_empty()
    })?;
    if rt
        .state
        .pages
        .iter()
        .any(|page| page.path.as_str() == "Capture.md")
    {
        return Err("scenario 29: Vault B pages leaked into Vault A".into());
    }
    assert_no_overflows(rt, "scenario 29 (back on Vault A)")?;

    send_cmd(rt, ',', false);
    if rt.state.settings_modal.is_some() {
        return Err("scenario 29: Cmd+, did not close Settings".into());
    }
    Ok(())
}

fn scenario_30_update_banner_and_settings(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    let dmg_url =
        "https://github.com/xchrisbailey/rain/releases/download/v0.5.0/Rain-0.5.0-arm64.dmg"
            .to_owned();
    let release_url = "https://github.com/xchrisbailey/rain/releases/tag/v0.5.0".to_owned();
    rt.update({
        let dmg_url = dmg_url.clone();
        let release_url = release_url.clone();
        move |app, _tx| {
            app.update_state.available = Some(crate::updater::AvailableUpdate {
                version: "0.5.0".to_owned(),
                tag_name: "v0.5.0".to_owned(),
                release_url,
                dmg_url: Some(dmg_url),
                sha256: None,
                sha256_url: None,
                published_at: Some("2026-01-02T00:00:00Z".to_owned()),
                is_prerelease: false,
            });
            app.update_state.skip_os_install = true;
            app.update_state.last_checked_status = Some("Update available: v0.5.0".to_owned());
        }
    });
    rt.frame(1.0 / 60.0);
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
        });
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 30 (banner {preset:?} {mode:?})"))?;
            for key in [
                "update-available-banner",
                "update-banner-install",
                "update-banner-notes",
                "update-banner-dismiss",
            ] {
                if rt.find(key).is_none() {
                    return Err(format!("scenario 30: missing {key} in update banner"));
                }
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);

    rt.click("sidebar-settings-btn");
    pump_until(rt, "scenario 30: settings modal opens", |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    })?;
    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-updates-card",
        "settings-updates-version",
        "settings-updates-status",
        "settings-auto-updates-toggle",
        "settings-check-updates-btn",
        "settings-install-update-btn",
        "settings-download-update-btn",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 30: missing {key} in Updates card"));
        }
    }
    assert_no_overflows(rt, "scenario 30 (settings updates card)")?;

    rt.click("settings-auto-updates-toggle");
    rt.frame(1.0 / 60.0);
    let saved = AppSettings::load(&rt.state.settings_path)
        .map_err(|e| format!("scenario 30: load settings: {e}"))?;
    if saved.check_for_updates {
        return Err("scenario 30: auto-update toggle did not persist false".into());
    }
    rt.click("settings-auto-updates-toggle");
    rt.frame(1.0 / 60.0);
    let saved = AppSettings::load(&rt.state.settings_path)
        .map_err(|e| format!("scenario 30: load settings: {e}"))?;
    if !saved.check_for_updates {
        return Err("scenario 30: auto-update toggle did not restore true".into());
    }

    rt.update(|app, _tx| app.close_settings_modal());
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
    });
    rt.click("update-banner-notes");
    rt.frame(1.0 / 60.0);
    if rt.state.last_opened_external_url.as_deref() != Some(release_url.as_str()) {
        return Err(format!(
            "scenario 30: release notes opened {:?}",
            rt.state.last_opened_external_url
        ));
    }

    // Installing without a checksum source surfaces the inline error and manual fallback.
    rt.click("update-banner-install");
    pump_until(rt, "scenario 30: update install error surfaces", |app| {
        matches!(
            app.update_state.install_phase,
            crate::updater::UpdateInstallPhase::Failed(_)
        )
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("update-error-msg").is_none() {
        return Err("scenario 30: failed install did not show update-error-msg".into());
    }
    assert_no_overflows(rt, "scenario 30 (failed update banner)")?;

    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
    });
    if rt.find("update-banner-download").is_none() {
        return Err("scenario 30: missing manual download fallback after failure".into());
    }
    rt.click("update-banner-download");
    rt.frame(1.0 / 60.0);
    if rt.state.last_opened_external_url.as_deref() != Some(dmg_url.as_str()) {
        return Err(format!(
            "scenario 30: download opened {:?}",
            rt.state.last_opened_external_url
        ));
    }

    rt.click("update-banner-dismiss");
    rt.frame(1.0 / 60.0);
    if rt.find("update-available-banner").is_some() || rt.state.update_state.available.is_some() {
        return Err("scenario 30: dismissing did not hide the update banner".into());
    }
    let saved = AppSettings::load(&rt.state.settings_path)
        .map_err(|e| format!("scenario 30: load settings: {e}"))?;
    if saved.dismissed_update_version.as_deref() != Some("0.5.0") {
        return Err(format!(
            "scenario 30: dismissed version not persisted: {:?}",
            saved.dismissed_update_version
        ));
    }
    assert_no_overflows(rt, "scenario 30 (banner dismissed)")?;
    Ok(())
}

fn scenario_16_trash(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    use crate::ui::delete_modal::DeleteTarget;

    let page = PagePath::new("Trash Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Trash Smoke".into()),
            Some("restore me".into()),
        );
    });
    pump_until(rt, "scenario 15: Trash Smoke created", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Trash Smoke.md")
    })?;

    let delete_page = page.clone();
    rt.update(move |app, _tx| {
        app.open_delete_modal(DeleteTarget::Page(delete_page));
        app.confirm_delete_modal();
    });
    pump_until(rt, "scenario 15: page appears in Trash", |app| {
        app.trash
            .items
            .iter()
            .any(|item| item.original_path == "Trash Smoke.md")
    })?;
    if vault.join("Trash Smoke.md").exists() {
        return Err("scenario 15: page should be moved out of vault root".into());
    }
    if rt.find("sidebar-trash-badge").is_none() {
        return Err("scenario 15: expected sidebar Trash count badge".into());
    }

    // Open Trash and verify zero overflows with the row controls.
    rt.update(|app, _tx| app.open_trash_view());
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 15: Trash view open", |app| {
        app.active_view == ActiveView::Trash
            && app
                .trash
                .items
                .iter()
                .any(|item| item.original_path == "Trash Smoke.md")
    })?;
    assert_no_overflows(rt, "scenario 15 (Trash view)")?;

    let item_id = rt
        .state
        .trash
        .items
        .iter()
        .find(|item| item.original_path == "Trash Smoke.md")
        .map(|item| item.id.clone())
        .ok_or_else(|| "scenario 15: missing Trash Smoke item".to_owned())?;

    // Restore: returns to the editor and the sidebar page list.
    let restore_id = item_id.clone();
    rt.update(move |app, _tx| {
        app.restore_trash_item(&restore_id, false);
    });
    if let Err(e) = pump_until(rt, "scenario 15: restored back to editor", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Trash Smoke.md")
            && app
                .pages
                .iter()
                .any(|page| page.path.as_str() == "Trash Smoke.md")
    }) {
        return Err(format!(
            "{e} (active={:?}, doc={:?}, trash_error={:?}, conflict={:?}, busy={:?}, pages={:?}, trash_items={:?})",
            rt.state.active_view,
            rt.state.doc.as_ref().map(|d| d.path.as_str().to_owned()),
            rt.state.trash.error,
            rt.state.trash.conflict,
            rt.state.trash.busy_id,
            rt.state
                .pages
                .iter()
                .map(|p| p.path.as_str())
                .collect::<Vec<_>>(),
            rt.state
                .trash
                .items
                .iter()
                .map(|i| i.original_path.clone())
                .collect::<Vec<_>>(),
        ));
    }
    if !vault.join("Trash Smoke.md").is_file() {
        return Err("scenario 15: restored page missing on disk".into());
    }
    if rt.find("sidebar-trash-badge").is_some() {
        return Err("scenario 15: sidebar Trash badge should clear after restore".into());
    }
    assert_no_overflows(rt, "scenario 15 (restored page)")?;

    // Permanent delete requires the explicit confirmation modal.
    let doomed = PagePath::new("Trash Forever.md").unwrap();
    let doomed_create = doomed.clone();
    rt.update(move |app, _tx| {
        app.create_page(doomed_create, Some("Trash Forever".into()), None);
    });
    pump_until(rt, "scenario 15: doomed page created", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Trash Forever.md")
    })?;
    let doomed_delete = doomed.clone();
    rt.update(move |app, _tx| {
        app.open_delete_modal(DeleteTarget::Page(doomed_delete));
        app.confirm_delete_modal();
    });
    pump_until(rt, "scenario 15: doomed page in Trash", |app| {
        app.trash
            .items
            .iter()
            .any(|item| item.original_path == "Trash Forever.md")
    })?;
    let doomed_id = rt
        .state
        .trash
        .items
        .iter()
        .find(|item| item.original_path == "Trash Forever.md")
        .map(|item| item.id.clone())
        .ok_or_else(|| "scenario 15: missing doomed Trash item".to_owned())?;

    let open_doomed = doomed_id.clone();
    rt.update(move |app, _tx| {
        app.open_trash_view();
        app.request_delete_trash_confirm(&open_doomed, "Trash Forever");
    });
    rt.frame(1.0 / 60.0);
    if rt.find("trash-confirm-modal").is_none() {
        return Err("scenario 15: expected permanent delete confirmation modal".into());
    }
    assert_no_overflows(rt, "scenario 15 (permanent delete confirmation)")?;
    let still_trashed = tokio_rt
        .block_on(client.list_trash())
        .map_err(|e| format!("scenario 15: list_trash failed: {e}"))?;
    if still_trashed.len() != 1 {
        return Err("scenario 15: item deleted before confirmation".into());
    }

    rt.update(|app, _tx| {
        app.confirm_trash_action();
    });
    pump_until(rt, "scenario 15: Trash emptied after confirm", |app| {
        app.trash.items.is_empty()
    })?;
    if rt.find("trash-confirm-modal").is_some() {
        return Err("scenario 15: confirmation modal should close after delete".into());
    }
    if vault.join(".rain/trash").join(&doomed_id).exists() {
        return Err("scenario 15: permanently deleted item still on disk".into());
    }
    assert_no_overflows(rt, "scenario 15 (after permanent delete)")
}

fn scenario_16_tags(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let tagged_path = PagePath::new("Tags Scenario.md").map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.create_page(
            &tagged_path,
            Some("Tags Scenario"),
            Some(
                "---\ntags: [work, scenario/alpha]\n---\n\n# Tags Scenario\n\nTagged with #work/smoke and #urgent.\n\n- [ ] Smoke tagged todo #release\n",
            ),
        ))
        .map_err(|e| format!("scenario 16: create tagged page: {e}"))?;

    rt.update(|app, _tx| {
        app.refresh_tags();
        app.set_sidebar_open(true);
        app.open_home_view();
    });
    pump_until(rt, "scenario 16: tags loaded", |app| {
        app.tags.iter().any(|t| t.tag == "work" && t.count == 1)
            && app.tags.iter().any(|t| t.tag == "work/smoke")
            && app.tags.iter().any(|t| t.tag == "scenario/alpha")
    })?;
    rt.update(|_app, tx| {
        tx.scroll_to_instant_f64("sidebar-scroll", 0.0, 9999.0);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 16 (Home with collapsed tags)")?;
    if rt.find("sidebar-tag-work").is_some() {
        return Err("scenario 16: TAGS should be collapsed by default".into());
    }
    rt.click("sidebar-tags-header");
    rt.frame(1.0 / 60.0);
    rt.update(|_app, tx| {
        tx.scroll_to_instant_f64("sidebar-scroll", 0.0, 9999.0);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 16 (Home with tags)")?;
    if rt.find("sidebar-tag-work").is_none() {
        return Err("scenario 16: sidebar tag chip missing after expanding TAGS".into());
    }

    // All four presets stay overflow-free with the TAGS section populated.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 16 (Home tags {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    rt.click("sidebar-tag-work");
    pump_until(rt, "scenario 16: sidebar tag filter applied", |app| {
        app.active_tag_filter.as_deref() == Some("work")
            && app
                .tag_filtered_pages
                .iter()
                .any(|p| p.path.as_str() == "Tags Scenario.md")
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("sidebar-clear-tag-filter").is_none() {
        return Err("scenario 16: clear tag filter pill missing".into());
    }
    if rt.find("sidebar-page-Tags Scenario.md").is_none() {
        return Err("scenario 16: tagged page missing from filtered sidebar".into());
    }
    if rt.find("sidebar-page-Inbox.md").is_some() {
        return Err("scenario 16: untagged page leaked through tag filter".into());
    }
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 16 (tag filtered {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-clear-tag-filter");
    pump_until(rt, "scenario 16: sidebar tag filter cleared", |app| {
        app.active_tag_filter.is_none() && app.tag_filtered_pages.is_empty()
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("sidebar-clear-tag-filter").is_some() {
        return Err("scenario 16: clear tag filter pill lingered".into());
    }

    // Todos view filters by tag.
    rt.update(|app, _tx| app.open_todos_view());
    pump_until(rt, "scenario 16: todos loaded", |app| {
        !app.todos.items.is_empty() && !app.tags.is_empty()
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("todos-tag-filter-all").is_none() || rt.find("todos-tag-filter-work").is_none() {
        return Err("scenario 16: todos tag filter controls missing".into());
    }
    rt.click("todos-tag-filter-work");
    pump_until(rt, "scenario 16: todos tag filter applied", |app| {
        app.todos_tag_filter.as_deref() == Some("work")
            && app.todos.items.len() == 1
            && app.todos.items[0].text.contains("Smoke tagged todo")
    })?;
    rt.frame(1.0 / 60.0);
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 16 (todos tags {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    rt.click("todos-tag-filter-all");
    pump_until(rt, "scenario 16: todos tag filter cleared", |app| {
        app.todos_tag_filter.is_none() && app.todos.items.len() > 1
    })?;
    assert_no_overflows(rt, "scenario 16 (todos tags cleared)")?;
    Ok(())
}

fn scenario_17_attachments(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    use crate::app::AttachmentImageState;
    use rain_core::resolve_attachment_path;

    // Valid 1x1 PNG.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    let page = PagePath::new("Attachment Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Attachment Smoke".into()),
            Some("Some intro text.".into()),
        );
    });
    pump_until(rt, "scenario 17: attachment page created", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Attachment Smoke.md")
    })?;

    let drop_path = vault.join(".rain").join("attachment-smoke.png");
    fs::write(&drop_path, TINY_PNG)
        .map_err(|e| format!("scenario 17: write drop fixture failed: {e}"))?;
    let drop_arg = drop_path.clone();
    rt.update(move |app, _tx| {
        app.attach_dropped_files_to_page(&[drop_arg]);
    });

    pump_until(rt, "scenario 17: image block inserted and saved", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                matches!(&b.kind, EditorBlockKind::Image { url, .. } if url.starts_with("attachments/"))
            }) && !doc.dirty
                && !doc.save_in_flight
        })
    })?;

    let markdown = fs::read_to_string(vault.join("Attachment Smoke.md"))
        .map_err(|e| format!("scenario 17: read saved page failed: {e}"))?;
    if !markdown.contains("![attachment-smoke](")
        || !markdown.contains("attachments/attachment-smoke-")
    {
        return Err(format!(
            "scenario 17: saved page missing GFM image block: {markdown:?}"
        ));
    }
    if markdown.contains("<!--") {
        return Err("scenario 17: saved page contains HTML comment block IDs".into());
    }

    pump_until(rt, "scenario 17: attachment fetched and decoded", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| match &b.kind {
                EditorBlockKind::Image { url, .. } => resolve_attachment_path(&doc.path, url)
                    .is_some_and(|path| {
                        matches!(
                            app.loaded_images.get(path.as_str()),
                            Some(AttachmentImageState::Ready(img)) if img.size().is_some()
                        )
                    }),
                _ => false,
            })
        })
    })?;

    let image_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| b.is_image())
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 17: missing image block".to_owned())?;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt
        .find(&format!("editor-image-pixels-{image_id}"))
        .is_none()
    {
        return Err("scenario 17: rendered image pixels element missing".into());
    }
    assert_no_overflows(rt, "scenario 17 (image rendered)")?;

    for preset in [
        ThemePreset::Sunshower,
        ThemePreset::Cloudberry,
        ThemePreset::Greenhouse,
        ThemePreset::Atelier,
    ] {
        rt.update(|app, _tx| {
            app.set_theme_preset(preset);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 17 (image {preset:?})"))?;
    }
    Ok(())
}
fn scenario_18_find_replace(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let page = PagePath::new("Find Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Find Smoke".into()),
            Some("Alpha one\n\nBeta alpha\n\nGamma ALPHA alpha".into()),
        );
    });
    pump_until(rt, "scenario 18: find page created", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Find Smoke.md")
    })?;
    rt.frame(1.0 / 60.0);
    if rt.state.active_view != ActiveView::Editor {
        return Err("scenario 18: find page did not open in editor".into());
    }

    // Cmd+F opens and focuses the find bar.
    send_key(
        rt,
        Key::Command('f'),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    rt.frame(1.0 / 60.0);
    if !rt.state.find.open || rt.state.find.replace_open {
        return Err("scenario 18: Cmd+F did not open find bar".into());
    }
    if rt.find("editor-find-input").is_none() {
        return Err("scenario 18: find input element missing".into());
    }
    let input_focused = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("editor-find-input"))
        .is_some_and(|e| e.focused);
    if !input_focused {
        return Err("scenario 18: find input did not receive focus".into());
    }
    assert_no_overflows(rt, "scenario 18 (find bar open)")?;

    // Typing finds all four case-insensitive matches across three blocks.
    for ch in "alpha".chars() {
        send_key(rt, Key::Text(ch.to_string()), Mods::default());
    }
    if rt.state.find.matches.len() != 4 {
        return Err(format!(
            "scenario 18: expected 4 matches, got {}",
            rt.state.find.matches.len()
        ));
    }
    let first_selection = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first())
        .map(|b| b.edit.selected().to_owned());
    if first_selection.as_deref() != Some("Alpha") {
        return Err(format!(
            "scenario 18: first match not selected, got {first_selection:?}"
        ));
    }

    // Enter and Shift+Enter step with wrap-around.
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.find.current != 1 {
        return Err("scenario 18: Enter did not advance to match 1".into());
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.find.current != 2 {
        return Err("scenario 18: Enter did not advance to match 2".into());
    }
    send_key(
        rt,
        Key::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    if rt.state.find.current != 1 {
        return Err("scenario 18: Shift+Enter did not return to match 1".into());
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.find.current != 2 {
        return Err("scenario 18: Enter did not advance back to match 2".into());
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.find.current != 3 {
        return Err("scenario 18: Enter did not advance to match 3".into());
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt.state.find.current != 0 {
        return Err("scenario 18: Enter did not wrap to match 0".into());
    }

    // Cmd+Alt+F reveals the replace row.
    send_key(
        rt,
        Key::Command('f'),
        Mods {
            cmd: true,
            alt: true,
            ..Mods::default()
        },
    );
    rt.frame(1.0 / 60.0);
    if !rt.state.find.replace_open || rt.find("editor-replace-input").is_none() {
        return Err("scenario 18: Cmd+Alt+F did not show replace row".into());
    }
    assert_no_overflows(rt, "scenario 18 (replace row open)")?;

    // Replace the active match once from the replace field.
    rt.update(|_app, tx| tx.focus("editor-replace-input", false));
    rt.frame(1.0 / 60.0);
    for ch in "omega".chars() {
        send_key(rt, Key::Text(ch.to_string()), Mods::default());
    }
    send_key(rt, Key::Enter, Mods::default());
    if rt
        .state
        .doc
        .as_ref()
        .map(|doc| doc.blocks[0].edit.text.as_str())
        != Some("omega one")
    {
        return Err("scenario 18: Replace did not update first block".into());
    }
    if rt.state.find.matches.len() != 3 {
        return Err("scenario 18: matches not recomputed after Replace".into());
    }

    // Escape closes the bar and refocuses the active block.
    send_key(rt, Key::Escape, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt.state.find.open || rt.find("editor-find-bar").is_some() {
        return Err("scenario 18: Escape did not close find bar".into());
    }
    let active_idx = rt
        .state
        .doc
        .as_ref()
        .map(|doc| doc.focused_block)
        .unwrap_or(0);
    let active_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.get(active_idx))
        .map(|b| b.id.clone())
        .ok_or_else(|| "scenario 18: missing active block".to_owned())?;
    let active_key = EditorDoc::block_key(&active_id);
    let block_focused = rt
        .elements()
        .into_iter()
        .any(|e| e.key.as_deref() == Some(active_key.as_str()) && e.focused);
    if !block_focused {
        return Err("scenario 18: Escape did not refocus active block".into());
    }

    // Cmd+Z undoes the single replacement.
    send_cmd(rt, 'z', false);
    if rt
        .state
        .doc
        .as_ref()
        .map(|doc| doc.blocks[0].edit.text.as_str())
        != Some("Alpha one")
    {
        return Err("scenario 18: Cmd+Z did not undo Replace".into());
    }

    // Reopen find & replace and replace all four matches across blocks.
    send_key(
        rt,
        Key::Command('f'),
        Mods {
            cmd: true,
            alt: true,
            ..Mods::default()
        },
    );
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        app.find.replacement.replace_text("beta");
        app.recompute_find_matches();
    });
    rt.frame(1.0 / 60.0);
    if rt.state.find.matches.len() != 4 {
        return Err("scenario 18: expected 4 matches before Replace All".into());
    }
    rt.click("editor-replace-all-btn");
    rt.frame(1.0 / 60.0);
    let texts: Vec<String> = rt
        .state
        .doc
        .as_ref()
        .map(|doc| doc.blocks.iter().map(|b| b.edit.text.clone()).collect())
        .unwrap_or_default();
    if texts != vec!["beta one", "Beta beta", "Gamma beta beta"] {
        return Err(format!(
            "scenario 18: Replace All produced unexpected blocks: {texts:?}"
        ));
    }
    if !rt.state.find.matches.is_empty() {
        return Err("scenario 18: Replace All left stale matches".into());
    }
    pump_until(rt, "scenario 18: replaced page saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let markdown = fs::read_to_string(vault.join("Find Smoke.md"))
        .map_err(|e| format!("scenario 18: read saved page failed: {e}"))?;
    if !markdown.contains("beta one")
        || !markdown.contains("Beta beta")
        || !markdown.contains("Gamma beta beta")
    {
        return Err(format!(
            "scenario 18: saved page missing replacements: {markdown:?}"
        ));
    }

    // One Cmd+Z undoes all Replace All edits at once.
    send_cmd(rt, 'z', false);
    let restored: Vec<String> = rt
        .state
        .doc
        .as_ref()
        .map(|doc| doc.blocks.iter().map(|b| b.edit.text.clone()).collect())
        .unwrap_or_default();
    if restored != vec!["Alpha one", "Beta alpha", "Gamma ALPHA alpha"] {
        return Err(format!(
            "scenario 18: one Cmd+Z did not restore all blocks: {restored:?}"
        ));
    }

    // No overflows across theme presets while both find and replace rows are visible.
    for preset in [
        ThemePreset::Sunshower,
        ThemePreset::Cloudberry,
        ThemePreset::Greenhouse,
        ThemePreset::Atelier,
    ] {
        rt.update(|app, _tx| {
            app.set_theme_preset(preset);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 18 (find replace {preset:?})"))?;
    }
    Ok(())
}

fn scenario_18_code_blocks(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    clipboard: &rune::clipboard::MemoryClipboard,
) -> Result<(), String> {
    let page = PagePath::new("Code Blocks Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Code Blocks Smoke".into()),
            Some("```\nfn main() {\n    println!(\"hi\");\n}\n```\n".into()),
        );
    });
    pump_until(rt, "scenario 18: code page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Code Blocks Smoke.md" && !doc.dirty && !doc.save_in_flight
            })
    })?;
    let block_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Code { .. }))
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 18: missing code block".to_owned())?;
    let raw = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
        .map(|b| b.edit.text.clone())
        .ok_or_else(|| "scenario 18: missing code block text".to_owned())?;

    // Open the language picker and choose Rust.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    if rt.state.code_lang_picker.is_none()
        || rt.find(&format!("code-lang-input-{block_id}")).is_none()
    {
        return Err("scenario 18: language picker did not open".into());
    }
    rt.click("code-lang-opt-rust");
    rt.frame(1.0 / 60.0);
    let saved_id = block_id.clone();
    pump_until(rt, "scenario 18: rust language saved", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                b.id == saved_id
                    && matches!(&b.kind, EditorBlockKind::Code { language: Some(lang) } if lang == "rust")
            }) && !doc.dirty
                && !doc.save_in_flight
        })
    })?;
    let disk = fs::read_to_string(vault.join("Code Blocks Smoke.md"))
        .map_err(|e| format!("scenario 18: read page failed: {e}"))?;
    if !disk.contains("```rust\n") {
        return Err(format!(
            "scenario 18: expected rust fence on disk: {disk:?}"
        ));
    }
    let block = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
        .ok_or_else(|| "scenario 18: code block vanished".to_owned())?;
    if block.edit.text != raw {
        return Err("scenario 18: highlighting altered raw code text".into());
    }
    if !block
        .edit
        .marks()
        .iter()
        .any(|m| matches!(m.mark, rune::Mark::Color(_)))
    {
        return Err("scenario 18: expected syntax highlight marks".into());
    }

    // Copy copies the exact raw body without fences and shows feedback.
    rt.click(&format!("code-copy-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    if rt.state.copied_code_block.is_none() {
        return Err("scenario 18: copy feedback not set".into());
    }
    pump_until(rt, "scenario 18: clipboard populated", |_| {
        clipboard.text().as_deref().map(String::as_str) == Some(raw.as_str())
    })?;

    // Escape closes the picker.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.code_lang_picker.is_some() {
        return Err("scenario 18: Escape did not close language picker".into());
    }

    // Code block plus open picker stays overflow-free across all theme presets.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 18 (code block + picker)")?;
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 18 (code block {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    Ok(())
}

fn type_text(rt: &mut Runtime<RainApp>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
}

fn fill_text_input(rt: &mut Runtime<RainApp>, key: &str, text: &str) {
    rt.update(|_app, tx| {
        tx.focus(key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    type_text(rt, text);
}

fn scenario_19_tables_and_raw_blocks(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let source = "Placeholder\n\n[^1]: Original note\n\n<div>\nraw html\n</div>\n\n```rain-habit\n- name: stretch\n  cadence: daily\n```\n";
    let page = PagePath::new("Tables Raw Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Tables Raw Smoke".into()),
            Some(source.into()),
        );
    });
    pump_until(rt, "scenario 19: page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Tables Raw Smoke.md" && !doc.dirty && !doc.save_in_flight
            })
    })?;
    rt.frame(1.0 / 60.0);

    // Replace the placeholder paragraph with a table via the /table slash command.
    let first_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first().map(|b| b.id.clone()))
        .ok_or_else(|| "scenario 19: missing initial block".to_owned())?;
    fill_text_input(rt, &EditorDoc::block_key(&first_id), "/table");
    send_key(rt, Key::Enter, Mods::default());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 19: /table did not insert a table".to_owned())?;
    if rt.find(&format!("editor-table-{table_id}")).is_none()
        || rt.find(&format!("table-add-row-{table_id}")).is_none()
    {
        return Err("scenario 19: table controls missing".into());
    }
    assert_no_overflows(rt, "scenario 19 (table inserted)")?;

    fill_text_input(rt, &format!("table-hdr-{table_id}-0"), "Name");
    fill_text_input(rt, &format!("table-hdr-{table_id}-1"), "Count");
    fill_text_input(rt, &format!("table-cell-{table_id}-0-0"), "Apples");
    fill_text_input(rt, &format!("table-cell-{table_id}-0-1"), "3");
    rt.click(&format!("table-add-row-{table_id}"));
    rt.frame(1.0 / 60.0);
    rt.click(&format!("table-add-col-{table_id}"));
    rt.frame(1.0 / 60.0);
    fill_text_input(rt, &format!("table-hdr-{table_id}-2"), "Note");
    fill_text_input(rt, &format!("table-cell-{table_id}-0-2"), "fresh");
    fill_text_input(rt, &format!("table-cell-{table_id}-1-0"), "Pears");
    fill_text_input(rt, &format!("table-cell-{table_id}-1-1"), "5");
    rt.click(&format!("table-align-{table_id}-0"));
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 19: table saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let disk = fs::read_to_string(vault.join("Tables Raw Smoke.md"))
        .map_err(|e| format!("scenario 19: read page failed: {e}"))?;
    for expected in [
        "| Name | Count | Note |",
        "| :--- | --- | --- |",
        "| Apples | 3 | fresh |",
        "| Pears | 5 |  |",
        "[^1]: Original note",
        "<div>\nraw html\n</div>",
        "```rain-habit\n- name: stretch\n  cadence: daily\n```",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 19: expected {expected:?} on disk:\n{disk}"
            ));
        }
    }

    // Reopen the page from a different page and confirm the saved table round-trips.
    rt.update(|app, _tx| {
        app.open_page("Welcome.md");
    });
    pump_until(rt, "scenario 19: opened Welcome.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    })?;
    rt.update(|app, _tx| {
        app.open_page("Tables Raw Smoke.md");
    });
    pump_until(rt, "scenario 19: reopened saved table", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Tables Raw Smoke.md"
                && !doc.save_in_flight
                && doc.blocks.iter().any(|b| match &b.kind {
                    EditorBlockKind::Table(t) => {
                        t.headers.first().is_some_and(|h| h.text == "Name")
                            && t.rows.len() == 2
                            && t.rows[0].first().is_some_and(|c| c.text == "Apples")
                    }
                    _ => false,
                })
        })
    })?;
    let reopened_table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 19: table missing after reopen".to_owned())?;
    fill_text_input(rt, &format!("table-cell-{reopened_table_id}-0-2"), "crisp");
    rt.click(&format!("table-del-row-{reopened_table_id}-1"));
    rt.frame(1.0 / 60.0);

    // Edit a raw extension footnote, leaving html and rain-habit blocks verbatim.
    let footnote_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| {
                    matches!(
                        &b.kind,
                        EditorBlockKind::RawExtension { kind, .. } if kind == "footnote"
                    )
                })
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 19: missing footnote raw block".to_owned())?;
    rt.click(&format!("raw-ext-toggle-{footnote_id}"));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.find(&format!("raw-ext-input-{footnote_id}")).is_none() {
        return Err("scenario 19: raw extension editor did not open".into());
    }
    fill_text_input(
        rt,
        &format!("raw-ext-input-{footnote_id}"),
        "[^1]: Updated smoke note",
    );
    pump_until(rt, "scenario 19: raw edit saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let disk = fs::read_to_string(vault.join("Tables Raw Smoke.md"))
        .map_err(|e| format!("scenario 19: read page failed: {e}"))?;
    for expected in [
        "[^1]: Updated smoke note",
        "<div>\nraw html\n</div>",
        "```rain-habit\n- name: stretch\n  cadence: daily\n```",
        "| Apples | 3 | crisp |",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 19: expected {expected:?} after edit:\n{disk}"
            ));
        }
    }
    if disk.contains("| Pears |") {
        return Err(format!(
            "scenario 19: removed table row still on disk:\n{disk}"
        ));
    }

    // Table plus open raw extension editor stay overflow-free across presets.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 19 ({preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    Ok(())
}

fn scenario_19_external_links(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let page = PagePath::new("Links Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Links Smoke".into()),
            Some("Visit Rain".into()),
        );
    });
    pump_until(rt, "scenario 19: link page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Links Smoke.md" && !doc.dirty && !doc.save_in_flight
            })
    })?;

    // Select "Rain" and open the link popover with Cmd+L.
    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_selection(6, 10);
        }
    });
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'l', false);
    rt.frame(1.0 / 60.0);
    let popover = rt
        .state
        .link_popover
        .as_ref()
        .ok_or_else(|| "scenario 19: Cmd+L did not open link popover".to_owned())?;
    if popover.label.text != "Rain"
        || !popover.url.text.is_empty()
        || popover.editing_existing
        || popover.range != (6, 10)
    {
        return Err(format!(
            "scenario 19: unexpected popover prefill: label={:?} url={:?} existing={} range={:?}",
            popover.label.text, popover.url.text, popover.editing_existing, popover.range
        ));
    }
    if rt.find("editor-link-popover").is_none()
        || rt.find("editor-link-label-input").is_none()
        || rt.find("editor-link-url-input").is_none()
        || rt.find("editor-link-apply-btn").is_none()
        || rt.find("editor-link-cancel-btn").is_none()
    {
        return Err("scenario 19: link popover controls missing".into());
    }
    let url_focused = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("editor-link-url-input"))
        .is_some_and(|e| e.focused);
    if !url_focused {
        return Err("scenario 19: URL input did not receive focus".into());
    }
    assert_no_overflows(rt, "scenario 19 (link popover open)")?;
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 19 (link popover {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    // Invalid unsafe scheme shows an inline error and never applies.
    rt.update(|app, _tx| {
        if let Some(popover) = app.link_popover.as_mut() {
            popover.url.replace_text("javascript:alert(1)");
        }
    });
    send_key(rt, Key::Enter, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt
        .state
        .link_popover
        .as_ref()
        .and_then(|popover| popover.error.as_ref())
        .is_none()
    {
        return Err("scenario 19: unsafe URL did not show inline error".into());
    }
    assert_no_overflows(rt, "scenario 19 (link error visible)")?;

    // Enter a safe URL and apply it.
    rt.update(|app, _tx| {
        if let Some(popover) = app.link_popover.as_mut() {
            popover.url.replace_text("https://example.com");
            popover.error = None;
        }
    });
    send_key(rt, Key::Enter, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt.state.link_popover.is_some() || rt.find("editor-link-popover").is_some() {
        return Err("scenario 19: applying link did not close popover".into());
    }
    if !rt.state.doc.as_ref().is_some_and(|doc| doc.dirty) {
        return Err("scenario 19: applying link did not mark dirty".into());
    }
    pump_until(rt, "scenario 19: linked page saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && std::fs::read_to_string(vault.join("Links Smoke.md"))
                .is_ok_and(|text| text.contains("[Rain](https://example.com)"))
    })?;
    let markdown = fs::read_to_string(vault.join("Links Smoke.md"))
        .map_err(|e| format!("scenario 19: read saved page failed: {e}"))?;
    if markdown.contains("<!--") {
        return Err("scenario 19: saved page contains HTML comment block IDs".into());
    }

    // Click the rendered external link: safe URL is recorded without spawning a browser.
    let block_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first())
        .map(|b| b.id.clone())
        .ok_or_else(|| "scenario 19: missing block".to_owned())?;
    let block_key = EditorDoc::block_key(&block_id);
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(block_key.as_str()))
        .map(|e| e.rect)
        .ok_or_else(|| "scenario 19: block element missing".to_owned())?;
    let mut first_x = None;
    let mut last_x = None;
    let mut x = rect[0] + 1.0;
    while x < rect[0] + rect[2] {
        if rt
            .text_offset_on_edge_line(&block_key, true, x)
            .is_some_and(|offset| (6..10).contains(&offset))
        {
            first_x.get_or_insert(x);
            last_x = Some(x);
        }
        x += 1.0;
    }
    let click_x = match (first_x, last_x) {
        (Some(a), Some(b)) => (a + b) * 0.5,
        _ => return Err("scenario 19: could not locate link hit point".into()),
    };
    let click_y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(click_x, click_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(click_x, click_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(click_x, click_y);
    rt.frame(1.0 / 60.0);
    if rt.state.last_opened_external_url.as_deref() != Some("https://example.com") {
        return Err(format!(
            "scenario 19: clicking external link recorded {:?}",
            rt.state.last_opened_external_url
        ));
    }

    // Unsafe schemes are rejected with a subtle notice and never recorded.
    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
        app.status_notice = None;
        app.open_editor_link("javascript:alert(1)");
    });
    if rt.state.last_opened_external_url.is_some() || rt.state.status_notice.is_none() {
        return Err("scenario 19: unsafe link was not rejected cleanly".into());
    }

    // Cmd+L on the existing link edits it, and Remove strips the mark while keeping text.
    send_cmd(rt, 'l', false);
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .link_popover
        .as_ref()
        .is_some_and(|popover| popover.editing_existing)
        || rt.find("editor-link-remove-btn").is_none()
    {
        return Err("scenario 19: Cmd+L did not detect existing link".into());
    }
    rt.click("editor-link-remove-btn");
    rt.frame(1.0 / 60.0);
    if rt.state.link_popover.is_some() {
        return Err("scenario 19: Remove did not close popover".into());
    }
    if !rt.state.doc.as_ref().is_some_and(|doc| {
        doc.blocks[0].edit.text == "Visit Rain"
            && !doc.blocks[0]
                .edit
                .marks()
                .iter()
                .any(|m| matches!(m.mark, rune::Mark::Link(_)))
    }) {
        return Err("scenario 19: Remove did not strip link mark".into());
    }
    pump_until(rt, "scenario 19: removed link saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && std::fs::read_to_string(vault.join("Links Smoke.md")).is_ok_and(|text| {
                text.contains("Visit Rain") && !text.contains("https://example.com")
            })
    })?;
    assert_no_overflows(rt, "scenario 19 (link removed)")?;
    Ok(())
}

fn scenario_20_multiblock_paste_and_selection(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    clipboard: &rune::clipboard::MemoryClipboard,
) -> Result<(), String> {
    let page = PagePath::new("Multiblock Smoke.md").unwrap();
    let create_path = page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Multiblock Smoke".into()),
            Some(String::new()),
        );
    });
    pump_until(rt, "scenario 20: multiblock page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Multiblock Smoke.md"
                    && doc.blocks.len() == 1
                    && !doc.dirty
                    && !doc.save_in_flight
            })
    })?;

    let block_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first())
        .map(|b| b.id.clone())
        .ok_or_else(|| "scenario 20: missing paste target block".to_owned())?;
    let block_key = EditorDoc::block_key(&block_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_caret(0);
        }
        tx.focus(block_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let markdown = "# Plan\n\nHello **bold** [[Inbox]]\n\n- [ ] Ship\n- Bullet\n\n```rust\nfn main() {}\n```\n";
    clipboard.set_content(ClipboardContent::new(markdown));
    send_key(rt, Key::Command('v'), Mods::CMD);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 20: multi-block paste saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.blocks.len() == 5 && !doc.dirty && !doc.save_in_flight)
    })?;

    {
        let doc = rt
            .state
            .doc
            .as_ref()
            .ok_or_else(|| "scenario 20: missing doc after paste".to_owned())?;
        if doc.blocks[0].kind != (EditorBlockKind::Heading { level: 1 }) {
            return Err("scenario 20: first pasted block is not a heading".into());
        }
        if doc.blocks[1].edit.text != "Hello bold Inbox"
            || !doc.blocks[1]
                .edit
                .marks()
                .iter()
                .any(|m| m.mark == rune::Mark::Bold)
            || !doc.blocks[1]
                .edit
                .marks()
                .iter()
                .any(|m| matches!(&m.mark, rune::Mark::Pill(id) if id == "wikilink:Inbox"))
        {
            return Err("scenario 20: inline formatting or wikilink lost on paste".into());
        }
        if doc.blocks[2].kind != (EditorBlockKind::Todo { checked: false })
            || doc.blocks[3].kind != EditorBlockKind::Bullet
            || doc.blocks[4].kind
                != (EditorBlockKind::Code {
                    language: Some("rust".into()),
                })
        {
            return Err("scenario 20: unexpected pasted block kinds".into());
        }
    }
    let disk = fs::read_to_string(vault.join("Multiblock Smoke.md"))
        .map_err(|e| format!("scenario 20: read page failed: {e}"))?;
    for expected in ["# Plan", "**bold**", "[[Inbox]]", "- [ ] Ship", "```rust"] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 20: expected {expected:?} on disk:\n{disk}"
            ));
        }
    }
    if disk.contains("<!--") {
        return Err("scenario 20: saved page contains HTML comment block IDs".into());
    }

    // A single Cmd+Z reverts the whole multi-block paste.
    send_cmd(rt, 'z', false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt
        .state
        .doc
        .as_ref()
        .is_none_or(|doc| doc.blocks.len() != 1 || !doc.blocks[0].edit.text.is_empty())
    {
        return Err("scenario 20: Cmd+Z did not undo the multi-block paste in one step".into());
    }

    // Second page: cross-block selection, copy, indent, delete, and undo.
    let page2 = PagePath::new("Selection Smoke.md").unwrap();
    let create_path2 = page2.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path2,
            Some("Selection Smoke".into()),
            Some("One\n\nTwo\n\nThree".into()),
        );
    });
    pump_until(rt, "scenario 20: selection page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Selection Smoke.md"
                    && doc.blocks.len() == 3
                    && !doc.dirty
                    && !doc.save_in_flight
            })
    })?;
    let first_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first())
        .map(|b| b.id.clone())
        .ok_or_else(|| "scenario 20: missing selection block".to_owned())?;
    let first_key = EditorDoc::block_key(&first_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            let end = doc.blocks[0].edit.text.len();
            doc.blocks[0].edit.set_caret(end);
        }
        tx.focus(first_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    send_key(rt, Key::Down, Mods::CMD | Mods::SHIFT);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.state.doc.as_ref().and_then(|doc| doc.selected_blocks) != Some((0, 1)) {
        return Err("scenario 20: Cmd+Shift+Down did not extend block selection".into());
    }

    clipboard.set_content(ClipboardContent::new(""));
    send_cmd(rt, 'c', false);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 20: selected blocks copied", |_| {
        clipboard.text().as_deref().map(String::as_str) == Some("One\n\nTwo\n")
    })?;

    send_key(rt, Key::Tab, Mods::default());
    rt.frame(1.0 / 60.0);
    if rt.state.doc.as_ref().is_none_or(|doc| {
        doc.blocks[0].indent != 1 || doc.blocks[1].indent != 1 || doc.blocks[2].indent != 0
    }) {
        return Err("scenario 20: Tab did not indent every selected block".into());
    }
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 20 (selection {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    send_key(rt, Key::Backspace, Mods::default());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.state.doc.as_ref().is_none_or(|doc| {
        doc.blocks.len() != 1 || doc.blocks[0].edit.text != "Three" || doc.selected_blocks.is_some()
    }) {
        return Err("scenario 20: Backspace did not delete the selected blocks".into());
    }

    send_cmd(rt, 'z', false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.state.doc.as_ref().is_none_or(|doc| {
        doc.blocks.len() != 3
            || doc.blocks[0].edit.text != "One"
            || doc.blocks[1].edit.text != "Two"
            || doc.blocks[2].edit.text != "Three"
            || doc.blocks[0].indent != 1
            || doc.blocks[1].indent != 1
    }) {
        return Err("scenario 20: Cmd+Z did not restore deleted selection in one step".into());
    }
    assert_no_overflows(rt, "scenario 20 (restored selection)")?;
    Ok(())
}

fn scenario_21_nav_history(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    rt.update(|app, _tx| app.open_home_view());
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.open_or_create_wikilink("Welcome"));
    pump_until(rt, "scenario 26: open Welcome", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    })?;
    rt.update(|app, _tx| app.open_or_create_wikilink("Inbox"));
    pump_until(rt, "scenario 26: open Inbox", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Inbox.md")
    })?;
    rt.update(|app, _tx| app.open_todos_view());
    rt.frame(1.0 / 60.0);

    send_cmd(rt, '[', false);
    pump_until(rt, "scenario 26: Back to Inbox", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Inbox.md")
    })?;
    send_cmd(rt, '[', false);
    pump_until(rt, "scenario 26: Back to Welcome", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    })?;
    send_cmd(rt, '[', false);
    pump_until(rt, "scenario 26: Back to Home", |app| {
        app.active_view == ActiveView::Home
    })?;

    send_cmd(rt, ']', false);
    pump_until(rt, "scenario 26: Forward to Welcome", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    })?;
    send_cmd(rt, ']', false);
    pump_until(rt, "scenario 26: Forward to Inbox", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Inbox.md")
    })?;
    send_cmd(rt, ']', false);
    pump_until(rt, "scenario 26: Forward to Todos", |app| {
        app.active_view == ActiveView::Todos
    })?;

    if rt.find("topbar-nav-back").is_none() || rt.find("topbar-nav-forward").is_none() {
        return Err("scenario 26: topbar navigation buttons missing".into());
    }
    rt.click("topbar-nav-back");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 26: topbar Back to Inbox", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Inbox.md")
    })?;
    rt.click("topbar-nav-forward");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 26: topbar Forward to Todos", |app| {
        app.active_view == ActiveView::Todos
    })?;

    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 26 (nav history {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    Ok(())
}

fn scenario_22_deep_links(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    // Page deep link switches to Editor and opens the target Page.
    rt.update(|app, tx| {
        app.handle_deep_link("rain://page/Inbox.md", tx);
    });
    pump_until(rt, "scenario 27: open Inbox via deep link", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Inbox.md")
    })?;
    if rt.state.status_notice.is_some() {
        return Err(format!(
            "scenario 27: valid page link left notice {:?}",
            rt.state.status_notice
        ));
    }
    assert_no_overflows(rt, "scenario 27 (page deep link)")?;

    // Spreadsheet deep link opens the target Spreadsheet and loads its first Sheet.
    rt.update(|app, tx| {
        app.handle_deep_link("rain://sheet/Moved.sheet", tx);
    });
    pump_until(rt, "scenario 27: open Moved via deep link", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Moved.sheet")
            && app.spreadsheet.active_sheet_name() == Some("Budget")
    })?;
    assert_no_overflows(rt, "scenario 27 (spreadsheet deep link)")?;

    // Daily deep link opens or creates the dated Daily Note.
    rt.update(|app, tx| {
        app.handle_deep_link("rain://daily/2027-01-15", tx);
    });
    pump_until(rt, "scenario 27: open dated daily note", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Daily/2027-01-15.md")
    })?;
    assert_no_overflows(rt, "scenario 27 (daily deep link)")?;

    // Pair deep link requires explicit confirmation: opens the modal on the Remote tab
    // with the URI pre-filled, but never claims the code or switches servers.
    let pair_uri = "rain://pair?url=http://100.64.0.1:7426&code=confirm-me";
    let server_before = rt.state.connection.server_url.clone();
    let doc_before = rt.state.doc.as_ref().map(|doc| doc.path.clone());
    rt.update(|app, tx| {
        app.handle_deep_link(pair_uri, tx);
    });
    rt.frame(1.0 / 60.0);
    pump_until(
        rt,
        "scenario 27: pair modal opens for confirmation",
        |app| app.pair_modal_open && app.pair_modal.active_pair.is_some(),
    )?;
    if !rt.state.pair_modal.connect_tab {
        return Err("scenario 27: pair deep link did not select the Remote tab".into());
    }
    if rt.state.pair_modal.remote_uri_input.text != pair_uri {
        return Err("scenario 27: pair URI was not pre-filled".into());
    }
    let expected_msg = "Confirm pairing with http://100.64.0.1:7426 before connecting.";
    if rt.state.pair_modal.status_msg.as_deref() != Some(expected_msg) {
        return Err(format!(
            "scenario 27: missing pairing confirmation prompt, got {:?}",
            rt.state.pair_modal.status_msg
        ));
    }
    if !matches!(rt.state.connection.mode, ConnectionMode::Local)
        || rt.state.connection.server_url != server_before
    {
        return Err("scenario 27: pair deep link switched servers without confirmation".into());
    }
    if rt.state.doc.as_ref().map(|doc| doc.path.clone()) != doc_before {
        return Err("scenario 27: pair deep link navigated the open document".into());
    }
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 27 (pair confirmation {preset:?})"))?;
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.close_overlays();
    });
    rt.frame(1.0 / 60.0);

    // Invalid and traversal links leave the document, connection, and page preserved.
    let doc_before = rt.state.doc.as_ref().map(|doc| doc.path.clone());
    for bad in [
        "rain://page/../etc/passwd",
        "rain://page/%2e%2e/secret.md",
        "rain://page/.rain/local.token",
        "rain://sheet/../evil.sheet",
        "rain://unknown/foo",
        "https://example.com/Inbox.md",
    ] {
        let mut accepted = true;
        rt.update(|app, tx| {
            accepted = app.handle_deep_link(bad, tx);
        });
        if accepted {
            return Err(format!("scenario 27: invalid link accepted: {bad}"));
        }
        if !matches!(rt.state.connection.mode, ConnectionMode::Local)
            || rt.state.connection.server_url != server_before
        {
            return Err(format!(
                "scenario 27: invalid link changed connection: {bad}"
            ));
        }
        if rt.state.doc.as_ref().map(|doc| doc.path.clone()) != doc_before {
            return Err(format!("scenario 27: invalid link changed document: {bad}"));
        }
        let notice = rt.state.status_notice.clone().unwrap_or_default();
        if !notice.starts_with("invalid rain:// link:") {
            return Err(format!(
                "scenario 27: expected invalid-link notice for {bad}, got {notice:?}"
            ));
        }
    }
    Ok(())
}

fn scenario_23_properties(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
    client: &RainClient,
) -> Result<(), String> {
    let path =
        PagePath::new("External Props.md").map_err(|e| format!("scenario 28: bad path: {e}"))?;
    tokio_rt
        .block_on(client.update_page_markdown(&path, "# External Props\n\nOriginal body.\n", None))
        .map_err(|e| format!("scenario 28: seed raw page failed: {e}"))?;
    rt.update(|app, _tx| app.open_page("External Props.md"));
    pump_until(rt, "scenario 28: open External Props", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "External Props.md" && !doc.save_in_flight)
    })?;
    if !rt
        .state
        .doc
        .as_ref()
        .is_some_and(|doc| doc.frontmatter.is_empty())
    {
        return Err("scenario 28: expected frontmatter-free external page".into());
    }

    // Editing the body of a frontmatter-free page must not add a YAML header.
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        if let Some(block) = doc
            .blocks
            .iter_mut()
            .find(|b| matches!(b.kind, EditorBlockKind::Paragraph))
        {
            block.edit.replace_text("Edited body.");
        }
        doc.mark_dirty();
    });
    pump_until(rt, "scenario 28: body save", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let disk = fs::read_to_string(vault.join("External Props.md"))
        .map_err(|e| format!("scenario 28: read raw page: {e}"))?;
    if disk.starts_with("---") || disk.contains("---\n") {
        return Err(format!(
            "scenario 28: frontmatter-free page gained a header:\n{disk}"
        ));
    }
    if !disk.contains("Edited body.") {
        return Err(format!("scenario 28: body edit not saved:\n{disk}"));
    }

    // Open the inspector, add a property through the UI, and verify it saves.
    rt.click("editor-properties-toggle");
    rt.frame(1.0 / 60.0);
    if rt.find("editor-properties-panel").is_none() {
        return Err("scenario 28: properties panel did not open".into());
    }
    rt.click("prop-add-btn");
    rt.frame(1.0 / 60.0);
    if rt.find("prop-new-key").is_none() || rt.find("prop-new-val").is_none() {
        return Err("scenario 28: add-property form did not render".into());
    }
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        doc.properties.new_key.replace_text("status");
        doc.properties.new_value.replace_text("active");
    });
    rt.click("prop-new-submit");
    rt.frame(1.0 / 60.0);
    if !rt.state.doc.as_ref().is_some_and(|doc| {
        doc.frontmatter.extra.get("status").map(String::as_str) == Some("active")
    }) {
        return Err("scenario 28: property was not added".into());
    }
    pump_until(rt, "scenario 28: property save", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let disk = fs::read_to_string(vault.join("External Props.md"))
        .map_err(|e| format!("scenario 28: read saved page: {e}"))?;
    if !disk.starts_with("---") || !disk.contains("status: active") {
        return Err(format!(
            "scenario 28: added property missing from disk:\n{disk}"
        ));
    }

    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 28 (properties {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| app.open_page("External Props.md"));
    pump_until(rt, "scenario 28: reload with property", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "External Props.md"
                && !doc.save_in_flight
                && doc.frontmatter.extra.get("status").map(String::as_str) == Some("active")
        })
    })?;
    assert_no_overflows(rt, "scenario 28 (properties reloaded)")
}

fn scenario_24_live_embeds(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    let client = rt.state.client.clone();
    let client = &client;
    let alpha = PagePath::new("Embed Alpha.md").map_err(|e| e.to_string())?;
    let beta = PagePath::new("Embed Beta.md").map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.update_page_markdown(
            &alpha,
            "---\ntitle: Embed Alpha\ntags: [embedtest]\nstatus: active\ndue: 2026-04-01\n---\n\n# Embed Alpha\n",
            None,
        ))
        .map_err(|e| format!("scenario 31: seed embed alpha: {e}"))?;
    tokio_rt
        .block_on(client.update_page_markdown(
            &beta,
            "---\ntitle: Embed Beta\ntags: [embedtest]\nstatus: active\ndue: 2026-05-01\n---\n\n# Embed Beta\n",
            None,
        ))
        .map_err(|e| format!("scenario 31: seed embed beta: {e}"))?;

    let embeds_page = PagePath::new("Live Embeds.md").map_err(|e| e.to_string())?;
    let markdown = "---\ntitle: Live Embeds\n---\n\n```rain-sheet\npath: Moved.sheet\nsheet: Budget\nrange: A1:C3\n```\n\n```rain-query\ntag: embedtest\nwhere: status = active\ncolumns: status, due\nsort: title asc\nlimit: 10\n```\n";
    tokio_rt
        .block_on(client.update_page_markdown(&embeds_page, markdown, None))
        .map_err(|e| format!("scenario 31: seed live embeds page: {e}"))?;

    rt.update(|app, _tx| app.open_page("Live Embeds.md"));
    pump_until(rt, "scenario 31: live embeds loaded", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Live Embeds.md")
            && app.sheet_embeds.values().any(|state| {
                matches!(
                    state,
                    SheetEmbedState::Loaded { rows, .. }
                        if rows.iter().flatten().any(|value| value == "Category")
                            && rows.iter().flatten().any(|value| value == "Rent")
                )
            })
            && app.query_embeds.values().any(|state| {
                matches!(
                    state,
                    QueryEmbedState::Loaded { rows, .. }
                        if rows.len() == 2
                            && rows[0].title == "Embed Alpha"
                            && rows[1].title == "Embed Beta"
                )
            })
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 31 (live embeds loaded)")?;

    let (sheet_id, query_id) = {
        let doc = rt.state.doc.as_ref().ok_or("scenario 31: missing doc")?;
        let mut sheet_id = None;
        let mut query_id = None;
        for block in &doc.blocks {
            if let EditorBlockKind::RawExtension { kind, .. } = &block.kind {
                if kind == "rain-sheet" {
                    sheet_id = Some(block.id.clone());
                } else if kind == "rain-query" {
                    query_id = Some(block.id.clone());
                }
            }
        }
        (
            sheet_id.ok_or("scenario 31: missing rain-sheet block")?,
            query_id.ok_or("scenario 31: missing rain-query block")?,
        )
    };
    if rt.find(&format!("embed-sheet-card-{sheet_id}")).is_none()
        || rt.find(&format!("embed-query-card-{query_id}")).is_none()
    {
        return Err("scenario 31: embed cards did not render".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|el| el.text.as_deref() == Some("Category"))
    {
        return Err("scenario 31: evaluated sheet cell missing".into());
    }

    // Clicking a query result navigates to that Page.
    rt.click(&format!("embed-query-row-{query_id}-0"));
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 31: query row opens page", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Embed Alpha.md")
    })?;

    // Reopen and check all themes for layout overflows.
    rt.update(|app, _tx| app.open_page("Live Embeds.md"));
    pump_until(rt, "scenario 31: reopen embeds", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Live Embeds.md")
            && app.sheet_embeds.values().any(
                |state| matches!(state, SheetEmbedState::Loaded { rows, .. } if !rows.is_empty()),
            )
            && app.query_embeds.values().any(
                |state| matches!(state, QueryEmbedState::Loaded { rows, .. } if rows.len() == 2),
            )
    })?;
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 31 (live embeds {preset:?})"))?;
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    // Open jumps to the referenced Spreadsheet.
    rt.click(&format!("embed-sheet-open-{sheet_id}"));
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 31: open sheet from embed", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|path| path.as_str() == "Moved.sheet")
    })?;
    assert_no_overflows(rt, "scenario 31 (sheet opened from embed)")?;

    let disk = fs::read_to_string(vault.join("Live Embeds.md"))
        .map_err(|e| format!("scenario 31: read embeds page: {e}"))?;
    if !disk.contains("```rain-sheet\npath: Moved.sheet")
        || !disk.contains("```rain-query\ntag: embedtest")
    {
        return Err(format!(
            "scenario 31: raw fenced blocks changed on disk:\n{disk}"
        ));
    }
    Ok(())
}

fn scenario_25_tabs_and_split_view(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    rt.update(|app, _tx| app.open_page("Welcome.md"));
    pump_until(rt, "scenario 32: open Welcome.md", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    })?;

    let sheet = SpreadsheetPath::new("Moved.sheet").map_err(|e| e.to_string())?;
    let sheet_target = sheet.clone();
    rt.update(move |app, _tx| {
        app.open_in_split(TabTarget::Spreadsheet(sheet_target));
    });
    pump_until(rt, "scenario 32: split Moved loaded", |app| {
        app.split_pane.open
            && matches!(
                app.split_pane.content,
                Some(SplitContent::Spreadsheet { .. })
            )
    })?;
    rt.frame(1.0 / 60.0);
    for key in [
        "workspace-tab-bar",
        "split-pane-shell",
        "split-pane-secondary",
        "split-pane-header",
        "split-pane-swap",
        "split-pane-promote",
        "split-pane-close",
        "split-sheet-open-full",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 32: missing {key}"));
        }
    }
    assert_no_overflows(rt, "scenario 32 (split spreadsheet)")?;

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 32 (split {preset:?} {mode:?})"))?;
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = rain_core::ThemeMode::System;
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| app.swap_split_pane());
    pump_until(rt, "scenario 32: swap panes", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|path| path.as_str() == "Moved.sheet")
            && app.split_pane.target
                == Some(TabTarget::Page(
                    PagePath::new("Welcome.md").expect("valid page"),
                ))
            && matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("split-pane-page").is_none() {
        return Err("scenario 32: missing split Page reading view".into());
    }
    assert_no_overflows(rt, "scenario 32 (split page)")?;

    // Cmd+backslash closes Split View in the Spreadsheet view.
    send_cmd(rt, '\\', false);
    if rt.state.split_pane.open {
        return Err("scenario 32: expected Cmd+\\ to close Split View".into());
    }
    assert_no_overflows(rt, "scenario 32 (split closed)")?;
    Ok(())
}

fn scenario_31_page_export(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let out_dir = TempDir::new().map_err(|e| format!("scenario 33: out dir: {e}"))?;
    rt.update(|app, _tx| app.open_page("Inbox.md"));
    pump_until(rt, "scenario 33: Inbox open", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Inbox.md")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 33 (Inbox open for export)")?;

    let entries = palette::build_entries(&rt.state);
    for action in [PaletteAction::ExportPageHtml, PaletteAction::ExportPagePdf] {
        if !entries
            .iter()
            .any(|entry| matches!(entry, PaletteEntry::Action(a) if *a == action))
        {
            return Err(format!("scenario 33: palette is missing {action:?}"));
        }
    }

    let wait_dialog = |rt: &mut Runtime<RainApp>, expected_name: &str| -> Result<(), String> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            rt.frame(1.0 / 60.0);
            if let Some((kind, options)) = rt.file_dialog() {
                if kind != FileDialogKind::Save {
                    return Err(format!("scenario 33: expected save dialog, got {kind:?}"));
                }
                if options.file_name.as_deref() != Some(expected_name) {
                    return Err(format!(
                        "scenario 33: save dialog suggested {:?}",
                        options.file_name
                    ));
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("scenario 33: export save dialog did not open".into());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    // HTML export through the palette and save dialog.
    rt.update(|app, _tx| app.status_notice = None);
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::ExportPageHtml));
    });
    wait_dialog(rt, "Inbox.html")?;
    let html_path = out_dir.path().join("Inbox.html");
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: html_path.clone(),
        filter_index: Some(0),
    }))
    .map_err(|e| format!("scenario 33: resolve HTML save dialog: {e}"))?;
    pump_until(rt, "scenario 33: HTML export notice", |app| {
        app.status_notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Exported Inbox.html ("))
    })?;
    let html = fs::read_to_string(&html_path)
        .map_err(|e| format!("scenario 33: read exported HTML: {e}"))?;
    if !html.starts_with("<!DOCTYPE html>") || !html.contains("<h1>") {
        return Err("scenario 33: exported HTML is not a standalone document".into());
    }
    if !vault.join("Inbox.md").is_file() {
        return Err("scenario 33: exporting changed the source Page".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 33 (HTML exported)")?;

    // PDF export through the palette and save dialog.
    rt.update(|app, _tx| app.status_notice = None);
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::ExportPagePdf));
    });
    wait_dialog(rt, "Inbox.pdf")?;
    let pdf_path = out_dir.path().join("Inbox.pdf");
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: pdf_path.clone(),
        filter_index: Some(0),
    }))
    .map_err(|e| format!("scenario 33: resolve PDF save dialog: {e}"))?;
    pump_until(rt, "scenario 33: PDF export notice", |app| {
        app.status_notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Exported Inbox.pdf ("))
    })?;
    let pdf = fs::read(&pdf_path).map_err(|e| format!("scenario 33: read exported PDF: {e}"))?;
    if !pdf.starts_with(b"%PDF-1.4") || !pdf.ends_with(b"%%EOF\n") {
        return Err("scenario 33: exported PDF is missing header or EOF".into());
    }
    if !pdf.windows(b"xref".len()).any(|w| w == b"xref") {
        return Err("scenario 33: exported PDF has no xref table".into());
    }
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 33 (PDF exported)")
}

fn scenario_32_database_views(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    let client = rt.state.client.clone();
    let client = &client;
    let alpha = PagePath::new("ViewsSmoke/View Alpha.md").map_err(|e| e.to_string())?;
    let beta = PagePath::new("ViewsSmoke/View Beta.md").map_err(|e| e.to_string())?;
    let alpha_md = "---\n# keep comment\ntitle: View Alpha\nstatus: active\n---\n\n# View Alpha\n\nAlpha body verbatim.\n";
    tokio_rt
        .block_on(client.update_page_markdown(&alpha, alpha_md, None))
        .map_err(|e| format!("scenario 35: seed alpha: {e}"))?;
    tokio_rt
        .block_on(client.update_page_markdown(
            &beta,
            "---\ntitle: View Beta\nstatus: done\n---\n\n# View Beta\n",
            None,
        ))
        .map_err(|e| format!("scenario 35: seed beta: {e}"))?;

    send_cmd(rt, 'v', true);
    pump_until(rt, "scenario 35: views open", |app| {
        app.active_view == ActiveView::Views
            && !app.views.loading
            && app.views.rows.iter().any(|row| row.path == alpha)
            && app.views.rows.iter().any(|row| row.path == beta)
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("views-topbar").is_none()
        || rt.find("views-table").is_none()
        || rt.find("views-new-btn").is_none()
    {
        return Err("scenario 35: views chrome missing".into());
    }
    assert_no_overflows(rt, "scenario 35 (views table)")?;

    rt.click("views-new-btn");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        app.views.name_input.replace_text("Projects");
        app.views.folder_input.replace_text("ViewsSmoke");
        app.views.columns_input.replace_text("status, priority");
        app.views.group_by_input.replace_text("status");
    });
    rt.click("views-create-submit");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 35: saved view", |app| {
        app.views.active_view_id.as_deref() == Some("projects")
            && app
                .views
                .saved_views
                .iter()
                .any(|view| view.name == "Projects")
            && !app.views.loading
    })?;
    if !vault.join(".rain/views.json").is_file()
        || !fs::read_to_string(vault.join(".rain/views.json"))
            .map(|raw| raw.contains("Projects"))
            .unwrap_or(false)
    {
        return Err("scenario 35: saved view missing from .rain/views.json".into());
    }

    let alpha_idx = rt
        .state
        .views
        .rows
        .iter()
        .position(|row| row.path == alpha)
        .ok_or("scenario 35: alpha row missing")?;
    rt.click(&format!("views-cell-{alpha_idx}-priority"));
    rt.frame(1.0 / 60.0);
    if rt.find("views-cell-input").is_none() || rt.find("views-cell-save").is_none() {
        return Err("scenario 35: inline cell editor missing".into());
    }
    fill_text_input(rt, "views-cell-input", "high");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let disk = fs::read_to_string(vault.join("ViewsSmoke/View Alpha.md")).unwrap_or_default();
        if disk.contains("priority: high") {
            if !disk.contains("# keep comment") || !disk.ends_with("Alpha body verbatim.\n") {
                return Err(format!("scenario 35: comment/body lost:\n{disk}"));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("scenario 35: inline edit did not save:\n{disk}"));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }

    rt.click("views-layout-board");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.find("views-board").is_none()
        || rt.find("views-board-col-active").is_none()
        || rt.find("views-board-col-done").is_none()
    {
        return Err("scenario 35: board columns missing".into());
    }
    rt.click(&format!("views-card-move-{alpha_idx}-done"));
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 35: board move", |app| {
        app.views
            .rows
            .iter()
            .find(|row| row.path == alpha)
            .and_then(|row| row.properties.get("status"))
            .map(String::as_str)
            == Some("done")
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let disk = fs::read_to_string(vault.join("ViewsSmoke/View Alpha.md")).unwrap_or_default();
        if disk.contains("status: done") {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("scenario 35: board move did not save:\n{disk}"));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            for layout in [SavedViewLayout::Table, SavedViewLayout::Board] {
                rt.update(move |app, _tx| {
                    app.set_theme_preset(preset);
                    app.settings.theme = mode;
                    app.sidebar_open = true;
                    app.backlinks_open = false;
                    app.views.active_spec.layout = layout;
                });
                rt.frame(1.0 / 60.0);
                rt.frame(1.0 / 60.0);
                assert_no_overflows(
                    rt,
                    &format!("scenario 35 (views {layout:?}, {preset:?}, {mode:?})"),
                )?;
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = rain_core::ThemeMode::Light;
        app.views.active_spec.layout = SavedViewLayout::Board;
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    rt.click(&format!("views-card-open-{alpha_idx}"));
    pump_until(rt, "scenario 35: card opens page", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 35 (opened page)")?;
    Ok(())
}

fn scenario_38_web_clipper(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    rt.enable_key_warnings();
    rt.update(|app, _tx| {
        app.close_overlays();
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    send_cmd(rt, 'u', true);
    if rt.state.clip_modal.is_none() {
        return Err("scenario 38: expected Cmd+Shift+U to open clip modal".into());
    }
    rt.frame(1.0 / 60.0);
    for key in [
        "clip-modal",
        "clip-url-input",
        "clip-path-input",
        "clip-tags-input",
        "clip-cancel-btn",
        "clip-submit-btn",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 38: missing {key}"));
        }
    }
    assert_no_overflows(rt, "scenario 38 (clip modal)")?;

    rt.update(|app, _tx| {
        if let Some(modal) = app.clip_modal.as_mut() {
            modal.url_input.replace_text("http://127.0.0.1/secret");
        }
        app.submit_clip_modal(None);
    });
    rt.frame(1.0 / 60.0);
    let err = rt
        .state
        .clip_modal
        .as_ref()
        .and_then(|modal| modal.error.clone())
        .ok_or_else(|| "scenario 38: expected SSRF error".to_owned())?;
    if !err.contains("not allowed") {
        return Err(format!("scenario 38: unexpected SSRF error: {err}"));
    }
    if rt.find("clip-error").is_none() {
        return Err("scenario 38: clip error element missing".into());
    }
    assert_no_overflows(rt, "scenario 38 (SSRF error)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 38: key warnings in clip modal: {:?}",
            rt.key_warnings()
        ));
    }

    let html = r#"<html><head><meta property="og:title" content="Sample Article"></head><body><article><h1>Sample Article</h1><p>Hello <strong>bold</strong> web.</p><ul><li>Point one</li></ul></article></body></html>"#;
    let html_owned = html.to_owned();
    rt.update(move |app, _tx| {
        if let Some(modal) = app.clip_modal.as_mut() {
            modal
                .url_input
                .replace_text("https://example.com/clip-sample");
            modal.tags_input.replace_text("research");
        }
        app.submit_clip_modal(Some(html_owned));
    });
    pump_until(rt, "scenario 38: clipped page opened", |app| {
        app.clip_modal.is_none()
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Clippings/Sample Article.md"
                    && doc.initial_title == "Sample Article"
            })
    })?;
    rt.frame(1.0 / 60.0);
    if rt.state.active_view != ActiveView::Editor {
        return Err("scenario 38: clipped page did not open in Editor".into());
    }
    if rt.state.status_notice.as_deref() != Some("Clipped Sample Article") {
        return Err(format!(
            "scenario 38: unexpected status notice: {:?}",
            rt.state.status_notice
        ));
    }
    let disk = fs::read_to_string(vault.join("Clippings/Sample Article.md"))
        .map_err(|err| format!("scenario 38: cannot read clipped page: {err}"))?;
    for expected in [
        "source: https://example.com/clip-sample",
        "clipped_at:",
        "tags: [clipped, research]",
        "# Sample Article",
        "**bold**",
        "- Point one",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 38: expected {expected:?} in clipped page:\n{disk}"
            ));
        }
    }
    assert_no_overflows(rt, "scenario 38 (clipped page)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 38: key warnings after clipping: {:?}",
            rt.key_warnings()
        ));
    }

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
                app.open_clip_modal();
                if let Some(modal) = app.clip_modal.as_mut() {
                    modal
                        .url_input
                        .replace_text("https://example.com/clip-sample");
                    modal.error = Some(
                        "URL host '127.0.0.1' is not allowed (private or loopback address)"
                            .to_owned(),
                    );
                }
            });
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 38 (clip modal {preset:?} {mode:?})"))?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 38: key warnings in clip modal {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
        }
    }
    rt.update(|app, _tx| {
        app.close_clip_modal();
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 38 (done)")?;
    Ok(())
}

fn scenario_39_markdown_importer(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    rt.enable_key_warnings();
    let source = TempDir::new().map_err(|e| format!("scenario 41: temp source: {e}"))?;
    let src = source.path();
    fs::create_dir_all(src.join(".obsidian"))
        .map_err(|e| format!("scenario 41: create .obsidian: {e}"))?;
    fs::write(src.join(".obsidian/config.json"), "{\"x\":1}")
        .map_err(|e| format!("scenario 41: write .obsidian config: {e}"))?;
    fs::create_dir_all(src.join("assets"))
        .map_err(|e| format!("scenario 41: create assets: {e}"))?;
    fs::write(src.join("assets/hero.png"), TINY_PNG)
        .map_err(|e| format!("scenario 41: write hero.png: {e}"))?;
    fs::create_dir_all(src.join("Guides"))
        .map_err(|e| format!("scenario 41: create Guides: {e}"))?;
    fs::write(
        src.join("Guides/Welcome.md"),
        "---\ntitle: Welcome\n# kept comment\ncustom_key: kept\n---\n\n![[hero.png|300]]\n\n> [!NOTE] Callout\n",
    )
    .map_err(|e| format!("scenario 41: write Welcome.md: {e}"))?;

    rt.update(|app, _tx| {
        app.close_overlays();
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if !PaletteAction::ALL.iter().any(|action| {
        *action == PaletteAction::ImportMarkdownFolder
            && action.label() == "Import Markdown / Obsidian Folder..."
    }) {
        return Err("scenario 41: palette action missing".into());
    }

    // Settings Vault tab opens the modal.
    rt.update(|app, _tx| {
        app.open_settings_modal();
    });
    rt.frame(1.0 / 60.0);
    if rt.find("settings-import-md-btn").is_none() {
        return Err("scenario 41: settings import button missing".into());
    }
    rt.click("settings-import-md-btn");
    rt.frame(1.0 / 60.0);
    if rt.state.import_md_modal.is_none() {
        return Err("scenario 41: expected import modal to open".into());
    }
    for key in [
        "import-md-modal",
        "import-md-source",
        "import-md-dest",
        "import-md-choose-btn",
        "import-md-policy-rename",
        "import-md-policy-skip",
        "import-md-preview-btn",
        "import-md-run-btn",
        "import-md-close-btn",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 41: missing {key}"));
        }
    }
    assert_no_overflows(rt, "scenario 41 (import modal)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 41: key warnings in import modal: {:?}",
            rt.key_warnings()
        ));
    }

    let source_str = src.to_string_lossy().into_owned();
    rt.update(move |app, _tx| {
        if let Some(modal) = app.import_md_modal.as_mut() {
            modal.source_input.replace_text(source_str);
            modal.dest_folder_input.replace_text("Imported");
        }
        app.preview_markdown_import();
    });
    pump_until(rt, "scenario 41: preview plan", |app| {
        app.import_md_modal
            .as_ref()
            .is_some_and(|modal| !modal.busy && (modal.plan.is_some() || modal.error.is_some()))
    })?;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let Some(plan) = rt
        .state
        .import_md_modal
        .as_ref()
        .and_then(|modal| modal.plan.clone())
    else {
        return Err(format!(
            "scenario 41: preview failed: {:?}",
            rt.state
                .import_md_modal
                .as_ref()
                .and_then(|modal| modal.error.clone())
        ));
    };
    if plan.pages.len() != 1 || plan.attachments.len() != 1 || plan.converted_embeds != 1 {
        return Err(format!("scenario 41: unexpected plan: {plan:?}"));
    }
    if rt.find("import-md-plan-summary").is_none() {
        return Err("scenario 41: plan summary missing".into());
    }
    assert_no_overflows(rt, "scenario 41 (import plan)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 41: key warnings with plan: {:?}",
            rt.key_warnings()
        ));
    }

    rt.update(|app, _tx| {
        app.run_markdown_import();
    });
    pump_until(rt, "scenario 41: import finished", |app| {
        app.import_md_modal
            .as_ref()
            .is_some_and(|modal| !modal.busy && (modal.result.is_some() || modal.error.is_some()))
    })?;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let Some(result) = rt
        .state
        .import_md_modal
        .as_ref()
        .and_then(|modal| modal.result.clone())
    else {
        return Err(format!(
            "scenario 41: import failed: {:?}",
            rt.state
                .import_md_modal
                .as_ref()
                .and_then(|modal| modal.error.clone())
        ));
    };
    if result.imported_pages.len() != 1
        || result.imported_pages[0].as_str() != "Imported/Guides/Welcome.md"
        || result.imported_attachments.len() != 1
        || result.converted_embeds != 1
    {
        return Err(format!("scenario 41: unexpected result: {result:?}"));
    }
    if rt.find("import-md-result-summary").is_none() {
        return Err("scenario 41: result summary missing".into());
    }
    let disk = fs::read_to_string(vault.join("Imported/Guides/Welcome.md"))
        .map_err(|e| format!("scenario 41: read imported page: {e}"))?;
    for expected in [
        "custom_key: kept",
        "# kept comment",
        "![hero.png](attachments/hero.png)",
        "> [!note] Callout",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 41: expected {expected:?} in imported page:\n{disk}"
            ));
        }
    }
    if disk.contains(".obsidian") {
        return Err("scenario 41: hidden folder leaked into page".into());
    }
    let attachment_path = result.imported_attachments[0].as_str().to_owned();
    let attachment_bytes = fs::read(vault.join(&attachment_path))
        .map_err(|e| format!("scenario 41: read attachment: {e}"))?;
    if attachment_bytes != TINY_PNG {
        return Err("scenario 41: attachment bytes differ".into());
    }
    assert_no_overflows(rt, "scenario 41 (import result)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 41: key warnings after import: {:?}",
            rt.key_warnings()
        ));
    }

    pump_until(rt, "scenario 41: imported page listed", |app| {
        app.pages
            .iter()
            .any(|page| page.path.as_str() == "Imported/Guides/Welcome.md")
    })?;
    rt.update(|app, _tx| {
        app.open_page("Imported/Guides/Welcome.md");
    });
    pump_until(rt, "scenario 41: imported page opened", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Imported/Guides/Welcome.md")
    })?;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.state.active_view != ActiveView::Editor {
        return Err("scenario 41: imported page did not open in Editor".into());
    }
    assert_no_overflows(rt, "scenario 41 (imported page)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 41: key warnings after opening page: {:?}",
            rt.key_warnings()
        ));
    }

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            let plan_clone = plan.clone();
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
                app.open_import_md_modal();
                if let Some(modal) = app.import_md_modal.as_mut() {
                    modal.source_input.replace_text("/tmp/obsidian-vault");
                    modal.dest_folder_input.replace_text("Imported");
                    modal.plan = Some(plan_clone);
                }
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(
                rt,
                &format!("scenario 41 (import modal {preset:?} {mode:?})"),
            )?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 41: key warnings in import modal {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
            if rt.find("import-md-plan-summary").is_none() {
                return Err("scenario 41: plan summary missing in theme loop".into());
            }
        }
    }
    rt.update(|app, _tx| {
        app.close_import_md_modal();
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 41 (done)")?;
    Ok(())
}

fn scenario_42_git_backups(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    rt.enable_key_warnings();
    rt.update(|app, _tx| {
        app.close_overlays();
        app.open_settings_modal();
    });
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 42: settings git status loaded", |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.loading_prefs && !modal.git.busy && modal.git.status.is_some()
        })
    })?;
    let initialized = rt
        .state
        .settings_modal
        .as_ref()
        .and_then(|modal| modal.git.status.as_ref())
        .is_some_and(|status| status.initialized);
    if initialized {
        return Err("scenario 42: expected fresh vault without Git repository".into());
    }
    for key in ["settings-git-card", "settings-git-init-btn"] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 42: missing {key}"));
        }
    }
    assert_no_overflows(rt, "scenario 42 (git card before init)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 42: key warnings before init: {:?}",
            rt.key_warnings()
        ));
    }

    rt.click("settings-git-init-btn");
    pump_until(rt, "scenario 42: git repository initialized", |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal
                    .git
                    .status
                    .as_ref()
                    .is_some_and(|status| status.initialized)
        })
    })?;
    rt.frame(1.0 / 60.0);
    if !vault.join(".git").is_dir() {
        return Err("scenario 42: .git directory missing after init".into());
    }
    let ignore = fs::read_to_string(vault.join(".gitignore"))
        .map_err(|err| format!("scenario 42: read .gitignore: {err}"))?;
    for entry in [
        ".rain/index.db*",
        ".rain/local.token",
        ".rain/activity.jsonl",
        ".rain/history/",
    ] {
        if !ignore.lines().any(|line| line.trim() == entry) {
            return Err(format!(
                "scenario 42: missing {entry} in .gitignore:\n{ignore}"
            ));
        }
    }
    for key in [
        "settings-git-card",
        "settings-git-branch",
        "settings-git-dirty",
        "settings-git-msg-input",
        "settings-git-commit-btn",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 42: missing {key} after init"));
        }
    }
    assert_no_overflows(rt, "scenario 42 (git card initialized)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 42: key warnings after init: {:?}",
            rt.key_warnings()
        ));
    }

    rt.update(|_app, tx| {
        tx.scroll_to_instant_f64("settings-panel", 0.0, 480.0);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    fill_text_input(rt, "settings-git-msg-input", "Smoke snapshot");
    rt.click("settings-git-commit-btn");
    pump_until(rt, "scenario 42: snapshot committed", |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal.git.status.as_ref().is_some_and(|status| {
                    status.recent_commits.first().map(|c| c.message.as_str())
                        == Some("Smoke snapshot")
                })
        })
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("settings-git-commit-0").is_none() || rt.find("settings-git-message").is_none() {
        return Err("scenario 42: snapshot row or status message missing".into());
    }
    let log = std::process::Command::new("git")
        .current_dir(vault)
        .args(["log", "-1", "--format=%s"])
        .output()
        .map_err(|err| format!("scenario 42: run git log: {err}"))?;
    if !log.status.success() {
        return Err(format!(
            "scenario 42: git log failed: {}",
            String::from_utf8_lossy(&log.stderr)
        ));
    }
    let message = String::from_utf8_lossy(&log.stdout).trim().to_owned();
    if message != "Smoke snapshot" {
        return Err(format!(
            "scenario 42: unexpected git log message: {message}"
        ));
    }
    let tracked = std::process::Command::new("git")
        .current_dir(vault)
        .args(["ls-files"])
        .output()
        .map_err(|err| format!("scenario 42: run git ls-files: {err}"))?;
    let tracked = String::from_utf8_lossy(&tracked.stdout);
    if !tracked.lines().any(|line| line == "Welcome.md") {
        return Err(format!("scenario 42: Welcome.md not tracked:\n{tracked}"));
    }
    for excluded in [
        ".rain/index.db",
        ".rain/local.token",
        ".rain/activity.jsonl",
    ] {
        if tracked.lines().any(|line| line == excluded) {
            return Err(format!("scenario 42: derived file tracked: {excluded}"));
        }
    }
    assert_no_overflows(rt, "scenario 42 (snapshot committed)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 42: key warnings after commit: {:?}",
            rt.key_warnings()
        ));
    }

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 42 (git card {preset:?} {mode:?})"))?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 42: key warnings in git card {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
            if rt.find("settings-git-card").is_none() || rt.find("settings-git-commit-0").is_none()
            {
                return Err(format!(
                    "scenario 42: git card missing in {preset:?} {mode:?}"
                ));
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.settings_modal.is_some() {
        return Err("scenario 42: Escape did not close Settings".into());
    }
    assert_no_overflows(rt, "scenario 42 (done)")?;
    Ok(())
}

fn scenario_43_rollups_and_tabular_paste(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
    clipboard: &rune::clipboard::MemoryClipboard,
) -> Result<(), String> {
    rt.enable_key_warnings();
    let client = rt.state.client.clone();
    let alpha = PagePath::new("RollupSmoke/Alpha.md").map_err(|e| e.to_string())?;
    let beta = PagePath::new("RollupSmoke/Beta.md").map_err(|e| e.to_string())?;
    tokio_rt
        .block_on(client.update_page_markdown(
            &alpha,
            "---\ntitle: Alpha\ntags: [rollupsmoke]\namount: $1,200.50\nstatus: active\n---\n\n# Alpha\n",
            None,
        ))
        .map_err(|e| format!("scenario 44: seed alpha: {e}"))?;
    tokio_rt
        .block_on(client.update_page_markdown(
            &beta,
            "---\ntitle: Beta\ntags: [rollupsmoke]\namount: 300\nstatus: done\n---\n\n# Beta\n",
            None,
        ))
        .map_err(|e| format!("scenario 44: seed beta: {e}"))?;
    let view = rain_core::SavedView {
        id: "rollup-smoke".into(),
        name: "Rollup Smoke".into(),
        layout: SavedViewLayout::Table,
        folder: Some("RollupSmoke".into()),
        tag: None,
        columns: vec!["amount".into(), "status".into()],
        group_by: "status".into(),
        sort_by: Some("title".into()),
        sort_desc: false,
        rollups: Default::default(),
    };
    tokio_rt
        .block_on(client.upsert_view(&view))
        .map_err(|e| format!("scenario 44: upsert view: {e}"))?;

    rt.update(|app, _tx| {
        app.views.active_view_id = Some("rollup-smoke".into());
    });
    send_cmd(rt, 'v', true);
    pump_until(rt, "scenario 44: rollup view loaded", |app| {
        app.active_view == ActiveView::Views
            && !app.views.loading
            && app.views.active_view_id.as_deref() == Some("rollup-smoke")
            && app.views.rows.len() == 2
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("views-rollup-footer").is_none() || rt.find("views-rollup-cell-amount").is_none() {
        return Err("scenario 44: views rollup footer missing".into());
    }
    rt.click("views-rollup-cell-amount");
    rt.frame(1.0 / 60.0);
    rt.click("views-rollup-cell-amount");
    rt.frame(1.0 / 60.0);
    if rt.state.views.active_spec.rollups.get("amount") != Some(&rain_core::RollupOp::Sum) {
        return Err("scenario 44: rollup did not cycle to SUM".into());
    }
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    if !texts.iter().any(|text| text == "SUM 1500.5") {
        return Err(format!("scenario 44: SUM 1500.5 missing: {texts:?}"));
    }
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let persisted = fs::read_to_string(vault.join(".rain/views.json")).unwrap_or_default();
        if persisted.contains("\"amount\"") && persisted.contains("\"sum\"") {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "scenario 44: rollup not persisted to views.json: {persisted}"
            ));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_no_overflows(rt, "scenario 44 (views rollup)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 44: views rollup key warnings: {:?}",
            rt.key_warnings()
        ));
    }

    let embed_page = PagePath::new("Rollup Smoke Embed.md").map_err(|e| e.to_string())?;
    let markdown = "---\ntitle: Rollup Smoke Embed\n---\n\n```rain-query\ntag: rollupsmoke\ncolumns: amount, status\nsort: title asc\nrollup: amount=sum\n```\n";
    tokio_rt
        .block_on(client.update_page_markdown(&embed_page, markdown, None))
        .map_err(|e| format!("scenario 44: write embed page: {e}"))?;
    rt.update(|app, _tx| app.open_page("Rollup Smoke Embed.md"));
    pump_until(rt, "scenario 44: rollup embed loaded", |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == embed_page)
            && app.query_embeds.values().any(|state| {
                matches!(
                    state,
                    QueryEmbedState::Loaded { rows, rollups, .. }
                        if rows.len() == 2
                            && rollups.get("amount").map(String::as_str) == Some("1500.5")
                )
            })
    })?;
    let block_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|block| {
                    matches!(
                        &block.kind,
                        EditorBlockKind::RawExtension { kind, .. } if kind == "rain-query"
                    )
                })
                .map(|block| block.id.clone())
        })
        .ok_or_else(|| "scenario 44: missing rain-query block".to_owned())?;
    rt.frame(1.0 / 60.0);
    if rt.find(&format!("embed-query-rollup-{block_id}")).is_none() {
        return Err("scenario 44: query embed rollup footer missing".into());
    }
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    if !texts.iter().any(|text| text == "SUM amount 1500.5") {
        return Err(format!("scenario 44: embed rollup text missing: {texts:?}"));
    }
    assert_no_overflows(rt, "scenario 44 (query embed rollup)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 44: embed rollup key warnings: {:?}",
            rt.key_warnings()
        ));
    }

    let paste_page = PagePath::new("Rollup Smoke Paste.md").map_err(|e| e.to_string())?;
    let create_page = paste_page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_page,
            Some("Rollup Smoke Paste".into()),
            Some(String::new()),
        );
    });
    pump_until(rt, "scenario 44: paste page created", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Rollup Smoke Paste.md" && !doc.dirty && !doc.save_in_flight
            })
    })?;
    let para_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first().map(|b| b.id.clone()))
        .ok_or_else(|| "scenario 44: missing paste paragraph".to_owned())?;
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_caret(0);
        }
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    clipboard.set_content(ClipboardContent::new(
        "Name\tAmount\nCoffee\t4.50\nTea\t3.00",
    ));
    send_cmd(rt, 'v', false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 44: TSV table saved", |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                && !doc.dirty
                && !doc.save_in_flight
        })
    })?;
    let disk = fs::read_to_string(vault.join("Rollup Smoke Paste.md"))
        .map_err(|e| format!("scenario 44: read paste page: {e}"))?;
    for expected in [
        "| Name | Amount |",
        "| --- | --- |",
        "| Coffee | 4.50 |",
        "| Tea | 3.00 |",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 44: expected {expected:?} on disk:\n{disk}"
            ));
        }
    }
    let table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .ok_or_else(|| "scenario 44: pasted table missing".to_owned())?;
    let cell_key = format!("table-cell-{table_id}-1-1");
    rt.update(move |_app, tx| {
        tx.focus(cell_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    clipboard.set_content(ClipboardContent::new("x\ty\nz\tw"));
    send_cmd(rt, 'v', false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt
            .state
            .doc
            .as_ref()
            .ok_or_else(|| "scenario 44: missing doc after cell paste".to_owned())?;
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            return Err("scenario 44: expected table after cell paste".into());
        };
        if table.headers.len() != 3
            || table.rows.len() != 3
            || table.rows[1][1].text != "x"
            || table.rows[1][2].text != "y"
            || table.rows[2][1].text != "z"
            || table.rows[2][2].text != "w"
        {
            return Err("scenario 44: cell paste did not expand and fill grid".into());
        }
    }
    pump_until(rt, "scenario 44: cell paste saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let disk = fs::read_to_string(vault.join("Rollup Smoke Paste.md"))
        .map_err(|e| format!("scenario 44: read paste page: {e}"))?;
    if !disk.contains("| Tea | x | y |") || !disk.contains("|  | z | w |") {
        return Err(format!("scenario 44: cell paste not on disk:\n{disk}"));
    }
    send_cmd(rt, 'z', false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt
            .state
            .doc
            .as_ref()
            .ok_or_else(|| "scenario 44: missing doc after undo".to_owned())?;
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            return Err("scenario 44: expected table after undo".into());
        };
        if table.headers.len() != 2
            || table.rows.len() != 2
            || table.rows[1][0].text != "Tea"
            || table.rows[1][1].text != "3.00"
        {
            return Err("scenario 44: Cmd+Z did not undo grid paste in one step".into());
        }
    }
    assert_no_overflows(rt, "scenario 44 (tabular paste)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 44: paste key warnings: {:?}",
            rt.key_warnings()
        ));
    }
    Ok(())
}

fn scenario_44_editor_and_views_polish(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    rt.enable_key_warnings();
    let client = rt.state.client.clone();
    let page = PagePath::new("PolishSmoke.md").map_err(|e| e.to_string())?;
    let markdown = "---\n# keep comment\ntitle: Polish Smoke\nstatus: active\n---\n\n# Chapter One\n\nIntro paragraph.\n\n## Section Two\n\n> [!tip] Fast workflow\n\n> [!warning] Watch out\n\n### Deep Dive\n\nEnd.\n";
    tokio_rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .map_err(|e| format!("scenario 44: seed page: {e}"))?;
    rt.update(|app, _tx| app.open_page("PolishSmoke.md"));
    pump_until(rt, "scenario 44: page open", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == page && !doc.save_in_flight)
    })?;
    rt.frame(1.0 / 60.0);

    let outline = rt
        .state
        .doc
        .as_ref()
        .map(extract_page_outline)
        .ok_or("scenario 44: page doc missing")?;
    let levels: Vec<u8> = outline.iter().map(|item| item.level).collect();
    if levels != vec![1, 2, 3] {
        return Err(format!("scenario 44: unexpected outline levels {levels:?}"));
    }

    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::OpenOutline));
    });
    rt.frame(1.0 / 60.0);
    if !rt.state.backlinks_open || rt.state.right_panel_tab != RightPanelTab::Outline {
        return Err("scenario 44: OpenOutline palette action failed".into());
    }
    if rt.find("inspector-tab-outline").is_none() {
        return Err("scenario 44: outline tab missing".into());
    }
    let h2 = outline[1].clone();
    let h2_key = format!("outline-item-{}", h2.block_id);
    if rt.find(&h2_key).is_none() {
        return Err(format!("scenario 44: outline item {h2_key} missing"));
    }
    rt.click(&h2_key);
    rt.frame(1.0 / 60.0);
    if rt
        .state
        .doc
        .as_ref()
        .is_none_or(|doc| doc.focused_block != h2.block_index)
    {
        return Err("scenario 44: outline click did not focus heading".into());
    }

    let (tip_id, warning_id) = {
        let doc = rt.state.doc.as_ref().ok_or("scenario 44: doc missing")?;
        let tip = doc
            .blocks
            .iter()
            .find(|block| block.edit.text.starts_with("[!tip]"))
            .ok_or("scenario 44: tip callout block missing")?;
        if parse_callout_prefix(&tip.edit.text)
            .map(|info| info.kind)
            .is_none()
        {
            return Err("scenario 44: tip callout prefix not recognized".into());
        }
        let warning = doc
            .blocks
            .iter()
            .find(|block| block.edit.text.starts_with("[!warning]"))
            .ok_or("scenario 44: warning callout block missing")?;
        (tip.id.clone(), warning.id.clone())
    };
    if rt.find(&format!("editor-callout-{tip_id}")).is_none()
        || rt.find(&format!("editor-callout-{warning_id}")).is_none()
    {
        return Err("scenario 44: callout cards missing".into());
    }
    assert_no_overflows(rt, "scenario 44 (outline + callouts)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 44: key warnings in outline/callouts: {:?}",
            rt.key_warnings()
        ));
    }

    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            if let Some(block) = doc
                .blocks
                .iter_mut()
                .find(|block| block.edit.text.starts_with("[!tip]"))
            {
                block.edit.replace_text("[!tip] Fast workflow saved");
            }
            doc.mark_dirty();
            app.flush_save(false);
        }
    });
    pump_until(rt, "scenario 44: callout saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let disk = fs::read_to_string(vault.join("PolishSmoke.md")).unwrap_or_default();
        if disk.contains("> [!tip] Fast workflow saved") {
            if !disk.contains("> [!warning] Watch out") || !disk.contains("## Section Two") {
                return Err(format!(
                    "scenario 44: callout round-trip lost markdown:\n{disk}"
                ));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("scenario 44: callout edit did not save:\n{disk}"));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }

    // Kanban Board drag-and-drop updates frontmatter while preserving YAML comments and body.
    let board_page = PagePath::new("Polish Board.md").map_err(|e| e.to_string())?;
    let board_md = "---\n# keep comment\ntitle: Polish Board\nstatus: active\n---\n\n# Polish Board\n\nBoard body.\n";
    tokio_rt
        .block_on(client.update_page_markdown(&board_page, board_md, None))
        .map_err(|e| format!("scenario 44: seed board page: {e}"))?;
    send_cmd(rt, 'v', true);
    rt.update(|app, _tx| app.select_saved_view(None));
    pump_until(rt, "scenario 44: views rows", |app| {
        app.active_view == ActiveView::Views
            && !app.views.loading
            && app.views.rows.iter().any(|row| row.path == board_page)
    })?;
    rt.click("views-layout-board");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    if rt.find("views-board-col-done").is_none() {
        return Err("scenario 44: board done column missing".into());
    }
    let board_idx = rt
        .state
        .views
        .rows
        .iter()
        .position(|row| row.path == board_page)
        .ok_or("scenario 44: board card missing")?;
    let card_key = format!("views-card-{board_idx}");
    let card_rect = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(card_key.as_str()))
        .map(|element| element.rect)
        .ok_or("scenario 44: board card rect missing")?;
    let (sx, sy) = (card_rect[0] + 5.0, card_rect[1] + card_rect[3] * 0.5);
    let (tx, ty) = rt
        .find("views-board-col-done")
        .ok_or("scenario 44: board done column point missing")?;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 12.0, sy);
    rt.frame(1.0 / 60.0);
    if rt.state.views.dragging_card.as_ref() != Some(&board_page) {
        return Err("scenario 44: card drag did not start".into());
    }
    rt.pointer_move(tx, ty);
    rt.frame(1.0 / 60.0);
    if rt.state.views.drag_over_column.as_deref() != Some("done") {
        return Err("scenario 44: done column did not highlight on hover".into());
    }
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 44: board drop saved", |app| {
        app.views
            .rows
            .iter()
            .find(|row| row.path == board_page)
            .and_then(|row| row.properties.get("status"))
            .map(String::as_str)
            == Some("done")
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let disk = fs::read_to_string(vault.join("Polish Board.md")).unwrap_or_default();
        if disk.contains("status: done") {
            if !disk.contains("# keep comment") || !disk.ends_with("Board body.\n") {
                return Err(format!(
                    "scenario 44: board drop lost comment/body:\n{disk}"
                ));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("scenario 44: board drop did not save:\n{disk}"));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }

    rt.update(|app, _tx| app.open_page("PolishSmoke.md"));
    pump_until(rt, "scenario 44: reopen polish page", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == page && !doc.save_in_flight)
    })?;
    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
                app.sidebar_open = true;
                app.backlinks_open = true;
                app.right_panel_tab = RightPanelTab::Outline;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 44 (polish {preset:?} {mode:?})"))?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 44: key warnings in polish ({preset:?} {mode:?}): {:?}",
                    rt.key_warnings()
                ));
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
        app.backlinks_open = false;
        app.right_panel_tab = RightPanelTab::Backlinks;
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 44 (done)")?;
    Ok(())
}

fn move_caret_to_end(edit: &mut TextEdit) {
    let end = edit.text.len();
    edit.anchor = end;
    edit.focus = end;
}

fn send_cmd(rt: &mut Runtime<RainApp>, ch: char, shift: bool) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            shift,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn pump_until(
    rt: &mut Runtime<RainApp>,
    label: &str,
    pred: impl Fn(&RainApp) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("timed out waiting for: {label}"))
}

/// Returns visible text, icon, button, or textbox elements intersecting Rune's 4 pt clearance box
/// around the macOS traffic lights configured by [`titlebar_for_state`].
#[must_use]
pub fn traffic_light_overlaps(rt: &Runtime<RainApp>) -> Vec<(String, [f32; 4])> {
    let Some(lights) = titlebar_for_state(&rt.state, true)
        .mac_chrome(Chrome::DEFAULT)
        .traffic_light_rects()
    else {
        return Vec::new();
    };
    let m = 4.0;
    let left = lights.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let top = lights.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let right = lights
        .iter()
        .map(|r| r[0] + r[2])
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom = lights
        .iter()
        .map(|r| r[1] + r[3])
        .fold(f32::NEG_INFINITY, f32::max);
    let zone = [left - m, top - m, right + m, bottom + m];

    rt.elements()
        .into_iter()
        .filter_map(|e| {
            let drawn = e.text.is_some() || matches!(e.role, "icon" | "button" | "textbox");
            let v = e.visible;
            let (x1, y1) = (v[0] + v[2], v[1] + v[3]);
            (drawn
                && e.opacity > 0.01
                && v[2] > 0.0
                && v[3] > 0.0
                && v[0] < zone[2]
                && x1 > zone[0]
                && v[1] < zone[3]
                && y1 > zone[1])
                .then_some((e.path, e.visible))
        })
        .collect()
}

fn scenario_45_mermaid_diagrams(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    rt.enable_key_warnings();
    let client = rt.state.client.clone();
    let page = PagePath::new("Mermaid Smoke.md").map_err(|e| e.to_string())?;
    let markdown = "```mermaid\nflowchart TD\n  A[Start] --> B{Ready?}\n  B -->|Yes| C([Ship it])\n  B -->|No| D((Iterate))\n  subgraph Core\n    A --> D\n  end\n```\n\n```mermaid\nsequenceDiagram\n  participant A as Alice\n  actor B as Bob\n  A->>B: Hello Bob\n  B-->>A: Hi Alice\n  Note right of A: Remember this\n```\n\n```mermaid\nstateDiagram-v2\n  [*] --> Idle\n  Idle --> Done : Finish\n  Done --> [*]\n```\n\n```mermaid\npie showData\n  title Pets\n  \"Dogs\" : 42\n  \"Cats\" : 30\n```\n\n```mermaid\nflowchart TD\n  A -->\n```\n";
    tokio_rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .map_err(|e| format!("scenario 46: seed page: {e}"))?;
    rt.update(|app, _tx| app.open_page("Mermaid Smoke.md"));
    pump_until(rt, "scenario 46: page open", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == page && !doc.save_in_flight && doc.blocks.len() >= 5)
    })?;
    rt.frame(1.0 / 60.0);

    let ids: Vec<String> = rt
        .state
        .doc
        .as_ref()
        .ok_or("scenario 46: doc missing")?
        .blocks
        .iter()
        .filter_map(|block| match &block.kind {
            EditorBlockKind::Code { language } if language.as_deref() == Some("mermaid") => {
                Some(block.id.clone())
            }
            _ => None,
        })
        .collect();
    if ids.len() != 5 {
        return Err(format!(
            "scenario 46: expected 5 mermaid blocks, got {ids:?}"
        ));
    }
    for id in &ids[..4] {
        if rt.find(&format!("mermaid-diagram-{id}")).is_none()
            || rt.find(&format!("mermaid-header-{id}")).is_none()
            || rt.find(&format!("mermaid-edit-toggle-{id}")).is_none()
            || rt.find(&format!("code-copy-btn-{id}")).is_none()
            || rt
                .find(&format!("mermaid-diagram-{id}-stage-canvas"))
                .is_none()
        {
            return Err(format!("scenario 46: missing Mermaid diagram UI for {id}"));
        }
    }
    let bad_id = &ids[4];
    if rt.find(&format!("mermaid-error-{bad_id}")).is_none()
        || rt.find(&format!("mermaid-edit-source-{bad_id}")).is_none()
        || rt.find(&format!("mermaid-raw-{bad_id}")).is_none()
    {
        return Err("scenario 46: error banner/raw fallback missing".into());
    }
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    for expected in [
        "Ready?",
        "Ship it",
        "Iterate",
        "Core",
        "Alice",
        "Bob",
        "Hello Bob",
        "Remember this",
        "Idle",
        "Finish",
        "Dogs",
    ] {
        if !texts.iter().any(|text| text.contains(expected)) {
            return Err(format!("scenario 46: rendered text missing {expected:?}"));
        }
    }
    assert_no_overflows(rt, "scenario 46 (mermaid cards)")?;
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_no_overflows(rt, &format!("scenario 46 (mermaid {preset:?})"))?;
        if !rt.key_warnings().unwrap_or(&[]).is_empty() {
            return Err(format!(
                "scenario 46: key warnings in {preset:?}: {:?}",
                rt.key_warnings()
            ));
        }
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    let edit_id = ids[0].clone();
    rt.click(&format!("mermaid-edit-toggle-{edit_id}"));
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .doc
        .as_ref()
        .ok_or("scenario 46: doc missing")?
        .mermaid_edit_blocks
        .contains(&edit_id)
    {
        return Err("scenario 46: Edit did not open Mermaid source mode".into());
    }
    if rt.find(&EditorDoc::block_key(&edit_id)).is_none()
        || rt.find(&format!("mermaid-diagram-{edit_id}")).is_none()
    {
        return Err("scenario 46: Mermaid source editor or live preview missing".into());
    }
    let update_id = edit_id.clone();
    rt.update(move |app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            if let Some(block) = doc.blocks.iter_mut().find(|b| b.id == update_id) {
                block.edit.replace_text(
                    "flowchart TD\n  A[Start] --> B{Launch?}\n  B -->|Go| C[Done]".to_owned(),
                );
            }
            doc.mark_dirty();
        }
    });
    rt.frame(1.0 / 60.0);
    if !rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Launch?"))
    }) {
        return Err("scenario 46: live Mermaid preview did not update".into());
    }
    rt.update(|app, _tx| app.flush_save(false));
    pump_until(rt, "scenario 46: mermaid saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let disk = fs::read_to_string(vault.join("Mermaid Smoke.md")).unwrap_or_default();
        if disk.contains("B{Launch?}") {
            if disk.matches("```mermaid").count() != 5 {
                return Err(format!(
                    "scenario 46: plain GFM mermaid fences not preserved:\n{disk}"
                ));
            }
            if disk.contains("<!--")
                || !disk.contains("sequenceDiagram")
                || !disk.contains("stateDiagram-v2")
                || !disk.contains("pie showData")
            {
                return Err(format!(
                    "scenario 46: mermaid round-trip lost content:\n{disk}"
                ));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("scenario 46: mermaid edit did not save:\n{disk}"));
        }
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }
    rt.click(&format!("mermaid-edit-toggle-{edit_id}"));
    rt.frame(1.0 / 60.0);
    if rt
        .state
        .doc
        .as_ref()
        .ok_or("scenario 46: doc missing")?
        .mermaid_edit_blocks
        .contains(&edit_id)
    {
        return Err("scenario 46: Done did not close Mermaid source mode".into());
    }

    // /mermaid inserts the starter diagram in edit mode with focus preserved.
    let slash_page = PagePath::new("Mermaid Slash Smoke.md").map_err(|e| e.to_string())?;
    let create_path = slash_page.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Mermaid Slash Smoke".into()),
            Some(String::new()),
        );
    });
    pump_until(rt, "scenario 46: slash page open", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Mermaid Slash Smoke.md" && !doc.save_in_flight
            })
    })?;
    rt.frame(1.0 / 60.0);
    let para_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.first())
        .map(|block| block.id.clone())
        .ok_or("scenario 46: slash page empty")?;
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |_app, tx| {
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    type_text(rt, "/mermaid");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let slash_block = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == para_id))
        .ok_or("scenario 46: /mermaid block missing")?;
    if !matches!(&slash_block.kind, EditorBlockKind::Code { language: Some(lang) } if lang == "mermaid")
        || !slash_block.edit.text.contains("A[Start]")
    {
        return Err(format!(
            "scenario 46: /mermaid block wrong kind/text: {:?}",
            slash_block.kind
        ));
    }
    if !rt
        .state
        .doc
        .as_ref()
        .is_some_and(|doc| doc.mermaid_edit_blocks.contains(&para_id))
    {
        return Err("scenario 46: /mermaid did not open source edit mode".into());
    }
    if rt.find(&format!("mermaid-diagram-{para_id}")).is_none()
        || rt.find(&format!("mermaid-error-{para_id}")).is_some()
    {
        return Err("scenario 46: /mermaid starter preview missing or invalid".into());
    }
    if !rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(&EditorDoc::block_key(&para_id)) && e.focused)
    {
        return Err("scenario 46: /mermaid lost focus".into());
    }

    // Split View renders Mermaid diagrams instead of raw code.
    let split_page = page.clone();
    rt.update(move |app, _tx| app.open_in_split(TabTarget::Page(split_page)));
    pump_until(rt, "scenario 46: split page loaded", |app| {
        matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    })?;
    rt.frame(1.0 / 60.0);
    for index in 0..4 {
        if rt.find(&format!("split-mermaid-{index}")).is_none()
            || rt
                .find(&format!("split-mermaid-{index}-stage-canvas"))
                .is_none()
        {
            return Err(format!("scenario 46: split mermaid {index} missing"));
        }
    }
    if rt.find("split-mermaid-4").is_none() {
        return Err("scenario 46: split invalid mermaid error card missing".into());
    }
    assert_no_overflows(rt, "scenario 46 (mermaid split)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 46: key warnings after split: {:?}",
            rt.key_warnings()
        ));
    }
    Ok(())
}

fn scenario_38_activity_history(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    rt.enable_key_warnings();
    let page = PagePath::new("History Smoke.md").map_err(|e| e.to_string())?;
    let client = rt.state.client.clone();
    let cli_client = client.clone().with_source(ActivitySource::Cli);
    let initial = "# History Smoke\n\nfirst line\n\nsecond line\n";
    rt.state
        .rt
        .block_on(cli_client.update_page_markdown(&page, initial, None))
        .map_err(|e| format!("scenario 38: cli create failed: {e}"))?;
    let mcp_markdown = "# History Smoke\n\nfirst line\n\nsecond line\n\nthird line\n";
    rt.state
        .rt
        .block_on(client.mcp_call(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "write_page",
                "arguments": {
                    "path": "History Smoke.md",
                    "markdown": mcp_markdown
                }
            }
        })))
        .map_err(|e| format!("scenario 38: mcp write failed: {e}"))?;

    rt.update(|app, _tx| app.open_page("History Smoke.md"));
    pump_until(rt, "scenario 38: page open", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path == page && !doc.save_in_flight)
    })?;
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut()
            && let Some(block) = doc
                .blocks
                .iter_mut()
                .find(|block| block.edit.text.contains("third line"))
        {
            block.edit.replace_text("third line edited in app");
            doc.mark_dirty();
            app.flush_save(false);
        }
    });
    pump_until(rt, "scenario 38: app edit saved", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;
    std::thread::sleep(Duration::from_millis(160));
    pump_until(rt, "scenario 38: app edit settled", |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    })?;

    send_cmd(rt, 'h', true);
    pump_until(rt, "scenario 38: history activity loaded", |app| {
        app.history_modal
            .as_ref()
            .is_some_and(|modal| modal.entries.len() >= 3 && !modal.loading)
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("history-modal").is_none() || rt.find("activity-row-0").is_none() {
        return Err("scenario 38: history modal activity rows missing".into());
    }
    let activity_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    for badge in ["App", "MCP", "CLI"] {
        if !activity_texts.iter().any(|text| text == badge) {
            return Err(format!("scenario 38: missing activity badge {badge}"));
        }
    }
    assert_no_overflows(rt, "scenario 38 (Vault Activity)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 38: key warnings in activity: {:?}",
            rt.key_warnings()
        ));
    }

    rt.click("history-tab-page");
    pump_until(rt, "scenario 38: page history loaded", |app| {
        app.history_modal.as_ref().is_some_and(|modal| {
            !modal.snapshots.is_empty() && modal.diff.is_some() && !modal.loading
        })
    })?;
    rt.frame(1.0 / 60.0);
    for key in ["history-snap-0", "history-diff-view", "history-restore-btn"] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 38: missing {key}"));
        }
    }
    let diff_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    if !diff_texts
        .iter()
        .any(|text| text == "third line edited in app")
    {
        return Err("scenario 38: diff missing added line".into());
    }
    assert_no_overflows(rt, "scenario 38 (Page History)")?;

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(
                rt,
                &format!("scenario 38 (Page History {preset:?} {mode:?})"),
            )?;
            rt.click("history-tab-activity");
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(
                rt,
                &format!("scenario 38 (Vault Activity {preset:?} {mode:?})"),
            )?;
            rt.click("history-tab-page");
            rt.frame(1.0 / 60.0);
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 38: key warnings in {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    rt.click("history-restore-btn");
    pump_until(rt, "scenario 38: snapshot restored", |app| {
        app.history_modal.as_ref().is_some_and(|modal| {
            !modal.restoring && modal.status.as_deref() == Some("Restored snapshot")
        }) && app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|block| block.edit.text.contains("third line"))
                && !doc
                    .blocks
                    .iter()
                    .any(|block| block.edit.text.contains("edited in app"))
        })
    })?;
    rt.frame(1.0 / 60.0);
    let disk = fs::read_to_string(vault.join("History Smoke.md")).unwrap_or_default();
    if !disk.contains("third line") || disk.contains("edited in app") {
        return Err(format!(
            "scenario 38: restore did not revert disk content: {disk}"
        ));
    }
    assert_no_overflows(rt, "scenario 38 (restored)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 38: key warnings after restore: {:?}",
            rt.key_warnings()
        ));
    }
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    Ok(())
}

fn assert_no_overflows(rt: &Runtime<RainApp>, label: &str) -> Result<(), String> {
    let warnings = rt.overflow_warnings();
    if !warnings.is_empty() {
        return Err(format!("layout overflow warnings in {label}: {warnings:?}"));
    }
    let overlaps = traffic_light_overlaps(rt);
    if !overlaps.is_empty() {
        return Err(format!("traffic-light overlaps in {label}: {overlaps:?}"));
    }
    Ok(())
}

fn scenario_34_knowledge_graph(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    // Cmd+Shift+G opens the global Knowledge Graph with seeded pages and wikilink edges.
    send_cmd(rt, 'g', true);
    pump_until(rt, "scenario 34: global graph loaded", |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.graph.nodes.iter().any(|n| n.id == "Welcome.md")
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("graph-canvas").is_none() || rt.find("graph-stats").is_none() {
        return Err("scenario 34: graph canvas or stats badge missing".into());
    }
    for expected in ["Welcome.md", "Inbox.md", "Rain Guide.md"] {
        if !rt
            .state
            .graph
            .layout
            .nodes
            .iter()
            .any(|n| n.node.id == expected)
        {
            return Err(format!(
                "scenario 34: expected {expected} in global graph layout"
            ));
        }
    }
    if !rt.state.graph.layout.edges.iter().any(|(s, t, resolved)| {
        *resolved
            && rt.state.graph.layout.nodes[*s].node.id == "Welcome.md"
            && rt.state.graph.layout.nodes[*t].node.id == "Inbox.md"
    }) {
        return Err("scenario 34: Welcome.md -> Inbox.md wikilink edge missing".into());
    }
    assert_no_overflows(rt, "scenario 34 (global graph)")?;

    // Select Welcome and open it from the inspector.
    let welcome_idx = rt
        .state
        .graph
        .layout
        .nodes
        .iter()
        .position(|n| n.node.id == "Welcome.md")
        .ok_or("scenario 34: Welcome node index missing")?;
    rt.click(&format!("graph-node-{welcome_idx}"));
    rt.frame(1.0 / 60.0);
    if rt.state.graph.selected_node.as_deref() != Some("Welcome.md") {
        return Err("scenario 34: clicking graph node did not select it".into());
    }
    if rt.find("graph-selected-card").is_none() || rt.find("graph-open-selected").is_none() {
        return Err("scenario 34: graph inspector or Open Page missing".into());
    }
    rt.click("graph-open-selected");
    pump_until(rt, "scenario 34: open selected graph page", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Welcome.md")
    })?;

    // Local mode scopes to the active Page (Welcome.md) with 1-hop and 2-hop toggles.
    rt.update(|app, _tx| app.open_graph_view(true));
    pump_until(rt, "scenario 34: local graph loaded", |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.filter.local_center.as_ref().map(PagePath::as_str) == Some("Welcome.md")
    })?;
    rt.frame(1.0 / 60.0);
    for expected in ["Welcome.md", "Inbox.md", "Rain Guide.md"] {
        if !rt
            .state
            .graph
            .layout
            .nodes
            .iter()
            .any(|n| n.node.id == expected)
        {
            return Err(format!(
                "scenario 34: expected {expected} in 1-hop local graph"
            ));
        }
    }
    if rt.find("graph-depth-1").is_none() || rt.find("graph-depth-2").is_none() {
        return Err("scenario 34: local depth toggles missing".into());
    }
    rt.click("graph-depth-2");
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 34 (local graph)")?;

    // Search filters nodes live.
    rt.update(|app, _tx| {
        app.graph.search_edit.replace_text("Inbox");
    });
    pump_until(rt, "scenario 34: graph search filter", |app| {
        app.graph
            .layout
            .nodes
            .iter()
            .any(|n| n.node.id == "Inbox.md")
            && app.graph.layout.nodes.iter().all(|n| {
                n.node.id.to_ascii_lowercase().contains("inbox")
                    || n.node.title.to_ascii_lowercase().contains("inbox")
            })
    })?;
    rt.update(|app, _tx| {
        app.graph.search_edit.replace_text("");
    });
    pump_until(rt, "scenario 34: graph search cleared", |app| {
        app.graph.layout.nodes.len() >= 3
    })?;

    // Live WebSocket update refreshes the open graph when a new linked Page is created.
    let live_path = PagePath::new("Graph Live.md").map_err(|e| format!("scenario 34: {e}"))?;
    let current_client = rt.state.client.clone();
    tokio_rt
        .block_on(current_client.create_page(
            &live_path,
            Some("Graph Live"),
            Some("# Graph Live\n\nLinks [[Welcome]].\n"),
        ))
        .map_err(|e| format!("scenario 34: create live page failed: {e}"))?;
    pump_until(rt, "scenario 34: live graph refresh", |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app
                .graph
                .graph
                .nodes
                .iter()
                .any(|n| n.id == "Graph Live.md")
            && app
                .graph
                .layout
                .nodes
                .iter()
                .any(|n| n.node.id == "Graph Live.md")
    })?;
    if !vault.join("Graph Live.md").is_file() {
        return Err("scenario 34: live page file missing on disk".into());
    }

    // Zero layout overflows across all 4 theme presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
                app.open_graph_view(false);
            });
            pump_until(rt, "scenario 34: themed graph loaded", |app| {
                app.active_view == ActiveView::Graph && !app.graph.loading
            })?;
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 34 (graph {preset:?} {mode:?})"))?;
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 34 (done)")
}

fn scenario_35_sheet_conditional_formatting(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
) -> Result<(), String> {
    let client = rt.state.client.clone();
    let path = SpreadsheetPath::new("Conditional.sheet").map_err(|e| e.to_string())?;
    let created = tokio_rt
        .block_on(client.create_spreadsheet(&path, Some("Data")))
        .map_err(|e| format!("scenario 36: create: {e}"))?;
    let cells = [
        ("A1", "Name"),
        ("B1", "Amount"),
        ("A2", "Rent"),
        ("B2", "1500"),
        ("A3", "Food"),
        ("B3", "50"),
        ("A4", "Refund"),
        ("B4", "-10"),
        ("A5", "Coffee"),
        ("B5", "500"),
    ];
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(
                cells
                    .iter()
                    .map(|(a1, value)| CellAssignment {
                        cell: CellRef::parse_a1(a1).unwrap(),
                        value: (*value).into(),
                        kept: None,
                    })
                    .collect(),
            ),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .map_err(|e| format!("scenario 36: seed cells: {e}"))?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 36: Conditional open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B2").unwrap())
                .is_some_and(|cell| cell.displayed == "1500")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 36 (open)")?;

    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::cells(
                crate::ui::grid::GridCellPos::new(1, 1),
                crate::ui::grid::GridCellPos::new(4, 1),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-btn");
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-condfmt-popover").is_none() {
        return Err("scenario 36: rules popover did not open".into());
    }
    if rt.state.spreadsheet.condfmt.range.text != "B2:B5" {
        return Err(format!(
            "scenario 36: range prefill was {:?}",
            rt.state.spreadsheet.condfmt.range.text
        ));
    }
    assert_no_overflows(rt, "scenario 36 (popover open)")?;
    let type_into = |rt: &mut Runtime<RainApp>, key: &str, value: &str| {
        rt.click(key);
        rt.frame(1.0 / 60.0);
        for ch in value.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        }
    };
    let read_file = || {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .map_err(|e| format!("scenario 36: read file: {e}"))
    };
    type_into(rt, "sheet-condfmt-value", "100");
    rt.click("sheet-condfmt-tone-green");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-add");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 36: first rule saved", |_| {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .is_ok_and(|text| text.contains("@condfmt B2:B5 gt 100 green"))
    })?;
    if rt.state.spreadsheet.conditional_formats().len() != 1 {
        return Err("scenario 36: first rule missing from overview".into());
    }
    rt.click("sheet-condfmt-op-lt");
    rt.frame(1.0 / 60.0);
    type_into(rt, "sheet-condfmt-value", "0");
    rt.click("sheet-condfmt-tone-red");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-add");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 36: second rule saved", |_| {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .is_ok_and(|text| text.contains("@condfmt B2:B5 lt 0 red"))
    })?;
    if rt.state.spreadsheet.conditional_formats().len() != 2 {
        return Err("scenario 36: second rule missing from overview".into());
    }
    let text = read_file()?;
    if !text.contains("@condfmt B2:B5 gt 100 green") || !text.contains("@condfmt B2:B5 lt 0 red") {
        return Err(format!("scenario 36: @condfmt lines missing:\n{text}"));
    }
    let palette = crate::ui::theme::ThemePalette::for_theme(
        ThemePreset::Atelier,
        rain_core::ThemeMode::Light,
        false,
    );
    let matching = rt.state.spreadsheet.grid_cell(1, 1, &palette);
    if matching.style.fill != Some(palette.conditional_fill(CondFormatTone::Green)) {
        return Err("scenario 36: matching cell not tinted green".into());
    }
    let negative = rt.state.spreadsheet.grid_cell(3, 1, &palette);
    if negative.style.fill != Some(palette.conditional_fill(CondFormatTone::Red)) {
        return Err("scenario 36: negative cell not tinted red".into());
    }
    assert_no_overflows(rt, "scenario 36 (rules added)")?;

    // Cmd+Z removes the last rule; Cmd+Shift+Z restores it.
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 36: undo rule", |app| {
        app.spreadsheet.conditional_formats().len() == 1
    })?;
    pump_until(rt, "scenario 36: undo rule saved", |_| {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .is_ok_and(|text| !text.contains("@condfmt B2:B5 lt 0 red"))
    })?;
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 36: redo rule", |app| {
        app.spreadsheet.conditional_formats().len() == 2
    })?;
    pump_until(rt, "scenario 36: redo rule saved", |_| {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .is_ok_and(|text| text.contains("@condfmt B2:B5 lt 0 red"))
    })?;
    rt.frame(1.0 / 60.0);

    // Rules popover stays overflow-free across all four presets in Light and Dark.
    for preset in [
        ThemePreset::Atelier,
        ThemePreset::Sunshower,
        ThemePreset::Cloudberry,
        ThemePreset::Greenhouse,
    ] {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 36 (rules {preset:?} {mode:?})"))?;
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-del-1");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 36: delete rule", |app| {
        app.spreadsheet.conditional_formats().len() == 1
    })?;
    pump_until(rt, "scenario 36: delete rule saved", |_| {
        fs::read_to_string(vault.join("Conditional.sheet"))
            .is_ok_and(|text| !text.contains("@condfmt B2:B5 lt 0 red"))
    })?;
    rt.click("sheet-condfmt-close");
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 36 (closed)")?;
    Ok(())
}

fn scenario_37_sheet_charts(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &tokio::runtime::Runtime,
    client: &RainClient,
) -> Result<(), String> {
    use crate::ui::grid::{GridCellPos, GridSelection};
    use std::collections::BTreeMap;

    let path = SpreadsheetPath::new("Charts.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(rt, "scenario 37: Charts open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B2").unwrap())
                .is_some_and(|cell| cell.displayed == "10")
    })?;
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 37 (open)")?;
    if rt.find("sheet-chart-btn").is_none() || rt.find("sheet-charts-panel").is_some() {
        return Err("scenario 37: chart toolbar button or empty panel wrong".into());
    }

    // Select A1:B4 so the popover prefills its range.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(0, 0),
            GridCellPos::new(3, 1),
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-chart-btn");
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-chart-popover").is_none()
        || rt.state.spreadsheet.chart_ui.range.text != "A1:B4"
    {
        return Err(format!(
            "scenario 37: chart popover missing or range wrong: {:?}",
            rt.state.spreadsheet.chart_ui.range.text
        ));
    }
    assert_no_overflows(rt, "scenario 37 (chart popover)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 37: key warnings in chart popover: {:?}",
            rt.key_warnings()
        ));
    }
    rt.click("sheet-chart-title");
    rt.frame(1.0 / 60.0);
    type_text(rt, "Monthly Spend");
    rt.frame(1.0 / 60.0);
    if rt.state.spreadsheet.chart_ui.title.text != "Monthly Spend" {
        return Err(format!(
            "scenario 37: typed chart title wrong: {:?}",
            rt.state.spreadsheet.chart_ui.title.text
        ));
    }

    let add_chart = |rt: &mut Runtime<RainApp>,
                     kind_key: &str,
                     title: &str,
                     expected: usize|
     -> Result<(), String> {
        if rt.find("sheet-chart-popover").is_none() {
            rt.click("sheet-chart-btn");
            rt.frame(1.0 / 60.0);
        }
        rt.click(kind_key);
        rt.frame(1.0 / 60.0);
        let title = title.to_owned();
        rt.update(move |app, _tx| {
            app.spreadsheet.chart_ui.title.replace_text(&title);
            app.spreadsheet.chart_ui.range.replace_text("A1:B4");
        });
        rt.frame(1.0 / 60.0);
        rt.click("sheet-chart-add");
        rt.frame(1.0 / 60.0);
        pump_until(rt, "scenario 37: chart saved", |app| {
            app.spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| sheet.charts.len() == expected)
        })
    };
    // The first chart was typed through the title input above.
    rt.click("sheet-chart-add");
    rt.frame(1.0 / 60.0);
    pump_until(rt, "scenario 37: bar chart saved", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.charts.len() == 1)
    })?;
    add_chart(rt, "sheet-chart-kind-line", "Revenue vs Cost", 2)?;
    add_chart(rt, "sheet-chart-kind-pie", "Budget Split", 3)?;

    pump_until(rt, "scenario 37: @chart directives on disk", |_| {
        fs::read_to_string(vault.join("Charts.sheet")).is_ok_and(|disk| {
            disk.contains("@chart c1 bar A1:B4 \"Monthly Spend\"")
                && disk.contains("@chart c2 line A1:B4 \"Revenue vs Cost\"")
                && disk.contains("@chart c3 pie A1:B4 \"Budget Split\"")
        })
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-charts-panel").is_none() {
        return Err("scenario 37: charts panel missing".into());
    }
    for id in ["c1", "c2", "c3"] {
        for key in [
            format!("sheet-chart-card-{id}"),
            format!("sheet-chart-canvas-{id}"),
            format!("sheet-chart-del-{id}"),
            format!("sheet-chart-legend-{id}"),
        ] {
            if rt.find(&key).is_none() {
                return Err(format!("scenario 37: missing {key}"));
            }
        }
    }
    if rt.find("sheet-chart-labels-c1").is_none() || rt.find("sheet-chart-labels-c2").is_none() {
        return Err("scenario 37: category labels missing".into());
    }
    assert_no_overflows(rt, "scenario 37 (three charts)")?;

    // Cmd+Z removes the last chart; Cmd+Shift+Z restores it.
    send_cmd(rt, 'z', false);
    pump_until(rt, "scenario 37: undo last chart", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.charts.len() == 2)
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-chart-card-c3").is_some() || rt.find("sheet-chart-card-c2").is_none() {
        return Err("scenario 37: undo did not remove the last chart".into());
    }
    send_cmd(rt, 'z', true);
    pump_until(rt, "scenario 37: redo last chart", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.charts.len() == 3)
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("sheet-chart-card-c3").is_none() {
        return Err("scenario 37: redo did not restore the last chart".into());
    }

    // Editing B2 refreshes chart data live.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::single(1, 1));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    type_text(rt, "50");
    send_key(rt, Key::Enter, Mods::default());
    pump_until(rt, "scenario 37: edited chart cell saved", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed == "50")
    })?;
    rt.frame(1.0 / 60.0);
    let chart = rt
        .state
        .spreadsheet
        .active_sheet_overview()
        .and_then(|sheet| sheet.charts.first().cloned())
        .ok_or_else(|| "scenario 37: first chart missing".to_owned())?;
    let range_cells: BTreeMap<CellRef, rain_core::SheetCell> = rt
        .state
        .spreadsheet
        .cells
        .iter()
        .filter(|(cell, _)| chart.range.contains(**cell))
        .map(|(cell, value)| (*cell, value.clone()))
        .collect();
    let data = crate::ui::sheet_charts::extract_chart_data(&chart.range, &range_cells);
    if data.labels != ["Jan", "Feb", "Mar"]
        || data
            .series
            .first()
            .is_none_or(|series| series.values != [50.0, 20.0, 30.0])
    {
        return Err(format!(
            "scenario 37: chart data did not refresh live: {data:?}"
        ));
    }
    if rt.find("sheet-chart-canvas-c1").is_none() {
        return Err("scenario 37: chart canvas disappeared after edit".into());
    }
    let _ = tokio_rt;
    let _ = client;
    assert_no_overflows(rt, "scenario 37 (live update)")?;

    // Zero overflows and key warnings across all 4 presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 37 (charts {preset:?} {mode:?})"))?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 37: key warnings in charts {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
            for key in [
                "sheet-charts-panel",
                "sheet-chart-card-c1",
                "sheet-chart-card-c2",
                "sheet-chart-card-c3",
                "sheet-chart-canvas-c1",
                "sheet-chart-canvas-c2",
                "sheet-chart-canvas-c3",
            ] {
                if rt.find(key).is_none() {
                    return Err(format!("scenario 37: missing {key} in {preset:?} {mode:?}"));
                }
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 37 (done)")?;
    Ok(())
}

fn scenario_39_quick_capture(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    rt.update(|app, _tx| {
        app.open_page("Welcome.md");
    });
    pump_until(rt, "scenario 40: open Welcome", |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md" && !doc.save_in_flight)
    })?;
    let open_before = rt.state.doc.as_ref().map(|doc| doc.path.clone());

    // Cmd+Shift+N opens the Quick Capture overlay.
    send_cmd(rt, 'n', true);
    rt.frame(1.0 / 60.0);
    for key in [
        "capture-modal",
        "capture-mode-note",
        "capture-mode-todo",
        "capture-dest-today",
        "capture-dest-inbox",
        "capture-dest-custom",
        "capture-text-input",
        "capture-tags-input",
        "capture-cancel-btn",
        "capture-submit-btn",
    ] {
        if rt.find(key).is_none() {
            return Err(format!("scenario 40: missing {key}"));
        }
    }
    assert_no_overflows(rt, "scenario 40 (capture open)")?;
    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
        return Err(format!(
            "scenario 40: key warnings opening capture: {:?}",
            rt.key_warnings()
        ));
    }

    // Capture a Todo with #urgent to Today via Cmd+Enter; open Page stays put.
    rt.click("capture-mode-todo");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        if let Some(modal) = app.capture_modal.as_mut() {
            modal.text_input.replace_text("Ship quick capture");
            modal.tags_input.replace_text("urgent");
        }
    });
    rt.frame(1.0 / 60.0);
    rt.update(|_app, tx| {
        tx.focus("capture-text-input", false);
    });
    rt.frame(1.0 / 60.0);
    send_key(
        rt,
        Key::Enter,
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    let daily = format!("Journal/{}.md", chrono::Local::now().format("%Y-%m-%d"));
    let daily_status = format!("Captured to {daily}");
    pump_until(rt, "scenario 40: Todo captured to Today", |app| {
        app.capture_modal.is_none() && app.status_notice.as_deref() == Some(daily_status.as_str())
    })?;
    let disk = fs::read_to_string(vault.join(&daily)).map_err(|e| e.to_string())?;
    if !disk.contains("- [ ] Ship quick capture #urgent") {
        return Err(format!("scenario 40: daily note missing todo:\n{disk}"));
    }
    if rt.state.doc.as_ref().map(|doc| doc.path.clone()) != open_before {
        return Err("scenario 40: capture navigated away from open Page".into());
    }
    if rt.state.active_view != ActiveView::Editor {
        return Err("scenario 40: capture changed active view".into());
    }
    assert_no_overflows(rt, "scenario 40 (Todo to Today)")?;

    // rain://capture deep link prefills and appends to the configured Inbox.
    rt.update(|app, tx| {
        app.handle_deep_link(
            "rain://capture?text=Ship%20it&target=inbox&todo=false&tag=work",
            tx,
        );
    });
    rt.frame(1.0 / 60.0);
    let modal = rt
        .state
        .capture_modal
        .as_ref()
        .ok_or_else(|| "scenario 40: capture deep link did not open modal".to_owned())?;
    if modal.text_input.text != "Ship it"
        || modal.is_todo
        || modal.destination != crate::ui::capture_modal::CaptureDestination::Inbox
        || modal.tags_input.text != "#work"
    {
        return Err(format!(
            "scenario 40: deep link prefill wrong: {:?} todo={} tags={:?}",
            modal.text_input.text, modal.is_todo, modal.tags_input.text
        ));
    }
    rt.click("capture-submit-btn");
    pump_until(rt, "scenario 40: deep link captured to Inbox", |app| {
        app.capture_modal.is_none()
            && app.status_notice.as_deref() == Some("Captured to Capture.md")
    })?;
    let inbox = fs::read_to_string(vault.join("Capture.md")).map_err(|e| e.to_string())?;
    if !inbox.contains("Ship it #work") {
        return Err(format!(
            "scenario 40: Capture.md missing captured note:\n{inbox}"
        ));
    }
    if rt.state.active_view != ActiveView::Editor
        || rt.state.doc.as_ref().map(|doc| doc.path.clone()) != open_before
    {
        return Err("scenario 40: deep link capture changed the open Page".into());
    }
    assert_no_overflows(rt, "scenario 40 (deep link Inbox)")?;

    // Zero overflow and key warnings across all 4 presets in Light and Dark with custom path.
    send_cmd(rt, 'n', true);
    rt.frame(1.0 / 60.0);
    rt.click("capture-dest-custom");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        if let Some(modal) = app.capture_modal.as_mut() {
            modal.custom_path.replace_text("Projects/Idea.md");
            modal.tags_input.replace_text("#work #idea");
            modal.error = Some("Could not save capture".to_owned());
        }
    });
    rt.frame(1.0 / 60.0);
    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_no_overflows(rt, &format!("scenario 40 (capture {preset:?} {mode:?})"))?;
            if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                return Err(format!(
                    "scenario 40: key warnings in capture {preset:?} {mode:?}: {:?}",
                    rt.key_warnings()
                ));
            }
            for key in ["capture-modal", "capture-custom-path", "capture-error"] {
                if rt.find(key).is_none() {
                    return Err(format!("scenario 40: missing {key} in {preset:?} {mode:?}"));
                }
            }
        }
    }
    send_key(rt, Key::Escape, Mods::default());
    if rt.state.capture_modal.is_some() {
        return Err("scenario 40: Escape did not close capture modal".into());
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(rain_core::ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    assert_no_overflows(rt, "scenario 40 (done)")?;
    Ok(())
}

fn scenario_46_prose_typography(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &tokio::runtime::Runtime,
) -> Result<(), String> {
    rt.enable_key_warnings();
    let client = rt.state.client.clone();
    let page = PagePath::new("ProseSmoke.md").map_err(|e| e.to_string())?;
    let markdown = "# Chapter One\n\nFirst paragraph with **bold** and *italic* text that wraps across several lines inside the editorial measure.\n\nSecond paragraph with [[Welcome]] link.\n\n## Section Two\n\n### Deep Dive\n\n- First bullet\n  - Nested bullet\n- Second bullet\n\n1. First step\n2. Second step\n\n- [ ] Open task\n- [x] Done task\n\n> Quoted italic reading line.\n\n> [!tip] Fast workflow\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n";
    tokio_rt
        .block_on(client.create_page(&page, Some("Prose Smoke"), Some(markdown)))
        .map_err(|e| format!("scenario 46: seed page: {e}"))?;
    rt.update(|app, _tx| app.open_page("ProseSmoke.md"));
    pump_until(rt, "scenario 46: page open", |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path == page && doc.blocks.len() >= 10 && !doc.save_in_flight
            })
    })?;
    rt.frame(1.0 / 60.0);

    let split_page = page.clone();
    rt.update(move |app, _tx| {
        app.open_in_split(TabTarget::Page(split_page));
    });
    pump_until(rt, "scenario 46: split page loaded", |app| {
        app.split_pane.open
            && app.split_pane.target == Some(TabTarget::Page(page.clone()))
            && matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    })?;
    rt.frame(1.0 / 60.0);
    if rt.find("editor-column").is_none() || rt.find("split-pane-page").is_none() {
        return Err("scenario 46: editor or split reading pane missing".into());
    }
    assert_no_overflows(rt, "scenario 46 (editor + split page)")?;

    for &preset in ThemePreset::ALL {
        for mode in [rain_core::ThemeMode::Light, rain_core::ThemeMode::Dark] {
            for &font in ProseFont::ALL {
                for &size in ProseSize::ALL {
                    rt.update(move |app, _tx| {
                        app.settings.theme_preset = preset;
                        app.settings.theme = mode;
                        app.settings.prose_font = font;
                        app.settings.prose_size = size;
                        app.sidebar_open = true;
                        app.backlinks_open = false;
                        app.active_view = ActiveView::Editor;
                    });
                    rt.frame(1.0 / 60.0);
                    rt.frame(1.0 / 60.0);
                    assert_no_overflows(
                        rt,
                        &format!("scenario 46 ({font:?}, {size:?}, {preset:?}, {mode:?})"),
                    )?;
                    if !rt.key_warnings().unwrap_or(&[]).is_empty() {
                        return Err(format!(
                            "scenario 46: key warnings ({font:?}, {size:?}, {preset:?}, {mode:?}): {:?}",
                            rt.key_warnings()
                        ));
                    }
                }
            }
        }
    }
    rt.update(|app, _tx| {
        app.settings.theme_preset = ThemePreset::Atelier;
        app.settings.theme = rain_core::ThemeMode::Light;
        app.settings.prose_font = ProseFont::Sans;
        app.settings.prose_size = ProseSize::Comfortable;
    });
    rt.frame(1.0 / 60.0);
    Ok(())
}
