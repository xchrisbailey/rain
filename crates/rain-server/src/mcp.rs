//! Reusable JSON-RPC 2.0 MCP handler shared by Streamable HTTP `POST /mcp`
//! and the stdio `rain mcp` bridge.

use std::fs;

use rain_core::{
    FolderPath, PagePath, PageRevision, TodoFilter, Vault, VaultEvent, parse_markdown,
    serialize_page,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Incoming JSON-RPC 2.0 request or notification.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JsonRpcRequest {
    /// Protocol version (`"2.0"`).
    #[serde(default = "default_jsonrpc")]
    pub jsonrpc: String,
    /// Request identifier (`None` for notifications).
    #[serde(default)]
    pub id: Option<Value>,
    /// Method name.
    pub method: String,
    /// Optional parameters object.
    #[serde(default)]
    pub params: Value,
}

fn default_jsonrpc() -> String {
    "2.0".to_owned()
}

/// Outgoing JSON-RPC 2.0 response.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JsonRpcResponse {
    /// Protocol version (`"2.0"`).
    pub jsonrpc: String,
    /// Matching request identifier.
    pub id: Value,
    /// Success result payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JsonRpcError {
    /// Numeric error code.
    pub code: i64,
    /// Human-readable error message.
    pub message: String,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Dispatches a single MCP JSON-RPC 2.0 request directly against `vault`.
///
/// Returns `(Option<JsonRpcResponse>, Vec<VaultEvent>)`. Notifications return `None`
/// for the response.
pub fn handle_mcp_request(
    vault: &mut Vault,
    req: JsonRpcRequest,
) -> (Option<JsonRpcResponse>, Vec<VaultEvent>) {
    let Some(id) = req.id else {
        return (None, Vec::new());
    };

    match req.method.as_str() {
        "initialize" => {
            let result = json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "rain",
                    "version": env!("CARGO_PKG_VERSION")
                }
            });
            (Some(JsonRpcResponse::ok(id, result)), Vec::new())
        }
        "ping" => (Some(JsonRpcResponse::ok(id, json!({}))), Vec::new()),
        "tools/list" => (
            Some(JsonRpcResponse::ok(id, json!({ "tools": tool_specs() }))),
            Vec::new(),
        ),
        "tools/call" => {
            let name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (result, events) = call_tool(vault, name, &args);
            (Some(JsonRpcResponse::ok(id, result)), events)
        }
        "resources/list" => {
            let result = match vault.list_pages(None) {
                Ok(pages) => {
                    let resources: Vec<Value> = pages
                        .into_iter()
                        .map(|p| {
                            json!({
                                "uri": format!("rain://page/{}", p.path),
                                "name": p.title,
                                "mimeType": "text/markdown"
                            })
                        })
                        .collect();
                    JsonRpcResponse::ok(id, json!({ "resources": resources }))
                }
                Err(e) => JsonRpcResponse::err(id, -32000, e.to_string()),
            };
            (Some(result), Vec::new())
        }
        "resources/read" => {
            let uri = req.params.get("uri").and_then(Value::as_str).unwrap_or("");
            let Some(raw_path) = uri.strip_prefix("rain://page/") else {
                return (
                    Some(JsonRpcResponse::err(
                        id,
                        -32602,
                        format!("unsupported resource URI: {uri}"),
                    )),
                    Vec::new(),
                );
            };
            let result = match PagePath::new(raw_path) {
                Ok(page_path) => {
                    let abs = vault.root().join(page_path.to_relative_path());
                    match fs::read_to_string(&abs) {
                        Ok(text) => JsonRpcResponse::ok(
                            id,
                            json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": "text/markdown",
                                    "text": text
                                }]
                            }),
                        ),
                        Err(_) => match vault.read_page_by_path(&page_path) {
                            Ok(page) => JsonRpcResponse::ok(
                                id,
                                json!({
                                    "contents": [{
                                        "uri": uri,
                                        "mimeType": "text/markdown",
                                        "text": serialize_page(&page)
                                    }]
                                }),
                            ),
                            Err(e) => JsonRpcResponse::err(id, -32002, e.to_string()),
                        },
                    }
                }
                Err(e) => JsonRpcResponse::err(id, -32602, e.to_string()),
            };
            (Some(result), Vec::new())
        }
        other => (
            Some(JsonRpcResponse::err(
                id,
                -32601,
                format!("method not found: {other}"),
            )),
            Vec::new(),
        ),
    }
}

