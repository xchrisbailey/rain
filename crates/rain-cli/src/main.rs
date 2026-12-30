//! Single `rain` CLI binary: human/`--json` commands, `rain serve`, `rain pair`,
//! `rain devices`, and stdio `rain mcp` bridge.

mod backend;
mod cli;
mod mcp_stdio;
mod output;

use std::fs::{self, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser as _;
use rain_core::{
    CellAssignment, CellAssignments, CellRange, CellRef, ClearCell, ClearTargets,
    DailyNotesPreferences, EditBatch, EditOp, EditSpreadsheetResponse, ExportFormat, ExportOptions,
    ExportReport, FolderPath, ImportOptions, MAX_READ_CELLS, MarkdownImportConflictPolicy,
    MarkdownImportOptions, MarkdownImportPlan, MarkdownImportResult, PageExportFormat,
    PageExportOptions, PagePath, SpreadsheetPath, SpreadsheetRevision, TodoFilter, VaultError,
    build_clipped_page_markdown, execute_markdown_import, export_page_html, export_page_pdf,
    free_import_target, html_to_clipped_article, plan_import_file_with_options,
    plan_markdown_import, resolve_clip_path, serialize_page, validate_clip_url,
};
use rain_server::auth::DeviceStore;
use rain_server::pairing::detect_tailscale_host;
use rain_server::{RainServer, ServerConfig};
use serde_json::{Value, json};

use crate::backend::{
    Backend, require_remote_client, resolve_backend, resolve_vault_dir, try_remote_client,
};
use crate::cli::{
    AttachmentCmd, CalCmd, Cli, Command, DailyArgs, DailyCmd, DevicesCmd, FolderCmd, GitCmd,
    PageCmd, PageExportFormatArg, SheetCmd, SheetReadView, TagCmd, TemplateCmd, TodoCmd, TrashCmd,
    VaultCmd,
};
use crate::output::{emit_json_err, emit_json_ok, render_qr_unicode};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_mode = cli.json;

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            if json_mode {
                emit_json_err(&e.to_string());
            } else {
                eprintln!("error: {e}");
            }
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(dispatch(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            if json_mode {
                emit_json_err(&msg);
            } else {
                eprintln!("error: {msg}");
            }
            if msg.starts_with("export interrupted") {
                ExitCode::from(130)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

async fn dispatch(cli: Cli) -> Result<(), String> {
    let json_out = cli.json;
    let vault_flag = cli.vault.as_deref();
    let server_flag = cli.server.as_deref();
    let token_flag = cli.token.as_deref();

    match cli.command {
        Command::Serve { bind, tailscale } => {
            let vault_path = resolve_vault_dir(vault_flag);
            let effective_bind = if tailscale && bind == "127.0.0.1:7426" {
                "0.0.0.0:7426".to_owned()
            } else {
                bind
            };
            let bind_addr: SocketAddr = effective_bind
                .parse()
                .map_err(|e| format!("invalid bind address '{effective_bind}': {e}"))?;

            let mut cfg = ServerConfig::new(vault_path);
            cfg.bind_addr = bind_addr;
            cfg.enable_calendar = true;
            if tailscale {
                cfg.advertise_host = detect_tailscale_host();
            }

            let handle = RainServer::start(cfg).await.map_err(|e| e.to_string())?;
            if json_out {
                emit_json_ok(&json!({
                    "url": handle.base_url(),
                    "bind_addr": handle.addr().to_string(),
                    "vault_path": handle.vault_path().to_string_lossy(),
                }));
            } else {
                println!(
                    "Rain server listening on {} (vault: {})",
                    handle.base_url(),
                    handle.vault_path().display()
                );
            }

            tokio::signal::ctrl_c()
                .await
                .map_err(|e| format!("signal error: {e}"))?;
            handle.shutdown().await;
            Ok(())
        }
        Command::Pair { host } => {
            let client = require_remote_client(vault_flag, server_flag, token_flag).await?;
            let info = client
                .pair_start(host.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            if json_out {
                emit_json_ok(&info);
            } else {
                println!("{}", render_qr_unicode(&info.qr_modules));
                println!("Pairing URI: {}", info.uri);
                println!("Code:        {}", info.code);
                println!("Expires:     {} ({}s)", info.expires_at, info.ttl_seconds);
            }
            Ok(())
        }
        Command::Devices { cmd } => {
            let remote = try_remote_client(vault_flag, server_flag, token_flag).await?;
            match cmd {
                DevicesCmd::List => {
                    let devices_json: Value = if let Some(client) = remote {
                        let devs = client.list_devices().await.map_err(|e| e.to_string())?;
                        serde_json::to_value(devs).map_err(|e| e.to_string())?
                    } else {
                        let vp = resolve_vault_dir(vault_flag);
                        let store = DeviceStore::load(vp.join(".rain").join("devices.json"))
                            .map_err(|e| e.to_string())?;
                        serde_json::to_value(store.list()).map_err(|e| e.to_string())?
                    };
                    if json_out {
                        emit_json_ok(&json!({ "devices": devices_json }));
                    } else if let Some(arr) = devices_json.as_array() {
                        if arr.is_empty() {
                            println!("No paired devices.");
                        }
                        for d in arr {
                            let status = if d["revoked"].as_bool().unwrap_or(false) {
                                "revoked"
                            } else {
                                "active"
                            };
                            println!(
                                "{}  {}  [{}]",
                                d["id"].as_str().unwrap_or(""),
                                d["name"].as_str().unwrap_or(""),
                                status
                            );
                        }
                    }
                    Ok(())
                }
                DevicesCmd::Revoke { id } => {
                    if let Some(client) = remote {
                        client.revoke_device(&id).await.map_err(|e| e.to_string())?;
                    } else {
                        let vp = resolve_vault_dir(vault_flag);
                        let mut store = DeviceStore::load(vp.join(".rain").join("devices.json"))
                            .map_err(|e| e.to_string())?;
                        let found = store.revoke(&id).map_err(|e| e.to_string())?;
                        if !found {
                            return Err(format!("device not found: {id}"));
                        }
                    }
                    if json_out {
                        emit_json_ok(&json!({ "revoked": id }));
                    } else {
                        println!("Revoked device {id}");
                    }
                    Ok(())
                }
            }
        }
        Command::Vault {
            cmd: VaultCmd::Info,
        } => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            let data = match backend {
                Backend::Remote(client) => {
                    let info = client.vault_info().await.map_err(|e| e.to_string())?;
                    serde_json::to_value(info).map_err(|e| e.to_string())?
                }
                Backend::Local(vault) => {
                    let pages = vault.list_pages(None).map_err(|e| e.to_string())?;
                    let spreadsheet_count =
                        vault.count_spreadsheets().map_err(|e| e.to_string())?;
                    let open_todos: usize = pages.iter().map(|p| p.open_todos).sum();
                    let total_todos: usize = pages.iter().map(|p| p.total_todos).sum();
                    json!({
                        "vault_path": vault.root().to_string_lossy(),
                        "page_count": pages.len(),
                        "spreadsheet_count": spreadsheet_count,
                        "open_todos": open_todos,
                        "total_todos": total_todos,
                    })
                }
            };
            if json_out {
                emit_json_ok(&data);
            } else {
                println!("Vault: {}", data["vault_path"].as_str().unwrap_or(""));
                println!("Pages: {}", data["page_count"].as_u64().unwrap_or(0));
                println!(
                    "Spreadsheets: {}",
                    data["spreadsheet_count"].as_u64().unwrap_or(0)
                );
                println!(
                    "Todos: {} open / {} total",
                    data["open_todos"].as_u64().unwrap_or(0),
                    data["total_todos"].as_u64().unwrap_or(0)
                );
            }
            Ok(())
        }
        Command::Page { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_page_cmd(&mut backend, cmd, json_out).await
        }
        Command::Git { cmd } => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_git_cmd(backend, cmd, json_out).await
        }
        Command::Export {
            page,
            format,
            output,
            frontmatter,
        } => {
            handle_page_export(
                vault_flag,
                server_flag,
                token_flag,
                &page,
                format,
                &output,
                frontmatter,
                json_out,
            )
            .await
        }
        Command::Folder { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_folder_cmd(&mut backend, cmd, json_out).await
        }
        Command::Sheet { cmd } => match cmd {
            SheetCmd::Import {
                source,
                to,
                yes,
                all_text,
            } => {
                handle_sheet_import(
                    vault_flag,
                    server_flag,
                    token_flag,
                    &source,
                    to.as_deref(),
                    yes,
                    all_text,
                    json_out,
                )
                .await
            }
            SheetCmd::Export {
                target,
                output,
                to,
                sheet,
                force,
                escape_formulas,
            } => {
                let output = match (output, to) {
                    (Some(path), None) | (None, Some(path)) => path,
                    (Some(_), Some(_)) => {
                        return Err(
                            "pass the output path either positionally or with --to, not both"
                                .to_owned(),
                        );
                    }
                    (None, None) => return Err("export needs an output path".to_owned()),
                };
                handle_sheet_export(
                    vault_flag,
                    server_flag,
                    token_flag,
                    &target,
                    &output,
                    sheet.as_deref(),
                    force,
                    escape_formulas,
                    json_out,
                )
                .await
            }
            other => {
                let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
                handle_sheet_cmd(&mut backend, other, json_out).await
            }
        },
        Command::Todo { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_todo_cmd(&mut backend, cmd, json_out).await
        }
        Command::Trash { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_trash_cmd(&mut backend, cmd, json_out).await
        }
        Command::Tag { cmd } => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_tag_cmd(backend, cmd, json_out).await
        }
        Command::Search { query, limit } => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            let (hits, indexing) = match backend {
                Backend::Remote(client) => {
                    let results = client
                        .search_results(&query, limit)
                        .await
                        .map_err(|e| e.to_string())?;
                    (results.hits, results.indexing)
                }
                Backend::Local(vault) => (
                    vault.search(&query, limit).map_err(|e| e.to_string())?,
                    false,
                ),
            };
            if json_out {
                emit_json_ok(&json!({ "hits": hits, "indexing": indexing }));
            } else if hits.is_empty() {
                println!("No matches.");
            } else {
                for h in hits {
                    match h {
                        rain_core::SearchHit::Page(h) => {
                            println!("{}  ({}) — {}", h.path, h.title, h.snippet);
                        }
                        rain_core::SearchHit::Spreadsheet(h) => {
                            let loc = if h.sheet.is_empty() {
                                h.cell.clone()
                            } else {
                                format!("{}!{}", h.sheet, h.cell)
                            };
                            println!(
                                "{}  ({}) [spreadsheet {}] — {}",
                                h.path, h.title, loc, h.row
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        Command::Backlinks { target } => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            let (backlinks, outgoing) = match backend {
                Backend::Remote(client) => {
                    let b = client.backlinks(&target).await.map_err(|e| e.to_string())?;
                    (b.backlinks, b.outgoing)
                }
                Backend::Local(vault) => {
                    let resolved = vault
                        .resolve_link(&target)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("page not found: {target}"))?;
                    let bl = vault.backlinks_to(&resolved).map_err(|e| e.to_string())?;
                    let out = match &resolved {
                        rain_core::VaultItemPath::Page(path) => {
                            vault.outgoing_links(path).map_err(|e| e.to_string())?
                        }
                        rain_core::VaultItemPath::Spreadsheet(_) => Vec::new(),
                    };
                    (bl, out)
                }
            };
            if json_out {
                emit_json_ok(&json!({ "backlinks": backlinks, "outgoing": outgoing }));
            } else {
                println!("Backlinks ({}):", backlinks.len());
                for b in backlinks {
                    println!("  <- {} (b{}): {}", b.source_path, b.block_index, b.snippet);
                }
                println!("Outgoing ({}):", outgoing.len());
                for o in outgoing {
                    let dst = if let Some(path) = o.resolved_path.as_ref() {
                        path.as_str()
                    } else if let Some(path) = o.resolved_spreadsheet_path.as_ref() {
                        path.as_str()
                    } else {
                        "unresolved"
                    };
                    println!("  -> [[{}]] ({dst})", o.target_raw);
                }
            }
            Ok(())
        }
        Command::Cal { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_cal_cmd(&mut backend, cmd, json_out).await
        }
        Command::Daily(args) => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_daily_cmd(&mut backend, args, json_out).await
        }
        Command::Template { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_template_cmd(&mut backend, cmd, json_out).await
        }
        Command::Attachment { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_attachment_cmd(&mut backend, cmd, json_out).await
        }
        Command::Clip {
            url,
            path,
            tags,
            html_file,
        } => {
            handle_clip_cmd(
                vault_flag,
                server_flag,
                token_flag,
                &url,
                path.as_deref(),
                &tags,
                html_file.as_deref(),
                json_out,
            )
            .await
        }
        Command::ImportVault {
            source_dir,
            dest_folder,
            on_conflict,
            dry_run,
        } => {
            handle_import_vault_cmd(
                vault_flag,
                server_flag,
                token_flag,
                &source_dir,
                dest_folder.as_deref(),
                on_conflict.into(),
                dry_run,
                json_out,
            )
            .await
        }
        Command::Mcp => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            mcp_stdio::run_stdio_mcp(backend).await
        }
    }
}

fn emit_clipped_page(page: &rain_core::Page, json_out: bool) {
    if json_out {
        emit_json_ok(page);
    } else {
        println!("Clipped {} -> {}", page.title, page.path);
    }
}

fn offline_unique_clip_path(vault: &rain_core::Vault, base: PagePath) -> PagePath {
    if !vault.root().join(base.to_relative_path()).exists() {
        return base;
    }
    let stem = base.file_stem();
    let folder = base.folder();
    for suffix in 2usize..10_000 {
        let candidate = match folder {
            Some(dir) => format!("{dir}/{stem} {suffix}.md"),
            None => format!("{stem} {suffix}.md"),
        };
        if let Ok(path) = PagePath::new(&candidate)
            && !vault.root().join(path.to_relative_path()).exists()
        {
            return path;
        }
    }
    base
}

#[allow(clippy::too_many_arguments)]
async fn handle_clip_cmd(
    vault_flag: Option<&Path>,
    server_flag: Option<&str>,
    token_flag: Option<&str>,
    url: &str,
    path: Option<&str>,
    tags: &[String],
    html_file: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let html_override = match html_file {
        Some(file) => Some(
            fs::read_to_string(file)
                .map_err(|err| format!("cannot read {}: {err}", file.display()))?,
        ),
        None => None,
    };
    let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
    match backend {
        Backend::Remote(client) => {
            let custom = match path.map(str::trim).filter(|p| !p.is_empty()) {
                Some(raw) if raw.ends_with('/') => {
                    return Err(
                        "--path folder destinations are only supported offline; pass a full .md path"
                            .to_owned(),
                    );
                }
                Some(raw) => {
                    Some(PagePath::normalize_with_extension(raw).map_err(|err| err.to_string())?)
                }
                None => None,
            };
            let page = client
                .clip_url(url, custom.as_ref(), tags, html_override.as_deref())
                .await
                .map_err(|err| err.to_string())?;
            emit_clipped_page(&page, json_out);
        }
        Backend::Local(mut vault) => {
            validate_clip_url(url, html_override.is_some())?;
            let html = match html_override {
                Some(html) => html,
                None => rain_server::clip::fetch_clip_html(url)
                    .await
                    .map_err(|err| err.to_string())?,
            };
            let article = html_to_clipped_article(url, &html);
            let markdown = build_clipped_page_markdown(&article, tags);
            let custom = path.map(str::trim).filter(|p| !p.is_empty());
            let mut target = resolve_clip_path(&article.title, custom)?;
            if custom.is_none() {
                target = offline_unique_clip_path(&vault, target);
            }
            if let Some(folder) = target.folder() {
                let dir = vault.root().join(folder);
                if !dir.is_dir() {
                    let folder_path = FolderPath::new(folder).map_err(|err| err.to_string())?;
                    vault
                        .create_folder(folder_path, None, None)
                        .map_err(|err| err.to_string())?;
                }
            }
            let page = vault
                .create_page(target, Some(article.title.clone()), Some(markdown))
                .map_err(|err| err.to_string())?;
            emit_clipped_page(&page, json_out);
        }
    }
    Ok(())
}

fn emit_import_plan(plan: &MarkdownImportPlan, json_out: bool) {
    if json_out {
        emit_json_ok(plan);
        return;
    }
    println!("Import plan for {}:", plan.source_root.display());
    let active_pages = plan.pages.iter().filter(|page| !page.skipped).count();
    println!(
        "  Pages: {active_pages} ({} renamed, {} skipped)",
        plan.renamed_conflicts, plan.skipped_conflicts
    );
    println!("  Attachments: {}", plan.attachments.len());
    println!("  Converted embeds: {}", plan.converted_embeds);
    println!(
        "  Conflicts: {}",
        plan.skipped_conflicts + plan.renamed_conflicts
    );
    for warning in &plan.warnings {
        println!("  Warning: {warning}");
    }
}

fn emit_import_result(result: &MarkdownImportResult, json_out: bool) {
    if json_out {
        emit_json_ok(result);
        return;
    }
    println!(
        "Imported {} pages and {} attachments.",
        result.imported_pages.len(),
        result.imported_attachments.len()
    );
    println!("  Converted embeds: {}", result.converted_embeds);
    println!(
        "  Conflicts: {} renamed, {} skipped",
        result.renamed_conflicts, result.skipped_conflicts
    );
    for warning in &result.warnings {
        println!("  Warning: {warning}");
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_import_vault_cmd(
    vault_flag: Option<&Path>,
    server_flag: Option<&str>,
    token_flag: Option<&str>,
    source_dir: &Path,
    dest_folder: Option<&str>,
    on_conflict: MarkdownImportConflictPolicy,
    dry_run: bool,
    json_out: bool,
) -> Result<(), String> {
    let options = MarkdownImportOptions {
        dest_folder: dest_folder
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        on_conflict,
    };
    let source_str = source_dir.to_string_lossy().into_owned();
    let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
    match backend {
        Backend::Remote(client) => {
            if dry_run {
                let plan = client
                    .plan_markdown_import(&source_str, &options)
                    .await
                    .map_err(|err| err.to_string())?;
                emit_import_plan(&plan, json_out);
            } else {
                let result = client
                    .execute_markdown_import(&source_str, &options)
                    .await
                    .map_err(|err| err.to_string())?;
                emit_import_result(&result, json_out);
            }
        }
        Backend::Local(mut vault) => {
            if dry_run {
                let plan = plan_markdown_import(&vault, source_dir, &options)
                    .map_err(|err| err.to_string())?;
                emit_import_plan(&plan, json_out);
            } else {
                let result = execute_markdown_import(&mut vault, source_dir, &options)
                    .map_err(|err| err.to_string())?;
                emit_import_result(&result, json_out);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_sheet_import(
    vault_flag: Option<&Path>,
    server_flag: Option<&str>,
    token_flag: Option<&str>,
    source: &Path,
    to: Option<&str>,
    yes: bool,
    all_text: bool,
    json_out: bool,
) -> Result<(), String> {
    let plan = plan_import_file_with_options(
        source,
        &ImportOptions {
            csv_all_text: all_text,
        },
    )
    .map_err(|error| error.to_string())?;
    let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
    let existing: Vec<String> = match &backend {
        Backend::Remote(client) => client
            .list_spreadsheets()
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|summary| summary.path.as_str().to_owned())
            .collect(),
        Backend::Local(vault) => vault
            .list_spreadsheets()
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|summary| summary.path.as_str().to_owned())
            .collect(),
    };
    let target = if let Some(raw) = to {
        let path =
            SpreadsheetPath::normalize_with_extension(raw).map_err(|error| error.to_string())?;
        if existing
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(path.as_str()))
        {
            return Err(format!(
                "spreadsheet already exists: {path}; choose another --to name"
            ));
        }
        path
    } else {
        let source_name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        free_import_target(&source_name, &existing).map_err(|error| error.to_string())?
    };
    if !yes {
        if !json_out {
            print!("{}", rain_core::render_import_report_text(&plan.report));
        }
        if !std::io::stdin().is_terminal() {
            if json_out {
                eprint!("{}", rain_core::render_import_report_text(&plan.report));
            }
            return Err(
                "refusing to save without a terminal; pass --yes to skip the confirmation"
                    .to_owned(),
            );
        }
        if json_out {
            eprint!("Import to {target}? [y/N] ");
            std::io::stderr()
                .flush()
                .map_err(|error| error.to_string())?;
        } else {
            print!("Import to {target}? [y/N] ");
            std::io::stdout()
                .flush()
                .map_err(|error| error.to_string())?;
        }
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|error| error.to_string())?;
        let accepted = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !accepted {
            if json_out {
                emit_json_ok(&json!({
                    "saved": false,
                    "cancelled": true,
                    "path": target,
                    "report": plan.report,
                }));
            } else {
                println!("Import cancelled; nothing saved.");
            }
            return Ok(());
        }
    } else if !json_out {
        print!("{}", rain_core::render_import_report_text(&plan.report));
    }
    let text = plan.to_text();
    let created = match &mut backend {
        Backend::Remote(client) => client
            .import_spreadsheet(&target, &text)
            .await
            .map_err(|error| error.to_string())?,
        Backend::Local(vault) => {
            vault.set_read_only_revisions(false);
            vault
                .import_spreadsheet(&target, &text)
                .map_err(|error| error.to_string())?
        }
    };
    if json_out {
        emit_json_ok(&json!({
            "saved": true,
            "path": created.path,
            "rev": created.rev.value(),
            "report": plan.report,
        }));
    } else {
        println!(
            "Imported {} at revision {}",
            created.path,
            created.rev.value()
        );
    }
    Ok(())
}

fn render_export_report(report: &ExportReport) -> String {
    let mut out = String::new();
    if !report.notices.is_empty() {
        out.push_str(&format!(
            "Export report ({}):
",
            report.notices.len()
        ));
        for notice in report.notices.iter().take(20) {
            out.push_str(&format!(
                "  {}: {}: {}
",
                notice.kind, notice.location, notice.detail
            ));
        }
        if report.notices.len() > 20 {
            out.push_str(&format!(
                "  ... and {} more
",
                report.notices.len() - 20
            ));
        }
    }
    if !report.notes.is_empty() {
        out.push_str(
            "Notes:
",
        );
        for note in &report.notes {
            out.push_str(&format!(
                "  {note}
"
            ));
        }
    }
    if report.truncated {
        out.push_str(
            "  (report was truncated)
",
        );
    }
    out
}

fn absolute_output_path(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .map_err(|error| format!("cannot resolve output path: {error}"))
    }
}

fn output_is_inside_vault(path: &Path, vault_root: &Path) -> bool {
    let root = fs::canonicalize(vault_root).unwrap_or_else(|_| vault_root.to_path_buf());
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let Some(name) = path.file_name() else {
        return false;
    };
    parent.join(name).starts_with(root)
}

static EXPORT_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static INTERRUPT_NOTIFY: tokio::sync::Notify = tokio::sync::Notify::const_new();

struct InterruptWatcher(tokio::task::JoinHandle<()>);

impl Drop for InterruptWatcher {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn watch_interrupts() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut stream) = signal(SignalKind::interrupt()) {
            while stream.recv().await.is_some() {
                INTERRUPTED.store(true, Ordering::SeqCst);
                INTERRUPT_NOTIFY.notify_waiters();
            }
        }
    }
    #[cfg(not(unix))]
    {
        while tokio::signal::ctrl_c().await.is_ok() {
            INTERRUPTED.store(true, Ordering::SeqCst);
            INTERRUPT_NOTIFY.notify_waiters();
        }
    }
}

async fn interrupted() {
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return;
        }
        let notified = INTERRUPT_NOTIFY.notified();
        tokio::pin!(notified);
        if INTERRUPTED.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_page_export(
    vault_flag: Option<&Path>,
    server_flag: Option<&str>,
    token_flag: Option<&str>,
    target: &str,
    format_arg: Option<PageExportFormatArg>,
    output: &Path,
    include_frontmatter: bool,
    json_out: bool,
) -> Result<(), String> {
    let format = match format_arg {
        Some(arg) => PageExportFormat::from(arg),
        None => {
            let extension = output
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default();
            PageExportFormat::parse(extension).ok_or_else(|| {
                "output path must end in .html or .pdf when --format is omitted".to_owned()
            })?
        }
    };
    let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
    let page = match backend {
        Backend::Remote(client) => client.read_page(target).await.map_err(|e| e.to_string())?,
        Backend::Local(vault) => vault.read_page(target).map_err(|e| e.to_string())?,
    };
    let options = PageExportOptions {
        include_frontmatter,
    };
    let bytes = match format {
        PageExportFormat::Html => export_page_html(&page, &options).into_bytes(),
        PageExportFormat::Pdf => export_page_pdf(&page, &options),
    };
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && !parent.is_dir()
    {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "cannot create output directory {}: {error}",
                parent.display()
            )
        })?;
    }
    rain_core::atomic::write_atomic(output, &bytes, ".rain-export", None)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    if json_out {
        emit_json_ok(&json!({
            "page": page.path.as_str(),
            "format": format.as_str(),
            "output": output.display().to_string(),
            "bytes": bytes.len(),
        }));
    } else {
        println!(
            "Exported {} to {} ({} bytes)",
            page.path,
            output.display(),
            bytes.len()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_sheet_export(
    vault_flag: Option<&Path>,
    server_flag: Option<&str>,
    token_flag: Option<&str>,
    target: &str,
    output: &Path,
    sheet: Option<&str>,
    force: bool,
    escape_formulas: bool,
    json_out: bool,
) -> Result<(), String> {
    INTERRUPTED.store(false, Ordering::SeqCst);
    let _watcher = InterruptWatcher(tokio::spawn(watch_interrupts()));
    tokio::task::yield_now().await;
    let extension = output
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let vault_root = resolve_vault_dir(vault_flag);
    let dest = absolute_output_path(output)?;
    if matches!(extension.as_str(), "sheet" | "md") && output_is_inside_vault(&dest, &vault_root) {
        return Err(format!(
            "refusing to write a .{extension} file inside the vault; export writes .xlsx or .csv"
        ));
    }
    let format = match extension.as_str() {
        "xlsx" => ExportFormat::Xlsx,
        "csv" => ExportFormat::Csv,
        _ => return Err("output path must end in .xlsx or .csv".to_owned()),
    };
    if format == ExportFormat::Xlsx && sheet.is_some() {
        return Err("--sheet chooses a CSV Sheet; use a .csv output".to_owned());
    }
    if format == ExportFormat::Xlsx && escape_formulas {
        return Err("--escape-formulas only applies to CSV export".to_owned());
    }
    if let Some(parent) = dest.parent()
        && !parent.is_dir()
    {
        return Err(format!(
            "output directory does not exist: {}",
            parent.display()
        ));
    }
    if !force && fs::symlink_metadata(&dest).is_ok() {
        return Err(format!(
            "output file already exists: {}; pass --force to overwrite",
            output.display()
        ));
    }
    let path = SpreadsheetPath::normalize_with_extension(target).map_err(|e| e.to_string())?;
    let options = ExportOptions {
        csv_escape_formulas: escape_formulas,
    };
    let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
    let exported = match backend {
        Backend::Remote(client) => {
            let request = client.export_spreadsheet_with_options(&path, format, sheet, &options);
            tokio::select! {
                result = request => result.map_err(|e| e.to_string())?,
                _ = interrupted() => {
                    return Err("export interrupted; no file was written".to_owned());
                }
            }
        }
        Backend::Local(vault) => {
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_task = Arc::clone(&cancel);
            let path_task = path.clone();
            let sheet_task = sheet.map(str::to_owned);
            let mut handle = tokio::task::spawn_blocking(move || {
                vault.export_spreadsheet_cancellable(
                    &path_task,
                    format,
                    sheet_task.as_deref(),
                    &options,
                    Some(cancel_task),
                )
            });
            tokio::select! {
                result = &mut handle => {
                    match result {
                        Ok(Ok(output)) => output,
                        Ok(Err(error)) => {
                            let message = error.to_string();
                            if message.starts_with("export interrupted") {
                                return Err("export interrupted; no file was written".to_owned());
                            }
                            return Err(message);
                        }
                        Err(error) => return Err(format!("export task failed: {error}")),
                    }
                }
                _ = interrupted() => {
                    cancel.store(true, Ordering::SeqCst);
                    let _ = handle.await;
                    return Err("export interrupted; no file was written".to_owned());
                }
            }
        }
    };
    let byte_count = exported.bytes.len();
    write_export_file(&dest, exported.bytes, force).await?;
    if json_out {
        emit_json_ok(&json!({
            "path": output.display().to_string(),
            "format": format,
            "rev": exported.rev,
            "bytes": byte_count,
            "report": exported.report,
        }));
    } else {
        println!(
            "Exported {} to {} ({} bytes)",
            target,
            output.display(),
            byte_count
        );
        print!("{}", render_export_report(&exported.report));
    }
    Ok(())
}

async fn write_export_file(dest: &Path, bytes: Vec<u8>, force: bool) -> Result<(), String> {
    if !force && fs::symlink_metadata(dest).is_ok() {
        return Err(format!(
            "output file already exists: {}; pass --force to overwrite",
            dest.display()
        ));
    }
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let dest = dest.to_path_buf();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_task = Arc::clone(&cancel);
    let mut handle = tokio::task::spawn_blocking(move || {
        write_temp_and_commit(&parent, &dest, &bytes, force, &cancel_task)
    });
    tokio::select! {
        result = &mut handle => result
            .map_err(|error| format!("export write task failed: {error}"))
            .and_then(|inner| inner),
        _ = interrupted() => {
            cancel.store(true, Ordering::SeqCst);
            let _ = handle.await;
            Err("export interrupted; no file was written".to_owned())
        }
    }
}

fn write_temp_and_commit(
    parent: &Path,
    dest: &Path,
    bytes: &[u8],
    force: bool,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = EXPORT_TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut temp_path = None;
    let mut file = None;
    for attempt in 0..100u32 {
        let candidate = parent.join(format!(
            ".rain-export-{pid}-{nanos}-{counter}-{attempt}.tmp"
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(opened) => {
                temp_path = Some(candidate);
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "cannot create a temporary file in {}: {error}",
                    parent.display()
                ));
            }
        }
    }
    let Some(temp) = temp_path else {
        return Err(format!(
            "cannot find a free temporary file name in {}",
            parent.display()
        ));
    };
    let mut file = file.expect("temp file opened");
    let cleanup = || {
        let _ = fs::remove_file(&temp);
    };
    for chunk in bytes.chunks(64 * 1024) {
        if cancel.load(Ordering::SeqCst) {
            drop(file);
            cleanup();
            return Err("export interrupted; no file was written".to_owned());
        }
        if let Err(error) = file.write_all(chunk) {
            drop(file);
            cleanup();
            return Err(format!("cannot write temporary export file: {error}"));
        }
    }
    if let Err(error) = file.sync_all() {
        drop(file);
        cleanup();
        return Err(format!("cannot flush temporary export file: {error}"));
    }
    drop(file);
    if cancel.load(Ordering::SeqCst) {
        cleanup();
        return Err("export interrupted; no file was written".to_owned());
    }
    if force {
        if let Err(error) = fs::rename(&temp, dest) {
            cleanup();
            return Err(format!("cannot write {}: {error}", dest.display()));
        }
    } else {
        match fs::hard_link(&temp, dest) {
            Ok(()) => {
                if let Err(error) = fs::remove_file(&temp) {
                    return Err(format!(
                        "wrote {} but could not remove temporary file {}: {error}",
                        dest.display(),
                        temp.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                cleanup();
                return Err(format!(
                    "output file already exists: {}; pass --force to overwrite",
                    dest.display()
                ));
            }
            Err(error) => {
                cleanup();
                return Err(format!("cannot write {}: {error}", dest.display()));
            }
        }
    }
    Ok(())
}

async fn handle_sheet_cmd(
    backend: &mut Backend,
    cmd: SheetCmd,
    json_out: bool,
) -> Result<(), String> {
    if let Backend::Local(vault) = backend {
        vault.set_read_only_revisions(true);
    }
    match cmd {
        SheetCmd::Create { target, sheet } => {
            if let Backend::Local(vault) = backend {
                vault.set_read_only_revisions(false);
            }
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let created = match backend {
                Backend::Remote(client) => client
                    .create_spreadsheet(&path, sheet.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .create_spreadsheet(&path, sheet.as_deref())
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&created);
            } else {
                println!(
                    "Created {} at revision {}",
                    created.path,
                    created.rev.value()
                );
            }
            Ok(())
        }
        SheetCmd::Set {
            target,
            sheet,
            cells,
            clear,
            base_rev,
        } => {
            if let Backend::Local(vault) = backend {
                vault.set_read_only_revisions(false);
            }
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let assignments = cells
                .iter()
                .map(|raw| {
                    let Some((cell_raw, value)) = raw.split_once('=') else {
                        return Err(format!("expected CELL=VALUE, got '{raw}'"));
                    };
                    let cell = CellRef::parse_a1(cell_raw)?;
                    Ok(CellAssignment {
                        cell,
                        value: value.to_owned().into(),
                        kept: None,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let clears = clear
                .iter()
                .map(|raw| CellRef::parse_a1(raw).map(|cell| ClearCell { cell, kept: None }))
                .collect::<Result<Vec<_>, String>>()?;
            if assignments.is_empty() && clears.is_empty() {
                return Err("set needs at least one CELL=VALUE or --clear CELL".to_owned());
            }
            let base_given = base_rev.is_some();
            let base_rev = match base_rev {
                Some(rev) => SpreadsheetRevision::new(rev),
                None => {
                    let overview = match backend {
                        Backend::Remote(client) => client
                            .read_spreadsheet(&path)
                            .await
                            .map_err(|e| e.to_string())?,
                        Backend::Local(vault) => vault
                            .read_spreadsheet_overview(&path)
                            .map_err(|e| e.to_string())?,
                    };
                    overview.rev
                }
            };
            let mut ops = Vec::new();
            if !assignments.is_empty() {
                ops.push(EditOp::SetCells {
                    sheet: sheet.clone(),
                    cells: CellAssignments(assignments),
                });
            }
            if !clears.is_empty() {
                ops.push(EditOp::ClearCells {
                    sheet,
                    cells: ClearTargets(clears),
                });
            }
            let batch = EditBatch {
                base_rev,
                ops,
                allow_changed_results: false,
                origin: None,
            };
            emit_sheet_edit(backend, &path, &batch, json_out, base_given).await
        }
        SheetCmd::Edit {
            target,
            base_rev,
            allow_changed_results,
        } => {
            if let Backend::Local(vault) = backend {
                vault.set_read_only_revisions(false);
            }
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let mut raw = String::new();
            std::io::stdin()
                .read_to_string(&mut raw)
                .map_err(|e| format!("stdin read failed: {e}"))?;
            let parsed: Value =
                serde_json::from_str(&raw).map_err(|e| format!("invalid edit batch JSON: {e}"))?;
            let mut value = if parsed.is_array() {
                json!({ "ops": parsed })
            } else {
                parsed
            };
            let base_given = base_rev.is_some()
                || value
                    .as_object()
                    .is_some_and(|object| object.contains_key("base_rev"));
            if allow_changed_results && let Some(object) = value.as_object_mut() {
                object.insert("allow_changed_results".to_owned(), json!(true));
            }
            if let Some(rev) = base_rev
                && let Some(object) = value.as_object_mut()
            {
                object.insert("base_rev".to_owned(), json!(rev));
            }
            let needs_rev = value
                .as_object()
                .is_some_and(|object| !object.contains_key("base_rev"));
            if needs_rev {
                let overview = match backend {
                    Backend::Remote(client) => client
                        .read_spreadsheet(&path)
                        .await
                        .map_err(|e| e.to_string())?,
                    Backend::Local(vault) => vault
                        .read_spreadsheet_overview(&path)
                        .map_err(|e| e.to_string())?,
                };
                if let Some(object) = value.as_object_mut() {
                    object.insert("base_rev".to_owned(), json!(overview.rev.value()));
                }
            }
            let batch: EditBatch =
                serde_json::from_value(value).map_err(|e| format!("invalid edit batch: {e}"))?;
            emit_sheet_edit(backend, &path, &batch, json_out, base_given).await
        }
        SheetCmd::List { folder } => {
            let spreadsheets = match backend {
                Backend::Remote(client) => client
                    .list_spreadsheets_in(folder.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .list_spreadsheets_in(folder.as_deref())
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "spreadsheets": spreadsheets }));
            } else if spreadsheets.is_empty() {
                println!("No spreadsheets.");
            } else {
                for sheet in spreadsheets {
                    if let Some(problem) = &sheet.problem {
                        println!(
                            "{}  invalid (line {}: {})",
                            sheet.path, problem.line, problem.message
                        );
                    } else {
                        println!("{}  ({})", sheet.path, sheet.sheets.join(", "));
                    }
                }
            }
            Ok(())
        }
        SheetCmd::Rename {
            target,
            to,
            base_rev,
        } => {
            if let Backend::Local(vault) = backend {
                vault.set_read_only_revisions(false);
            }
            let from =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let to = SpreadsheetPath::normalize_with_extension(&to).map_err(|e| e.to_string())?;
            let base_rev = base_rev.map(SpreadsheetRevision::new);
            let summary = match backend {
                Backend::Remote(client) => client
                    .rename_spreadsheet(&from, &to, base_rev)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .rename_spreadsheet(&from, &to, base_rev)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&summary);
            } else {
                println!("Renamed {from} -> {to} (r{})", summary.rev.value());
            }
            Ok(())
        }
        SheetCmd::Delete { target, permanent } => {
            if let Backend::Local(vault) = backend {
                vault.set_read_only_revisions(false);
            }
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            match backend {
                Backend::Remote(client) => client
                    .delete_spreadsheet(&path, permanent)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .delete_spreadsheet(&path, permanent)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "deleted": path, "permanent": permanent }));
            } else if permanent {
                println!("Deleted {path} permanently");
            } else {
                println!("Moved {path} to trash");
            }
            Ok(())
        }
        SheetCmd::Info { target } => {
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let overview = match backend {
                Backend::Remote(client) => client
                    .read_spreadsheet(&path)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .read_spreadsheet_overview(&path)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&overview);
            } else if let Some(problem) = &overview.problem {
                if problem.line == 0 {
                    println!("{}: {}", overview.path, problem.message);
                } else {
                    println!(
                        "{}: line {}: {}",
                        overview.path, problem.line, problem.message
                    );
                }
                if let Some(text) = &overview.text {
                    print!("{text}");
                }
            } else {
                println!("Spreadsheet: {}", overview.path);
                for sheet in &overview.sheets {
                    let used = sheet
                        .used_range
                        .map_or_else(|| "-".to_owned(), |r| r.to_string());
                    println!(
                        "  {}: {} cells, used {}, frozen rows={} columns={}, formats={}, kept={}, widths={}",
                        sheet.name,
                        sheet.cells,
                        used,
                        sheet.frozen.rows,
                        sheet.frozen.columns,
                        sheet.formats,
                        sheet.kept_values,
                        sheet.column_widths.len()
                    );
                }
            }
            Ok(())
        }
        SheetCmd::Read {
            target,
            sheet,
            range,
            from,
            limit,
            show,
            formulas,
            both,
        } => {
            let view = if both {
                SheetReadView::Both
            } else if formulas {
                SheetReadView::Formulas
            } else {
                show.unwrap_or(SheetReadView::Results)
            };
            let path =
                SpreadsheetPath::normalize_with_extension(&target).map_err(|e| e.to_string())?;
            let range = match range {
                Some(raw) => Some(CellRange::parse_a1(&raw)?),
                None => None,
            };
            let from = match from {
                Some(raw) => Some(CellRef::parse_a1(&raw)?),
                None => None,
            };
            let limit = limit.min(MAX_READ_CELLS);
            let cells = match backend {
                Backend::Remote(client) => client
                    .read_spreadsheet_cells(&path, sheet.as_deref(), range, from, Some(limit))
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .read_spreadsheet_cells(&path, sheet.as_deref(), range, from, limit)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&cells);
            } else if let Some(problem) = &cells.problem {
                if problem.line == 0 {
                    println!("{}: {}", cells.path, problem.message);
                } else {
                    println!("{}: line {}: {}", cells.path, problem.line, problem.message);
                }
                if let Some(text) = &cells.text {
                    print!("{text}");
                }
            } else {
                if let Some(reason) = &cells.calculation_problem {
                    println!("{}: {reason}", cells.path);
                }
                if cells.cells.is_empty() {
                    println!("No cells in {} ({}).", cells.sheet, cells.range);
                }
                for cell in &cells.cells {
                    let marker = if cells.calculation_problem.is_some() {
                        "\t(not calculated)"
                    } else if !cell.live {
                        "\t(not live)"
                    } else if cell.spilled {
                        "\t(spilled)"
                    } else {
                        ""
                    };
                    match view {
                        SheetReadView::Results => {
                            println!("{}\t{}{marker}", cell.cell, cell.displayed);
                        }
                        SheetReadView::Formulas => {
                            println!("{}\t{}{marker}", cell.cell, cell.contents);
                        }
                        SheetReadView::Both => {
                            println!(
                                "{}\t{}\t{}{marker}",
                                cell.cell, cell.contents, cell.displayed
                            );
                        }
                    }
                }
                if let Some(next) = cells.next {
                    println!("Continue from: {next}");
                }
            }
            Ok(())
        }
        _ => unreachable!("import and export are handled before backend resolution"),
    }
}

