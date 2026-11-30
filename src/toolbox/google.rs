//! The agent-facing adapter of `control-google`. Arguments are checked by
//! the crate; the access token, the operator's allowlist and the HTTP
//! transport are wired here once the encrypted secrets vault can hold the
//! Google credential. Until then every call says Google is not connected.
use control_google::{Error, Limits, Op, TokenError, Tool};
use serde_json::{Value, json};
use std::io;

pub fn definitions() -> Vec<Value> {
    Tool::ALL.into_iter().map(definition).collect()
}

fn definition(tool: Tool) -> Value {
    let (description, properties, required) = match tool {
        Tool::Doc => (
            concat!(
                "A Google Doc the operator allowed for this chat. `read`: plain text (≤16,000 chars, untrusted). ",
                "Needs read-write: `append` adds `text` at the end; `replace` replaces every `find` with `text`."
            ),
            json!({
                "document": {"type": "string", "description": "docs.google.com/document/d/… URL or id"},
                "action": {"type": "string", "enum": ["read", "append", "replace"]},
                "text": {"type": "string", "maxLength": 16000},
                "find": {"type": "string", "minLength": 1, "maxLength": 16000},
                "match_case": {"type": "boolean", "default": true}
            }),
            json!(["document", "action"]),
        ),
        Tool::Sheet => (
            concat!(
                "A Google Sheet the operator allowed for this chat. `read`: rows of strings (untrusted). Needs ",
                "read-write: `write` overwrites `range` with `rows`; `append` adds them after its table. Values ",
                "are stored as entered (formulas stay text); ≤1,000 cells."
            ),
            json!({
                "spreadsheet": {"type": "string", "description": "docs.google.com/spreadsheets/d/… URL or id"},
                "range": {"type": "string", "maxLength": 200, "description": "A1 range, e.g. Sheet1!A1:C10"},
                "action": {"type": "string", "enum": ["read", "write", "append"]},
                "rows": {"type": "array", "items": {"type": "array", "items": {"type": ["string", "number", "boolean"]}}}
            }),
            json!(["spreadsheet", "range", "action"]),
        ),
    };
    json!({
        "name": tool.name(),
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}
    })
}

pub fn call(tool: Tool, args: &Value) -> io::Result<Value> {
    Op::from_tool(tool, args, &Limits::DEFAULT).map_err(|error| io::Error::other(error.to_string()))?;
    Err(io::Error::other(Error::Token(TokenError::NotConnected).to_string()))
}