/// Returns the static MCP tool definitions for all 18 Rain vault tools.
#[must_use]
pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "list_pages",
            "description": "List pages and spreadsheets in the Rain vault, optionally filtered by folder.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Optional vault-relative folder prefix" }
                }
            }
        }),
        json!({
            "name": "read_page",
            "description": "Read a page by vault-relative path, path without .md, or title.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Page path, stem, or title" }
                },
                "required": ["target"]
            }
        }),
        json!({
            "name": "create_page",
            "description": "Create a new Markdown page in the vault.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "write_page",
            "description": "Overwrite a page's Markdown content with optional optimistic base_rev.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "markdown": { "type": "string" },
                    "base_rev": { "type": "integer" }
                },
                "required": ["path", "markdown"]
            }
        }),
        json!({
            "name": "append_blocks",
            "description": "Append Markdown blocks to an existing page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "markdown": { "type": "string" },
                    "base_rev": { "type": "integer" }
                },
                "required": ["path", "markdown"]
            }
        }),
        json!({
            "name": "search_pages",
            "description": "Full-text search across the vault using SQLite FTS5.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "list_todos",
            "description": "List todos across the vault.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "enum": ["open", "done", "all"] },
                    "page": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "add_todo",
            "description": "Add a todo item (defaults to Inbox).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "page": { "type": "string" }
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "toggle_todo",
            "description": "Toggle or set a todo checkbox by page path and block index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "page": { "type": "string" },
                    "block_index": { "type": "integer" },
                    "checked": { "type": "boolean" },
                    "base_rev": { "type": "integer" }
                },
                "required": ["page", "block_index"]
            }
        }),
        json!({
            "name": "get_backlinks",
            "description": "Get incoming backlinks and outgoing wikilinks for a page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" }
                },
                "required": ["target"]
            }
        }),
        json!({
            "name": "list_folders",
            "description": "List all folders in the vault (including empty folders) with icon/color metadata.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "create_folder",
            "description": "Create a vault folder with optional icon and color metadata.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "icon": { "type": "string" },
                    "color": { "type": "string" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "update_folder_meta",
            "description": "Update optional icon/color metadata for an existing folder.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "icon": { "type": "string" },
                    "color": { "type": "string" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "rename_folder",
            "description": "Rename or move a folder and optionally rewrite incoming wikilinks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "update_links": { "type": "boolean" }
                },
                "required": ["from", "to"]
            }
        }),
        json!({
            "name": "delete_folder",
            "description": "Delete a folder, moving contained Pages and Spreadsheets to .rain/trash/ by default.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "permanent": { "type": "boolean" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "list_calendars",
            "description": "List cached calendars (iCloud, Gmail, etc.) and whether each is enabled.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "list_calendar_events",
            "description": "List cached calendar events optionally bounded by RFC 3339 from/to timestamps.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "include_disabled": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "create_event_note",
            "description": "Open or idempotently create a Markdown event note linked to a calendar event UID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "event_uid": { "type": "string" }
                },
                "required": ["event_uid"]
            }
        }),
    ]
}

