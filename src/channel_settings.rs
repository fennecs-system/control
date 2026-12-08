//! The web controls for messaging channels: operator forwarding (off by
//! default), command prefix, and explicit external channel bindings saved to
//! the generic `channels.json` that every channel adapter reads on each poll.
//! HTML rendering lives in `control_web::browser::channels_panel`.
use crate::{server::routes::Response, store::Store};
use control_protocol::channel;
use std::collections::HashMap;

fn binding_rows(settings: &channel::Settings) -> Vec<control_web::browser::ChannelBindingRow<'_>> {
    settings
        .bindings
        .iter()
        .map(|binding| control_web::browser::ChannelBindingRow {
            channel_id: &binding.channel_id,
            mode: binding.mode.as_str(),
            chat_id: binding.chat_id.as_deref(),
            label: binding.label.as_deref(),
            allowed_senders: binding.allowed_senders.len(),
        })
        .collect()
}

fn adapter_title(adapter: &str) -> &str {
    channel::ADAPTERS
        .iter()
        .find(|(name, _)| *name == adapter)
        .map_or(adapter, |(_, title)| *title)
}

/// Forwarding toggle and command prefix form for one messaging adapter.
pub(crate) fn forwarding_panel(adapter: &str) -> String {
    let settings = channel::settings(adapter);
    let bindings = binding_rows(&settings);
    let row = control_web::browser::ChannelRow {
        name: adapter,
        title: adapter_title(adapter),
        enabled: settings.enabled,
        prefix: &settings.prefix,
        bindings: &bindings,
    };
    control_web::browser::channel_forwarding_form(&row)
}

/// Bound channels list and bind/unbind forms for one messaging adapter.
pub(crate) fn bindings_panel(adapter: &str) -> String {
    let settings = channel::settings(adapter);
    let bindings = binding_rows(&settings);
    let row = control_web::browser::ChannelRow {
        name: adapter,
        title: adapter_title(adapter),
        enabled: settings.enabled,
        prefix: &settings.prefix,
        bindings: &bindings,
    };
    control_web::browser::channel_bindings_panel(&row)
}

/// Each adapter's forwarding toggle, prefix, and bound channels.
#[cfg(test)]
pub(crate) fn panel() -> String {
    let loaded: Vec<_> = channel::ADAPTERS
        .iter()
        .map(|(name, title)| (*name, *title, channel::settings(name)))
        .collect();
    let rows_bindings: Vec<Vec<_>> = loaded.iter().map(|(_, _, settings)| binding_rows(settings)).collect();
    let rows: Vec<_> = loaded
        .iter()
        .zip(&rows_bindings)
        .map(|((name, title, settings), bindings)| control_web::browser::ChannelRow {
            name,
            title,
            enabled: settings.enabled,
            prefix: &settings.prefix,
            bindings,
        })
        .collect();
    control_web::browser::channels_panel(&rows)
}

/// `POST /tools/channels`, `POST /tools/channels/bind`, and `POST /tools/channels/unbind`.
pub(crate) fn http(state: &Store, method: &str, path: &str, body: &[u8]) -> Option<Response> {
    if !matches!(
        path,
        "/tools/channels" | "/tools/channels/bind" | "/tools/channels/unbind"
    ) {
        return None;
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let result = match path {
        "/tools/channels" => update(method, &fields, channel::settings, channel::save_settings),
        "/tools/channels/bind" => bind(
            method,
            &fields,
            |chat_id| {
                state
                    .read(|s| s.chats.iter().any(|chat| chat.id == chat_id))
                    .unwrap_or(false)
            },
            channel::settings,
            channel::save_settings,
        ),
        "/tools/channels/unbind" => unbind(method, &fields, channel::settings, channel::save_settings),
        _ => unreachable!(),
    };
    let back = match path {
        "/tools/channels/bind" | "/tools/channels/unbind" => "/discord?tab=channels",
        _ => "/discord",
    };
    Some(match result {
        Ok(()) => Response::built(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: {back}\r\n"),
            control_http::Policy::Page,
        ),
        Err(error) => Response::built(
            "400 Bad Request",
            "text/html; charset=utf-8",
            crate::error_page(error, back).as_bytes(),
            "",
            control_http::Policy::Page,
        ),
    })
}

fn known_adapter(fields: &HashMap<String, String>) -> Result<&str, &'static str> {
    let name = fields.get("channel").map(String::as_str).ok_or("Missing channel")?;
    if !crate::operator_tools::known_adapter(name) {
        return Err("Unknown channel");
    }
    Ok(name)
}

fn update(
    method: &str,
    fields: &HashMap<String, String>,
    load: impl FnOnce(&str) -> channel::Settings,
    save: impl FnOnce(&str, channel::Settings) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if method != "POST" {
        return Err("Use POST");
    }
    let name = known_adapter(fields)?;
    let mut settings = load(name);
    settings.enabled = fields.get("enabled").is_some_and(|value| value == "yes");
    settings.prefix = fields
        .get("prefix")
        .map_or(settings.prefix, |prefix| prefix.trim().to_owned());
    save(name, settings)
}

fn bind(
    method: &str,
    fields: &HashMap<String, String>,
    chat_exists: impl FnOnce(&str) -> bool,
    load: impl FnOnce(&str) -> channel::Settings,
    save: impl FnOnce(&str, channel::Settings) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if method != "POST" {
        return Err("Use POST");
    }
    let name = known_adapter(fields)?;
    let channel_id = fields
        .get("channel_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("Missing channel ID")?;
    let mode_raw = fields.get("mode").map(String::as_str).ok_or("Missing binding mode")?;
    let mode = channel::BindingMode::parse(mode_raw).ok_or("Mode must be post_only, mention_only, or respond_all.")?;
    let chat_id = match fields.get("chat_id").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => None,
        Some(id) => {
            if !crate::chat::valid_id(id) {
                return Err("Invalid chat ID.");
            }
            if !chat_exists(id) {
                return Err("Chat not found.");
            }
            Some(id.to_owned())
        }
    };
    let label = fields
        .get("label")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut settings = load(name);
    let allowed_senders = settings
        .binding(channel_id)
        .map(|existing| existing.allowed_senders.clone())
        .unwrap_or_default();
    settings.upsert_binding(channel::ChannelBinding {
        channel_id: channel_id.to_owned(),
        mode,
        chat_id,
        label,
        allowed_senders,
    })?;
    save(name, settings)
}

fn unbind(
    method: &str,
    fields: &HashMap<String, String>,
    load: impl FnOnce(&str) -> channel::Settings,
    save: impl FnOnce(&str, channel::Settings) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if method != "POST" {
        return Err("Use POST");
    }
    let name = known_adapter(fields)?;
    let channel_id = fields
        .get("channel_id")
        .map(|s| s.trim())
        .filter(|id| channel::ChannelBinding::valid_channel_id(id))
        .ok_or("Missing or invalid channel ID")?;
    let mut settings = load(name);
    if settings.remove_binding(channel_id) {
        save(name, settings)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
