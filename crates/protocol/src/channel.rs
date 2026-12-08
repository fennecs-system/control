//! Channel settings (`channels.json`), UTC date formatting, and Markdown splitting.
use crate::{
    chats,
    operator::{self, Kind},
};
use serde::{Deserialize, Serialize};

/// Maximum number of bound channels stored per messaging adapter.
pub const MAX_BINDINGS: usize = 64;
/// Maximum number of explicit external sender IDs allowed on a single binding.
pub const MAX_ALLOWED_SENDERS: usize = 64;

/// How an explicitly bound external channel participates in messaging.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingMode {
    /// Outbound posts/deliveries only; ignores all inbound messages.
    PostOnly,
    /// Outbound posts + responds to inbound messages only when explicitly `@mentioned`.
    MentionOnly,
    /// Outbound posts + responds to all authorized inbound messages in that channel.
    RespondAll,
}
impl BindingMode {
    pub const ALL: [Self; 3] = [Self::PostOnly, Self::MentionOnly, Self::RespondAll];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PostOnly => "post_only",
            Self::MentionOnly => "mention_only",
            Self::RespondAll => "respond_all",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "post_only" => Some(Self::PostOnly),
            "mention_only" => Some(Self::MentionOnly),
            "respond_all" => Some(Self::RespondAll),
            _ => None,
        }
    }
}

/// One explicitly bound external channel on a messaging adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelBinding {
    /// Opaque external channel ID (non-empty safe ASCII identifier, max 64 bytes).
    pub channel_id: String,
    pub mode: BindingMode,
    /// Optional Control chat/bot DM ID linked to this external channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Optional human display label (e.g. `#updates`); purely display, never assumed as a role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional extra allowed external sender IDs; empty means strictly operator-only (fail closed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_senders: Vec<String>,
}
impl ChannelBinding {
    pub fn valid_channel_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }
    pub fn valid_chat_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 100
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }
    pub fn valid_label(label: &str) -> bool {
        !label.is_empty()
            && label.chars().count() <= 64
            && label.trim() == label
            && !label.chars().any(char::is_control)
    }
    pub fn valid_sender_id(id: &str) -> bool {
        Self::valid_channel_id(id)
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        if !Self::valid_channel_id(&self.channel_id) {
            return Err("Use a non-empty channel ID of 1–64 ASCII letters, digits, '-' or '_'.");
        }
        if let Some(chat_id) = &self.chat_id
            && !Self::valid_chat_id(chat_id)
        {
            return Err("Invalid chat ID for channel binding.");
        }
        if let Some(label) = &self.label
            && !Self::valid_label(label)
        {
            return Err("Channel binding label must be 1–64 visible characters without surrounding whitespace.");
        }
        if self.allowed_senders.len() > MAX_ALLOWED_SENDERS {
            return Err("Too many allowed senders on a channel binding (maximum 64).");
        }
        let mut seen = std::collections::HashSet::with_capacity(self.allowed_senders.len());
        for sender in &self.allowed_senders {
            if !Self::valid_sender_id(sender) {
                return Err("Allowed sender IDs must be 1–64 ASCII letters, digits, '-' or '_'.");
            }
            if !seen.insert(sender.as_str()) {
                return Err("Duplicate sender ID in allowed_senders.");
            }
        }
        Ok(())
    }
}

