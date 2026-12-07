//! The web controls for messaging channels: operator forwarding (off by
//! default) and the command prefix, saved to the generic `channels.json`
//! that every channel adapter reads on each poll.
//! HTML rendering lives in `control_web::browser::channels_panel`.
use crate::server::routes::Response;
use control_protocol::channel;

/// Each adapter's forwarding toggle and prefix, for the Connections page.
pub(crate) fn panel() -> String {
    let loaded: Vec<_> = channel::ADAPTERS
        .iter()
        .map(|(name, title)| (*name, *title, channel::settings(name)))
        .collect();
    let rows: Vec<_> = loaded
        .iter()
        .map(|(name, title, settings)| control_web::browser::ChannelRow {
            name,
            title,
            enabled: settings.enabled,
            prefix: &settings.prefix,
        })
        .collect();
    control_web::browser::channels_panel(&rows)
}

/// `POST /tools/channels` from the Connections page.
pub(crate) fn http(method: &str, path: &str, body: &[u8]) -> Option<Response> {
    if path != "/tools/channels" {
        return None;
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let result = update(method, &fields, channel::save_settings);
    let back = "/?view=integrations";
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
fn update(
    method: &str,
    fields: &std::collections::HashMap<String, String>,
    save: impl FnOnce(&str, channel::Settings) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if method != "POST" {
        return Err("Use POST");
    }
    let name = fields.get("channel").map(String::as_str).ok_or("Missing channel")?;
    if !channel::ADAPTERS.iter().any(|(adapter, _)| *adapter == name) {
        return Err("Unknown channel");
    }
    let mut settings = channel::settings(name);
    settings.enabled = fields.get("enabled").is_some_and(|value| value == "yes");
    settings.prefix = fields
        .get("prefix")
        .map_or(settings.prefix, |prefix| prefix.trim().to_owned());
    save(name, settings)
}

#[cfg(test)]
mod tests;
