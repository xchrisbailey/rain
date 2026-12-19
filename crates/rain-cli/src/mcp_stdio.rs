//! Stdio JSON-RPC 2.0 MCP server bridge (`rain mcp`).
//!
//! Strictly writes only protocol JSON-RPC lines to stdout; all diagnostics go to stderr.

use std::io::{self, BufRead as _, Write as _};

use rain_server::mcp::{JsonRpcRequest, handle_mcp_request};
use serde_json::{Value, json};

use crate::backend::Backend;

/// Runs the newline-delimited JSON-RPC 2.0 MCP loop on stdin/stdout.
pub async fn run_stdio_mcp(mut backend: Backend) -> Result<(), String> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                eprintln!("rain mcp stdin error: {e}");
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let raw_val: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(stdout, "{err_resp}").map_err(|io_e| io_e.to_string())?;
                stdout.flush().map_err(|io_e| io_e.to_string())?;
                continue;
            }
        };

        let out_line: Option<String> = match &mut backend {
            Backend::Remote(client) => match client.mcp_call(&raw_val).await {
                Ok(Some(resp)) => serde_json::to_string(&resp).ok(),
                Ok(None) => None,
                Err(e) => {
                    eprintln!("rain mcp proxy error: {e}");
                    raw_val.get("id").map(|id| {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32000, "message": e.to_string() }
                        })
                        .to_string()
                    })
                }
            },
            Backend::Local(vault) => {
                match serde_json::from_value::<JsonRpcRequest>(raw_val.clone()) {
                    Ok(req) => {
                        let (resp, _) = handle_mcp_request(vault, req);
                        resp.and_then(|r| serde_json::to_string(&r).ok())
                    }
                    Err(e) => raw_val.get("id").map(|id| {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32600, "message": format!("invalid request: {e}") }
                        })
                        .to_string()
                    }),
                }
            }
        };

        if let Some(json_line) = out_line {
            writeln!(stdout, "{json_line}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}
