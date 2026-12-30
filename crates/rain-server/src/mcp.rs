//! Reusable JSON-RPC 2.0 MCP handler shared by Streamable HTTP `POST /mcp`
//! and the stdio `rain mcp` bridge.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use rain_core::spreadsheet::{CELL_TEXT_LIMIT, SpreadsheetErrors};
use rain_core::{
    ActivitySource, CellRange, CellRef, CellValue, CellValueType, ChangedResult,
    ConditionalFormatRule, EditBatch, EditOp, EditSpreadsheetResponse, FolderPath, MAX_READ_CELLS,
    PageExportFormat, PageExportOptions, PagePath, PageQuery, PageRevision, SavedView, SheetCell,
    SheetChart, SpreadsheetCells, SpreadsheetPath, SpreadsheetRevision, TodoFilter, Vault,
    VaultError, VaultEvent, export_page_html, export_page_pdf, parse_daily_date, parse_markdown,
    serialize_page, typed_cell_text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::spreadsheet_ops::{self, EditError, ReadError};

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
    vault.set_activity_source(ActivitySource::Mcp);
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

const AGENT_CELL_TEXT_DEFAULT: usize = 200;
const AGENT_PREVIEW_TEXT_LIMIT: usize = 120;
const AGENT_PREVIEW_ROWS: u32 = 5;
const AGENT_PREVIEW_COLUMNS: u32 = 12;
const AGENT_ERROR_LIMIT: usize = 5;
const KEPT_VALUES_NOTE: &str = "Kept Values are formulas Rain cannot calculate; they keep their last saved value and are marked kept: true.";
const READ_CELLS_DEFAULT_LIMIT: usize = 200;

fn refusal(
    kind: &str,
    message: impl Into<String>,
    next: impl Into<String>,
    fields: Value,
) -> String {
    let mut out = Map::new();
    out.insert("refused".to_owned(), Value::Bool(true));
    out.insert("kind".to_owned(), Value::String(kind.to_owned()));
    out.insert("message".to_owned(), Value::String(message.into()));
    out.insert("next".to_owned(), Value::String(next.into()));
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            out.insert(key, value);
        }
    }
    Value::Object(out).to_string()
}

fn missing_arg(field: &str, next: &str) -> String {
    refusal(
        "missing_argument",
        format!("missing required argument '{field}'"),
        next,
        json!({ "argument": field }),
    )
}

fn parse_spreadsheet_path(args: &Value) -> Result<SpreadsheetPath, String> {
    let raw = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            missing_arg(
                "path",
                "Pass a vault-relative Spreadsheet path from list_spreadsheets, for example {\"path\":\"Work/Budget.sheet\"}.",
            )
        })?;
    SpreadsheetPath::normalize_with_extension(raw).map_err(|error| {
        refusal(
            "invalid_path",
            error.to_string(),
            "Use a vault-relative path ending in .sheet, for example Work/Budget.sheet.",
            json!({ "path": raw }),
        )
    })
}

fn cut_text(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() > max_chars {
        (text.chars().take(max_chars).collect(), true)
    } else {
        (text.to_owned(), false)
    }
}

fn value_type_name(value_type: CellValueType) -> &'static str {
    match value_type {
        CellValueType::Empty => "empty",
        CellValueType::Number => "number",
        CellValueType::Text => "text",
        CellValueType::Boolean => "boolean",
        CellValueType::Date => "date",
        CellValueType::Error => "error",
    }
}

fn is_kept_cell(cell: &SheetCell, calculation_problem: bool) -> bool {
    !calculation_problem && !cell.live && !cell.calculated
}

/// Contents as an agent should read them: a cell that became empty has none,
/// rather than the apostrophe that typing an empty text would need.
fn reply_contents(contents: &CellValue, value_type: CellValueType) -> String {
    if value_type == CellValueType::Empty {
        String::new()
    } else {
        typed_cell_text(contents)
    }
}

fn agent_cell(
    cell: &SheetCell,
    max_chars: usize,
    kept: bool,
    sheet: Option<&str>,
) -> (Value, bool) {
    let mut out = Map::new();
    if let Some(sheet) = sheet {
        out.insert("sheet".to_owned(), Value::String(sheet.to_owned()));
    }
    out.insert("cell".to_owned(), Value::String(cell.cell.to_a1()));
    let (contents, cut_contents) =
        cut_text(&reply_contents(&cell.contents, cell.value_type), max_chars);
    let (displayed, cut_displayed) = cut_text(&cell.displayed, max_chars);
    out.insert("contents".to_owned(), Value::String(contents));
    out.insert("displayed".to_owned(), Value::String(displayed));
    out.insert(
        "type".to_owned(),
        Value::String(value_type_name(cell.value_type).to_owned()),
    );
    if let Some(error) = &cell.error {
        out.insert("error".to_owned(), Value::String(error.clone()));
    }
    if kept {
        out.insert("kept".to_owned(), Value::Bool(true));
    }
    if cell.spilled {
        out.insert("spilled".to_owned(), Value::Bool(true));
    }
    let cut = cut_contents || cut_displayed;
    if cut {
        out.insert("truncated".to_owned(), Value::Bool(true));
    }
    (Value::Object(out), cut)
}

fn agent_changed_cell(cell: &ChangedResult, max_chars: usize) -> (Value, bool, bool) {
    let mut out = Map::new();
    out.insert("sheet".to_owned(), Value::String(cell.sheet.clone()));
    out.insert("cell".to_owned(), Value::String(cell.cell.to_a1()));
    let (contents, cut_contents) =
        cut_text(&reply_contents(&cell.contents, cell.value_type), max_chars);
    let (displayed, cut_displayed) = cut_text(&cell.displayed, max_chars);
    out.insert("contents".to_owned(), Value::String(contents));
    out.insert("displayed".to_owned(), Value::String(displayed));
    out.insert(
        "type".to_owned(),
        Value::String(value_type_name(cell.value_type).to_owned()),
    );
    if let Some(error) = &cell.error {
        out.insert("error".to_owned(), Value::String(error.clone()));
    }
    let kept = !cell.live && !cell.calculated;
    if kept {
        out.insert("kept".to_owned(), Value::Bool(true));
    }
    if cell.spilled {
        out.insert("spilled".to_owned(), Value::Bool(true));
    }
    let cut = cut_contents || cut_displayed;
    if cut {
        out.insert("truncated".to_owned(), Value::Bool(true));
    }
    (Value::Object(out), cut, kept)
}

fn append_hint(existing: &mut Option<String>, addition: impl AsRef<str>) {
    let addition = addition.as_ref();
    if addition.is_empty() {
        return;
    }
    match existing {
        Some(text) => {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(addition);
        }
        None => *existing = Some(addition.to_owned()),
    }
}

fn damaged_refusal(vault: &Vault, path: &SpreadsheetPath, message: &str) -> String {
    let mut fields = Map::new();
    fields.insert("path".to_owned(), Value::String(path.as_str().to_owned()));
    let mut detail = message.to_owned();
    if let Ok(overview) = vault.read_spreadsheet_overview(path) {
        fields.insert("current_rev".to_owned(), json!(overview.rev.value()));
        if !detail.contains("line ")
            && let Some(problem) = &overview.problem
        {
            detail = format!("line {}: {}", problem.line, problem.message);
        }
        if let Some(problem) = overview.problem {
            fields.insert("problem".to_owned(), json!(problem));
        }
    }
    refusal(
        "damaged",
        format!("spreadsheet {path} is damaged or newer than Rain supports: {detail}"),
        "Call read_spreadsheet to read the problem line and raw file text. Rain never edits a damaged or newer file; fix it outside Rain or create a new Spreadsheet.",
        Value::Object(fields),
    )
}

fn unknown_sheet_refusal(
    vault: &Vault,
    path: &SpreadsheetPath,
    sheet: &str,
    extra: Option<String>,
) -> String {
    let (available_sheets, current_rev) =
        if let Ok(overview) = vault.read_spreadsheet_overview(path) {
            let names: Vec<String> = overview
                .sheets
                .into_iter()
                .map(|sheet| sheet.name)
                .collect();
            (names, Some(overview.rev.value()))
        } else {
            (Vec::new(), None)
        };
    let mut fields = Map::new();
    fields.insert("sheet".to_owned(), Value::String(sheet.to_owned()));
    fields.insert("available_sheets".to_owned(), json!(available_sheets));
    if let Some(rev) = current_rev {
        fields.insert("current_rev".to_owned(), json!(rev));
    }
    let message = match extra {
        Some(extra) => format!("sheet '{sheet}' not found in {path}: {extra}"),
        None => format!("sheet '{sheet}' not found in {path}"),
    };
    refusal(
        "unknown_sheet",
        message,
        "Use one of the names in available_sheets, or add a Sheet with edit_spreadsheet op add_sheet.",
        Value::Object(fields),
    )
}

fn cell_address_schema() -> Value {
    json!({
        "type": "string",
        "description": "A1 address such as A1 or B12 (1-based row; columns A..XFD, rows 1..1048576)."
    })
}

fn cell_input_schema() -> Value {
    json!({
        "oneOf": [
            { "type": "string" },
            { "type": "number" },
            { "type": "boolean" },
            { "type": "null" }
        ]
    })
}

fn color_choice_schema() -> Value {
    json!({
        "description": "Named colour: rose, amber, green, blue, violet, grey; or auto/none (and \"\" for number_format) to clear.",
        "oneOf": [
            {
                "type": "string",
                "enum": ["rose", "amber", "green", "blue", "violet", "grey", "none", "auto"]
            },
            {
                "type": "object",
                "properties": {
                    "named": {
                        "type": "string",
                        "enum": ["rose", "amber", "green", "blue", "violet", "grey"]
                    }
                },
                "required": ["named"],
                "additionalProperties": false
            }
        ]
    })
}

fn format_range_schema() -> Value {
    json!({
        "description": "Cells, whole rows, whole columns, or the whole Sheet. Short string forms: \"B2:C5\", \"A:C\", \"2:4\", \"*\" (also \"A1\" for one cell).",
        "oneOf": [
            { "type": "string", "minLength": 1 },
            {
                "type": "object",
                "properties": {
                    "kind": { "const": "cells" },
                    "range": { "type": "string", "description": "A1 range such as B2:C5." }
                },
                "required": ["kind", "range"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "kind": { "const": "columns" },
                    "from": { "type": "integer", "minimum": 1, "maximum": 16384 },
                    "to": { "type": "integer", "minimum": 1, "maximum": 16384 }
                },
                "required": ["kind", "from", "to"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "kind": { "const": "rows" },
                    "from": { "type": "integer", "minimum": 1, "maximum": 1048576 },
                    "to": { "type": "integer", "minimum": 1, "maximum": 1048576 }
                },
                "required": ["kind", "from", "to"],
                "additionalProperties": false
            }
        ]
    })
}