/// One channel's settings in `channels.json`. Forwarding is opt-in: absent
/// settings forward no requests; `"enabled":true` alone forwards every kind
/// from every chat. Commands and steering work either way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Whether operator requests are forwarded (and so can be answered here).
    pub enabled: bool,
    pub kinds: Vec<Kind>,
    /// Top-level chat IDs; empty forwards all chats.
    pub chats: Vec<String>,
    /// What starts a command in this service. `!` avoids clashing with
    /// Discord's own slash commands; a service with native `/` keeps it.
    pub prefix: String,
    /// Deliver the node's daily intel brief (`control.intel.brief`) here.
    pub brief: bool,
    /// UTC hour (0–23) after which each day's brief is delivered.
    pub brief_hour: u8,
    /// Explicitly bound external channels (for example server channels).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<ChannelBinding>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            kinds: Kind::ALL.to_vec(),
            chats: Vec::new(),
            prefix: "!".into(),
            brief: false,
            brief_hour: 8,
            bindings: Vec::new(),
        }
    }
}
impl Settings {
    pub fn forwards(&self, chat: &str, kind: Kind) -> bool {
        // Settings saved before folder requests were forwarded list the four
        // older kinds; folder access and grants follow port access and
        // knowledge proposals follow questions.
        let listed = self.kinds.contains(&kind)
            || (kind == Kind::Folder && self.kinds.contains(&Kind::Port))
            || (kind == Kind::Knowledge && self.kinds.contains(&Kind::Question))
            || (kind == Kind::Grant && self.kinds.contains(&Kind::Port));
        self.enabled && listed && (self.chats.is_empty() || self.chats.iter().any(|c| c == chat))
    }
    /// Valid prefixes are 1–3 visible ASCII punctuation characters.
    pub fn valid_prefix(prefix: &str) -> bool {
        (1..=3).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_punctuation())
    }
    /// Text as typed, with this channel's prefix turned into Control's `/`.
    pub fn command<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let text = text.trim();
        match text.strip_prefix(self.prefix.as_str()) {
            Some(rest) if self.prefix != "/" && rest.starts_with(|c: char| c.is_ascii_alphabetic()) => {
                format!("/{rest}").into()
            }
            _ => text.into(),
        }
    }
    /// Control's text with `/command` spelled with this channel's prefix.
    pub fn present(&self, text: &str) -> String {
        if self.prefix == "/" {
            return text.into();
        }
        let mut out = String::with_capacity(text.len());
        let mut previous = None;
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            let boundary = previous.is_none_or(|p: char| p.is_whitespace() || p == '(' || p == '`');
            if c == '/'
                && boundary
                && command_word(rest[1..].split(|n: char| !n.is_ascii_lowercase()).next().unwrap_or(""))
            {
                out.push_str(&self.prefix);
            } else {
                out.push(c);
            }
            previous = Some(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }
    /// `help`: every command from the shared tables, in this channel's spelling.
    pub fn help(&self) -> String {
        let server = control_context::commands::DEFINITIONS
            .iter()
            .filter(|d| d.id != "answer")
            .map(|d| (d.text, d.description));
        let rows = chats::COMMANDS
            .iter()
            .copied()
            .chain(operator::COMMANDS.iter().copied())
            .chain(server)
            .chain([("/help", "This list")]);
        let lines = rows
            .map(|(usage, description)| format!("{usage} — {description}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.present(&format!("Commands (anything else goes to the selected DM):\n{lines}"))
    }
    /// Looks up an explicit channel binding by external `channel_id`.
    pub fn binding(&self, channel_id: &str) -> Option<&ChannelBinding> {
        self.bindings.iter().find(|binding| binding.channel_id == channel_id)
    }
    /// Returns every binding linked to Control `chat_id`.
    pub fn bindings_for_chat(&self, chat_id: &str) -> Vec<&ChannelBinding> {
        self.bindings
            .iter()
            .filter(|binding| binding.chat_id.as_deref() == Some(chat_id))
            .collect()
    }
    /// Validates every binding currently stored on this settings object.
    pub fn validate_bindings(&self) -> Result<(), &'static str> {
        if self.bindings.len() > MAX_BINDINGS {
            return Err("Too many channel bindings (maximum 64).");
        }
        let mut seen = std::collections::HashSet::with_capacity(self.bindings.len());
        for binding in &self.bindings {
            binding.validate()?;
            if !seen.insert(binding.channel_id.as_str()) {
                return Err("Duplicate channel ID in channel bindings.");
            }
        }
        Ok(())
    }
    /// Inserts or updates a channel binding, enforcing bounds and validation.
    pub fn upsert_binding(&mut self, binding: ChannelBinding) -> Result<(), &'static str> {
        binding.validate()?;
        if let Some(existing) = self
            .bindings
            .iter_mut()
            .find(|existing| existing.channel_id == binding.channel_id)
        {
            *existing = binding;
            return Ok(());
        }
        if self.bindings.len() >= MAX_BINDINGS {
            return Err("Too many channel bindings (maximum 64).");
        }
        self.bindings.push(binding);
        Ok(())
    }
    /// Removes the binding for `channel_id`, returning whether one existed.
    pub fn remove_binding(&mut self, channel_id: &str) -> bool {
        let before = self.bindings.len();
        self.bindings.retain(|binding| binding.channel_id != channel_id);
        self.bindings.len() != before
    }
    /// Fail-closed check for whether an inbound message in `channel_id` from
    /// `sender_id` may command Control.
    pub fn allows_inbound(&self, channel_id: &str, sender_id: &str, is_operator: bool, mentioned: bool) -> bool {
        let Some(binding) = self.binding(channel_id) else {
            return false;
        };
        match binding.mode {
            BindingMode::PostOnly => return false,
            BindingMode::MentionOnly if !mentioned => return false,
            BindingMode::MentionOnly | BindingMode::RespondAll => {}
        }
        if sender_id.is_empty() {
            return false;
        }
        is_operator || binding.allowed_senders.iter().any(|allowed| allowed == sender_id)
    }
    /// Whether Control is explicitly permitted to post outbound messages to `channel_id`.
    pub fn allows_outbound(&self, channel_id: &str) -> bool {
        self.binding(channel_id).is_some()
    }
    /// Whether any configured binding listens for inbound guild/server messages.
    pub fn needs_guild_intents(&self) -> bool {
        self.bindings
            .iter()
            .any(|binding| binding.mode != BindingMode::PostOnly)
    }
}