async fn emit_sheet_edit(
    backend: &mut Backend,
    path: &SpreadsheetPath,
    batch: &EditBatch,
    json_out: bool,
    base_given: bool,
) -> Result<(), String> {
    let response: EditSpreadsheetResponse = match backend {
        Backend::Remote(client) => client
            .edit_spreadsheet(path, batch)
            .await
            .map_err(|e| e.to_string())?,
        Backend::Local(vault) => match vault.edit_spreadsheet(path, batch) {
            Ok(response) => response,
            Err(VaultError::SpreadsheetConflict { current_rev, .. }) if base_given => {
                return Err(format!(
                    "base_rev {} is from before a restart: checking stale revisions needs a running Rain server; leaving base_rev out applies the batch to the file as it is now (current revision is {})",
                    batch.base_rev.value(),
                    current_rev.value()
                ));
            }
            Err(error) => return Err(error.to_string()),
        },
    };
    if json_out {
        emit_json_ok(&response);
    } else {
        println!(
            "Saved {} at revision {} ({} changed results, {} new errors)",
            response.path,
            response.rev.value(),
            response.changed_total,
            response.new_errors.len()
        );
        for change in &response.changed {
            match &change.error {
                Some(error) => println!("  {}!{}	{error}", change.sheet, change.cell.to_a1()),
                None => println!(
                    "  {}!{}	{}",
                    change.sheet,
                    change.cell.to_a1(),
                    change.displayed
                ),
            }
        }
        if let Some(reason) = &response.calculation_problem {
            println!("Results not calculated: {reason}");
        }
        if let Some(reason) = &response.comparison_problem {
            println!("{reason}");
        }
    }
    Ok(())
}

