//! Local operator commands. Private value entry is consumed before parsing any
//! chat draft, so neither command dispatch nor a failed save can send it to a model.
use super::{App, Hive, failure};
use std::io;

pub(super) fn submit(app: &mut App, hive: &mut Hive) -> io::Result<bool> {
    if let Some((name, tier, replace)) = app.private_secret.take() {
        let value = zeroize::Zeroizing::new(std::mem::take(&mut app.input));
        let reply = hive.save_secret(&name, &tier, replace, value.as_bytes())?;
        app.status = reply["message"].as_str().unwrap_or("Secret saved.").into();
        return Ok(true);
    }
    let (command, input) = app.input.trim().split_once(' ').unwrap_or((app.input.trim(), ""));
    let Some(command) = command.strip_prefix('/') else {
        return Ok(false);
    };
    if !matches!(command, "google" | "secrets" | "tool") {
        return Ok(false);
    }
    if let Some(secret) = private_entry(command, input) {
        app.private_secret = Some(secret);
        app.input.clear();
        app.status = "Private secret entry · input hidden · Enter saves to the vault · Esc cancels".into();
    } else {
        let (name, arguments) = if command == "tool" {
            let (name, input) = input.split_once(' ').unwrap_or((input, "{}"));
            (
                name,
                serde_json::from_str(input).map_err(|_| failure("Use /tool NAME JSON"))?,
            )
        } else {
            control_client::integrations::request(command, input)?
        };
        let value = hive.tool(name, arguments)?;
        app.inspector = Some((
            "Integrations and operator tools".into(),
            serde_json::to_string_pretty(&value).map_err(failure)?,
        ));
        app.scroll = 0;
        app.follow = false;
        app.status = "Shared node operation · /chat returns · secret values belong in private entry forms".into();
        app.input.clear();
    }
    app.menu = None;
    app.history.invalidate();
    app.input_changed();
    Ok(true)
}

fn private_entry(command: &str, input: &str) -> Option<(String, String, bool)> {
    if command == "google" && input.trim() == "secret" {
        return Some(("google-client-secret".into(), "standard".into(), false));
    }
    if command != "secrets" {
        return None;
    }
    let parts: Vec<_> = input.split_whitespace().collect();
    match parts.as_slice() {
        ["add", name, "--tier", tier] => Some(((*name).into(), (*tier).into(), false)),
        ["add", name, "--tier", tier, "--replace"] => Some(((*name).into(), (*tier).into(), true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_entry_requires_an_exact_command_and_explicit_replacement() {
        assert_eq!(
            private_entry("google", "secret"),
            Some(("google-client-secret".into(), "standard".into(), false))
        );
        assert_eq!(
            private_entry("secrets", "add key --tier everyday --replace"),
            Some(("key".into(), "everyday".into(), true))
        );
        assert!(private_entry("secrets", "add key --source /private/value").is_none());
        assert!(private_entry("secrets", "add key INLINE-VALUE").is_none());
        assert!(private_entry("chat", "add key").is_none());
    }
}
