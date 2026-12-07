//! Pure HTML renderers for the offline Browser preview page and messaging
//! channel settings panel.
use crate::html::escape;

pub fn capture_page(capture: Option<&str>) -> String {
    let preview = capture
        .map(|s| {
            format!(
                "<a href='/tools/browser/artifacts/{s}'><img class='browser-capture' src='/tools/browser/artifacts/{s}' alt='Browser capture'></a>"
            )
        })
        .unwrap_or_default();
    format!(
        "<h2>Browser</h2><p><a href='/tools/browser/access'>Web access</a></p><p class='muted'>Offline HTML preview · Firefox</p><form method='post' action='/tools/browser/capture'><label>HTML file<input name='input' required placeholder='path/to/preview.html' maxlength='1000'></label><div class='browser-viewport'><label>Width<input name='width' type='number' min='240' max='2560' value='1280' required></label><label>Height<input name='height' type='number' min='240' max='2560' value='800' required></label></div><button class='primary'>Capture</button></form>{preview}"
    )
}

pub struct ChannelRow<'a> {
    pub name: &'a str,
    pub title: &'a str,
    pub enabled: bool,
    pub prefix: &'a str,
}

pub fn channels_panel(rows: &[ChannelRow<'_>]) -> String {
    rows.iter()
        .map(|row| {
            let prefix = escape(row.prefix);
            format!(
                "<form class='decision-form channel-settings' method='post' action='/tools/channels'><input type='hidden' name='channel' value='{}'><label><input type='checkbox' name='enabled' value='yes'{}> Forward operator requests to {} (architects only)</label><label>Command prefix <input name='prefix' value='{prefix}' size='3' maxlength='3' required pattern='[!-/:-@\\[-`{{-~]{{1,3}}'></label><button>Save</button><p class='muted'>Commands and steering work for architects with forwarding on or off. Type {prefix}help in a DM to see them.</p></form>",
                escape(row.name),
                if row.enabled { " checked" } else { "" },
                escape(row.title),
            )
        })
        .collect()
}

pub struct ChatOption {
    pub id: String,
    pub label: String,
}

pub struct WebGrantRow {
    pub id: String,
    pub origin: String,
    pub chat: String,
    pub remaining_seconds: u64,
}

pub fn web_access_page(chats: &[ChatOption], grants: &[WebGrantRow]) -> String {
    let chat_options = chats
        .iter()
        .map(|c| format!("<option value='{}'>{}</option>", escape(&c.id), escape(&c.label)))
        .collect::<String>();
    let grant_items = grants
        .iter()
        .map(|g| {
            format!(
                "<li>{} · {} · {}s <form class='decision-form' method='post' action='/tools/browser/access'><input type='hidden' name='revoke' value='{}'><button>Revoke</button></form></li>",
                escape(&g.origin),
                escape(&g.chat),
                g.remaining_seconds,
                escape(&g.id)
            )
        })
        .collect::<String>();
    format!(
        "<h2>Web access</h2><form method='post' action='/tools/browser/access'><label>DM<select name='chat'>{chat_options}</select></label><label>Origin<input name='origin' type='url' placeholder='https://example.com' required></label><label>Seconds<input name='seconds' type='number' value='900' min='1' max='3600' required></label><button class='primary'>Allow origin</button></form><ul>{grant_items}</ul><a href='/tools/browser'>Browser</a>"
    )
}