fn cell_format_schema() -> Value {
    json!({
        "type": "object",
        "description": "Attributes to set; omit a field to leave its earlier value alone. false turns a boolean attribute off; align auto, text auto, fill none and number_format \"\" clear.",
        "properties": {
            "bold": { "type": "boolean" },
            "italic": { "type": "boolean" },
            "underline": { "type": "boolean" },
            "strike": { "type": "boolean" },
            "align": {
                "type": "string",
                "enum": ["auto", "left", "center", "right"],
                "description": "Horizontal alignment; auto clears it."
            },
            "text": color_choice_schema(),
            "fill": color_choice_schema(),
            "number_format": {
                "type": "string",
                "description": "Spreadsheet number format such as \"$#,##0.00\", \"0.0%\" or \"yyyy-mm-dd\"; empty string clears to General."
            }
        },
        "additionalProperties": false
    })
}

fn schema_type_matches(schema: &Value, value: &Value) -> bool {
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        _ => true,
    }
}

/// Checks every object in a value against the documented MCP schema, refusing
/// unknown fields at every level by name.
fn validate_documented_fields(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        if let Some(object) = value.as_object() {
            for tag in ["op", "kind"] {
                if let Some(actual) = object.get(tag).and_then(Value::as_str) {
                    let pointer = format!("/properties/{tag}/const");
                    if let Some(branch) = branches.iter().find(|branch| {
                        branch.pointer(&pointer).and_then(Value::as_str) == Some(actual)
                    }) {
                        return validate_documented_fields(value, branch, path);
                    }
                }
            }
        }
        let mut last_error = None;
        let mut unknown_error = None;
        for branch in branches {
            match validate_documented_fields(value, branch, path) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if error.contains("unknown field") && unknown_error.is_none() {
                        unknown_error = Some(error.clone());
                    }
                    if last_error.is_none() {
                        last_error = Some(error);
                    }
                }
            }
        }
        return Err(unknown_error
            .or(last_error)
            .unwrap_or_else(|| format!("invalid value at {path}")));
    }
    if !schema_type_matches(schema, value) {
        return Err(format!(
            "expected {} at {path}",
            schema
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("value")
        ));
    }
    if let Some(expected) = schema.get("const")
        && value != expected
    {
        return Err(format!("expected {expected} at {path}"));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array)
        && !options.contains(value)
    {
        return Err(format!("value at {path} is not documented"));
    }
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Value::as_object);
        for (key, child) in object {
            if let Some(property) = properties.and_then(|map| map.get(key)) {
                validate_documented_fields(child, property, &format!("{path}.{key}"))?;
            } else {
                match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        return Err(format!("unknown field '{key}' at {path}"));
                    }
                    Some(additional @ Value::Object(_)) => {
                        validate_documented_fields(child, additional, &format!("{path}.{key}"))?;
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(array) = value.as_array()
        && let Some(items) = schema.get("items")
    {
        for (index, item) in array.iter().enumerate() {
            validate_documented_fields(item, items, &format!("{path}[{index}]"))?;
        }
    }
    Ok(())
}

fn documented_edit_op_names() -> Vec<String> {
    edit_ops_schema()
        .pointer("/items/oneOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|branch| {
            branch
                .pointer("/properties/op/const")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

fn edit_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": { "type": "string", "description": "Vault-relative Spreadsheet path; .sheet is appended if omitted." },
            "base_rev": { "type": "integer", "minimum": 1, "description": "Revision you last read (from read_spreadsheet, read_cells or the previous edit_spreadsheet reply). Required so a stale edit is refused with current_rev and changed cells instead of overwriting newer changes." },
            "ops": edit_ops_schema(),
            "allow_changed_results": { "type": "boolean", "default": false, "description": "Accept positional-formula (INDEX, OFFSET) result changes after a refusal that lists old and new results; false refuses the batch by default." },
            "include_reverse": { "type": "boolean", "default": false, "description": "Include the reverse Edit Batch in the reply (default false: it can be huge, such as every cell in deleted rows or cleared ranges)." }
        },
        "required": ["path", "base_rev", "ops"],
        "additionalProperties": false,
        "examples": [
            {
                "path": "Work/Budget.sheet",
                "base_rev": 1,
                "ops": [
                    { "op": "set_cells", "sheet": "Budget", "cells": { "A1": "Rent", "B1": 1200, "C1": "=B1*12" } },
                    { "op": "format", "sheet": "Budget", "range": "A1:C1", "format": { "bold": true, "fill": "blue" } }
                ]
            },
            {
                "path": "Work/Budget.sheet",
                "base_rev": 1,
                "ops": [
                    { "op": "fill", "sheet": "Budget", "source": "B1", "target": "B2:B5" }
                ]
            }
        ]
    })
}

