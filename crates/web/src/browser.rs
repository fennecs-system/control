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

pub struct ChannelBindingRow<'a> {
    pub channel_id: &'a str,
    pub mode: &'a str,
    pub chat_id: Option<&'a str>,
    pub label: Option<&'a str>,
    pub allowed_senders: usize,
}

pub struct ChannelRow<'a> {
    pub name: &'a str,
    pub title: &'a str,
    pub enabled: bool,
    pub prefix: &'a str,
    pub bindings: &'a [ChannelBindingRow<'a>],
}

pub fn channel_forwarding_form(row: &ChannelRow<'_>) -> String {
    let adapter = escape(row.name);
    let prefix = escape(row.prefix);
    format!(
        "<form class='decision-form channel-settings' method='post' action='/tools/channels'><input type='hidden' name='channel' value='{adapter}'><label><input type='checkbox' name='enabled' value='yes'{}> Forward operator requests to {} (architects only)</label><label>Command prefix <input name='prefix' value='{prefix}' size='3' maxlength='3' required pattern='[!-/:-@\\[-`{{-~]{{1,3}}'></label><button>Save</button><p class='muted'>Commands and steering work for architects with forwarding on or off. Type {prefix}help in a DM to see them.</p></form>",
        if row.enabled { " checked" } else { "" },
        escape(row.title),
    )
}

pub fn channel_bindings_panel(row: &ChannelRow<'_>) -> String {
    let adapter = escape(row.name);
    let bound_card = if row.bindings.is_empty() {
        "<section class='record'><h3>Bound channels</h3><div class='empty'>No bound channels.</div></section>"
            .to_owned()
    } else {
        let rows_html = row
            .bindings
            .iter()
            .map(|binding| {
                let channel_id = escape(binding.channel_id);
                let label = binding
                    .label
                    .map(escape)
                    .unwrap_or_else(|| "<span class='muted'>—</span>".to_owned());
                let chat = match (binding.chat_id, binding.allowed_senders) {
                    (Some(id), 0) => format!("<code>{}</code>", escape(id)),
                    (Some(id), n) => format!("<code>{}</code> <span class='muted'>+{n}</span>", escape(id)),
                    (None, 0) => "<span class='muted'>—</span>".to_owned(),
                    (None, n) => format!("<span class='muted'>— +{n}</span>"),
                };
                format!(
                    "<tr><td>{label}</td><td><code>{channel_id}</code></td><td><span class='tag'>{}</span></td><td>{chat}</td><td class='vault-table-action'><form class='inline' method='post' action='/tools/channels/unbind'><input type='hidden' name='channel' value='{adapter}'><input type='hidden' name='channel_id' value='{channel_id}'><button>Remove</button></form></td></tr>",
                    escape(binding.mode)
                )
            })
            .collect::<String>();
        format!(
            "<section class='record'><h3>Bound channels</h3><div class='usage-scroll'><table class='vault-table'><thead><tr><th>Channel</th><th>Channel ID</th><th>Mode</th><th>Linked DM</th><th></th></tr></thead><tbody>{rows_html}</tbody></table></div></section>"
        )
    };
    format!(
        "{bound_card}<section class='record'><h3>Bind channel</h3><form method='post' action='/tools/channels/bind'><input type='hidden' name='channel' value='{adapter}'><label>Discord channel ID<input name='channel_id' required maxlength='64' placeholder='123456789012345678'></label><label>Mode<select name='mode'><option value='post_only'>Post only (outbound)</option><option value='mention_only'>Mention only (@control)</option><option value='respond_all'>Respond to all</option></select></label><label>Linked Control DM (optional · only needed for mention/respond)<input name='chat_id' maxlength='100' placeholder='Leave blank for post-only'></label><label>Label (optional)<input name='label' maxlength='64' placeholder='#news'></label><div class='actions'><button class='primary'>Bind channel</button></div></form></section>"
    )
}

pub fn channels_panel(rows: &[ChannelRow<'_>]) -> String {
    rows.iter()
        .map(|row| format!("{}{}", channel_forwarding_form(row), channel_bindings_panel(row)))
        .collect()
}

pub struct ChatOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebGrantLease {
    Timed(u64),
    Standing,
}

pub struct WebGrantRow {
    pub id: String,
    pub origin: String,
    pub chat: String,
    pub lease: WebGrantLease,
}

pub fn web_access_page(chats: &[ChatOption], grants: &[WebGrantRow]) -> String {
    let chat_options = chats
        .iter()
        .map(|c| format!("<option value='{}'>{}</option>", escape(&c.id), escape(&c.label)))
        .collect::<String>();
    let grant_items = grants
        .iter()
        .map(|g| {
            let lease = match g.lease {
                WebGrantLease::Standing => "until revoked".to_owned(),
                WebGrantLease::Timed(seconds) => format!("{seconds}s"),
            };
            format!(
                "<li>{} · {} · {} <form class='decision-form' method='post' action='/tools/browser/access'><input type='hidden' name='revoke' value='{}'><button>Revoke</button></form></li>",
                escape(&g.origin),
                escape(&g.chat),
                lease,
                escape(&g.id)
            )
        })
        .collect::<String>();
    format!(
        "<h2>Web access</h2><form method='post' action='/tools/browser/access'><label>DM<select name='chat'>{chat_options}</select></label><label>Origin<input name='origin' type='url' placeholder='https://example.com' required></label><label>Lease<select name='seconds'><option value='900'>15 minutes</option><option value='3600'>1 hour</option><option value='-1'>Standing (until revoked)</option></select></label><label><input type='checkbox' name='follow' value='yes'>Allow one level of public HTTPS links from this origin</label><button class='primary'>Allow origin</button></form><ul>{grant_items}</ul><a href='/tools/browser'>Browser</a>"
    )
}
