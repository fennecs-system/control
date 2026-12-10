//! Chat operations executed through [`Hive`]; pure chat navigation and
//! projection helpers live in `control_protocol::chats`.
use super::Hive;
use serde_json::Value;

pub use control_protocol::chats::*;

/// Checks lenses against the server's library (`control.lenses.list`) and
/// resolves them, so invalid names change nothing. Returns the library.
pub fn check_lenses(hive: &mut Hive, lenses: &[impl AsRef<str>]) -> std::io::Result<Value> {
    let library = hive.tool("control_lenses_list", serde_json::json!({}))?;
    let ids = library
        .as_array()
        .ok_or_else(|| std::io::Error::other("Invalid lens library response."))?
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect::<std::collections::HashSet<_>>();
    let names = lenses.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    let missing = unknown(&names, |id| ids.contains(id));
    if !missing.is_empty() {
        return Err(std::io::Error::other(format!(
            "Unknown {}: {}. Nothing changed; /genes lists them.",
            if missing.len() == 1 { "gene" } else { "genes" },
            missing.join(", ")
        )));
    }
    hive.tool("control_lenses_resolve", serde_json::json!({"lenses":names}))?;
    Ok(library)
}

/// Applies lenses to `chat` as the TUI and web lens picker do: checked first,
/// then set atomically. Returns the chat view.
pub fn use_lenses(hive: &mut Hive, chat: &str, lenses: &[String]) -> std::io::Result<Value> {
    check_lenses(hive, lenses)?;
    hive.tool("control_chat_lenses", serde_json::json!({"id":chat,"lenses":lenses}))
}

/// Names `chat` as `/rename` does, for every client. Returns the chat view,
/// whose `title` is the new name.
pub fn rename(hive: &mut Hive, chat: &str, name: &str) -> std::io::Result<Value> {
    hive.tool("control_chat_rename", serde_json::json!({"id":chat,"name":name}))
}

/// Deletes `chat` (and its spawned team) via `control.chat.delete`.
pub fn delete(hive: &mut Hive, chat: &str) -> std::io::Result<Value> {
    hive.tool(
        "control_chat_delete",
        serde_json::json!({"id": chat, "include_children": true}),
    )
}

/// Selects (or with `none` clears) a DM's persona, for every client.
pub fn use_persona(hive: &mut Hive, chat: &str, persona: &str) -> std::io::Result<Value> {
    let persona = if persona == "none" {
        Value::Null
    } else {
        Value::String(persona.to_owned())
    };
    hive.tool("control_chat_persona", serde_json::json!({"id":chat,"persona":persona}))
}