/// Whether `word` names a command in the shared tables; `present` respells
/// only those, leaving other `/text` (paths, URLs) alone.
fn command_word(word: &str) -> bool {
    let tables = chats::COMMANDS
        .iter()
        .chain(operator::COMMANDS)
        .map(|(usage, _)| *usage)
        .chain(control_context::commands::DEFINITIONS.iter().map(|d| d.text))
        .chain(["/help"]);
    !word.is_empty()
        && tables
            .filter_map(|usage| usage.strip_prefix('/'))
            .any(|usage| usage.split(|c: char| !c.is_ascii_lowercase()).next() == Some(word))
}

/// Every channel's settings.
pub fn all_settings() -> std::collections::BTreeMap<String, Settings> {
    let read = || {
        let path = control_config::directory().ok()?.join("channels.json");
        let bytes = control_config::read_regular(&path, 65536, false).ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    read().unwrap_or_default()
}
/// The settings of channel `name`; absent means disabled.
pub fn settings(name: &str) -> Settings {
    all_settings().remove(name).unwrap_or_default()
}
/// Saves channel `name`'s settings, keeping the others.
pub fn save_settings(name: &str, settings: Settings) -> Result<(), &'static str> {
    if !Settings::valid_prefix(&settings.prefix) {
        return Err("Use a command prefix of 1–3 punctuation characters, such as !");
    }
    if settings.brief_hour > 23 {
        return Err("Use a brief hour from 0 to 23 (UTC).");
    }
    settings.validate_bindings()?;
    let mut all = all_settings();
    all.insert(name.into(), settings);
    let bytes = serde_json::to_vec_pretty(&all).map_err(|_| "Could not encode channel settings.")?;
    control_config::write_private("channels.json", &bytes).map_err(|_| "Could not save channel settings.")
}
/// The UTC date whose brief is due now, if `settings` asks for briefs, the
/// day's hour has come and that day was not yet delivered.
pub fn brief_due(settings: &Settings, briefed: &str, now: u64) -> Option<String> {
    let today = utc_date(now);
    (settings.brief && (now % 86_400) / 3600 >= u64::from(settings.brief_hour) && briefed != today).then_some(today)
}
/// `YYYY-MM-DD` (UTC) for a unix time (civil-from-days).
pub fn utc_date(unix: u64) -> String {
    let days = (unix / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
/// Splits Markdown into messages of at most `max` characters, at line breaks
/// where possible.
pub fn split(text: &str, max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.chars().take(max).collect::<String>();
        if current.chars().count() + line.chars().count() + 1 > max && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
        current.push_str(&line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}
/// The adapters this build provides; each is configured by name in `channels.json`.
pub const ADAPTERS: &[(&str, &str)] = &[("discord", "Discord · direct messages")];

#[cfg(test)]
mod tests;