async fn handle_folder_cmd(
    backend: &mut Backend,
    cmd: FolderCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        FolderCmd::List => {
            let folders = match backend {
                Backend::Remote(client) => {
                    client.list_folders().await.map_err(|e| e.to_string())?
                }
                Backend::Local(v) => v.list_folders().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "folders": folders }));
            } else if folders.is_empty() {
                println!("No folders.");
            } else {
                for f in folders {
                    let meta = match (f.icon.as_deref(), f.color.as_deref()) {
                        (Some(i), Some(c)) => format!("  [{i}, {c}]"),
                        (Some(i), None) => format!("  [{i}]"),
                        (None, Some(c)) => format!("  [{c}]"),
                        (None, None) => String::new(),
                    };
                    println!(
                        "{}{meta}  ({} pages, {} spreadsheets)",
                        f.path, f.page_count, f.spreadsheet_count
                    );
                }
            }
            Ok(())
        }
        FolderCmd::Create { path, icon, color } => {
            let fp = FolderPath::new(&path).map_err(|e| e.to_string())?;
            let summary = match backend {
                Backend::Remote(client) => client
                    .create_folder(&fp, icon.as_deref(), color.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .create_folder(fp, icon, color)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&summary);
            } else {
                println!("Created folder {}", summary.path);
            }
            Ok(())
        }
        FolderCmd::Update { path, icon, color } => {
            let fp = FolderPath::new(&path).map_err(|e| e.to_string())?;
            let summary = match backend {
                Backend::Remote(client) => client
                    .update_folder_meta(&fp, icon.as_deref(), color.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .update_folder_meta(&fp, icon, color)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&summary);
            } else {
                println!("Updated folder {}", summary.path);
            }
            Ok(())
        }
        FolderCmd::Rename {
            from,
            to,
            update_links,
        } => {
            let from_fp = FolderPath::new(&from).map_err(|e| e.to_string())?;
            let to_fp = FolderPath::new(&to).map_err(|e| e.to_string())?;
            let summary = match backend {
                Backend::Remote(client) => client
                    .rename_folder(&from_fp, &to_fp, update_links)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .rename_folder(&from_fp, &to_fp, update_links)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&summary);
            } else {
                println!("Renamed folder {from_fp} -> {}", summary.path);
            }
            Ok(())
        }
        FolderCmd::Delete { path, permanent } => {
            let fp = FolderPath::new(&path).map_err(|e| e.to_string())?;
            match backend {
                Backend::Remote(client) => client
                    .delete_folder(&fp, permanent)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v.delete_folder(&fp, permanent).map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "deleted": fp }));
            } else if permanent {
                println!("Deleted folder {fp} permanently.");
            } else {
                println!(
                    "Moved pages and spreadsheets from {fp} to .rain/trash/ and removed folder."
                );
            }
            Ok(())
        }
    }
}

