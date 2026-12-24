//! Single `rain` CLI binary: human/`--json` commands, `rain serve`, `rain pair`,
//! `rain devices`, and stdio `rain mcp` bridge.

mod backend;
mod cli;
mod mcp_stdio;
mod output;

use std::collections::HashMap;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use clap::Parser as _;
use rain_core::{
    CellAssignment, CellAssignments, CellRange, CellRef, ClearCell, ClearTargets, EditBatch,
    EditOp, EditSpreadsheetResponse, FolderPath, ImportFormat, ImportNotice, ImportOptions,
    ImportReport, MAX_READ_CELLS, NoticeKind, PagePath, SpreadsheetPath, SpreadsheetRevision,
    TodoFilter, VaultError, free_import_target, plan_import_file_with_options, serialize_page,
};
use rain_server::auth::DeviceStore;
use rain_server::pairing::detect_tailscale_host;
use rain_server::{RainServer, ServerConfig};
use serde_json::{Value, json};

use crate::backend::{
    Backend, require_remote_client, resolve_backend, resolve_vault_dir, try_remote_client,
};
use crate::cli::{
    CalCmd, Cli, Command, DevicesCmd, FolderCmd, PageCmd, SheetCmd, SheetReadView, TodoCmd,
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
            ExitCode::FAILURE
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
            other => {
                let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
                handle_sheet_cmd(&mut backend, other, json_out).await
            }
        },
        Command::Todo { cmd } => {
            let mut backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            handle_todo_cmd(&mut backend, cmd, json_out).await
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
        Command::Mcp => {
            let backend = resolve_backend(vault_flag, server_flag, token_flag).await?;
            mcp_stdio::run_stdio_mcp(backend).await
        }
    }
}

fn human_notice_label(kind: NoticeKind) -> &'static str {
    match kind {
        NoticeKind::Chart => "charts",
        NoticeKind::Image => "images and drawings",
        NoticeKind::Comment => "comments",
        NoticeKind::DataValidation => "data validation",
        NoticeKind::ConditionalFormatting => "conditional formatting",
        NoticeKind::PivotTable => "pivot tables",
        NoticeKind::Macro => "macros",
        NoticeKind::ExternalLink => "external workbook links",
        NoticeKind::Hyperlink => "cell hyperlinks",
        NoticeKind::Protection => "protection",
        NoticeKind::Filter => "filters",
        NoticeKind::Style => "fonts and styles",
        NoticeKind::PrintSettings => "print settings",
        NoticeKind::TableStyle => "table styles",
        NoticeKind::MergedCells => "merged cells split",
        NoticeKind::HiddenRows => "hidden rows made visible",
        NoticeKind::HiddenColumns => "hidden columns made visible",
        NoticeKind::HiddenSheet => "hidden Sheets made visible",
        NoticeKind::SplitPanes => "split panes",
        NoticeKind::Gridlines => "gridlines",
        NoticeKind::RichText => "rich text flattened",
        NoticeKind::Color => "colours mapped to named colours",
        NoticeKind::NamedRange => "named ranges turned into ranges",
        NoticeKind::TableReference => "tables turned into ranges",
        NoticeKind::ArrayFormula => "array formulas",
        NoticeKind::TimeOrDuration => "times or durations kept as numbers",
        NoticeKind::UnknownPart => "unknown package parts",
        NoticeKind::UnknownElement => "unknown elements",
        NoticeKind::UnknownAttribute => "unknown attributes",
        NoticeKind::UnknownRelationship => "unknown relationships",
        NoticeKind::UnknownExtension => "unknown extensions",
        NoticeKind::UnknownContent => "other unknown content",
    }
}

fn sample_locations(locations: &[String], limit: usize) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for location in locations {
        if seen.len() >= limit {
            break;
        }
        if !seen.contains(&location.as_str()) {
            seen.push(location);
        }
    }
    if seen.is_empty() {
        return String::new();
    }
    let more = locations.len().saturating_sub(seen.len());
    if more > 0 {
        format!(" ({}, and {more} more)", seen.join(", "))
    } else {
        format!(" ({})", seen.join(", "))
    }
}

fn grouped_notices(notices: &[ImportNotice]) -> Vec<(NoticeKind, usize, Vec<String>)> {
    let mut positions: HashMap<NoticeKind, usize> = HashMap::new();
    let mut grouped: Vec<(NoticeKind, usize, Vec<String>)> = Vec::new();
    for notice in notices {
        let index = if let Some(&index) = positions.get(&notice.kind) {
            index
        } else {
            let index = grouped.len();
            positions.insert(notice.kind, index);
            grouped.push((notice.kind, 0, Vec::new()));
            index
        };
        let group = &mut grouped[index];
        group.1 += 1;
        if group.2.len() < 3 {
            group.2.push(notice.location.clone());
        }
    }
    grouped
}