fn edit_ops_schema() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "description": "Ordered operations applied atomically: all apply or none. Any unknown Sheet refuses the batch with available_sheets. At most 10,000 cells may be set or cleared per batch.",
        "items": {
            "oneOf": [
                {
                    "type": "object",
                    "description": "Set cells in one Sheet. String values are literal typed text: a leading ' forces text, = starts a formula, \"\" or null clears; JSON numbers, booleans and null keep their exact meaning. Short form: {\"A1\":5,\"B1\":\"=A1*2\"}.",
                    "properties": {
                        "op": { "const": "set_cells" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "cells": {
                            "description": "Cells to set, either an object keyed by A1 address or explicit assignments.",
                            "oneOf": [
                                {
                                    "type": "object",
                                    "minProperties": 1,
                                    "description": "Cells keyed by A1 address, for example {\"A1\":5,\"B1\":\"=A1*2\"}.",
                                    "additionalProperties": cell_input_schema()
                                },
                                {
                                    "type": "array",
                                    "minItems": 1,
                                    "description": "Explicit cell assignments (also used by reversing batches).",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "cell": cell_address_schema(),
                                            "value": cell_input_schema(),
                                            "kept": { "type": "string", "description": "Kept formula restored by a reversing batch; omit for normal edits." }
                                        },
                                        "required": ["cell", "value"],
                                        "additionalProperties": false
                                    }
                                }
                            ]
                        }
                    },
                    "required": ["op", "sheet", "cells"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Clear cells in one Sheet, removing their stored contents. Short form: cells as [\"A1\",\"B2\"].",
                    "properties": {
                        "op": { "const": "clear_cells" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "cells": {
                            "description": "Cell addresses or targets to clear.",
                            "oneOf": [
                                {
                                    "type": "array",
                                    "minItems": 1,
                                    "items": cell_address_schema(),
                                    "description": "Cell addresses to clear, for example [\"A1\",\"B2\"]."
                                },
                                {
                                    "type": "array",
                                    "minItems": 1,
                                    "description": "Explicit clear targets (also used by reversing batches).",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "cell": cell_address_schema(),
                                            "kept": { "type": "string", "description": "Kept formula restored by a reversing batch." }
                                        },
                                        "required": ["cell"],
                                        "additionalProperties": false
                                    }
                                }
                            ]
                        }
                    },
                    "required": ["op", "sheet", "cells"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Insert rows into one Sheet before 1-based row; formulas follow the move.",
                    "properties": {
                        "op": { "const": "insert_rows" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "row": { "type": "integer", "minimum": 1, "maximum": 1048576, "description": "1-based first row of the inserted range." },
                        "count": { "type": "integer", "minimum": 1, "maximum": 1048576, "description": "Number of rows to insert." }
                    },
                    "required": ["op", "sheet", "row", "count"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Delete rows from one Sheet starting at 1-based row; formulas follow the move.",
                    "properties": {
                        "op": { "const": "delete_rows" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "row": { "type": "integer", "minimum": 1, "maximum": 1048576, "description": "1-based first row to delete." },
                        "count": { "type": "integer", "minimum": 1, "maximum": 1048576, "description": "Number of rows to delete." }
                    },
                    "required": ["op", "sheet", "row", "count"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Insert columns into one Sheet before 1-based column; formulas follow the move.",
                    "properties": {
                        "op": { "const": "insert_columns" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "column": { "type": "integer", "minimum": 1, "maximum": 16384, "description": "1-based first column of the inserted range." },
                        "count": { "type": "integer", "minimum": 1, "maximum": 16384, "description": "Number of columns to insert." }
                    },
                    "required": ["op", "sheet", "column", "count"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Delete columns from one Sheet starting at 1-based column; formulas follow the move.",
                    "properties": {
                        "op": { "const": "delete_columns" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "column": { "type": "integer", "minimum": 1, "maximum": 16384, "description": "1-based first column to delete." },
                        "count": { "type": "integer", "minimum": 1, "maximum": 16384, "description": "Number of columns to delete." }
                    },
                    "required": ["op", "sheet", "column", "count"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Add an empty Sheet, optionally at 0-based index (defaults to the end).",
                    "properties": {
                        "op": { "const": "add_sheet" },
                        "name": { "type": "string", "minLength": 1, "description": "New Sheet name (unique, no control characters)." },
                        "index": { "type": "integer", "minimum": 0, "description": "0-based tab position; omitted appends." }
                    },
                    "required": ["op", "name"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Rename a Sheet and update references to it everywhere.",
                    "properties": {
                        "op": { "const": "rename_sheet" },
                        "sheet": { "type": "string", "description": "Existing Sheet name." },
                        "name": { "type": "string", "minLength": 1, "description": "New Sheet name." }
                    },
                    "required": ["op", "sheet", "name"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Move a Sheet to 0-based position index in tab order.",
                    "properties": {
                        "op": { "const": "move_sheet" },
                        "sheet": { "type": "string", "description": "Existing Sheet name." },
                        "index": { "type": "integer", "minimum": 0, "description": "New 0-based position." }
                    },
                    "required": ["op", "sheet", "index"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Delete a Sheet; references to it elsewhere become #REF!.",
                    "properties": {
                        "op": { "const": "delete_sheet" },
                        "sheet": { "type": "string", "description": "Existing Sheet name." }
                    },
                    "required": ["op", "sheet"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Format cells, whole rows, whole columns, or the whole Sheet. Short forms: range \"B2:C5\", \"A:C\", \"2:4\", \"*\"; colours \"blue\", \"none\", \"auto\"; format {\"bold\":true,\"fill\":\"blue\",\"align\":\"right\"}.",
                    "properties": {
                        "op": { "const": "format" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "range": format_range_schema(),
                        "format": cell_format_schema()
                    },
                    "required": ["op", "sheet", "range", "format"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Set or clear column widths without touching cell contents. Short form: widths as {\"B\":90,\"D\":null}; widths are 24..2048, null restores the default.",
                    "properties": {
                        "op": { "const": "set_column_widths" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "widths": {
                            "description": "Column widths to set or clear, keyed by column letters or as explicit changes.",
                            "oneOf": [
                                {
                                    "type": "object",
                                    "minProperties": 1,
                                    "description": "Widths keyed by column letters (A..XFD), for example {\"B\":90,\"D\":null}.",
                                    "additionalProperties": {
                                        "oneOf": [
                                            { "type": "integer", "minimum": 24, "maximum": 2048 },
                                            { "type": "null" }
                                        ]
                                    }
                                },
                                {
                                    "type": "array",
                                    "minItems": 1,
                                    "description": "Explicit column width changes (also used by reversing batches).",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "column": { "type": "integer", "minimum": 1, "maximum": 16384 },
                                            "width": {
                                                "oneOf": [
                                                    { "type": "integer", "minimum": 24, "maximum": 2048 },
                                                    { "type": "null" }
                                                ]
                                            }
                                        },
                                        "required": ["column", "width"],
                                        "additionalProperties": false
                                    }
                                }
                            ]
                        }
                    },
                    "required": ["op", "sheet", "widths"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Sort a cell range by one or more columns using calculated results from the same revision. Numbers and dates come first, then text case-insensitively (accents folded and digits compared numerically), then FALSE and TRUE, then errors, with empty cells last in both directions. Stable. Formats, Kept Values and references from a moved row to its own row follow it; formulas in the range that refer to another row of the range, or a range that cuts through a spilled result, refuse the sort with a reason.",
                    "properties": {
                        "op": { "const": "sort" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "range": { "type": "string", "minLength": 1, "description": "Cell range to sort, such as A1:C10." },
                        "columns": {
                            "type": "array",
                            "minItems": 1,
                            "description": "Sort key columns in priority order, each with a 1-based column number inside the range.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "column": { "type": "integer", "minimum": 1, "maximum": 16384, "description": "1-based column number inside the range." },
                                    "direction": { "type": "string", "enum": ["asc", "desc"], "description": "asc sorts smallest first; desc reverses, keeping empty cells last." }
                                },
                                "required": ["column", "direction"],
                                "additionalProperties": false
                            }
                        },
                        "heading_row": { "type": "boolean", "default": false, "description": "Leave the first row of the range in place as a heading row." }
                    },
                    "required": ["op", "sheet", "range", "columns"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Freeze rows and columns at the top-left of one Sheet; zero unfreezes an axis.",
                    "properties": {
                        "op": { "const": "set_frozen" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "frozen": {
                            "type": "object",
                            "description": "Frozen row and column counts; 0 unfreezes an axis.",
                            "properties": {
                                "rows": { "type": "integer", "minimum": 0, "maximum": 1048576, "description": "Frozen rows from the top." },
                                "columns": { "type": "integer", "minimum": 0, "maximum": 16384, "description": "Frozen columns from the left." }
                            },
                            "required": ["rows", "columns"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["op", "sheet", "frozen"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "description": "Fill an adjacent range from a source range, continuing number, date, quarter, month, weekday and text-number series or extending formulas and formatting. Short form: source \"B2\", target \"B3:B500\". Up to 100,000 target cells; several fills in one batch share that limit.",
                    "properties": {
                        "op": { "const": "fill" },
                        "sheet": { "type": "string", "description": "Sheet name." },
                        "source": { "type": "string", "description": "Source range or cell, such as B2 or B2:B9." },
                        "target": { "type": "string", "description": "Adjacent target range, such as B3:B500 (below or right) or A1:A2 (above or left of the source)." }
                    },
                    "required": ["op", "sheet", "source", "target"],
                    "additionalProperties": false
                }
            ]
        }
    })
}

pub(crate) async fn handle_mcp_request_with_state(
    state: Arc<AppState>,
    req: JsonRpcRequest,
) -> (Option<JsonRpcResponse>, Vec<VaultEvent>) {
    let Some(id) = req.id.clone() else {
        return (None, Vec::new());
    };
    if req.method == "tools/call" {
        let name = req
            .params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let args = req
            .params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if name == "edit_spreadsheet" {
            let vault = state.vault.lock().await;
            vault.set_activity_source(ActivitySource::Mcp);
        }
        let result = match name.as_str() {
            "read_spreadsheet" => read_spreadsheet_tool_http(Arc::clone(&state), &args).await,
            "read_cells" => read_cells_tool_http(Arc::clone(&state), &args).await,
            "edit_spreadsheet" => edit_spreadsheet_tool_http(Arc::clone(&state), &args).await,
            "set_sheet_conditional_formats" => match parse_set_conditional_formats_args(&args) {
                Ok(parsed) => sheet_list_edit_tool_http(Arc::clone(&state), parsed).await,
                Err(message) => Err(message),
            },
            "set_sheet_charts" => match parse_set_sheet_charts_args(&args) {
                Ok(parsed) => sheet_list_edit_tool_http(Arc::clone(&state), parsed).await,
                Err(message) => Err(message),
            },
            _ => {
                let mut vault = state.vault.lock().await;
                vault.set_activity_source(ActivitySource::Mcp);
                let (result, events) = call_tool(&mut vault, &name, &args);
                drop(vault);
                return (Some(JsonRpcResponse::ok(id, result)), events);
            }
        };
        let wrapped = match result {
            Ok(value) => tool_result_ok(value),
            Err(message) => tool_result_err(message),
        };
        return (Some(JsonRpcResponse::ok(id, wrapped)), Vec::new());
    }
    let mut vault = state.vault.lock().await;
    handle_mcp_request(&mut vault, req)
}

/// Returns the static MCP tool definitions for all Rain vault tools.
#[must_use]
pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "list_pages",
            "description": "List pages and spreadsheets in the Rain vault, optionally filtered by folder and/or tag.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Optional vault-relative folder prefix" },
                    "tag": { "type": "string", "description": "Optional tag name (matches nested tags like work/rain)" }
                }
            }
        }),
        json!({
            "name": "list_tags",
            "description": "List all tags in the Rain vault with the number of pages carrying each tag.",
            "inputSchema": {
                "type": "object",
                "properties": {}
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
            "name": "rename_page",
            "description": "Rename or move a page and optionally rewrite incoming wikilinks.",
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
            "name": "delete_page",
            "description": "Delete a page, moving it to .rain/trash/ by default.",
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
            "name": "search_pages",
            "description": "Full-text search across Pages and Spreadsheets. Every hit has kind \"page\" or \"spreadsheet\"; page hits keep path/title/snippet/score; spreadsheet hits add sheet, cell and row, and can be passed straight to read_cells with path, sheet and range set to cell. Example arguments: {\"query\":\"Rent\",\"limit\":20}",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "list_todos",
            "description": "List todos across the vault, optionally filtered by tag.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "enum": ["open", "done", "all"] },
                    "page": { "type": "string" },
                    "tag": { "type": "string", "description": "Optional tag name (matches tagged pages or todo text)" }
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
        json!({
            "name": "open_daily_note",
            "description": "Open or idempotently create the Daily Note for a date (YYYY-MM-DD, defaults to today).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "date": { "type": "string", "description": "Optional YYYY-MM-DD date; defaults to today." }
                }
            }
        }),
        json!({
            "name": "list_spreadsheets",
            "description": "List Spreadsheets in the vault with paths, revisions, Sheet names and any damage problem, optionally in a folder. Example arguments: {\"folder\":\"Work\"}",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Optional vault-relative folder prefix." }
                },
                "additionalProperties": false,
                "examples": [{ "folder": "Work" }, {}]
            }
        }),
        json!({
            "name": "read_spreadsheet",
            "description": "Read a Spreadsheet overview before reading cells: every Sheet's used range, cell count, first rows, first few formula errors, Kept Values and the current revision needed by edit_spreadsheet. Never returns every cell; call read_cells for a range. Example arguments: {\"path\":\"Work/Budget.sheet\"}",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative Spreadsheet path; .sheet is appended if omitted." }
                },
                "required": ["path"],
                "additionalProperties": false,
                "examples": [{ "path": "Work/Budget.sheet" }]
            }
        }),
        json!({
            "name": "read_cells",
            "description": "Read non-empty cells from one Sheet as contents (formulas as text), displayed value and type or error; Kept Values are marked kept:true and spilled cells are marked spilled:true (spilled cells show their own number format, or the formula's cell format when they have none). Returns at most 2,000 cells, omits empty cells, gives next as a cursor to pass back as from unchanged, and cuts long cell text at max_chars with a hint. Example arguments: {\"path\":\"Work/Budget.sheet\",\"sheet\":\"Budget\",\"range\":\"A1:C10\"}",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative Spreadsheet path; .sheet is appended if omitted." },
                    "sheet": { "type": "string", "description": "Sheet name; defaults to the first Sheet. An unknown name is refused with available_sheets." },
                    "range": { "type": "string", "description": "A1 range such as A1:C10 or a single cell; defaults to the Sheet's used range." },
                    "from": { "type": "string", "description": "Continuation cursor: pass the next value from the previous reply unchanged." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "default": 200, "description": "Maximum non-empty cells to return (default 200, maximum 2,000)." },
                    "max_chars": { "type": "integer", "minimum": 1, "maximum": 32767, "default": 200, "description": "Maximum characters for each contents and displayed string before truncating (default 200, maximum 32,767)." }
                },
                "required": ["path"],
                "additionalProperties": false,
                "examples": [{ "path": "Work/Budget.sheet", "sheet": "Budget", "range": "A1:C10" }]
            }
        }),
        json!({
            "name": "create_spreadsheet",
            "description": "Create a new Spreadsheet with one empty Sheet; refuses an existing path. Example arguments: {\"path\":\"Work/NewBudget\",\"sheet\":\"Budget\"}",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative path for the new Spreadsheet; .sheet is appended if omitted." },
                    "sheet": { "type": "string", "description": "Name for the initial Sheet (default Sheet1)." }
                },
                "required": ["path"],
                "additionalProperties": false,
                "examples": [{ "path": "Work/NewBudget", "sheet": "Budget" }]
            }
        }),
        json!({
            "name": "edit_spreadsheet",
            "description": "Apply an Edit Batch to a Spreadsheet atomically (all operations apply or none). base_rev is required: pass the current revision from read_spreadsheet, read_cells or the previous edit_spreadsheet so an edit made from an old view is refused instead of overwriting someone else's changes; on a conflict, read again and retry with the new revision. Replies carry the new rev, changed results (at most 200, with changed_total; spilled cells show their own number format, or the formula's cell format when they have none) and new errors; the reverse batch is omitted unless include_reverse:true because it can be very large. Supports set_cells, clear_cells, format, set_column_widths, set_frozen, sort, insert_rows, delete_rows, insert_columns, delete_columns, add_sheet, rename_sheet, move_sheet, delete_sheet and fill. Example arguments: {\"path\":\"Work/Budget.sheet\",\"base_rev\":1,\"ops\":[{\"op\":\"set_cells\",\"sheet\":\"Budget\",\"cells\":{\"A1\":\"Rent\",\"B1\":1200,\"C1\":\"=B1*12\"}},{\"op\":\"format\",\"sheet\":\"Budget\",\"range\":\"A1:C1\",\"format\":{\"bold\":true,\"fill\":\"blue\"}}]}",
            "inputSchema": edit_input_schema()
        }),
        json!({
            "name": "query_pages",
            "description": "Run a structured query over vault Pages: filter by folder, tag and frontmatter property filters, project columns, sort and limit results (1..=200, default 50). Returns {\"rows\":[...]}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Optional vault-relative folder prefix." },
                    "tag": { "type": "string", "description": "Optional normalized tag filter." },
                    "filters": {
                        "type": "array",
                        "description": "Frontmatter property filters combined with AND.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "key": { "type": "string", "description": "Property key (case-insensitive)." },
                                "op": { "type": "string", "enum": ["eq", "not_eq", "contains"] },
                                "value": { "type": "string" }
                            },
                            "required": ["key", "op", "value"]
                        }
                    },
                    "columns": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Additional frontmatter property columns to project."
                    },
                    "sort_by": { "type": "string", "description": "title, updated, created, or any frontmatter property key." },
                    "sort_desc": { "type": "boolean", "description": "Sort descending when true." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }
        }),
        json!({
            "name": "set_page_property",
            "description": "Set, update or remove one custom frontmatter property on a Page while preserving YAML comments, key order and the Markdown body verbatim. Omit value or pass null to remove the key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative Page path; .md is appended if omitted." },
                    "key": { "type": "string" },
                    "value": {
                        "description": "String value to store, or null/omitted to remove the property.",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "null" }
                        ]
                    }
                },
                "required": ["path", "key"]
            }
        }),
        json!({
            "name": "get_graph",
            "description": "Get the vault-wide knowledge graph: deterministic wikilink nodes and edges, including unresolved wikilink targets.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "list_templates",
            "description": "List plain Markdown templates under the configured templates folder together with template preferences.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "apply_template",
            "description": "Create a new Page from a template, substituting template variables and preserving custom frontmatter keys with fresh id/title/created/updated.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "template": { "type": "string", "description": "Vault-relative template Page path." },
                    "path": { "type": "string", "description": "Destination Page path; .md is appended if omitted." },
                    "title": { "type": "string", "description": "Optional explicit Page title." }
                },
                "required": ["template", "path"]
            }
        }),
        json!({
            "name": "list_views",
            "description": "List saved database views from .rain/views.json. Returns {\"views\":[...]}.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "upsert_view",
            "description": "Insert or replace a saved database view by id, persisting .rain/views.json. Returns the saved view.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Stable slug or UUID (no path separators)." },
                    "name": { "type": "string" },
                    "layout": { "type": "string", "enum": ["table", "board"], "default": "table" },
                    "folder": { "type": "string" },
                    "tag": { "type": "string" },
                    "columns": { "type": "array", "items": { "type": "string" } },
                    "group_by": { "type": "string", "description": "Frontmatter property key used for Kanban columns." },
                    "sort_by": { "type": "string" },
                    "sort_desc": { "type": "boolean" }
                },
                "required": ["id", "name"]
            }
        }),
        json!({
            "name": "delete_view",
            "description": "Delete a saved view by id. Returns {\"deleted\": true|false}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "export_page",
            "description": "Export a Page as standalone HTML5 or pure-Rust PDF 1.4. With output, writes atomically and returns page/format/output/bytes; without output, html returns inline html, while pdf requires an output path.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "page": { "type": "string", "description": "Page path, stem, or title." },
                    "format": { "type": "string", "enum": ["html", "pdf"] },
                    "output": { "type": "string", "description": "Optional output file path to write." },
                    "frontmatter": { "type": "boolean", "default": false, "description": "Include a frontmatter properties table when true." }
                },
                "required": ["page", "format"]
            }
        }),
        json!({
            "name": "set_sheet_conditional_formats",
            "description": "Replace the ordered conditional formatting rules on one Sheet as an Edit Batch. base_rev is required; the reply is the EditSpreadsheetResponse including reverse for undo. Rule op is externally tagged: {\"Gt\":10}, {\"Lt\":10}, {\"Gte\":10}, {\"Lte\":10}, {\"Eq\":\"x\"}, {\"NotEq\":\"x\"}, {\"Contains\":\"x\"}, {\"Between\":{\"min\":0,\"max\":10}}, or \"NotEmpty\".",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative Spreadsheet path; .sheet is appended if omitted." },
                    "sheet": { "type": "string", "description": "Sheet name." },
                    "base_rev": { "type": "integer", "minimum": 1, "description": "Revision you last read." },
                    "rules": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "range": { "type": "string", "description": "A1 range such as A2:B4." },
                                "op": { "description": "Externally tagged comparison, for example {\"Gt\":10}." },
                                "tone": {
                                    "type": "string",
                                    "enum": ["green", "amber", "red", "blue", "violet", "accent"]
                                }
                            },
                            "required": ["range", "op", "tone"]
                        }
                    }
                },
                "required": ["path", "sheet", "base_rev", "rules"]
            }
        }),
        json!({
            "name": "set_sheet_charts",
            "description": "Replace the charts defined on one Sheet as an Edit Batch. base_rev is required; the reply is the EditSpreadsheetResponse including reverse for undo.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Vault-relative Spreadsheet path; .sheet is appended if omitted." },
                    "sheet": { "type": "string", "description": "Sheet name." },
                    "base_rev": { "type": "integer", "minimum": 1, "description": "Revision you last read." },
                    "charts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Stable identifier (ASCII letters, digits, _ or -)." },
                                "kind": { "type": "string", "enum": ["bar", "line", "pie"] },
                                "range": { "type": "string", "description": "A1 range such as A1:B6." },
                                "title": { "type": "string", "description": "Chart title; may be empty." }
                            },
                            "required": ["id", "kind", "range", "title"]
                        }
                    }
                },
                "required": ["path", "sheet", "base_rev", "charts"]
            }
        }),
    ]
}