async fn handle_git_cmd(backend: Backend, cmd: GitCmd, json_out: bool) -> Result<(), String> {
    let data: Value = match backend {
        Backend::Remote(client) => match cmd {
            GitCmd::Status => {
                serde_json::to_value(client.git_status().await.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?
            }
            GitCmd::Init => {
                serde_json::to_value(client.git_init().await.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?
            }
            GitCmd::Commit { message } => serde_json::to_value(
                client
                    .git_commit(message.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?,
            GitCmd::Sync => {
                serde_json::to_value(client.git_sync().await.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?
            }
        },
        Backend::Local(vault) => {
            let root = vault.root().to_path_buf();
            match cmd {
                GitCmd::Status => {
                    let status = tokio::task::spawn_blocking(move || rain_core::git_status(&root))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(status).map_err(|e| e.to_string())?
                }
                GitCmd::Init => {
                    let status = tokio::task::spawn_blocking(move || rain_core::git_init(&root))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(status).map_err(|e| e.to_string())?
                }
                GitCmd::Commit { message } => {
                    let result = tokio::task::spawn_blocking(move || {
                        rain_core::git_commit_snapshot(&root, message.as_deref())
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(result).map_err(|e| e.to_string())?
                }
                GitCmd::Sync => {
                    let result = tokio::task::spawn_blocking(move || rain_core::git_sync(&root))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(result).map_err(|e| e.to_string())?
                }
            }
        }
    };

    if json_out {
        emit_json_ok(&data);
        return Ok(());
    }

    match data.get("summary").and_then(Value::as_str) {
        Some(summary) => {
            println!("{summary}");
            if let Some(status) = data.get("status") {
                print_git_status(status);
            }
        }
        None => print_git_status(&data),
    }
    Ok(())
}

fn print_git_status(status: &Value) {
    if !status["git_available"].as_bool().unwrap_or(false) {
        println!("Git is not installed or not on PATH.");
        return;
    }
    if !status["initialized"].as_bool().unwrap_or(false) {
        println!("Vault is not a Git repository (run `rain git init`).");
        return;
    }
    println!(
        "Branch: {}",
        status["branch"].as_str().unwrap_or("(detached)")
    );
    println!("Remote: {}", status["remote"].as_str().unwrap_or("(none)"));
    println!(
        "Changes: {} modified, {} untracked",
        status["modified_count"].as_u64().unwrap_or(0),
        status["untracked_count"].as_u64().unwrap_or(0)
    );
    let ahead = status["ahead"].as_u64().unwrap_or(0);
    let behind = status["behind"].as_u64().unwrap_or(0);
    if ahead > 0 || behind > 0 {
        println!("Upstream: {ahead} ahead, {behind} behind");
    }
    if let Some(commits) = status["recent_commits"].as_array() {
        if commits.is_empty() {
            println!("No snapshots yet.");
        } else {
            println!("Recent snapshots:");
            for commit in commits {
                println!(
                    "  {} {}",
                    commit["short_sha"].as_str().unwrap_or(""),
                    commit["message"].as_str().unwrap_or("")
                );
            }
        }
    }
}

async fn handle_page_cmd(
    backend: &mut Backend,
    cmd: PageCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        PageCmd::List { folder, tag } => {
            let (pages, spreadsheets) = match backend {
                Backend::Remote(c) => {
                    let pages = c
                        .list_pages_by_tag(folder.as_deref(), tag.as_deref())
                        .await
                        .map_err(|e| e.to_string())?;
                    let (_, spreadsheets) = c
                        .list_pages_and_spreadsheets(folder.as_deref())
                        .await
                        .map_err(|e| e.to_string())?;
                    (pages, spreadsheets)
                }
                Backend::Local(v) => (
                    v.list_pages_filtered(folder.as_deref(), tag.as_deref())
                        .map_err(|e| e.to_string())?,
                    v.list_spreadsheets_in(folder.as_deref())
                        .map_err(|e| e.to_string())?,
                ),
            };
            if json_out {
                emit_json_ok(&json!({ "pages": pages, "spreadsheets": spreadsheets }));
            } else {
                for p in pages {
                    println!(
                        "{}  (r{}, {} open)  {}",
                        p.path,
                        p.rev.value(),
                        p.open_todos,
                        p.title
                    );
                }
                for s in spreadsheets {
                    match &s.problem {
                        Some(problem) => println!(
                            "{}  (r{}, spreadsheet, line {}: {})",
                            s.path,
                            s.rev.value(),
                            problem.line,
                            problem.message
                        ),
                        None => println!(
                            "{}  (r{}, spreadsheet)  {}",
                            s.path,
                            s.rev.value(),
                            s.sheets.join(", ")
                        ),
                    }
                }
            }
            Ok(())
        }
        PageCmd::Read { target, blocks } => {
            let page = match backend {
                Backend::Remote(c) => c.read_page(&target).await.map_err(|e| e.to_string())?,
                Backend::Local(v) => v.read_page(&target).map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else if blocks {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&page.blocks).unwrap_or_default()
                );
            } else {
                print!("{}", serialize_page(&page));
            }
            Ok(())
        }
        PageCmd::Create {
            path,
            title,
            body,
            stdin,
        } => {
            let pp = PagePath::normalize_with_extension(&path).map_err(|e| e.to_string())?;
            let content = read_content_arg(body, stdin)?;
            let page = match backend {
                Backend::Remote(c) => c
                    .create_page(&pp, title.as_deref(), content.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .create_page(pp, title, content)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Created {} (r{})", page.path, page.rev.value());
            }
            Ok(())
        }
        PageCmd::Write { path, body, stdin } => {
            let pp = PagePath::normalize_with_extension(&path).map_err(|e| e.to_string())?;
            let content = read_content_arg(body, stdin)?.unwrap_or_default();
            let page = match backend {
                Backend::Remote(c) => c
                    .update_page_markdown(&pp, &content, None)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .write_raw_markdown(&pp, &content, None)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Wrote {} (r{})", page.path, page.rev.value());
            }
            Ok(())
        }
        PageCmd::Append {
            path,
            text,
            todo,
            stdin,
        } => {
            let pp = PagePath::normalize_with_extension(&path).map_err(|e| e.to_string())?;
            let md = if let Some(t) = todo {
                format!("- [ ] {t}\n")
            } else {
                read_content_arg(text, stdin)?.ok_or("provide --text, --todo, or --stdin")?
            };
            let page = match backend {
                Backend::Remote(c) => c
                    .append_markdown(&pp, &md, None)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => {
                    let parsed =
                        rain_core::parse_markdown(pp.clone(), rain_core::PageRevision::new(1), &md);
                    v.append_blocks(&pp, parsed.blocks, None)
                        .map_err(|e| e.to_string())?
                }
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Appended to {} (r{})", page.path, page.rev.value());
            }
            Ok(())
        }
        PageCmd::Delete { path, permanent } => {
            let pp = PagePath::normalize_with_extension(&path).map_err(|e| e.to_string())?;
            match backend {
                Backend::Remote(c) => c
                    .delete_page(&pp, permanent)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v.delete_page(&pp, permanent).map_err(|e| e.to_string())?,
            }
            if json_out {
                emit_json_ok(&json!({ "deleted": pp, "permanent": permanent }));
            } else if permanent {
                println!("Deleted {pp} permanently");
            } else {
                println!("Moved {pp} to trash");
            }
            Ok(())
        }
        PageCmd::Rename {
            from,
            to,
            update_links,
        } => {
            let from_pp = PagePath::normalize_with_extension(&from).map_err(|e| e.to_string())?;
            let to_pp = PagePath::normalize_with_extension(&to).map_err(|e| e.to_string())?;
            let page = match backend {
                Backend::Remote(c) => c
                    .rename_page(&from_pp, &to_pp, update_links, None)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .rename_page(&from_pp, &to_pp, update_links, None)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Renamed {from_pp} -> {to_pp} (r{})", page.rev.value());
            }
            Ok(())
        }
    }
}

async fn handle_attachment_cmd(
    backend: &mut Backend,
    cmd: AttachmentCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        AttachmentCmd::List => {
            let attachments = match backend {
                Backend::Remote(client) => {
                    client.list_attachments().await.map_err(|e| e.to_string())?
                }
                Backend::Local(vault) => vault.list_attachments().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "attachments": attachments }));
            } else if attachments.is_empty() {
                println!("No attachments.");
            } else {
                for a in attachments {
                    println!(
                        "{}  [{}]  {} bytes{}",
                        a.path,
                        a.mime_type,
                        a.size_bytes,
                        if a.is_image { "  image" } else { "" }
                    );
                }
            }
            Ok(())
        }
        AttachmentCmd::Add { file } => {
            let suggested_name = file
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("invalid attachment filename: {}", file.display()))?
                .to_owned();
            let bytes =
                fs::read(&file).map_err(|e| format!("failed to read {}: {e}", file.display()))?;
            let info = match backend {
                Backend::Remote(client) => client
                    .upload_attachment(&suggested_name, bytes)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .save_attachment(&suggested_name, &bytes)
                    .map_err(|e| e.to_string())?,
            };
            let markdown = info.markdown_snippet();
            if json_out {
                let mut value = serde_json::to_value(&info).map_err(|e| e.to_string())?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("markdown".to_owned(), json!(markdown));
                }
                emit_json_ok(&value);
            } else {
                println!("Added {}", info.path);
                println!("{markdown}");
            }
            Ok(())
        }
    }
}
async fn handle_trash_cmd(
    backend: &mut Backend,
    cmd: TrashCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        TrashCmd::List => {
            let items = match backend {
                Backend::Remote(client) => client.list_trash().await.map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault.list_trash().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "items": items }));
            } else if items.is_empty() {
                println!("Trash is empty.");
            } else {
                for item in items {
                    println!(
                        "{}  [{}] {}  ({})  deleted {}",
                        item.id,
                        item.kind.as_str(),
                        item.title,
                        item.original_path,
                        item.deleted_at
                    );
                }
            }
            Ok(())
        }
        TrashCmd::Restore {
            id,
            to,
            rename_on_conflict,
        } => {
            let outcome = match backend {
                Backend::Remote(client) => client
                    .restore_trash_item(&id, to.as_deref(), rename_on_conflict)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault
                    .restore_from_trash(&id, to.as_deref(), rename_on_conflict)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&outcome);
            } else {
                println!(
                    "Restored {} to {}",
                    outcome.kind.as_str(),
                    outcome.restored_path
                );
            }
            Ok(())
        }
        TrashCmd::Delete { id } => {
            match backend {
                Backend::Remote(client) => client
                    .delete_trash_item(&id)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault.delete_trash_item(&id).map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "deleted": id }));
            } else {
                println!("Permanently deleted {id} from trash");
            }
            Ok(())
        }
        TrashCmd::Empty { confirm } => {
            if !confirm {
                return Err("refusing to permanently empty trash without --confirm".to_owned());
            }
            let deleted = match backend {
                Backend::Remote(client) => client.empty_trash().await.map_err(|e| e.to_string())?,
                Backend::Local(vault) => vault.empty_trash().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "deleted": deleted }));
            } else if deleted == 0 {
                println!("Trash is already empty.");
            } else {
                println!("Permanently deleted {deleted} trash item(s).");
            }
            Ok(())
        }
    }
}