fn render_import_report(report: &ImportReport) -> String {
    let mut out = String::new();
    let format = match report.format {
        ImportFormat::Xlsx => "xlsx",
        ImportFormat::Csv => "csv",
    };
    let nothing_lost = report.changed.is_empty()
        && report.dropped.is_empty()
        && report.unknown.is_empty()
        && report.kept_values.is_empty()
        && report.result_differences.is_empty()
        && report.sheet_renames.is_empty();
    out.push_str(&format!("Import {} ({format})\n", report.source));
    if nothing_lost {
        out.push_str("Nothing was changed or dropped.\n");
    }
    if !report.kept_values.is_empty() {
        out.push_str(&format!("Kept Values: {}\n", report.kept_values.len()));
        let mut groups: Vec<(String, usize, Vec<String>)> = Vec::new();
        for kept in &report.kept_values {
            let location = format!("{}!{}", kept.sheet, kept.cell);
            if let Some(group) = groups
                .iter_mut()
                .find(|(reason, _, _)| *reason == kept.reason)
            {
                group.1 += 1;
                if group.2.len() < 3 {
                    group.2.push(location);
                }
            } else {
                groups.push((kept.reason.clone(), 1, vec![location]));
            }
        }
        for (reason, count, locations) in groups {
            out.push_str(&format!(
                "  {count} ({reason}){}\n",
                sample_locations(&locations, 3)
            ));
        }
    }
    if !report.result_differences.is_empty() {
        out.push_str(&format!(
            "Result differences: {}\n",
            report.result_differences.len()
        ));
        let mut groups: Vec<(String, usize, Vec<String>)> = Vec::new();
        for diff in &report.result_differences {
            let reason = diff
                .reason
                .clone()
                .unwrap_or_else(|| "engine result differs from Excel".to_owned());
            let location = format!("{}!{}", diff.sheet, diff.cell);
            if let Some(group) = groups.iter_mut().find(|(label, _, _)| *label == reason) {
                group.1 += 1;
                if group.2.len() < 3 {
                    group.2.push(location);
                }
            } else {
                groups.push((reason, 1, vec![location]));
            }
        }
        for (reason, count, locations) in groups {
            out.push_str(&format!(
                "  {count} ({reason}){}\n",
                sample_locations(&locations, 3)
            ));
        }
    }
    if !report.sheet_renames.is_empty() {
        let names: Vec<String> = report
            .sheet_renames
            .iter()
            .map(|rename| format!("{} -> {}", rename.from, rename.to))
            .collect();
        out.push_str(&format!(
            "Renamed Sheets: {}{}\n",
            report.sheet_renames.len(),
            sample_locations(&names, 3)
        ));
    }
    let major_dropped = [
        NoticeKind::Chart,
        NoticeKind::Image,
        NoticeKind::Comment,
        NoticeKind::DataValidation,
        NoticeKind::ConditionalFormatting,
        NoticeKind::PivotTable,
        NoticeKind::Macro,
        NoticeKind::ExternalLink,
        NoticeKind::Hyperlink,
        NoticeKind::Protection,
        NoticeKind::Filter,
    ];
    let dropped_groups = grouped_notices(&report.dropped);
    for kind in major_dropped {
        if let Some((_, count, locations)) = dropped_groups
            .iter()
            .find(|(group_kind, _, _)| *group_kind == kind)
        {
            out.push_str(&format!(
                "Dropped {}: {count}{}\n",
                human_notice_label(kind),
                sample_locations(locations, 3)
            ));
        }
    }
    let minor_dropped: Vec<String> = dropped_groups
        .iter()
        .filter(|(kind, _, _)| !major_dropped.contains(kind))
        .map(|(kind, count, _)| format!("{} ({count})", human_notice_label(*kind)))
        .collect();
    if !minor_dropped.is_empty() {
        out.push_str(&format!("Not kept: {}\n", minor_dropped.join(", ")));
    }
    let changed_groups = grouped_notices(&report.changed);
    if !changed_groups.is_empty() {
        let parts: Vec<String> = changed_groups
            .iter()
            .map(|(kind, count, locations)| {
                format!(
                    "{} {count}{}",
                    human_notice_label(*kind),
                    sample_locations(locations, 2)
                )
            })
            .collect();
        out.push_str(&format!("Changed: {}\n", parts.join("; ")));
    }
    if !report.unknown.is_empty() {
        let unknown_groups = grouped_notices(&report.unknown);
        let parts: Vec<String> = unknown_groups
            .iter()
            .map(|(kind, count, locations)| {
                format!(
                    "{} {count}{}",
                    human_notice_label(*kind),
                    sample_locations(locations, 2)
                )
            })
            .collect();
        out.push_str(&format!("Unknown: {}\n", parts.join("; ")));
    }
    if !report.notes.is_empty() {
        out.push_str("Notes:\n");
        for note in &report.notes {
            out.push_str(&format!("  {note}\n"));
        }
    }
    if report.truncated {
        out.push_str("  (report was truncated)\n");
    }
    out
}

fn print_import_report(report: &ImportReport) {
    print!("{}", render_import_report(report));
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
            print_import_report(&plan.report);
        }
        if !std::io::stdin().is_terminal() {
            if json_out {
                eprint!("{}", render_import_report(&plan.report));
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
        print_import_report(&plan.report);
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
                own_revs: Vec::new(),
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
        SheetCmd::Import { .. } => Err("internal error: import handled elsewhere".to_owned()),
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

async fn handle_page_cmd(
    backend: &mut Backend,
    cmd: PageCmd,
    json_out: bool,
) -> Result<(), String> {
    match cmd {
        PageCmd::List { folder } => {
            let (pages, spreadsheets) = match backend {
                Backend::Remote(c) => c
                    .list_pages_and_spreadsheets(folder.as_deref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => (
                    v.list_pages(folder.as_deref()).map_err(|e| e.to_string())?,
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
                    .list_todos(filter, page_filter.as_ref())
                    .await
                    .map_err(|e| e.to_string())?,
                Backend::Local(v) => v
                    .list_todos(filter, page_filter.as_ref())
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