fn bounded_arg(
    args: &Value,
    field: &str,
    default: usize,
    max: usize,
    next: &str,
) -> Result<usize, String> {
    let Some(value) = args.get(field) else {
        return Ok(default);
    };
    let limit_refusal = |message: String, value: Option<u64>| {
        let mut fields = Map::new();
        fields.insert("argument".to_owned(), Value::String(field.to_owned()));
        fields.insert("max".to_owned(), json!(max));
        if let Some(value) = value {
            fields.insert("value".to_owned(), json!(value));
        }
        refusal("limit", message, next, Value::Object(fields))
    };
    let Some(number) = value.as_u64() else {
        return Err(limit_refusal(
            format!("{field} must be an integer between 1 and {max}"),
            None,
        ));
    };
    if number == 0 || number > max as u64 {
        return Err(limit_refusal(
            format!("{field} {number} is outside 1..={max}"),
            Some(number),
        ));
    }
    usize::try_from(number).map_err(|_| {
        limit_refusal(
            format!("{field} {number} is outside 1..={max}"),
            Some(number),
        )
    })
}

fn map_read_error(vault: &Vault, path: &SpreadsheetPath, error: VaultError) -> String {
    match error {
        VaultError::NotFound(_) => refusal(
            "not_found",
            format!("Spreadsheet not found: {path}"),
            "Call list_spreadsheets to see existing Spreadsheet paths.",
            json!({ "path": path.as_str() }),
        ),
        VaultError::SpreadsheetDamaged { message, .. } => damaged_refusal(vault, path, &message),
        other => refusal(
            "invalid",
            other.to_string(),
            "Call list_spreadsheets to check the Spreadsheet path, then retry.",
            json!({ "path": path.as_str() }),
        ),
    }
}

fn list_spreadsheets_tool(vault: &mut Vault, args: &Value) -> Result<Value, String> {
    let folder = args.get("folder").and_then(Value::as_str);
    let spreadsheets = vault
        .list_spreadsheets_in(folder)
        .map_err(|error| error.to_string())?;
    Ok(json!({ "spreadsheets": spreadsheets }))
}

fn create_spreadsheet_tool(
    vault: &mut Vault,
    args: &Value,
) -> Result<(Value, Vec<VaultEvent>), String> {
    let path = parse_spreadsheet_path(args)?;
    let sheet = args
        .get("sheet")
        .or_else(|| args.get("sheet_name"))
        .and_then(Value::as_str);
    match vault.create_spreadsheet(&path, sheet) {
        Ok(created) => {
            let event = VaultEvent::SpreadsheetCreated {
                path: created.path.clone(),
                rev: created.rev,
            };
            Ok((
                json!({ "path": created.path, "rev": created.rev }),
                vec![event],
            ))
        }
        Err(VaultError::SpreadsheetAlreadyExists(existing)) => Err(refusal(
            "already_exists",
            format!("spreadsheet already exists: {existing}"),
            "Choose another path with create_spreadsheet, or read the existing Spreadsheet with read_spreadsheet.",
            json!({ "path": existing.as_str() }),
        )),
        Err(VaultError::InvalidEdit(message)) => Err(refusal(
            "invalid",
            message,
            "Fix the path or Sheet name and retry create_spreadsheet.",
            json!({ "path": path.as_str() }),
        )),
        Err(other) => Err(refusal(
            "invalid",
            other.to_string(),
            "Fix the path and retry create_spreadsheet.",
            json!({ "path": path.as_str() }),
        )),
    }
}

struct SheetReadData {
    sheet: rain_core::SheetOverview,
    preview: Option<SpreadsheetCells>,
    errors: Option<SpreadsheetErrors>,
}

fn preview_bounds(used: CellRange) -> (CellRange, bool) {
    let end_row = used
        .end
        .row
        .min(used.start.row.saturating_add(AGENT_PREVIEW_ROWS - 1));
    let end_column = used
        .end
        .column
        .min(used.start.column.saturating_add(AGENT_PREVIEW_COLUMNS - 1));
    let truncated = end_row < used.end.row || end_column < used.end.column;
    (
        CellRange {
            start: used.start,
            end: CellRef::new(end_row, end_column),
        },
        truncated,
    )
}

fn preview_cell_limit() -> usize {
    usize::try_from(AGENT_PREVIEW_ROWS * AGENT_PREVIEW_COLUMNS).unwrap_or(60)
}

fn damaged_read_spreadsheet_response(overview: &rain_core::SpreadsheetOverview) -> Value {
    json!({
        "path": overview.path,
        "rev": overview.rev,
        "sheets": [],
        "problem": overview.problem,
        "text": overview.text,
        "hint": "This Spreadsheet is damaged or from a newer Rain version and opens read-only; read_cells and edit_spreadsheet will refuse it. Fix the problem line outside Rain with a text editor, or create a new Spreadsheet."
    })
}