async fn handle_tag_cmd(backend: Backend, cmd: TagCmd, json_out: bool) -> Result<(), String> {
    match cmd {
        TagCmd::List => {
            let tags = match backend {
                Backend::Remote(client) => client.list_tags().await.map_err(|e| e.to_string())?,
                Backend::Local(v) => v.list_tags().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "tags": tags }));
            } else if tags.is_empty() {
                println!("No tags.");
            } else {
                for t in tags {
                    println!("#{}  ({})", t.tag, t.count);
                }
            }
            Ok(())
        }
    }
}

async fn handle_todo_cmd(
    backend: &mut Backend,
    cmd: TodoCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        TodoCmd::List {
            open,
            done,
            all,
            page,
            tag,
        } => {
            let filter = if all || (open && done) {
                TodoFilter::All
            } else if done {
                TodoFilter::Done
            } else {
                TodoFilter::Open
            };
            let page_filter = match page {
                Some(raw) => {
                    Some(PagePath::normalize_with_extension(&raw).map_err(|e| e.to_string())?)
                }
                None => None,
            };
            let todos = match backend {
                Backend::Remote(c) => c
                    .list_todos_by_tag(filter, page_filter.as_ref(), tag.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .list_todos_filtered(filter, page_filter.as_ref(), tag.as_deref())
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "todos": todos }));
            } else if todos.is_empty() {
                println!("No todos.");
            } else {
                for t in todos {
                    let box_char = if t.checked { 'x' } else { ' ' };
                    println!("[{box_char}] {}#{}  {}", t.page_path, t.block_index, t.text);
                }
            }
            Ok(())
        }
        TodoCmd::Add { text, page } => {
            let page_opt = match page {
                Some(raw) => {
                    Some(PagePath::normalize_with_extension(&raw).map_err(|e| e.to_string())?)
                }
                None => None,
            };
            let (updated, block_index) = match backend {
                Backend::Remote(c) => {
                    let r = c
                        .add_todo(&text, page_opt.as_ref())
                        .await
                        .map_err(|e| e.to_string())?;
                    (r.page, r.block_index)
                }
                Backend::Local(v) => v.add_todo(text, page_opt).map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "page": updated, "block_index": block_index }));
            } else {
                println!("Added todo to {}#{block_index}", updated.path);
            }
            Ok(())
        }
        TodoCmd::Toggle {
            page,
            block_index,
            checked,
        } => {
            let pp = PagePath::normalize_with_extension(&page).map_err(|e| e.to_string())?;
            let updated = match backend {
                Backend::Remote(c) => c
                    .toggle_todo(&pp, block_index, checked, None)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .toggle_todo(&pp, block_index, checked, None)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&updated);
            } else {
                println!(
                    "Updated todo {}#{block_index} (r{})",
                    updated.path,
                    updated.rev.value()
                );
            }
            Ok(())
        }
    }
}

