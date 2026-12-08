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

pub fn channels_panel(rows: &[ChannelRow<'_>]) -> String {
    rows.iter()
        .map(|row| {
            let adapter = escape(row.name);
            let prefix = escape(row.prefix);
            let bound_list = if row.bindings.is_empty() {
                "<p class='muted'>No bound channels yet.</p>".to_owned()
            } else {
                let items = row
                    .bindings
                    .iter()
                    .map(|binding| {
                        let channel_id = escape(binding.channel_id);
                        let label = binding
                            .label
                            .map(|l| format!("<strong>{}</strong> · ", escape(l)))
                            .unwrap_or_default();
                        let chat = binding
                            .chat_id
                            .map(|id| format!(" · DM <code>{}</code>", escape(id)))
                            .unwrap_or_default();
                        let senders = if binding.allowed_senders > 0 {
                            format!(" · +{} sender(s)", binding.allowed_senders)
                        } else {
                            String::new()
                        };
                        format!(
                            "<li>{label}<code>{channel_id}</code> · <span class='tag'>{}</span>{chat}{senders} <form class='decision-form inline-form' method='post' action='/tools/channels/unbind'><input type='hidden' name='channel' value='{adapter}'><input type='hidden' name='channel_id' value='{channel_id}'><button>Remove</button></form></li>",
                            escape(binding.mode)
                        )
                    })
                    .collect::<String>();
                format!("<ul class='channel-bindings'>{items}</ul>")
            };
            format!(
                "<form class='decision-form channel-settings' method='post' action='/tools/channels'><input type='hidden' name='channel' value='{adapter}'><label><input type='checkbox' name='enabled' value='yes'{}> Forward operator requests to {} (architects only)</label><label>Command prefix <input name='prefix' value='{prefix}' size='3' maxlength='3' required pattern='[!-/:-@\\[-`{{-~]{{1,3}}'></label><button>Save</button><p class='muted'>Commands and steering work for architects with forwarding on or off. Type {prefix}help in a DM to see them.</p></form><div class='channel-bindings-section'><h4>Bound channels</h4>{bound_list}<form class='decision-form channel-binding-form' method='post' action='/tools/channels/bind'><input type='hidden' name='channel' value='{adapter}'><label>Channel ID <input name='channel_id' required maxlength='64' placeholder='123456789012345678'></label><label>Mode <select name='mode'><option value='post_only'>post_only</option><option value='mention_only'>mention_only</option><option value='respond_all'>respond_all</option></select></label><label>Chat ID <input name='chat_id' maxlength='100' placeholder='Required for inbound routing'></label><label>Label <input name='label' maxlength='64' placeholder='Optional label'></label><button>Bind channel</button><p class='muted'>Inbound guild routing requires an explicit Chat ID; unlinked channels fail closed.</p></form></div>",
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