fn build_read_spreadsheet_response(
    path: SpreadsheetPath,
    rev: SpreadsheetRevision,
    sheets_data: Vec<SheetReadData>,
) -> Value {
    let mut sheets = Vec::new();
    let mut any_kept = false;
    let mut any_preview_truncated = false;
    let mut any_text_truncated = false;
    let mut any_calculation_problem = false;
    for data in sheets_data {
        let SheetReadData {
            sheet,
            preview,
            errors: error_cells,
        } = data;
        let mut first_rows = Vec::new();
        let mut preview_truncated = false;
        let mut preview_text_truncated = false;
        let mut preview_calculation_problem = None;
        if let Some(used) = sheet.used_range {
            let (_, truncated) = preview_bounds(used);
            preview_truncated = truncated;
            if let Some(cells) = preview {
                preview_calculation_problem = cells.calculation_problem.clone();
                let calc_failed = cells.calculation_problem.is_some();
                let mut rows: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
                for cell in &cells.cells {
                    let kept = is_kept_cell(cell, calc_failed);
                    let (value, cut) = agent_cell(cell, AGENT_PREVIEW_TEXT_LIMIT, kept, None);
                    preview_text_truncated |= cut;
                    rows.entry(cell.cell.row).or_default().push(value);
                }
                first_rows = rows
                    .into_iter()
                    .map(|(row, cells)| json!({ "row": row, "cells": cells }))
                    .collect();
            }
        }
        let mut errors = Vec::new();
        let mut errors_truncated = false;
        if let Some(found) = error_cells {
            if found.calculation_problem.is_some() && preview_calculation_problem.is_none() {
                preview_calculation_problem = found.calculation_problem.clone();
            }
            errors_truncated = found.cells.len() > AGENT_ERROR_LIMIT;
            for cell in found.cells.into_iter().take(AGENT_ERROR_LIMIT) {
                let kept = is_kept_cell(&cell, false);
                let (value, cut) = agent_cell(&cell, AGENT_PREVIEW_TEXT_LIMIT, kept, None);
                preview_text_truncated |= cut;
                errors.push(value);
            }
        }
        any_preview_truncated |= preview_truncated;
        any_text_truncated |= preview_text_truncated;
        any_calculation_problem |= preview_calculation_problem.is_some();
        if sheet.kept_values > 0 {
            any_kept = true;
        }
        let column_widths: Map<String, Value> = sheet
            .column_widths
            .iter()
            .map(|(column, width)| (rain_core::column_letters(*column), json!(width)))
            .collect();
        let kept_cells: Vec<String> = sheet
            .kept_cells
            .iter()
            .take(10)
            .map(|cell| cell.to_a1())
            .collect();
        let mut out = Map::new();
        out.insert("name".to_owned(), Value::String(sheet.name));
        out.insert("cells".to_owned(), json!(sheet.cells));
        out.insert(
            "used_range".to_owned(),
            match sheet.used_range {
                Some(range) => Value::String(range.to_string()),
                None => Value::Null,
            },
        );
        out.insert("frozen".to_owned(), json!(sheet.frozen));
        out.insert("column_widths".to_owned(), Value::Object(column_widths));
        out.insert("formats".to_owned(), json!(sheet.formats));
        out.insert("first_rows".to_owned(), json!(first_rows));
        if preview_truncated {
            out.insert("first_rows_truncated".to_owned(), Value::Bool(true));
        }
        out.insert("errors".to_owned(), json!(errors));
        if errors_truncated {
            out.insert("errors_truncated".to_owned(), Value::Bool(true));
        }
        out.insert("kept_values".to_owned(), json!(sheet.kept_values));
        if !kept_cells.is_empty() {
            out.insert("kept_cells".to_owned(), json!(kept_cells));
            if sheet.kept_cells.len() > kept_cells.len() {
                out.insert("kept_cells_truncated".to_owned(), Value::Bool(true));
            }
        }
        if let Some(problem) = &preview_calculation_problem {
            out.insert("calculation_problem".to_owned(), json!(problem));
        }
        sheets.push(Value::Object(out));
    }
    let mut result = Map::new();
    result.insert("path".to_owned(), json!(path));
    result.insert("rev".to_owned(), json!(rev));
    result.insert("sheets".to_owned(), json!(sheets));
    if any_kept {
        result.insert("kept_values_note".to_owned(), json!(KEPT_VALUES_NOTE));
    }
    let mut hint = None;
    if any_preview_truncated {
        append_hint(
            &mut hint,
            format!(
                "first_rows shows only the first {AGENT_PREVIEW_ROWS} rows and {AGENT_PREVIEW_COLUMNS} columns; call read_cells with path and sheet to read more."
            ),
        );
    }
    if any_text_truncated {
        append_hint(
            &mut hint,
            format!(
                "Some preview cell text was cut to {AGENT_PREVIEW_TEXT_LIMIT} characters; call read_cells with max_chars up to {CELL_TEXT_LIMIT} to read it in full."
            ),
        );
    }
    if any_calculation_problem {
        append_hint(
            &mut hint,
            "A Sheet could not be calculated in time; first_rows and errors show stored contents.",
        );
    }
    if let Some(hint) = hint {
        result.insert("hint".to_owned(), json!(hint));
    }
    Value::Object(result)
}

fn read_spreadsheet_tool(vault: &mut Vault, args: &Value) -> Result<Value, String> {
    let path = parse_spreadsheet_path(args)?;
    let overview = vault
        .read_spreadsheet_overview(&path)
        .map_err(|error| map_read_error(vault, &path, error))?;
    if overview.problem.is_some() {
        return Ok(damaged_read_spreadsheet_response(&overview));
    }
    let mut sheets_data = Vec::new();
    for sheet in overview.sheets {
        let sheet_name = sheet.name.clone();
        let preview = if let Some(used) = sheet.used_range {
            let (preview_range, _) = preview_bounds(used);
            vault
                .read_spreadsheet_cells(
                    &path,
                    Some(&sheet_name),
                    Some(preview_range),
                    None,
                    preview_cell_limit(),
                )
                .ok()
        } else {
            None
        };
        let errors = vault
            .read_spreadsheet_errors(&path, Some(&sheet_name), AGENT_ERROR_LIMIT + 1)
            .ok();
        sheets_data.push(SheetReadData {
            sheet,
            preview,
            errors,
        });
    }
    Ok(build_read_spreadsheet_response(
        overview.path,
        overview.rev,
        sheets_data,
    ))
}

async fn read_spreadsheet_tool_http(state: Arc<AppState>, args: &Value) -> Result<Value, String> {
    let path = parse_spreadsheet_path(args)?;
    let overview = {
        let vault = state.vault.lock().await;
        vault
            .read_spreadsheet_overview(&path)
            .map_err(|error| map_read_error(&vault, &path, error))?
    };
    if overview.problem.is_some() {
        return Ok(damaged_read_spreadsheet_response(&overview));
    }
    let mut sheets_data = Vec::new();
    for sheet in overview.sheets {
        let sheet_name = sheet.name.clone();
        let preview = if let Some(used) = sheet.used_range {
            let (preview_range, _) = preview_bounds(used);
            spreadsheet_ops::read_spreadsheet_cells(
                Arc::clone(&state),
                path.clone(),
                Some(sheet_name.clone()),
                Some(preview_range),
                None,
                preview_cell_limit(),
            )
            .await
            .ok()
        } else {
            None
        };
        let errors = spreadsheet_ops::read_spreadsheet_errors(
            Arc::clone(&state),
            path.clone(),
            Some(sheet_name),
            AGENT_ERROR_LIMIT + 1,
        )
        .await
        .ok();
        sheets_data.push(SheetReadData {
            sheet,
            preview,
            errors,
        });
    }
    Ok(build_read_spreadsheet_response(
        overview.path,
        overview.rev,
        sheets_data,
    ))
}

struct ReadCellsPlan {
    path: SpreadsheetPath,
    sheet: String,
    range: Option<CellRange>,
    from: Option<CellRef>,
    limit: usize,
    max_chars: usize,
    overview_rev: SpreadsheetRevision,
}

fn damaged_cells_refusal(
    plan: &ReadCellsPlan,
    problem: &rain_core::SpreadsheetParseError,
) -> String {
    refusal(
        "damaged",
        format!(
            "spreadsheet {} is damaged or newer than Rain supports (line {}: {}); cells cannot be read",
            plan.path, problem.line, problem.message
        ),
        "Call read_spreadsheet to read the raw file text. Rain never edits a damaged or newer file; fix the problem line outside Rain or create a new Spreadsheet.",
        json!({
            "path": plan.path.as_str(),
            "current_rev": plan.overview_rev.value(),
            "problem": problem,
        }),
    )
}

fn plan_read_cells(vault: &Vault, args: &Value) -> Result<ReadCellsPlan, String> {
    let path = parse_spreadsheet_path(args)?;
    let overview = vault
        .read_spreadsheet_overview(&path)
        .map_err(|error| map_read_error(vault, &path, error))?;
    let overview_rev = overview.rev;
    if let Some(problem) = &overview.problem {
        return Err(refusal(
            "damaged",
            format!(
                "spreadsheet {path} is damaged or newer than Rain supports (line {}: {}); cells cannot be read",
                problem.line, problem.message
            ),
            "Call read_spreadsheet to read the raw file text. Rain never edits a damaged or newer file; fix the problem line outside Rain or create a new Spreadsheet.",
            json!({
                "path": path.as_str(),
                "current_rev": overview_rev.value(),
                "problem": problem,
            }),
        ));
    }
    let sheet = match args.get("sheet").and_then(Value::as_str) {
        Some(requested) => {
            if !overview.sheets.iter().any(|sheet| sheet.name == requested) {
                return Err(unknown_sheet_refusal(vault, &path, requested, None));
            }
            requested.to_owned()
        }
        None => match overview.sheets.first() {
            Some(sheet) => sheet.name.clone(),
            None => {
                return Err(unknown_sheet_refusal(
                    vault,
                    &path,
                    "",
                    Some("the Spreadsheet has no Sheets".to_owned()),
                ));
            }
        },
    };
    let range = match args.get("range").and_then(Value::as_str) {
        Some(raw) => Some(CellRange::parse_a1(raw).map_err(|reason| {
            refusal(
                "bad_range",
                format!("invalid range '{raw}': {reason}"),
                "Use an A1 range such as A1, B2, or A1:C10; omit range to read the Sheet's used range.",
                json!({ "range": raw }),
            )
        })?),
        None => None,
    };
    let from = match args.get("from").and_then(Value::as_str) {
        Some(raw) => Some(CellRef::parse_a1(raw).map_err(|reason| {
            refusal(
                "bad_range",
                format!("invalid from cursor '{raw}': {reason}"),
                "Pass the next value from a previous read_cells reply unchanged.",
                json!({ "from": raw }),
            )
        })?),
        None => None,
    };
    let limit = bounded_arg(
        args,
        "limit",
        READ_CELLS_DEFAULT_LIMIT,
        MAX_READ_CELLS,
        "Retry read_cells with limit between 1 and 2000, and pass next as from to continue.",
    )?;
    let max_chars = bounded_arg(
        args,
        "max_chars",
        AGENT_CELL_TEXT_DEFAULT,
        CELL_TEXT_LIMIT,
        "Retry read_cells with max_chars between 1 and 32767.",
    )?;
    Ok(ReadCellsPlan {
        path,
        sheet,
        range,
        from,
        limit,
        max_chars,
        overview_rev,
    })
}

