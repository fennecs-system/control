//! The CLI and TUI share Google command syntax and the operator MCP service.
use serde_json::{Value, json};
use std::io;

pub const USAGE: &str = "google status | client ID | connect | unlock | disconnect | secret | doc CHAT JSON | sheet CHAT JSON; tool NAME JSON; secrets [CLI-style arguments] (add NAME --tier TIER --source /private/file for MCP/TUI)";

pub fn request(command: &str, input: &str) -> io::Result<(&'static str, Value)> {
    let invalid = || io::Error::other(USAGE);
    let (action, rest) = input
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((input.trim(), ""));
    match command {
        "google" => match (action, rest.trim()) {
            ("" | "status", "") => Ok(("control_google", json!({"action":"status"}))),
            ("connect" | "unlock" | "disconnect", "") => Ok(("control_google", json!({"action":action}))),
            ("client", id) if !id.is_empty() => Ok(("control_google", json!({"action":"client","client_id":id}))),
            ("secret", "") => Ok(("control_secrets", json!({}))),
            ("doc" | "sheet", args) => {
                let (chat, json) = args.split_once(char::is_whitespace).ok_or_else(invalid)?;
                let mut value: Value = serde_json::from_str(json).map_err(|_| invalid())?;
                value
                    .as_object_mut()
                    .ok_or_else(invalid)?
                    .insert("chat_id".into(), json!(chat));
                Ok((
                    if action == "doc" {
                        "control_google_doc"
                    } else {
                        "control_google_sheet"
                    },
                    value,
                ))
            }
            _ => Err(invalid()),
        },
        "secrets" => {
            let mut args: Vec<_> = input.split_whitespace().map(str::to_owned).collect();
            let source = args
                .iter()
                .position(|arg| arg == "--source")
                .map(|position| {
                    if position + 2 != args.len() {
                        return Err(invalid());
                    }
                    let source = args.pop().unwrap();
                    args.pop();
                    Ok(source)
                })
                .transpose()?;
            Ok(("control_secrets", json!({"args":args,"source":source})))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn document_edits_preserve_spaces_and_require_an_object() {
        let (tool, args) = request(
            "google",
            r#"doc chat-1 {"document":"doc","action":"append","text":"two words"}"#,
        )
        .unwrap();
        assert_eq!(tool, "control_google_doc");
        assert_eq!(args["chat_id"], "chat-1");
        assert_eq!(args["text"], "two words");
        assert!(request("google", "doc chat-1 []").is_err());
        assert!(request("google", "secret DO-NOT-ACCEPT-VALUES").is_err());
    }
}