fn call_tool(vault: &mut Vault, name: &str, args: &Value) -> (Value, Vec<VaultEvent>) {
    let mut events = Vec::new();
    let res: Result<Value, String> = (|| match name {
        "list_pages" => {
            let folder = args.get("folder").and_then(Value::as_str);
            let pages = vault.list_pages(folder).map_err(|e| e.to_string())?;
            let spreadsheets = vault
                .list_spreadsheets_in(folder)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "pages": pages, "spreadsheets": spreadsheets }))
        }
        "read_page" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or("missing 'target'")?;
            let page = vault.read_page(target).map_err(|e| e.to_string())?;
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "create_page" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = PagePath::normalize_with_extension(raw_path).map_err(|e| e.to_string())?;
            let title = args.get("title").and_then(Value::as_str).map(str::to_owned);
            let body = args.get("body").and_then(Value::as_str).map(str::to_owned);
            let page = vault
                .create_page(path.clone(), title, body)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageCreated {
                path,
                rev: page.rev,
            });
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "write_page" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = PagePath::normalize_with_extension(raw_path).map_err(|e| e.to_string())?;
            let markdown = args
                .get("markdown")
                .and_then(Value::as_str)
                .ok_or("missing 'markdown'")?;
            let base_rev = args
                .get("base_rev")
                .and_then(Value::as_u64)
                .map(PageRevision::new);
            let page = vault
                .write_raw_markdown(&path, markdown, base_rev)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageUpdated {
                path,
                rev: page.rev,
            });
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "append_blocks" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = PagePath::normalize_with_extension(raw_path).map_err(|e| e.to_string())?;
            let markdown = args
                .get("markdown")
                .and_then(Value::as_str)
                .ok_or("missing 'markdown'")?;
            let base_rev = args
                .get("base_rev")
                .and_then(Value::as_u64)
                .map(PageRevision::new);
            let parsed = parse_markdown(path.clone(), PageRevision::new(1), markdown);
            let page = vault
                .append_blocks(&path, parsed.blocks, base_rev)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageUpdated {
                path,
                rev: page.rev,
            });
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "search_pages" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("missing 'query'")?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let hits = vault.search(query, limit).map_err(|e| e.to_string())?;
            Ok(json!({ "hits": hits }))
        }
        "list_todos" => {
            let filter = match args.get("filter").and_then(Value::as_str) {
                Some("done") => TodoFilter::Done,
                Some("all") => TodoFilter::All,
                _ => TodoFilter::Open,
            };
            let page = match args.get("page").and_then(Value::as_str) {
                Some(p) => Some(PagePath::normalize_with_extension(p).map_err(|e| e.to_string())?),
                None => None,
            };
            let todos = vault
                .list_todos(filter, page.as_ref())
                .map_err(|e| e.to_string())?;
            Ok(json!({ "todos": todos }))
        }
        "add_todo" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or("missing 'text'")?
                .to_owned();
            let page = match args.get("page").and_then(Value::as_str) {
                Some(p) => Some(PagePath::normalize_with_extension(p).map_err(|e| e.to_string())?),
                None => None,
            };
            let (updated, block_index) = vault.add_todo(text, page).map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageUpdated {
                path: updated.path.clone(),
                rev: updated.rev,
            });
            Ok(json!({ "page": updated, "block_index": block_index }))
        }
        "toggle_todo" => {
            let raw_path = args
                .get("page")
                .and_then(Value::as_str)
                .ok_or("missing 'page'")?;
            let path = PagePath::normalize_with_extension(raw_path).map_err(|e| e.to_string())?;
            let block_index = args
                .get("block_index")
                .and_then(Value::as_u64)
                .ok_or("missing 'block_index'")? as usize;
            let checked = args.get("checked").and_then(Value::as_bool);
            let base_rev = args
                .get("base_rev")
                .and_then(Value::as_u64)
                .map(PageRevision::new);
            let page = vault
                .toggle_todo(&path, block_index, checked, base_rev)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageUpdated {
                path,
                rev: page.rev,
            });
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "get_backlinks" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or("missing 'target'")?;
            let resolved = vault
                .resolve_link(target)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("page not found: {target}"))?;
            let backlinks = vault.backlinks_to(&resolved).map_err(|e| e.to_string())?;
            let outgoing = match &resolved {
                rain_core::VaultItemPath::Page(path) => {
                    vault.outgoing_links(path).map_err(|e| e.to_string())?
                }
                rain_core::VaultItemPath::Spreadsheet(_) => Vec::new(),
            };
            Ok(json!({ "backlinks": backlinks, "outgoing": outgoing }))
        }
        "list_folders" => {
            let folders = vault.list_folders().map_err(|e| e.to_string())?;
            Ok(json!({ "folders": folders }))
        }
        "create_folder" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = FolderPath::new(raw_path).map_err(|e| e.to_string())?;
            let icon = args.get("icon").and_then(Value::as_str).map(str::to_owned);
            let color = args.get("color").and_then(Value::as_str).map(str::to_owned);
            let summary = vault
                .create_folder(path, icon, color)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::FoldersChanged);
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "update_folder_meta" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = FolderPath::new(raw_path).map_err(|e| e.to_string())?;
            let icon = args.get("icon").and_then(Value::as_str).map(str::to_owned);
            let color = args.get("color").and_then(Value::as_str).map(str::to_owned);
            let summary = vault
                .update_folder_meta(&path, icon, color)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::FoldersChanged);
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "rename_folder" => {
            let from_raw = args
                .get("from")
                .and_then(Value::as_str)
                .ok_or("missing 'from'")?;
            let to_raw = args
                .get("to")
                .and_then(Value::as_str)
                .ok_or("missing 'to'")?;
            let from = FolderPath::new(from_raw).map_err(|e| e.to_string())?;
            let to = FolderPath::new(to_raw).map_err(|e| e.to_string())?;
            let update_links = args
                .get("update_links")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let summary = vault
                .rename_folder(&from, &to, update_links)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::VaultRescanned);
            events.push(VaultEvent::FoldersChanged);
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "delete_folder" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = FolderPath::new(raw_path).map_err(|e| e.to_string())?;
            let permanent = args
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            vault
                .delete_folder(&path, permanent)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::VaultRescanned);
            events.push(VaultEvent::FoldersChanged);
            Ok(json!({ "deleted": path }))
        }
        "list_calendars" => {
            let calendars = vault.list_calendars().map_err(|e| e.to_string())?;
            Ok(json!({ "calendars": calendars }))
        }
        "list_calendar_events" => {
            let from = args.get("from").and_then(Value::as_str);
            let to = args.get("to").and_then(Value::as_str);
            let include_disabled = args
                .get("include_disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let evs = vault
                .list_calendar_events(from, to, include_disabled)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "events": evs }))
        }
        "create_event_note" => {
            let event_uid = args
                .get("event_uid")
                .and_then(Value::as_str)
                .ok_or("missing 'event_uid'")?;
            let page = vault
                .create_or_open_event_note(event_uid)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageCreated {
                path: page.path.clone(),
                rev: page.rev,
            });
            events.push(VaultEvent::CalendarChanged);
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown tool: {other}")),
    })();

    match res {
        Ok(val) => (
            json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned())
                }],
                "isError": false
            }),
            events,
        ),
        Err(msg) => (
            json!({
                "content": [{
                    "type": "text",
                    "text": msg
                }],
                "isError": true
            }),
            events,
        ),
    }
}