fn build_read_cells_response(plan: &ReadCellsPlan, cells: SpreadsheetCells) -> Value {
    let calc_failed = cells.calculation_problem.is_some();
    let mut returned = Vec::new();
    let mut any_kept = false;
    let mut any_truncated = false;
    for cell in &cells.cells {
        let kept = is_kept_cell(cell, calc_failed);
        any_kept |= kept;
        let (value, cut) = agent_cell(cell, plan.max_chars, kept, None);
        any_truncated |= cut;
        returned.push(value);
    }
    let mut result = Map::new();
    result.insert("path".to_owned(), json!(cells.path));
    result.insert("rev".to_owned(), json!(plan.overview_rev));
    result.insert("sheet".to_owned(), json!(cells.sheet));
    result.insert("range".to_owned(), json!(cells.range.to_string()));
    result.insert("cells".to_owned(), json!(returned));
    if let Some(next) = cells.next {
        result.insert("next".to_owned(), json!(next.to_a1()));
    }
    if any_kept {
        result.insert("kept_values_note".to_owned(), json!(KEPT_VALUES_NOTE));
    }
    if let Some(problem) = &cells.calculation_problem {
        result.insert("calculation_problem".to_owned(), json!(problem));
    }
    let mut hint = None;
    if any_truncated {
        append_hint(
            &mut hint,
            format!(
                "Cell text was cut to {} characters; call read_cells again with max_chars up to {CELL_TEXT_LIMIT} (and range=<cell> if needed) to read the full text.",
                plan.max_chars
            ),
        );
    }
    if let Some(problem) = &cells.calculation_problem {
        append_hint(
            &mut hint,
            format!("Calculation failed ({problem}); showing stored contents."),
        );
    }
    if let Some(hint) = hint {
        result.insert("hint".to_owned(), json!(hint));
    }
    Value::Object(result)
}

fn read_cells_tool(vault: &mut Vault, args: &Value) -> Result<Value, String> {
    let plan = plan_read_cells(vault, args)?;
    let cells = vault
        .read_spreadsheet_cells(
            &plan.path,
            Some(&plan.sheet),
            plan.range,
            plan.from,
            plan.limit,
        )
        .map_err(|error| match error {
            VaultError::NotFound(message) if message.contains("sheet '") => {
                unknown_sheet_refusal(vault, &plan.path, &plan.sheet, Some(message))
            }
            other => map_read_error(vault, &plan.path, other),
        })?;
    if let Some(problem) = &cells.problem {
        return Err(damaged_cells_refusal(&plan, problem));
    }
    Ok(build_read_cells_response(&plan, cells))
}

async fn read_cells_tool_http(state: Arc<AppState>, args: &Value) -> Result<Value, String> {
    let plan = {
        let vault = state.vault.lock().await;
        plan_read_cells(&vault, args)?
    };
    let cells = match spreadsheet_ops::read_spreadsheet_cells(
        Arc::clone(&state),
        plan.path.clone(),
        Some(plan.sheet.clone()),
        plan.range,
        plan.from,
        plan.limit,
    )
    .await
    {
        Ok(cells) => cells,
        Err(ReadError::Vault(VaultError::NotFound(message))) if message.contains("sheet '") => {
            let vault = state.vault.lock().await;
            return Err(unknown_sheet_refusal(
                &vault,
                &plan.path,
                &plan.sheet,
                Some(message),
            ));
        }
        Err(ReadError::Vault(error)) => {
            let vault = state.vault.lock().await;
            return Err(map_read_error(&vault, &plan.path, error));
        }
        Err(ReadError::Changing) => {
            return Err(refusal(
                "conflict",
                "Spreadsheet kept changing while calculating",
                "Retry read_cells.",
                json!({ "path": plan.path.as_str() }),
            ));
        }
        Err(ReadError::TaskFailed(message)) => {
            return Err(refusal(
                "invalid",
                message,
                "Retry read_cells.",
                json!({ "path": plan.path.as_str() }),
            ));
        }
    };
    if let Some(problem) = &cells.problem {
        return Err(damaged_cells_refusal(&plan, problem));
    }
    Ok(build_read_cells_response(&plan, cells))
}

fn sheet_not_found_name(message: &str) -> Option<&str> {
    message
        .strip_prefix("sheet '")
        .and_then(|rest| rest.strip_suffix("' not found"))
}

fn edit_error_refusal(
    vault: &Vault,
    path: &SpreadsheetPath,
    base_rev: u64,
    error: VaultError,
) -> String {
    match error {
        VaultError::SpreadsheetConflict {
            current_rev,
            cells,
            reason,
            ..
        } => {
            let total = cells.len();
            let shown: Vec<String> = cells
                .iter()
                .take(50)
                .map(|item| format!("{}!{}", item.sheet, item.cell.to_a1()))
                .collect();
            let detail = if shown.is_empty() {
                format!("Reason: {reason}.")
            } else {
                format!(
                    "Reason: {reason}. Cells in the batch affected: {}{}.",
                    shown.join(", "),
                    if total > shown.len() {
                        format!(" (first {} of {total})", shown.len())
                    } else {
                        String::new()
                    }
                )
            };
            refusal(
                "conflict",
                format!(
                    "Edit refused: the Spreadsheet changed since base_rev {base_rev} (current revision is {}). {detail}",
                    current_rev.value()
                ),
                format!(
                    "Call read_spreadsheet or read_cells to see the current values, then retry edit_spreadsheet with base_rev: {}.",
                    current_rev.value()
                ),
                json!({
                    "current_rev": current_rev.value(),
                    "base_rev": base_rev,
                    "cells": shown,
                    "cells_total": total,
                    "reason": reason,
                }),
            )
        }
        VaultError::SpreadsheetResultChange {
            message,
            changes,
            total,
            ..
        } => {
            let current_rev = vault
                .read_spreadsheet_overview(path)
                .ok()
                .map(|overview| overview.rev.value());
            let mut fields = Map::new();
            if let Some(rev) = current_rev {
                fields.insert("current_rev".to_owned(), json!(rev));
            }
            fields.insert(
                "changes".to_owned(),
                serde_json::to_value(changes).unwrap_or_else(|_| json!([])),
            );
            fields.insert("total".to_owned(), json!(total));
            refusal(
                "result_change",
                message,
                "If these new results are intended, retry the same edit with allow_changed_results: true; otherwise change the operations so those results stay the same. Nothing was changed.",
                Value::Object(fields),
            )
        }
        VaultError::SpreadsheetDamaged { message, .. } => damaged_refusal(vault, path, &message),
        VaultError::InvalidEdit(message) => {
            if let Some(sheet) = sheet_not_found_name(&message) {
                unknown_sheet_refusal(vault, path, sheet, None)
            } else if message.contains("maximum") || message.contains("exceeds") {
                refusal(
                    "limit",
                    message,
                    "Split the change into smaller operations (at most 10,000 cells per batch) and retry with the same base_rev; nothing was changed.",
                    json!({ "max_cells": rain_core::MAX_EDIT_CELLS }),
                )
            } else if message.contains("range") {
                refusal(
                    "bad_range",
                    message,
                    "Use an A1 range like B2:C5, whole columns A:C, whole rows 2:4, or * for the whole Sheet; nothing was changed.",
                    json!({ "path": path.as_str() }),
                )
            } else {
                refusal(
                    "invalid_edit",
                    message,
                    "Fix the operations to match the edit_spreadsheet schema and retry with the same base_rev; nothing was changed.",
                    json!({ "path": path.as_str() }),
                )
            }
        }
        VaultError::NotFound(_) => refusal(
            "not_found",
            format!("Spreadsheet not found: {path}"),
            "Call list_spreadsheets to see existing Spreadsheet paths.",
            json!({ "path": path.as_str() }),
        ),
        other => refusal(
            "invalid_edit",
            other.to_string(),
            "Check the arguments and retry edit_spreadsheet; nothing was changed.",
            json!({ "path": path.as_str() }),
        ),
    }
}

struct ParsedEdit {
    path: SpreadsheetPath,
    base_rev: u64,
    batch: EditBatch,
    include_reverse: bool,
}

fn parse_edit_args(args: &Value) -> Result<ParsedEdit, String> {
    let path = parse_spreadsheet_path(args)?;
    let base_rev = match args.get("base_rev").and_then(Value::as_u64) {
        Some(rev) if rev > 0 => rev,
        Some(rev) => {
            return Err(refusal(
                "missing_argument",
                format!("base_rev must be a positive revision; got {rev}"),
                "Call read_spreadsheet or read_cells to get the current revision, then retry edit_spreadsheet with it.",
                json!({ "argument": "base_rev" }),
            ));
        }
        None => {
            return Err(missing_arg(
                "base_rev",
                "base_rev is required so an edit from an old view is refused instead of overwriting newer changes. Call read_spreadsheet or read_cells for the current revision, then pass it as base_rev.",
            ));
        }
    };
    let Some(ops_value) = args.get("ops") else {
        return Err(missing_arg(
            "ops",
            "Pass an ordered list of operations, for example [{\"op\":\"set_cells\",\"sheet\":\"Sheet1\",\"cells\":{\"A1\":5}}].",
        ));
    };
    let agent_ops = documented_edit_op_names();
    if let Some(list) = ops_value.as_array() {
        for item in list {
            let Some(name) = item.get("op").and_then(Value::as_str) else {
                continue;
            };
            if name == "paste" {
                return Err(refusal(
                    "unsupported_operation",
                    "paste is only for the Rain app's clipboard; use set_cells or fill instead.",
                    "Use set_cells for values and fill for formulas or series; nothing was changed.",
                    json!({}),
                ));
            }
            if name == "restore_cells" {
                return Err(refusal(
                    "unsupported_operation",
                    "restore_cells is only for the app's undo history; use set_cells or fill instead.",
                    "Write the desired cells with set_cells, or fill formulas and series with fill; nothing was changed.",
                    json!({}),
                ));
            }
            if !agent_ops.iter().any(|allowed| allowed == name) {
                return Err(refusal(
                    "invalid_edit",
                    format!(
                        "unknown operation '{name}'; supported operations are: {}",
                        agent_ops.join(", ")
                    ),
                    "Fix the operations to match the edit_spreadsheet schema and retry with the same base_rev; nothing was changed.",
                    json!({}),
                ));
            }
        }
    }
    if let Err(message) = validate_documented_fields(args, &edit_input_schema(), "arguments") {
        return Err(refusal(
            "invalid_edit",
            message,
            "Fix the arguments to match the edit_spreadsheet schema and retry with the same base_rev; nothing was changed.",
            json!({}),
        ));
    }
    let ops: Vec<EditOp> = serde_json::from_value(ops_value.clone()).map_err(|error| {
        let message = format!("invalid Edit Batch operations: {error}");
        if message.contains("range") {
            refusal(
                "bad_range",
                message,
                "Use an A1 range like B2:C5, whole columns A:C, whole rows 2:4, or * for the whole Sheet; nothing was changed.",
                json!({}),
            )
        } else {
            refusal(
                "invalid_edit",
                message,
                "Fix the operations to match the edit_spreadsheet schema and retry with the same base_rev; nothing was changed.",
                json!({}),
            )
        }
    })?;
    let allow_changed_results = args
        .get("allow_changed_results")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_reverse = args
        .get("include_reverse")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(ParsedEdit {
        path,
        base_rev,
        batch: EditBatch {
            base_rev: SpreadsheetRevision::new(base_rev),
            ops,
            allow_changed_results,
            origin: None,
        },
        include_reverse,
    })
}