async fn handle_daily_cmd(
    backend: &mut Backend,
    args: DailyArgs,
    json_out: bool,
) -> Result<(), String> {
    if let Some(DailyCmd::Config { folder }) = args.cmd {
        let prefs = set_or_get_daily_folder(backend, folder).await?;
        if json_out {
            emit_json_ok(&prefs);
        } else {
            println!("Daily Notes folder: {}", daily_folder_label(&prefs.folder));
        }
        return Ok(());
    }
    if let Some(folder) = args.folder {
        let _ = set_or_get_daily_folder(backend, Some(folder)).await?;
    }
    let parsed_date = match args.date.as_deref() {
        Some(raw) => Some(rain_core::parse_daily_date(raw).map_err(|e| e.to_string())?),
        None => None,
    };
    let (page, created) = match backend {
        Backend::Remote(c) => {
            let canonical = parsed_date.map(|d| d.format("%Y-%m-%d").to_string());
            let resp = c
                .open_or_create_daily_note(canonical.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            (resp.page, resp.created)
        }
        Backend::Local(v) => {
            let date = parsed_date.unwrap_or_else(|| chrono::Local::now().date_naive());
            v.open_or_create_daily_note(date)
                .map_err(|e| e.to_string())?
        }
    };
    if json_out {
        emit_json_ok(&json!({ "page": page, "created": created }));
    } else {
        let verb = if created { "Created" } else { "Opened" };
        println!("{verb} {} ({})", page.path, page.title);
    }
    Ok(())
}

async fn set_or_get_daily_folder(
    backend: &mut Backend,
    folder: Option<String>,
) -> Result<DailyNotesPreferences, String> {
    match folder {
        Some(raw) => {
            let normalized = DailyNotesPreferences { folder: raw }
                .normalized()
                .map_err(|e| e.to_string())?;
            match backend {
                Backend::Remote(c) => c
                    .update_daily_preferences(&normalized.folder)
                    .await
                    .map_err(|e| e.to_string()),
                Backend::Local(v) => {
                    v.save_daily_preferences(&normalized)
                        .map_err(|e| e.to_string())?;
                    Ok(normalized)
                }
            }
        }
        None => match backend {
            Backend::Remote(c) => c.daily_preferences().await.map_err(|e| e.to_string()),
            Backend::Local(v) => Ok(v.load_daily_preferences()),
        },
    }
}

fn daily_folder_label(folder: &str) -> &str {
    if folder.is_empty() {
        "(vault root)"
    } else {
        folder
    }
}

async fn handle_template_cmd(
    backend: &mut Backend,
    cmd: TemplateCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        TemplateCmd::List => {
            let (templates, preferences) = match backend {
                Backend::Remote(c) => {
                    let bundle = c.list_templates().await.map_err(|e| e.to_string())?;
                    (bundle.templates, bundle.preferences)
                }
                Backend::Local(v) => (
                    v.list_templates().map_err(|e| e.to_string())?,
                    v.load_template_preferences(),
                ),
            };
            if json_out {
                emit_json_ok(&json!({
                    "templates": templates,
                    "preferences": preferences,
                }));
            } else if templates.is_empty() {
                println!(
                    "No templates found in {}.",
                    template_folder_label(&preferences.folder)
                );
            } else {
                for t in templates {
                    println!("{}  ({})  {}", t.path, t.name, t.title);
                }
            }
            Ok(())
        }
        TemplateCmd::Apply {
            template,
            dest,
            title,
        } => {
            let template_path = resolve_template_path(backend, &template).await?;
            let dest_path = PagePath::normalize_with_extension(&dest).map_err(|e| e.to_string())?;
            let page = match backend {
                Backend::Remote(c) => c
                    .create_page_from_template(&dest_path, &template_path, title.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .create_page_from_template(dest_path, &template_path, title, None)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Created {} ({})", page.path, page.title);
            }
            Ok(())
        }
        TemplateCmd::Config {
            folder,
            daily,
            event,
        } => {
            let changing = folder.is_some() || daily.is_some() || event.is_some();
            let current = match backend {
                Backend::Remote(c) => {
                    c.list_templates()
                        .await
                        .map_err(|e| e.to_string())?
                        .preferences
                }
                Backend::Local(v) => v.load_template_preferences(),
            };
            let prefs = if changing {
                let mut next = current;
                if let Some(raw) = folder {
                    next.folder = if raw.trim().eq_ignore_ascii_case("none") {
                        String::new()
                    } else {
                        raw
                    };
                }
                if let Some(raw) = daily {
                    next.daily_template = parse_optional_template_arg(&raw);
                }
                if let Some(raw) = event {
                    next.event_template = parse_optional_template_arg(&raw);
                }
                let normalized = next.normalized().map_err(|e| e.to_string())?;
                match backend {
                    Backend::Remote(c) => c
                        .update_template_preferences(&normalized)
                        .await
                        .map_err(|e| e.to_string())?,
                    Backend::Local(v) => {
                        v.save_template_preferences(&normalized)
                            .map_err(|e| e.to_string())?;
                        normalized
                    }
                }
            } else {
                current
            };
            if json_out {
                emit_json_ok(&prefs);
            } else {
                println!("Templates folder: {}", template_folder_label(&prefs.folder));
                println!(
                    "Daily template:   {}",
                    optional_template_label(prefs.daily_template.as_deref())
                );
                println!(
                    "Event template:   {}",
                    optional_template_label(prefs.event_template.as_deref())
                );
            }
            Ok(())
        }
    }
}

fn parse_optional_template_arg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn template_folder_label(folder: &str) -> &str {
    if folder.is_empty() {
        "(disabled)"
    } else {
        folder
    }
}

fn optional_template_label(template: Option<&str>) -> &str {
    template.unwrap_or("(none)")
}

async fn resolve_template_path(backend: &Backend, raw: &str) -> Result<PagePath, String> {
    let templates = match backend {
        Backend::Remote(c) => {
            c.list_templates()
                .await
                .map_err(|e| e.to_string())?
                .templates
        }
        Backend::Local(v) => v.list_templates().map_err(|e| e.to_string())?,
    };
    let trimmed = raw.trim();
    if let Some(found) = templates.iter().find(|t| {
        t.path.as_str().eq_ignore_ascii_case(trimmed)
            || t.name.eq_ignore_ascii_case(trimmed)
            || t.path.file_stem().eq_ignore_ascii_case(trimmed)
    }) {
        return Ok(found.path.clone());
    }
    PagePath::normalize_with_extension(trimmed)
        .map_err(|e| format!("template not found: {raw} ({e})"))
}

async fn handle_cal_cmd(backend: &mut Backend, cmd: CalCmd, json_out: bool) -> Result<(), String> {
    use chrono::{Duration, Local, NaiveTime, TimeZone, Utc};
    match cmd {
        CalCmd::Status => match backend {
            Backend::Remote(c) => {
                let bundle = c.calendar_status().await.map_err(|e| e.to_string())?;
                if json_out {
                    emit_json_ok(&bundle);
                } else {
                    println!(
                        "Permission: {:?} | Calendars: {} | Events: {} | Last sync: {}",
                        bundle.status.permission,
                        bundle.status.calendar_count,
                        bundle.status.event_count,
                        bundle.status.last_synced_at.as_deref().unwrap_or("never")
                    );
                }
                Ok(())
            }
            Backend::Local(v) => {
                let prefs = v.load_calendar_preferences();
                let cals = v.list_calendars().map_err(|e| e.to_string())?;
                let evs = v
                    .list_calendar_events(None, None, true)
                    .map_err(|e| e.to_string())?;
                if json_out {
                    emit_json_ok(&json!({
                        "permission": "unknown",
                        "calendar_count": cals.len(),
                        "event_count": evs.len(),
                        "preferences": prefs,
                    }));
                } else {
                    println!(
                        "Offline cache | Calendars: {} | Events: {} | Events folder: {}",
                        cals.len(),
                        evs.len(),
                        prefs.events_folder
                    );
                }
                Ok(())
            }
        },
        CalCmd::Sources => {
            let calendars = match backend {
                Backend::Remote(c) => c.list_calendars().await.map_err(|e| e.to_string())?,
                Backend::Local(v) => v.list_calendars().map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "calendars": calendars }));
            } else if calendars.is_empty() {
                println!("No calendars cached. Start Rain or run `rain cal sync`.");
            } else {
                for cal in calendars {
                    let flag = if cal.enabled { "on" } else { "off" };
                    println!("[{flag}] {} ({}) — {}", cal.title, cal.account, cal.id);
                }
            }
            Ok(())
        }
        CalCmd::Today | CalCmd::Week => {
            let is_today = matches!(cmd, CalCmd::Today);
            let today = Local::now().date_naive();
            let start_local = Local
                .from_local_datetime(&today.and_time(NaiveTime::MIN))
                .single()
                .unwrap_or_else(Local::now);
            let end_local = start_local + Duration::days(if is_today { 1 } else { 7 });
            let from_s = start_local.with_timezone(&Utc).to_rfc3339();
            let to_s = end_local.with_timezone(&Utc).to_rfc3339();

            let events = match backend {
                Backend::Remote(c) => {
                    c.list_calendar_events(Some(&from_s), Some(&to_s), false)
                        .await
                        .map_err(|e| e.to_string())?
                        .events
                }
                Backend::Local(v) => v
                    .list_calendar_events(Some(&from_s), Some(&to_s), false)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&json!({ "events": events }));
            } else if events.is_empty() {
                println!("No events.");
            } else {
                for ev in events {
                    let note = ev
                        .linked_page
                        .as_ref()
                        .map(|p| format!(" [note: {p}]"))
                        .unwrap_or_default();
                    let when = if ev.all_day {
                        "all day".to_owned()
                    } else {
                        ev.start_at.clone()
                    };
                    println!(
                        "{when}  {} ({} · {}){note}\n  uid: {}",
                        ev.title, ev.calendar_title, ev.account, ev.uid
                    );
                }
            }
            Ok(())
        }
        CalCmd::Sync => match backend {
            Backend::Remote(c) => {
                let bundle = c.sync_calendar().await.map_err(|e| e.to_string())?;
                if json_out {
                    emit_json_ok(&bundle);
                } else {
                    println!(
                        "Synced {:?}: {} calendars, {} events",
                        bundle.status.permission,
                        bundle.status.calendar_count,
                        bundle.status.event_count
                    );
                }
                Ok(())
            }
            Backend::Local(_) => {
                Err("calendar sync requires a running rain-server (`rain serve`)".to_owned())
            }
        },
        CalCmd::Note { event_uid } => {
            let page = match backend {
                Backend::Remote(c) => c
                    .create_event_note(&event_uid)
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .create_or_open_event_note(&event_uid)
                    .map_err(|e| e.to_string())?,
            };
            if json_out {
                emit_json_ok(&page);
            } else {
                println!("Event note: {} (r{})", page.path, page.rev.value());
            }
            Ok(())
        }
    }
}

fn read_content_arg(inline: Option<String>, use_stdin: bool) -> Result<Option<String>, String> {
    if use_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("stdin read failed: {e}"))?;
        Ok(Some(buf))
    } else {
        Ok(inline)
    }
}