struct ParsedSheetListEdit {
    path: SpreadsheetPath,
    base_rev: u64,
    batch: EditBatch,
}

fn parse_base_rev_arg(args: &Value, next: &str) -> Result<u64, String> {
    match args.get("base_rev").and_then(Value::as_u64) {
        Some(rev) if rev > 0 => Ok(rev),
        Some(rev) => Err(refusal(
            "missing_argument",
            format!("base_rev must be a positive revision; got {rev}"),
            next,
            json!({ "argument": "base_rev" }),
        )),
        None => Err(missing_arg(
            "base_rev",
            "base_rev is required so an edit from an old view is refused instead of overwriting newer changes. Call read_spreadsheet or read_cells for the current revision, then pass it as base_rev.",
        )),
    }
}

fn parse_sheet_list_edit_args<T: serde::de::DeserializeOwned>(
    args: &Value,
    field: &str,
    next: &str,
    build_op: impl FnOnce(String, Vec<T>) -> EditOp,
) -> Result<ParsedSheetListEdit, String> {
    let path = parse_spreadsheet_path(args)?;
    let base_rev = parse_base_rev_arg(args, next)?;
    let sheet = args
        .get("sheet")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            missing_arg(
                "sheet",
                "Pass the Sheet name to update, for example {\"sheet\":\"Sheet1\"}.",
            )
        })?
        .to_owned();
    let raw = args.get(field).cloned().ok_or_else(|| {
        let next = format!("Pass a JSON array as '{field}'.");
        missing_arg(field, &next)
    })?;
    let items: Vec<T> = serde_json::from_value(raw).map_err(|error| {
        refusal(
            "invalid_edit",
            format!("invalid {field}: {error}"),
            format!("Fix '{field}' to match the tool schema and retry with the same base_rev."),
            json!({ "argument": field }),
        )
    })?;
    Ok(ParsedSheetListEdit {
        path,
        base_rev,
        batch: EditBatch {
            base_rev: SpreadsheetRevision::new(base_rev),
            ops: vec![build_op(sheet, items)],
            allow_changed_results: false,
            origin: None,
        },
    })
}

fn parse_set_conditional_formats_args(args: &Value) -> Result<ParsedSheetListEdit, String> {
    parse_sheet_list_edit_args(
        args,
        "rules",
        "Retry with a valid rules array and the current base_rev; nothing was changed.",
        |sheet, rules: Vec<ConditionalFormatRule>| EditOp::SetConditionalFormats { sheet, rules },
    )
}

fn parse_set_sheet_charts_args(args: &Value) -> Result<ParsedSheetListEdit, String> {
    parse_sheet_list_edit_args(
        args,
        "charts",
        "Retry with a valid charts array and the current base_rev; nothing was changed.",
        |sheet, charts: Vec<SheetChart>| EditOp::SetCharts { sheet, charts },
    )
}

fn sheet_list_edit_tool(
    vault: &mut Vault,
    parsed: ParsedSheetListEdit,
) -> Result<(Value, Vec<VaultEvent>), String> {
    let ParsedSheetListEdit {
        path,
        base_rev,
        batch,
    } = parsed;
    let report = vault
        .edit_spreadsheet_report(&path, &batch)
        .map_err(|error| edit_error_refusal(vault, &path, base_rev, error))?;
    let value = serde_json::to_value(&report.response).map_err(|e| e.to_string())?;
    let rev = report.response.rev;
    let changed_ranges = report.response.changed_ranges.clone();
    let events = vec![
        VaultEvent::SpreadsheetUpdated {
            path: path.clone(),
            rev,
            changed_ranges: report.touched_ranges,
            structure: report.structure.clone(),
        },
        VaultEvent::SpreadsheetUpdated {
            path,
            rev,
            changed_ranges,
            structure: report.structure,
        },
    ];
    Ok((value, events))
}

async fn sheet_list_edit_tool_http(
    state: Arc<AppState>,
    parsed: ParsedSheetListEdit,
) -> Result<Value, String> {
    let ParsedSheetListEdit {
        path,
        base_rev,
        batch,
    } = parsed;
    match spreadsheet_ops::edit_spreadsheet(Arc::clone(&state), path.clone(), Arc::new(batch)).await
    {
        Ok(response) => serde_json::to_value(&response).map_err(|e| e.to_string()),
        Err(EditError::Vault(error)) => {
            let vault = state.vault.lock().await;
            Err(edit_error_refusal(&vault, &path, base_rev, error))
        }
        Err(EditError::TaskFailed(message)) => Err(refusal(
            "invalid_edit",
            message,
            "Read the Spreadsheet again, then retry.",
            json!({ "path": path.as_str() }),
        )),
    }
}

fn parse_page_path_arg(args: &Value, field: &str, next: &str) -> Result<PagePath, String> {
    let raw = args
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| missing_arg(field, next))?;
    PagePath::normalize_with_extension(raw).map_err(|error| {
        refusal(
            "invalid_path",
            error.to_string(),
            next,
            json!({ "argument": field, "value": raw }),
        )
    })
}

fn export_page_tool(vault: &Vault, args: &Value) -> Result<Value, String> {
    let raw_page = args.get("page").and_then(Value::as_str).ok_or_else(|| {
        missing_arg(
            "page",
            "Pass a Page path, stem or title, for example {\"page\":\"Inbox.md\"}.",
        )
    })?;
    let raw_format = args.get("format").and_then(Value::as_str).ok_or_else(|| {
        missing_arg(
            "format",
            "Pass format html or pdf, for example {\"page\":\"Inbox\",\"format\":\"html\"}.",
        )
    })?;
    let format = PageExportFormat::parse(raw_format).ok_or_else(|| {
        refusal(
            "invalid_format",
            format!("unsupported export format '{raw_format}'; use html or pdf"),
            "Pass format html or pdf.",
            json!({ "format": raw_format }),
        )
    })?;
    let output = match args.get("output") {
        None | Some(Value::Null) => None,
        Some(Value::String(output)) if !output.trim().is_empty() => Some(output.clone()),
        Some(Value::String(_)) => {
            return Err(refusal(
                "invalid_path",
                "output path cannot be empty",
                "Pass a non-empty output file path, or omit output for inline html.",
                json!({ "argument": "output" }),
            ));
        }
        Some(_) => {
            return Err(refusal(
                "invalid_argument",
                "output must be a string path",
                "Pass an output file path as a string, for example /tmp/Inbox.html.",
                json!({ "argument": "output" }),
            ));
        }
    };
    let include_frontmatter = match args.get("frontmatter") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(refusal(
                "invalid_argument",
                "frontmatter must be a boolean",
                "Pass true to include a frontmatter properties table, or omit it.",
                json!({ "argument": "frontmatter" }),
            ));
        }
    };
    let page = match PagePath::normalize_with_extension(raw_page) {
        Ok(path) if vault.root().join(path.to_relative_path()).is_file() => {
            vault.read_page_by_path(&path).map_err(|error| {
                refusal(
                    "not_found",
                    error.to_string(),
                    "Check the Page path and retry.",
                    json!({ "page": raw_page }),
                )
            })?
        }
        Ok(_) => vault.read_page(raw_page).map_err(|error| {
            refusal(
                "not_found",
                error.to_string(),
                "Call list_pages to see existing Page paths.",
                json!({ "page": raw_page }),
            )
        })?,
        Err(error) => {
            return Err(refusal(
                "invalid_path",
                error.to_string(),
                "Use a vault-relative Page path, stem or title.",
                json!({ "page": raw_page }),
            ));
        }
    };
    let options = PageExportOptions {
        include_frontmatter,
    };
    let html = match format {
        PageExportFormat::Html => Some(export_page_html(&page, &options)),
        PageExportFormat::Pdf => None,
    };
    let bytes = match &html {
        Some(html) => html.as_bytes().to_vec(),
        None => export_page_pdf(&page, &options),
    };
    if let Some(output) = output {
        let dest = std::path::Path::new(&output);
        if dest.is_dir() {
            return Err(refusal(
                "invalid_path",
                format!("output path is a directory: {output}"),
                "Pass a file path for the exported document.",
                json!({ "output": output }),
            ));
        }
        if let Some(parent) = dest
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
        rain_core::atomic::write_atomic(dest, &bytes, ".rain-export", None)
            .map_err(|error| format!("cannot write {output}: {error}"))?;
        Ok(json!({
            "page": page.path,
            "format": format.as_str(),
            "output": output,
            "bytes": bytes.len()
        }))
    } else {
        match (format, html) {
            (PageExportFormat::Html, Some(html)) => Ok(json!({
                "page": page.path,
                "format": "html",
                "html": html,
                "bytes": bytes.len()
            })),
            _ => Err(refusal(
                "missing_argument",
                "output path is required for pdf export",
                "Pass \"output\":\"<path>.pdf\" to write the PDF file.",
                json!({ "argument": "output" }),
            )),
        }
    }
}

fn build_edit_tool_response(response: &EditSpreadsheetResponse, include_reverse: bool) -> Value {
    let mut changed = Vec::new();
    let mut any_truncated = false;
    let mut any_kept = false;
    for cell in &response.changed {
        let (value, cut, kept) = agent_changed_cell(cell, AGENT_CELL_TEXT_DEFAULT);
        any_truncated |= cut;
        any_kept |= kept;
        changed.push(value);
    }
    let mut out = Map::new();
    out.insert("path".to_owned(), json!(response.path));
    out.insert("rev".to_owned(), json!(response.rev));
    out.insert("calculated".to_owned(), json!(response.calculated));
    out.insert(
        "changed_results_known".to_owned(),
        json!(response.changed_results_known),
    );
    out.insert("changed".to_owned(), json!(changed));
    out.insert("changed_total".to_owned(), json!(response.changed_total));
    out.insert("new_errors".to_owned(), json!(response.new_errors));
    out.insert("changed_ranges".to_owned(), json!(response.changed_ranges));
    out.insert(
        "results_compared".to_owned(),
        json!(response.results_compared),
    );
    if let Some(problem) = &response.calculation_problem {
        out.insert("calculation_problem".to_owned(), json!(problem));
    }
    if let Some(problem) = &response.comparison_problem {
        out.insert("comparison_problem".to_owned(), json!(problem));
    }
    if let Some(structure) = &response.structure {
        out.insert("structure".to_owned(), json!(structure));
    }
    if include_reverse {
        out.insert("reverse".to_owned(), json!(response.reverse));
    }
    if any_kept {
        out.insert("kept_values_note".to_owned(), json!(KEPT_VALUES_NOTE));
    }
    let mut hint = None;
    if response.changed_total > changed.len() {
        append_hint(
            &mut hint,
            format!(
                "Showing {} of {} changed results; read the rest with read_cells using the ranges in changed_ranges.",
                changed.len(),
                response.changed_total
            ),
        );
    }
    if !response.changed_results_known {
        append_hint(
            &mut hint,
            "changed may be incomplete; read the ranges in changed_ranges to see every result that may have changed.",
        );
    }
    if any_truncated {
        append_hint(
            &mut hint,
            format!(
                "Cell text in changed was cut to {AGENT_CELL_TEXT_DEFAULT} characters; call read_cells with max_chars up to {CELL_TEXT_LIMIT} to read the full text."
            ),
        );
    }
    if let Some(hint) = hint {
        out.insert("hint".to_owned(), json!(hint));
    }
    Value::Object(out)
}

fn edit_spreadsheet_tool(
    vault: &mut Vault,
    args: &Value,
) -> Result<(Value, Vec<VaultEvent>), String> {
    let parsed = parse_edit_args(args)?;
    let report = vault
        .edit_spreadsheet_report(&parsed.path, &parsed.batch)
        .map_err(|error| edit_error_refusal(vault, &parsed.path, parsed.base_rev, error))?;
    let value = build_edit_tool_response(&report.response, parsed.include_reverse);
    let rev = report.response.rev;
    let changed_ranges = report.response.changed_ranges.clone();
    let events = vec![
        VaultEvent::SpreadsheetUpdated {
            path: parsed.path.clone(),
            rev,
            changed_ranges: report.touched_ranges,
            structure: report.structure.clone(),
        },
        VaultEvent::SpreadsheetUpdated {
            path: parsed.path,
            rev,
            changed_ranges,
            structure: report.structure,
        },
    ];
    Ok((value, events))
}

async fn edit_spreadsheet_tool_http(state: Arc<AppState>, args: &Value) -> Result<Value, String> {
    let parsed = parse_edit_args(args)?;
    let path = parsed.path;
    let base_rev = parsed.base_rev;
    let include_reverse = parsed.include_reverse;
    match spreadsheet_ops::edit_spreadsheet(
        Arc::clone(&state),
        path.clone(),
        Arc::new(parsed.batch),
    )
    .await
    {
        Ok(response) => Ok(build_edit_tool_response(&response, include_reverse)),
        Err(EditError::Vault(error)) => {
            let vault = state.vault.lock().await;
            Err(edit_error_refusal(&vault, &path, base_rev, error))
        }
        Err(EditError::TaskFailed(message)) => Err(refusal(
            "invalid_edit",
            message,
            "Read the Spreadsheet again, then retry edit_spreadsheet.",
            json!({ "path": path.as_str() }),
        )),
    }
}

fn agent_search_hits(hits: Vec<rain_core::SearchHit>) -> Vec<Value> {
    hits.into_iter()
        .map(|hit| match hit {
            rain_core::SearchHit::Page(page) => {
                let mut value = serde_json::to_value(page).unwrap_or_else(|_| json!({}));
                if let Value::Object(map) = &mut value {
                    map.insert("kind".to_owned(), Value::String("page".to_owned()));
                }
                value
            }
            rain_core::SearchHit::Spreadsheet(sheet) => {
                serde_json::to_value(sheet).unwrap_or_else(|_| json!({}))
            }
        })
        .collect()
}

fn call_tool(vault: &mut Vault, name: &str, args: &Value) -> (Value, Vec<VaultEvent>) {
    let mut events = Vec::new();
    let res: Result<Value, String> = (|| match name {
        "list_pages" => {
            let folder = args.get("folder").and_then(Value::as_str);
            let tag = args.get("tag").and_then(Value::as_str);
            let pages = vault
                .list_pages_filtered(folder, tag)
                .map_err(|e| e.to_string())?;
            let spreadsheets = vault
                .list_spreadsheets_in(folder)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "pages": pages, "spreadsheets": spreadsheets }))
        }
        "list_tags" => {
            let tags = vault.list_tags().map_err(|e| e.to_string())?;
            Ok(json!({ "tags": tags }))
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
        "rename_page" => {
            let from_raw = args
                .get("from")
                .and_then(Value::as_str)
                .ok_or("missing 'from'")?;
            let to_raw = args
                .get("to")
                .and_then(Value::as_str)
                .ok_or("missing 'to'")?;
            let from = PagePath::normalize_with_extension(from_raw).map_err(|e| e.to_string())?;
            let to = PagePath::normalize_with_extension(to_raw).map_err(|e| e.to_string())?;
            let update_links = args
                .get("update_links")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let updated_referrers = if update_links {
                let mut referrers: Vec<PagePath> = vault
                    .backlinks(&from)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|b| b.source_path)
                    .collect();
                referrers.sort();
                referrers.dedup();
                referrers
            } else {
                Vec::new()
            };
            let page = vault
                .rename_page(&from, &to, update_links, None)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageRenamed {
                from,
                to,
                rev: page.rev,
            });
            Ok(json!({ "page": page, "updated_referrers": updated_referrers }))
        }
        "delete_page" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("missing 'path'")?;
            let path = PagePath::normalize_with_extension(raw_path).map_err(|e| e.to_string())?;
            let permanent = args
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            vault
                .delete_page(&path, permanent)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageDeleted { path: path.clone() });
            if !permanent {
                events.push(VaultEvent::TrashChanged);
            }
            Ok(json!({ "deleted": path, "trashed": !permanent }))
        }
        "search_pages" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("missing 'query'")?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let hits = vault.search(query, limit).map_err(|e| e.to_string())?;
            Ok(json!({ "hits": agent_search_hits(hits) }))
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
            let tag = args.get("tag").and_then(Value::as_str);
            let todos = vault
                .list_todos_filtered(filter, page.as_ref(), tag)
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
        "open_daily_note" => {
            let date = match args.get("date") {
                None | Some(Value::Null) => chrono::Local::now().date_naive(),
                Some(Value::String(raw)) => parse_daily_date(raw).map_err(|e| e.to_string())?,
                Some(_) => return Err("'date' must be a YYYY-MM-DD string".to_owned()),
            };
            let prefs = vault
                .load_daily_preferences()
                .normalized()
                .map_err(|e| e.to_string())?;
            let folder_existed =
                prefs.folder.is_empty() || vault.root().join(&prefs.folder).is_dir();
            let (page, created) = vault
                .open_or_create_daily_note(date)
                .map_err(|e| e.to_string())?;
            if created {
                events.push(VaultEvent::PageCreated {
                    path: page.path.clone(),
                    rev: page.rev,
                });
                if !folder_existed {
                    events.push(VaultEvent::FoldersChanged);
                }
            }
            Ok(json!({ "page": page, "created": created }))
        }
        "list_spreadsheets" => list_spreadsheets_tool(vault, args),
        "read_spreadsheet" => read_spreadsheet_tool(vault, args),
        "read_cells" => read_cells_tool(vault, args),
        "create_spreadsheet" => {
            let (value, more) = create_spreadsheet_tool(vault, args)?;
            events.extend(more);
            Ok(value)
        }
        "edit_spreadsheet" => {
            let (value, more) = edit_spreadsheet_tool(vault, args)?;
            events.extend(more);
            Ok(value)
        }
        "query_pages" => {
            let query: PageQuery = serde_json::from_value(args.clone()).map_err(|error| {
                refusal(
                    "invalid_query",
                    format!("invalid Page query: {error}"),
                    "Pass documented Page query fields such as folder, tag, filters, columns, sort_by and limit.",
                    json!({}),
                )
            })?;
            let rows = vault.query_pages(&query).map_err(|e| e.to_string())?;
            Ok(json!({ "rows": rows }))
        }
        "set_page_property" => {
            let path = parse_page_path_arg(
                args,
                "path",
                "Pass a vault-relative Page path, for example {\"path\":\"Projects/Alpha\"}.",
            )?;
            let key = args.get("key").and_then(Value::as_str).ok_or_else(|| {
                missing_arg("key", "Pass the frontmatter property key to set or remove.")
            })?;
            let value = match args.get("value") {
                None | Some(Value::Null) => None,
                Some(Value::String(value)) => Some(value.clone()),
                Some(_) => {
                    return Err(refusal(
                        "invalid_value",
                        "value must be a string or null",
                        "Pass a string value, or null to remove the property.",
                        json!({ "argument": "value" }),
                    ));
                }
            };
            let page = vault
                .set_page_property(&path, key, value)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageUpdated {
                path,
                rev: page.rev,
            });
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "get_graph" => {
            let graph = vault.build_graph().map_err(|e| e.to_string())?;
            serde_json::to_value(graph).map_err(|e| e.to_string())
        }
        "list_templates" => {
            let templates = vault.list_templates().map_err(|e| e.to_string())?;
            let preferences = vault.load_template_preferences();
            Ok(json!({ "templates": templates, "preferences": preferences }))
        }
        "apply_template" => {
            let template = parse_page_path_arg(
                args,
                "template",
                "Pass a vault-relative template Page path from list_templates.",
            )?;
            let dest = parse_page_path_arg(
                args,
                "path",
                "Pass the destination vault-relative Page path, for example {\"path\":\"Meetings/Kickoff\"}.",
            )?;
            let title = args.get("title").and_then(Value::as_str).map(str::to_owned);
            let folder_existed = dest
                .folder()
                .is_none_or(|folder| vault.root().join(folder).is_dir());
            let page = vault
                .create_page_from_template(dest.clone(), &template, title, None)
                .map_err(|e| e.to_string())?;
            events.push(VaultEvent::PageCreated {
                path: dest,
                rev: page.rev,
            });
            if !folder_existed {
                events.push(VaultEvent::FoldersChanged);
            }
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        "list_views" => Ok(json!({ "views": vault.list_views() })),
        "upsert_view" => {
            let view: SavedView = serde_json::from_value(args.clone()).map_err(|error| {
                refusal(
                    "invalid_view",
                    format!("invalid Saved view: {error}"),
                    "Pass a Saved view object with id, name, layout and optional filters.",
                    json!({}),
                )
            })?;
            let saved = vault.upsert_view(view).map_err(|e| e.to_string())?;
            serde_json::to_value(saved).map_err(|e| e.to_string())
        }
        "delete_view" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| missing_arg("id", "Pass the saved view id to delete."))?;
            let deleted = vault.delete_view(id).map_err(|e| e.to_string())?;
            Ok(json!({ "deleted": deleted }))
        }
        "export_page" => export_page_tool(vault, args),
        "set_sheet_conditional_formats" => {
            let parsed = parse_set_conditional_formats_args(args)?;
            let (value, more) = sheet_list_edit_tool(vault, parsed)?;
            events.extend(more);
            Ok(value)
        }
        "set_sheet_charts" => {
            let parsed = parse_set_sheet_charts_args(args)?;
            let (value, more) = sheet_list_edit_tool(vault, parsed)?;
            events.extend(more);
            Ok(value)
        }
        other => Err(format!("unknown tool: {other}")),
    })();

    match res {
        Ok(val) => (tool_result_ok(val), events),
        Err(msg) => (tool_result_err(msg), events),
    }
}

fn tool_result_ok(value: Value) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned())
        }],
        "isError": false
    })
}

fn tool_result_err(message: String) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": message
        }],
        "isError": true
    })
}
