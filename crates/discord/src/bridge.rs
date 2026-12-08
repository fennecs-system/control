use super::{components, delivery::Snapshot, gateway, permissions as discord_permissions};
use control_client::{
    channel::{self, Channel, Inbound, Posted, Recipient},
    chats, operator,
};
use control_config as config;
use control_identity as identity;
use control_identity::{Action, Actor, DiscordId, DmBinding, DmBindings, Policy};
use control_ingress as discord;
use reqwest::{
    blocking::Client,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const API: &str = "https://discord.com/api/v10";
#[derive(Clone)]
struct Route {
    channel: DiscordId,
    recipient: Option<DiscordId>,
}
impl Route {
    fn actor(&self, user: DiscordId) -> Option<Actor> {
        match self.recipient {
            Some(recipient) if recipient == user => Some(Actor::DiscordDm {
                user_id: user,
                channel_id: self.channel,
            }),
            Some(_) => None,
            None => None,
        }
    }
}
struct Bridge {
    client: Client,
    token: zeroize::Zeroizing<String>,
    bot_id: DiscordId,
    bot_name: String,
    state: std::cell::RefCell<StateCache>,
    /// The shared operator channel core; this bridge is its Discord transport.
    channel: std::cell::RefCell<Channel>,
    /// This node's tag in button custom IDs.
    tag: String,
}
/// Cache only delivery fields; reload when the snapshot or its patch log
/// changes size, modification time or inode.
#[derive(Default)]
struct StateCache {
    stamp: Option<[Option<(SystemTime, u64, u64)>; 2]>,
    value: std::rc::Rc<Snapshot>,
}
impl StateCache {
    fn load(&mut self, directory: &Path) -> std::rc::Rc<Snapshot> {
        use std::os::unix::fs::MetadataExt;
        let stamp = [directory.join("state.json"), directory.join(config::STATE_LOG)].map(|path| {
            fs::symlink_metadata(path)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| (m.modified().unwrap_or(UNIX_EPOCH), m.len(), m.ino()))
        });
        let stamp = stamp[0].is_some().then_some(stamp);
        if stamp.is_none() || stamp != self.stamp {
            self.value = std::rc::Rc::new(
                config::read_state_in(directory, isize::MAX as usize)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            );
            self.stamp = stamp;
        }
        std::rc::Rc::clone(&self.value)
    }
}
/// Ok, retry after a delay, or a permanent refusal (None) that must not be retried.
type Sent = Result<Option<DiscordId>, Option<Duration>>;
fn retry_after(response: reqwest::blocking::Response) -> Duration {
    Duration::from_secs_f64(
        response
            .json::<Value>()
            .ok()
            .and_then(|v| v["retry_after"].as_f64())
            .unwrap_or(5.0)
            .clamp(1.0, 300.0),
    )
}
/// Vault secret name for the Discord bot token (`everyday` tier so the
/// background bridge can read it without prompting).
pub const DISCORD_TOKEN_SECRET: &str = "discord-bot-token";

fn vault_paths(config_dir: &Path, state_dir: &Path) -> control_secrets::Paths {
    control_secrets::Paths {
        vault: config_dir.join("secrets"),
        key: state_dir.join("secrets.key"),
        anchor: state_dir.join("secrets.anchor"),
    }
}

enum VaultLookup {
    Found(zeroize::Zeroizing<String>),
    Absent,
}

fn path_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

fn vault_token(paths: &control_secrets::Paths) -> Result<VaultLookup, &'static str> {
    if path_missing(&paths.vault) && path_missing(&paths.key) && path_missing(&paths.anchor) {
        return Ok(VaultLookup::Absent);
    }
    let name = control_secrets::SecretName::try_from(DISCORD_TOKEN_SECRET)
        .map_err(|_| "Invalid Discord bot token secret name.")?;
    let store = match control_secrets::Store::unlock(paths.clone()) {
        Ok(store) => store,
        Err(control_secrets::Error::NoVault) if path_missing(&paths.key) && path_missing(&paths.anchor) => {
            return Ok(VaultLookup::Absent);
        }
        Err(_) => return Err("Could not open the secrets vault for discord-bot-token."),
    };
    let now = control_secrets::UnixSeconds(now());
    match store.with_secret(&name, control_secrets::Unlock::Everyday, now, |secret| {
        let text =
            std::str::from_utf8(secret.expose()).map_err(|_| "Vault secret discord-bot-token is not valid UTF-8.")?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("Vault secret discord-bot-token is empty.");
        }
        Ok(zeroize::Zeroizing::new(trimmed.to_owned()))
    }) {
        Ok((Ok(token), _)) => Ok(VaultLookup::Found(token)),
        Ok((Err(error), _)) => Err(error),
        Err(control_secrets::Error::Missing(_)) => Ok(VaultLookup::Absent),
        Err(control_secrets::Error::WrongTier { .. } | control_secrets::Error::Locked) => {
            Err("Vault secret discord-bot-token must use the everyday tier.")
        }
        Err(_) => Err("Could not read discord-bot-token from the secrets vault."),
    }
}

fn credential_in(config_dir: &Path, state_dir: &Path) -> Result<zeroize::Zeroizing<String>, &'static str> {
    match vault_token(&vault_paths(config_dir, state_dir))? {
        VaultLookup::Found(token) => return Ok(token),
        VaultLookup::Absent => {}
    }
    // Only this explicitly activated process consumes the private credential file.
    // It is never discovered from the checkout or logged.
    let path = config_dir.join("discord.env");
    let raw = zeroize::Zeroizing::new(
        config::read_regular(&path, 16384, true)
            .map_err(|_| "discord.env must be a private regular file (mode 0600, at most 16 KiB)")?,
    );
    let contents = std::str::from_utf8(&raw).map_err(|_| "Could not load Discord configuration from discord.env.")?;
    for line in contents.lines().map(str::trim) {
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((name, value)) = line.split_once('=') {
            if name.trim() != "DISCORD_TOKEN" {
                continue;
            }
            let value = value.trim();
            let value = if value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')))
            {
                &value[1..value.len() - 1]
            } else {
                value
            };
            if !value.is_empty() {
                return Ok(zeroize::Zeroizing::new(value.to_owned()));
            }
        }
    }
    Err("Missing DISCORD_TOKEN.")
}

fn credential() -> Result<zeroize::Zeroizing<String>, &'static str> {
    credential_in(&config::directory()?, &config::state_directory()?)
}
/// This adapter's name in `channels.json` and the channel state directory.
const CHANNEL: &str = "discord";
/// A DM as the channel core addresses it.
fn recipient(user: DiscordId, channel: DiscordId) -> Recipient {
    Recipient {
        person: user.to_string(),
        conversation: channel.to_string(),
        home: Some(discord::chat_id(user, channel)),
    }
}
/// This channel's settings and the DM recipients who may use the operator
/// interface: architects with a matching binding. Identity alone decides who
/// operates; the settings' forwarding toggle only decides whether requests
/// are forwarded to them.
fn operators(routes: &[Route]) -> (channel::Settings, Vec<Recipient>) {
    let settings = channel::settings(CHANNEL);
    let (Ok(policy), Ok(dms)) = (Policy::load(), DmBindings::load()) else {
        return (settings, Vec::new());
    };
    (settings, operating(&policy, &dms, routes))
}
/// The DM routes whose recipient operates under `policy` and `dms`.
fn operating(policy: &Policy, dms: &DmBindings, routes: &[Route]) -> Vec<Recipient> {
    routes
        .iter()
        .filter_map(|route| {
            let user = route.recipient?;
            identity::operates(policy, &route.actor(user)?, dms).then(|| recipient(user, route.channel))
        })
        .collect()
}
fn posted(sent: Sent) -> Posted {
    match sent {
        Ok(message) => Posted::Sent(message.map(|id| id.to_string())),
        Err(Some(_)) => Posted::Retry,
        Err(None) => Posted::Refused,
    }
}
/// Desired gateway intents for the current channel bindings: `0` when only
/// DMs / buttons / `post_only` channels are configured, or
/// `GUILD_MESSAGE_INTENTS` when at least one binding listens for inbound guild
/// messages.
fn desired_gateway_intents(settings: &channel::Settings) -> u64 {
    if settings.needs_guild_intents() {
        gateway::GUILD_MESSAGE_INTENTS
    } else {
        0
    }
}
/// Whether `user_id` is an architect/operator in the node's Discord policy.
fn is_discord_operator(policy: &Policy, user_id: DiscordId) -> bool {
    policy
        .principals
        .iter()
        .any(|principal| principal.role == identity::Role::Architect && principal.user_id == Some(user_id))
}
/// Pure check for whether Control is allowed to post to `channel`: either an
/// explicitly configured binding in `channels.json` or an authorized DM binding.
fn channel_write_allowed(
    channel: DiscordId,
    settings: &channel::Settings,
    bindings: &DmBindings,
    policy: &Policy,
) -> bool {
    if settings.allows_outbound(&channel.to_string()) {
        return true;
    }
    bindings.recipients.iter().any(|r| {
        r.channel_id == channel
            && policy
                .authorize_with_dms(
                    &Actor::DiscordDm {
                        user_id: r.user_id,
                        channel_id: channel,
                    },
                    Action::Task,
                    bindings,
                )
                .is_ok()
    })
}
/// Planned handling of one guild channel `MESSAGE_CREATE` event.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GuildAction {
    Ignore,
    /// Operator-only command scoped strictly to the channel's pinned `chat_id`.
    OperatorCommand {
        to: Recipient,
        routed: channel::Routed,
        text: String,
    },
    /// Message sent strictly to the channel's pinned `chat_id`.
    /// `allow_commands` is `true` only for verified node operators; for
    /// allowlisted non-operators it is always `false` (plain literal text only).
    SendChat {
        chat_id: String,
        text: String,
        allow_commands: bool,
    },
}
/// Pure routing decision for an inbound guild channel message.
/// Fails closed for unbound channels, unlinked bindings (`chat_id == None`),
/// unauthorized senders, `PostOnly` channels, unmentioned messages in
/// `MentionOnly` channels, bot/self messages, non-operator commands, and
/// cross-chat operator navigation/decision commands.
fn plan_guild_message(
    settings: &channel::Settings,
    policy: &Policy,
    bot_id: DiscordId,
    msg: &gateway::GuildMessage,
) -> GuildAction {
    if msg.author_is_bot || msg.author_id == bot_id {
        return GuildAction::Ignore;
    }
    let channel_id = msg.channel_id.to_string();
    let author_id = msg.author_id.to_string();
    let is_operator = is_discord_operator(policy, msg.author_id);
    if !settings.allows_inbound(&channel_id, &author_id, is_operator, msg.mentions_bot) {
        return GuildAction::Ignore;
    }
    let Some(binding) = settings.binding(&channel_id) else {
        return GuildAction::Ignore;
    };
    // Fail closed: guild inbound routing requires an explicit channel-bound
    // chat_id and never falls back to an operator's private/active DM.
    let Some(chat_id) = binding.chat_id.as_deref() else {
        return GuildAction::Ignore;
    };
    let cleaned = gateway::strip_bot_mention(&msg.content, bot_id);
    if cleaned.is_empty() {
        return GuildAction::Ignore;
    }
    let command = settings.command(&cleaned);
    let looks_like_command = cleaned.starts_with('/') || command.starts_with('/');
    if !is_operator {
        // Allowlisted non-operators may only send plain literal messages scoped
        // strictly to `binding.chat_id` — never channel or slash commands.
        if looks_like_command {
            return GuildAction::Ignore;
        }
        return GuildAction::SendChat {
            chat_id: chat_id.to_owned(),
            text: cleaned,
            allow_commands: false,
        };
    }
    let to = Recipient {
        person: author_id,
        conversation: channel_id,
        home: Some(chat_id.to_owned()),
    };
    if command == "/help" {
        return GuildAction::OperatorCommand {
            to,
            routed: channel::Routed::Help,
            text: cleaned,
        };
    }
    if let Some(navigation) = chats::navigation(&command) {
        // Keep guild channels strictly pinned to `binding.chat_id`: reject
        // cross-chat navigation (/chats, /resume, /new, /delete) so even
        // operators cannot silently switch or delete arbitrary private DMs.
        return match navigation {
            chats::Navigation::Genes
            | chats::Navigation::Use(_)
            | chats::Navigation::Personas
            | chats::Navigation::Persona(_)
            | chats::Navigation::Rename(_) => GuildAction::OperatorCommand {
                to,
                routed: channel::Routed::Navigate(navigation),
                text: cleaned,
            },
            chats::Navigation::List
            | chats::Navigation::Open(_)
            | chats::Navigation::New
            | chats::Navigation::Delete(_) => GuildAction::Ignore,
        };
    }
    // Reject cross-chat operator gate decisions (!port, !bot, !folder, !knowledge, !grant)
    // in guild channels; decide those in private DMs or the operator UI.
    if operator::named(&command).is_some() {
        return GuildAction::Ignore;
    }
    GuildAction::SendChat {
        chat_id: chat_id.to_owned(),
        text: cleaned,
        allow_commands: true,
    }
}
/// Discord as an operator channel transport: DMs plus explicitly bound server
/// channels, replies by message reference, requests as embeds with buttons
/// (pressed through the gateway).
impl channel::Transport for Bridge {
    fn capabilities(&self) -> channel::Capabilities {
        channel::Capabilities {
            replies: true,
            buttons: true,
            edits: true,
            direct_only: false,
            max_text: 1800,
            ..Default::default()
        }
    }
    fn post(&self, to: &Recipient, text: &str, _reply_to: Option<&str>, key: &str) -> Posted {
        let Ok(channel) = to.conversation.parse::<DiscordId>() else {
            return Posted::Refused;
        };
        posted(self.send(channel, text, Some(&nonce(key))))
    }
    /// An embed with buttons. If Discord rejects the body (for example a link
    /// button's local URL), it is retried without link buttons, then as text.
    fn post_request(&self, to: &Recipient, request: &channel::Request, text: &str, key: &str) -> Posted {
        let Ok(channel) = to.conversation.parse::<DiscordId>() else {
            return Posted::Refused;
        };
        let nonce = nonce(key);
        for links in [true, false] {
            let mut body = components::message(request, &self.tag, links);
            body["nonce"] = json!(nonce);
            body["enforce_nonce"] = json!(true);
            match self.send_body(channel, &body) {
                Err(Failure::Invalid) => continue,
                other => return posted(other.map_err(Failure::sent)),
            }
        }
        posted(self.send(channel, text, Some(&nonce)))
    }
    fn settle(&self, to: &Recipient, message: &str, settled: &channel::Settled) -> Posted {
        let (Ok(channel), Ok(message)) = (to.conversation.parse::<DiscordId>(), message.parse::<DiscordId>()) else {
            return Posted::Refused;
        };
        if let Err(failure) = self.allowed(channel) {
            return posted(Err(failure));
        }
        let url = format!("{API}/channels/{channel}/messages/{message}");
        let current = match self.client.get(&url).send() {
            Ok(r) if r.status().is_success() => r.json::<Value>().unwrap_or_default(),
            Ok(r) if r.status().as_u16() == 429 => return Posted::Retry,
            Ok(r) if r.status().is_client_error() => return Posted::Refused,
            _ => return Posted::Retry,
        };
        let Some(edit) = components::settled(&current, settled) else {
            return Posted::Sent(None);
        };
        posted(Self::outcome(channel, self.client.patch(&url).json(&edit).send()).map_err(Failure::sent))
    }
}
/// Why Discord did not take a message.
enum Failure {
    /// Rate-limited or unavailable: retry after the delay.
    Retry(Duration),
    /// The body was rejected (HTTP 400); a simpler body may be accepted.
    Invalid,
    /// Refused for good (403, cannot DM the user, ...).
    Refused,
}
impl Failure {
    fn sent(self) -> Option<Duration> {
        match self {
            Failure::Retry(delay) => Some(delay),
            Failure::Invalid | Failure::Refused => None,
        }
    }
}
fn save_cursors(cursors: &HashMap<String, String>) -> Result<(), &'static str> {
    checkpoint(
        config::state("discord-cursors.json")?,
        &serde_json::to_vec(cursors).map_err(|_| "Could not encode conversation cursors.")?,
    )
}
fn checkpoint(path: impl AsRef<Path>, bytes: &[u8]) -> Result<(), &'static str> {
    let path = path.as_ref();
    let directory = path.parent().ok_or("Invalid bridge progress path")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid bridge progress path")?;
    config::write_in(directory, name, bytes).map_err(|_| "Could not save bridge progress.")
}
fn load_json<T: serde::de::DeserializeOwned + Default>(path: impl AsRef<Path>) -> T {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
fn design_report(question: &Value) -> Option<String> {
    let id = question["id"].as_str()?;
    if id.len() > 100 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let title: String = question["input"]["question"].as_str()?.chars().take(500).collect();
    let options = question["input"]["options"].as_array()?;
    let mut report = format!("Reply /answer {id} NUMBER or /answer {id} YOUR_DIRECTION\n\n{title}\n");
    for (index, option) in options.iter().take(4).enumerate() {
        let label: String = option.as_str()?.chars().take(140).collect();
        let recommended = question["input"]["recommended"].as_u64() == Some(index as u64);
        report.push_str(&format!(
            "\n{}. {}{}",
            index + 1,
            label,
            if recommended { " (recommended)" } else { "" }
        ));
    }
    Some(report)
}
fn delivery_message(change: Option<&control_delivery::Change>, status: &str, link: &str, report: &str) -> String {
    let prefix = format!("Control: {status}.\nContinue on this laptop: {link}\n\n");
    let edits = if status == "waiting" { None } else { change };
    let suffix = edits
        .map(|event| {
            format!(
                "\n\nChanges · {}\n{}",
                event.text.chars().take(100).collect::<String>(),
                control_diff::discord_preview(&event.output)
            )
        })
        .unwrap_or_default();
    let budget = 1800usize.saturating_sub(prefix.chars().count() + suffix.chars().count());
    let body = if report.chars().count() > budget {
        format!(
            "{}\n… Full reply in chat.",
            report.chars().take(budget.saturating_sub(23)).collect::<String>()
        )
    } else {
        report.to_owned()
    };
    format!("{prefix}{body}{suffix}")
}
/// A Discord message nonce (at most 25 characters) for one delivery receipt.
fn nonce(receipt: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    receipt.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}
use config::unix_seconds as now;
fn dm_channel(row: &Value, user: DiscordId) -> Option<DiscordId> {
    let recipients = row["recipients"].as_array()?;
    if row["type"].as_u64() != Some(1)
        || recipients.len() != 1
        || recipients[0]["id"].as_str()?.parse::<DiscordId>().ok() != Some(user)
    {
        return None;
    }
    row["id"].as_str()?.parse().ok()
}
fn sender(row: &Value, route: &Route, bot: DiscordId) -> Option<DiscordId> {
    route.recipient?;
    if row["author"]["bot"].as_bool() == Some(true)
        || !row["webhook_id"].is_null()
        || row["channel_id"].as_str()?.parse::<DiscordId>().ok() != Some(route.channel)
    {
        return None;
    }
    if !row["guild_id"].is_null() {
        return None;
    }
    let user: DiscordId = row["author"]["id"].as_str()?.parse().ok()?;
    if user == bot {
        return None;
    }
    route.actor(user)?;
    Some(user)
}
fn rejected(row: &Value, route: &Route, bot: DiscordId) -> Option<&'static str> {
    sender(row, route, bot)?;
    discord::direct_rejection(
        row["content"].as_str().unwrap_or(""),
        row["attachments"].as_array().is_some_and(|a| !a.is_empty()),
    )
}
fn incoming(row: &Value, route: &Route, bot: DiscordId) -> Option<discord::Incoming> {
    let user = sender(row, route, bot)?;
    let content = row["content"].as_str()?;
    let (action, objective) = if route.recipient.is_some() {
        discord::direct_command(content)?
    } else {
        discord::command(content)?
    };
    Some(discord::Incoming {
        message_id: row["id"].as_str()?.parse().ok()?,
        user_id: user,
        channel_id: route.channel,
        action,
        objective: objective.into(),
        direct: route.recipient.is_some(),
    })
}
impl Bridge {
    fn metadata(&self, path: &str) -> Result<Value, &'static str> {
        let response = self
            .client
            .get(format!("{API}{path}"))
            .send()
            .map_err(|_| "Discord metadata request failed.")?;
        if !response.status().is_success() {
            return Err("Discord denied a permission-metadata request.");
        }
        response.json().map_err(|_| "Invalid Discord permission metadata.")
    }
    fn audit_permissions(&self) -> Result<(), &'static str> {
        let guilds = self.metadata("/users/@me/guilds?limit=200")?;
        let guilds = guilds.as_array().ok_or("Invalid bot membership metadata")?;
        let mut reports = Vec::new();
        for guild in guilds {
            let id = guild["id"]
                .as_str()
                .and_then(|s| s.parse::<DiscordId>().ok())
                .ok_or("Invalid guild ID")?;
            let member = self.metadata(&format!("/guilds/{id}/members/{}", self.bot_id))?;
            let roles = self.metadata(&format!("/guilds/{id}/roles"))?;
            let roles = roles.as_array().ok_or("Invalid role metadata")?;
            let channels = self.metadata(&format!("/guilds/{id}/channels"))?;
            let channels = channels.as_array().ok_or("Invalid channel metadata")?;
            let (mut evaluated, mut visible, mut history, mut manage, mut admin, mut unknown) = (0, 0, 0, 0, false, 0);
            let mut visible_types = HashMap::<u64, usize>::new();
            for channel in channels.iter().filter(|c| c["type"].as_u64() != Some(4)) {
                match discord_permissions::effective(&id.to_string(), &self.bot_id.to_string(), &member, roles, channel)
                {
                    Ok(mut permissions) => {
                        if guild["owner"].as_bool() == Some(true) {
                            permissions = u128::MAX;
                        }
                        evaluated += 1;
                        visible += usize::from(permissions & discord_permissions::VIEW != 0);
                        if permissions & discord_permissions::VIEW != 0 {
                            *visible_types
                                .entry(channel["type"].as_u64().ok_or("Invalid channel type metadata")?)
                                .or_default() += 1;
                        }
                        history += usize::from(
                            permissions & (discord_permissions::VIEW | discord_permissions::HISTORY)
                                == (discord_permissions::VIEW | discord_permissions::HISTORY),
                        );
                        manage += usize::from(permissions & discord_permissions::MANAGE_ROLES != 0);
                        admin |= permissions == u128::MAX;
                    }
                    Err(_) => unknown += 1,
                }
            }
            reports.push(json!({"guild_id":id,"administrator_or_owner":admin,"channels_evaluated":evaluated,"channels_with_view_permission":visible,"visible_channel_types":visible_types,"channels_with_view_and_history_permission":history,"channels_with_manage_permissions_capability":manage,"channels_with_unknown_permissions":unknown}));
        }
        let bound_channels = channel::settings(CHANNEL).bindings.len();
        let report = json!({"dm_only_bridge":bound_channels == 0,"bound_channels":bound_channels,"audit_server_message_requests_made":0,"audit_server_permission_changes_made":0,"membership_list_complete":guilds.len()<200,"servers":reports});
        checkpoint(
            config::state("discord-permission-audit.json")?,
            &serde_json::to_vec(&report).map_err(|_| "Could not encode permission audit")?,
        )?;
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|_| "Could not encode permission audit")?
        );
        Ok(())
    }
    fn diagnose(&self) -> Result<(), &'static str> {
        // Emit only selected non-secret installation metadata, never raw API bodies.
        let response = self
            .client
            .get(format!("{API}/oauth2/applications/@me"))
            .send()
            .map_err(|_| "Application metadata request failed.")?;
        if !response.status().is_success() {
            return Err("Discord denied application metadata access.");
        }
        let app: Value = response.json().map_err(|_| "Invalid application metadata response.")?;
        let app_id = app["id"]
            .as_str()
            .and_then(|s| s.parse::<DiscordId>().ok())
            .ok_or("Invalid application ID.")?;
        let response = self
            .client
            .get(format!("{API}/users/@me/guilds"))
            .query(&[("limit", "200")])
            .send()
            .map_err(|_| "Bot server membership request failed.")?;
        if !response.status().is_success() {
            return Err("Discord denied bot server membership access.");
        }
        let guilds: Vec<Value> = response.json().map_err(|_| "Invalid bot server membership response.")?;
        let owner = Policy::load()?
            .principals
            .into_iter()
            .find(|p| p.role == identity::Role::Architect)
            .and_then(|p| p.user_id)
            .ok_or("No architect Discord ID is configured for the membership diagnostic.")?;
        let mut shared = 0;
        let mut unknown = 0;
        for guild in &guilds {
            let Some(id) = guild["id"].as_str().and_then(|s| s.parse::<DiscordId>().ok()) else {
                continue;
            };
            match self.client.get(format!("{API}/guilds/{id}/members/{owner}")).send() {
                Ok(r) if r.status().is_success() => shared += 1,
                Ok(r) if r.status().as_u16() == 404 => {}
                _ => unknown += 1,
            }
        }
        let report = json!({"application_id":app_id,"bot_id":self.bot_id,"bot_servers_checked":guilds.len(),"membership_list_complete":guilds.len()<200,"shared_servers_with_architect":shared,"membership_checks_unknown":unknown,"bot_public":app["bot_public"].as_bool(),"bot_require_code_grant":app["bot_require_code_grant"].as_bool(),"installation_contexts":app["integration_types_config"].as_object().map(|o|o.keys().cloned().collect::<Vec<_>>()),"server_install_url":format!("https://discord.com/oauth2/authorize?client_id={app_id}&scope=bot&permissions=0")});
        checkpoint(
            config::state("discord-installation.json")?,
            &serde_json::to_vec(&report).map_err(|_| "Could not save installation diagnostic.")?,
        )?;
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|_| "Could not encode diagnostic report.")?
        );
        Ok(())
    }
    fn connect(spawner: &control_effect::spawn::Spawner) -> Result<Self, &'static str> {
        let token = credential()?;
        let header = zeroize::Zeroizing::new(format!("Bot {}", token.as_str()));
        let mut auth = HeaderValue::from_str(&header).map_err(|_| "Invalid Discord credential format.")?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let client = Client::builder()
            .default_headers(headers)
            .user_agent("DiscordBot (https://github.com/fennecs/control, 0.1)")
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "Could not construct Discord client.")?;
        let response = client
            .get(format!("{API}/users/@me"))
            .send()
            .map_err(|_| "Discord connection failed.")?;
        if !response.status().is_success() {
            return Err("Discord rejected the bot credential. Check DISCORD_TOKEN locally.");
        }
        let user: Value = response.json().map_err(|_| "Invalid Discord identity response.")?;
        if user["bot"].as_bool() != Some(true) {
            return Err("The configured credential does not identify a Discord bot.");
        }
        let bot_id = user["id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or("Invalid Discord bot ID.")?;
        Ok(Self {
            client,
            token,
            bot_id,
            bot_name: user["username"].as_str().unwrap_or("Control").into(),
            state: Default::default(),
            channel: std::cell::RefCell::new(Channel::open(CHANNEL, spawner)),
            tag: components::tag(),
        })
    }
    fn status(&self, routes: &[Route], bound_channels: usize, ready: bool, message: &str) {
        let value = json!({"ready":ready,"updated_unix":now(),"message":message,"bot_id":self.bot_id,"bot_name":self.bot_name,"dm_users":routes.iter().filter_map(|r|r.recipient).collect::<Vec<_>>(),"bound_channels":bound_channels,"transport":"REST / direct messages; gateway for buttons and bound channels"});
        if let (Ok(bytes), Ok(path)) = (serde_json::to_vec(&value), config::state("discord-status.json")) {
            let _ = checkpoint(path, &bytes);
        }
    }
    fn routes(&self, previous: &[Route]) -> Result<Vec<Route>, &'static str> {
        let policy = Policy::load()?;
        let mut routes = Vec::new();
        for principal in policy.principals {
            let Some(user) = principal.user_id else {
                continue;
            };
            if let Some(route) = previous.iter().find(|r| r.recipient == Some(user)) {
                routes.push(route.clone());
                continue;
            }
            let response = self
                .client
                .post(format!("{API}/users/@me/channels"))
                .json(&json!({"recipient_id":user}))
                .send()
                .map_err(|_| "Could not open an authorized DM channel.")?;
            if response.status().as_u16() == 429 {
                return Err("Discord rate-limited DM setup; the bridge will retry.");
            }
            if !response.status().is_success() {
                eprintln!(
                    "An authorized DM channel could not be opened; check bot access and recipient privacy settings."
                );
                continue;
            }
            let row: Value = response.json().map_err(|_| "Invalid DM channel response.")?;
            let channel = dm_channel(&row, user).ok_or("Discord returned a mismatched DM recipient.")?;
            routes.push(Route {
                channel,
                recipient: Some(user),
            });
        }
        let bindings = DmBindings {
            recipients: routes
                .iter()
                .filter_map(|r| {
                    r.recipient.map(|user_id| DmBinding {
                        user_id,
                        channel_id: r.channel,
                    })
                })
                .collect(),
        };
        checkpoint(
            config::state("discord-dm-bindings.json")?,
            &serde_json::to_vec(&bindings).map_err(|_| "Could not encode DM bindings.")?,
        )?;
        Ok(routes)
    }
    fn reply(&self, channel: DiscordId, content: &str) -> bool {
        self.send(channel, content, None).is_ok()
    }
    fn snapshot(&self) -> Result<std::rc::Rc<Snapshot>, &'static str> {
        Ok(self.state.borrow_mut().load(&config::state_directory()?))
    }
    /// Posts a message. A `nonce` makes Discord drop a repeat of the same send
    /// (a retry after a crash or a lost response) instead of posting it twice.
    fn send(&self, channel: DiscordId, content: &str, nonce: Option<&str>) -> Sent {
        let content: String = content.chars().take(1800).collect();
        let body = match nonce {
            Some(nonce) => {
                json!({"content":content,"allowed_mentions":{"parse":[]},"nonce":nonce,"enforce_nonce":true})
            }
            None => json!({"content":content,"allowed_mentions":{"parse":[]}}),
        };
        self.send_body(channel, &body).map_err(Failure::sent)
    }
    /// Posts Markdown split across Discord's character limit cleanly.
    fn send_markdown(&self, channel: DiscordId, content: &str, key_prefix: Option<&str>) -> Sent {
        let parts = channel::split(content, 1800);
        let mut last = None;
        for (index, part) in parts.iter().enumerate() {
            let key = key_prefix.map(|prefix| nonce(&format!("{prefix}:{index}")));
            last = self.send(channel, part, key.as_deref())?;
        }
        Ok(last)
    }
    /// Only bound DM channels whose recipient may run tasks, or channels
    /// explicitly configured in `channels.json`, are written to.
    fn allowed(&self, channel: DiscordId) -> Result<(), Option<Duration>> {
        let settings = channel::settings(CHANNEL);
        if settings.allows_outbound(&channel.to_string()) {
            return Ok(());
        }
        let bindings = DmBindings::load().map_err(|_| Some(Duration::from_secs(5)))?;
        let policy = Policy::load().map_err(|_| Some(Duration::from_secs(5)))?;
        if channel_write_allowed(channel, &settings, &bindings, &policy) {
            Ok(())
        } else {
            Err(None)
        }
    }
    /// Posts a message body, with the credential redacted from its text.
    fn send_body(&self, channel: DiscordId, body: &Value) -> Result<Option<DiscordId>, Failure> {
        if let Err(delay) = self.allowed(channel) {
            return match delay {
                Some(delay) => Err(Failure::Retry(delay)),
                None => {
                    eprintln!("Discord refused outbound post to channel {channel} (unbound or unauthorized).");
                    Err(Failure::Refused)
                }
            };
        }
        let text = body.to_string();
        let body = if text.contains(self.token.as_str()) {
            serde_json::from_str(&text.replace(self.token.as_str(), "[REDACTED]")).map_err(|_| Failure::Refused)?
        } else {
            body.clone()
        };
        Self::outcome(
            channel,
            self.client
                .post(format!("{API}/channels/{channel}/messages"))
                .json(&body)
                .send(),
        )
    }
    fn outcome(
        channel: DiscordId,
        response: reqwest::Result<reqwest::blocking::Response>,
    ) -> Result<Option<DiscordId>, Failure> {
        match response {
            Ok(r) if r.status().is_success() => Ok(r.json::<Value>().ok().and_then(|v| v["id"].as_str()?.parse().ok())),
            Ok(r) if r.status().as_u16() == 429 => Err(Failure::Retry(retry_after(r))),
            Ok(r) if r.status().as_u16() == 400 => {
                eprintln!("Discord rejected outbound post to channel {channel} (HTTP 400).");
                Err(Failure::Invalid)
            }
            // Other 4xx (403, 404, 50007 cannot DM user, ...) will not succeed on retry.
            Ok(r) if r.status().is_client_error() => {
                eprintln!(
                    "Discord refused outbound post to channel {channel} (HTTP {}).",
                    r.status().as_u16()
                );
                Err(Failure::Refused)
            }
            _ => Err(Failure::Retry(Duration::from_secs(5))),
        }
    }
    /// Decides a button press or modal answer through the channel core, as
    /// a typed reply would, if it comes from an operator in their own DM.
    fn press(&self, routes: &[Route], press: &components::Press) {
        let Some(route) = routes
            .iter()
            .find(|r| r.channel == press.channel && r.recipient == Some(press.user))
        else {
            return;
        };
        let (settings, operating) = operators(std::slice::from_ref(route));
        let Some(to) = operating.iter().find(|to| to.person == press.user.to_string()) else {
            return;
        };
        let pressed = self.channel.borrow_mut().press(
            self,
            &settings,
            to,
            &press.message,
            &press.action,
            press.text.as_deref(),
        );
        if let channel::Pressed::Reply(text) = pressed {
            let _ = self.reply(route.channel, &text);
        }
    }
    /// Handles a guild channel `MESSAGE_CREATE` event strictly for explicitly
    /// bound channels with a pinned `chat_id` and authorized senders.
    fn guild_message(&self, seen: &mut SeenMessages, msg: &gateway::GuildMessage) {
        if !seen.insert(msg.message_id) {
            return;
        }
        let settings = channel::settings(CHANNEL);
        let Ok(policy) = Policy::load() else {
            return;
        };
        match plan_guild_message(&settings, &policy, self.bot_id, msg) {
            GuildAction::Ignore => {}
            GuildAction::OperatorCommand { to, routed, text } => {
                let mut channel = self.channel.borrow_mut();
                // Guarantee the command applies strictly to `to.home` (`binding.chat_id`),
                // never to any stale `ledger.active` selection.
                channel.ledger.select(&to, None);
                let outcome = channel.run(self, &settings, &to, routed, &text);
                drop(channel);
                let _ = self.send_markdown(msg.channel_id, &outcome, None);
            }
            GuildAction::SendChat {
                chat_id,
                text,
                allow_commands,
            } => {
                let outcome = self
                    .channel
                    .borrow_mut()
                    .send_bound_chat(&settings, &chat_id, &text, allow_commands);
                let _ = self.send_markdown(msg.channel_id, &outcome, None);
            }
        }
    }
    fn receive(&self, route: &Route, cursors: &mut HashMap<String, String>) -> Result<bool, &'static str> {
        let recipient = route
            .recipient
            .ok_or("Server-channel reads are disabled: this bridge is DM-only.")?;
        identity::authorize(&route.actor(recipient).ok_or("Invalid DM route")?, Action::Task)?;
        let channel = route.channel.to_string();
        let (settings, operating) = operators(std::slice::from_ref(route));
        let endpoint = format!("{API}/channels/{channel}/messages");
        if !cursors.contains_key(&channel) {
            let response = self
                .client
                .get(&endpoint)
                .query(&[("limit", "1")])
                .send()
                .map_err(|_| "Discord channel connection failed.")?;
            if !response.status().is_success() {
                return Err("Discord denied access to a configured conversation.");
            }
            let rows: Vec<Value> = response.json().map_err(|_| "Invalid Discord history response.")?;
            cursors.insert(
                channel.clone(),
                rows.first().and_then(|r| r["id"].as_str()).unwrap_or("0").into(),
            );
            return Ok(true);
        }
        let response = self
            .client
            .get(&endpoint)
            .query(&[("limit", "100"), ("after", cursors[&channel].as_str())])
            .send()
            .map_err(|_| "Discord message read failed.")?;
        if response.status().as_u16() == 429 {
            std::thread::sleep(retry_after(response).min(Duration::from_secs(30)));
            return Ok(false);
        }
        if !response.status().is_success() {
            return Err("Discord message read rejected; check bot access.");
        }
        let mut rows: Vec<Value> = response.json().map_err(|_| "Invalid Discord message response.")?;
        rows.sort_by_key(|r| r["id"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0));
        for row in rows {
            let Some(id) = row["id"].as_str().and_then(|s| s.parse::<DiscordId>().ok()) else {
                continue;
            };
            // An operator's decisions, navigation and messages to other chats
            // go through the shared operator interface instead of the DM chat.
            // They are consumed before they run, so a crash cannot repeat one.
            let text = row["content"].as_str().unwrap_or("");
            let next = sender(&row, route, self.bot_id).and_then(|user| {
                let to = operating.iter().find(|to| to.person == user.to_string())?;
                let replied = row["message_reference"]["message_id"].as_str();
                let routed = self.channel.borrow().route(&settings, to, Inbound { replied, text })?;
                Some((to, routed))
            });
            if let Some((to, routed)) = next {
                cursors.insert(channel.clone(), id.to_string());
                save_cursors(cursors)?;
                let outcome = self.channel.borrow_mut().run(self, &settings, to, routed, text);
                let _ = self.reply(route.channel, &outcome);
                continue;
            }
            if let Some(message) = incoming(&row, route, self.bot_id) {
                let actor = message.actor();
                if identity::authorize(&actor, message.action).is_ok() {
                    let native =
                        if message.action == Action::Improve && ["on", "off"].contains(&message.objective.as_str()) {
                            Some(format!(
                                "Improve mode change queued.\n{}",
                                discord::chat_link(&actor).unwrap_or_default()
                            ))
                        } else if message.action == Action::Task {
                            discord::native_reply(&actor, &message.objective)
                        } else {
                            None
                        };
                    let path = config::state("discord-inbox")?.join(format!("{id}.json"));
                    // Already written or ingested before the cursor checkpoint: do not acknowledge twice.
                    let duplicate =
                        Path::new(&path).exists() || self.snapshot()?.discord_seen.contains(&id.to_string());
                    if !duplicate {
                        checkpoint(
                            &path,
                            &serde_json::to_vec(&message).map_err(|_| "Could not encode Discord task.")?,
                        )?;
                    }
                    if duplicate && native.is_none() {
                    } else if message
                        .objective
                        .strip_prefix("/cancel")
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
                    {
                        let link = discord::chat_link(&actor).unwrap_or_default();
                        let _ = self.reply(route.channel, &format!("Cancellation queued.\n{link}"));
                    } else if message
                        .objective
                        .strip_prefix("/steer")
                        .is_some_and(|tail| tail.starts_with(char::is_whitespace))
                    {
                        let link = discord::chat_link(&actor).unwrap_or_default();
                        let _ = self.reply(
                            route.channel,
                            &format!("Queued for the next turn; the current task keeps running.\n{link}"),
                        );
                    } else if let Some(reply) = native {
                        if !self.reply(route.channel, &reply) {
                            return Ok(false);
                        }
                    } else {
                        let link = discord::chat_link(&actor).unwrap_or_default();
                        let _ = self.reply(
                            route.channel,
                            &format!(
                                "Received.\nContinue on this laptop: {link}\nI’ll reply here when the task finishes."
                            ),
                        );
                    }
                } else if identity::authorize(&actor, Action::Task).is_ok() {
                    let _=self.reply(route.channel,"Only the architect can request Control source changes. You can still DM me a normal task in your own isolated workspace.");
                }
            } else if let Some(reason) = rejected(&row, route, self.bot_id)
                && route
                    .recipient
                    .and_then(|user| route.actor(user))
                    .is_some_and(|actor| identity::authorize(&actor, Action::Task).is_ok())
            {
                let _ = self.reply(route.channel, reason);
            }
            cursors.insert(channel.clone(), id.to_string());
        }
        Ok(true)
    }
    /// One delivery attempt honouring per-receipt backoff. Permanent refusals are recorded and not retried.
    fn attempt(&self, receipt: &str, channel: DiscordId, content: &str, outbound: &mut Outbound) -> bool {
        if outbound.backoff.get(receipt).is_some_and(|(until, _)| now() < *until) {
            return false;
        }
        match self.send(channel, content, Some(&nonce(receipt))) {
            Ok(_) => {
                outbound.backoff.remove(receipt);
                true
            }
            Err(Some(delay)) => {
                let failures = outbound.backoff.get(receipt).map_or(0, |(_, n)| *n) + 1;
                let wait = delay.as_secs().max(5u64 << failures.min(7)).min(600);
                outbound.backoff.insert(receipt.into(), (now() + wait, failures));
                false
            }
            Err(None) => {
                eprintln!("Discord refused a delivery permanently; it will not be retried.");
                outbound.backoff.remove(receipt);
                outbound.undelivered.insert(receipt.into());
                if let Ok(path) = config::state("discord-undelivered.json") {
                    let _ = serde_json::to_vec(&outbound.undelivered)
                        .map_err(|_| "")
                        .and_then(|b| checkpoint(path, &b));
                }
                true
            }
        }
    }
    /// Follows Control's delivery outbox from this bridge's cursor; receipts make
    /// at-least-once events exactly-once messages.
    fn deliver(&self, routes: &[Route], outbound: &mut Outbound) -> Result<(), &'static str> {
        // Receipts that could not be saved are retried until they are.
        if outbound.unsaved {
            let _ = outbound.save_receipts();
        }
        let events = control_delivery::read(&control_delivery::path()?, outbound.cursor)
            .map_err(|_| "Could not read the delivery outbox.")?;
        // Recipients who receive design questions as operator requests.
        let (forwarding, operating) = operators(routes);
        let questions: Vec<DiscordId> = if forwarding.enabled
            && forwarding.chats.is_empty()
            && forwarding.kinds.contains(&operator::Kind::Question)
        {
            operating.iter().filter_map(|to| to.conversation.parse().ok()).collect()
        } else {
            Vec::new()
        };
        let mut authorize = identity::authorizer();
        // Events parked until their authorization or route is available again;
        // anything not yet retried stays parked if a receipt cannot be saved.
        let mut parked = std::mem::take(&mut outbound.parked).into_iter();
        while let Some(run) = parked.next() {
            match self.deliver_one(&run, routes, &questions, outbound, &mut authorize) {
                Ok(Outcome::Done) => {}
                Ok(_) => outbound.parked.push(run),
                Err(error) => {
                    outbound.parked.push(run);
                    outbound.parked.extend(parked);
                    return Err(error);
                }
            }
        }
        for (run, next) in &events {
            match self.deliver_one(run, routes, &questions, outbound, &mut authorize)? {
                Outcome::Done => {}
                // Parking never drops an event: with the set full, the cursor holds.
                Outcome::Park if outbound.parked.len() < PARKED => outbound.parked.push(run.clone()),
                // A transient send failure holds the cursor: retried next poll.
                Outcome::Park | Outcome::Stop => break,
            }
            outbound.cursor = *next;
        }
        Ok(())
    }
    fn deliver_one(
        &self,
        run: &control_delivery::Delivery,
        routes: &[Route],
        questions: &[DiscordId],
        outbound: &mut Outbound,
        authorize: &mut impl FnMut(&Actor, Action) -> Result<identity::Workspace, &'static str>,
    ) -> Result<Outcome, &'static str> {
        {
            {
                let (actor, action, status) = (&run.actor, run.action, run.status.as_str());
                let receipt = format!("{}:{status}", run.run);
                let (channel, direct) = match actor {
                    Actor::DiscordDm { channel_id, .. } => (*channel_id, true),
                    _ => return Ok(Outcome::Done),
                };
                if status == "waiting" && !run.question.is_null() && questions.contains(&channel) {
                    return Ok(Outcome::Done);
                }
                // A withdrawn question only closes its earlier message; its run ending is no news.
                if status == "cancelled" && !run.question["withdrawn"].is_null() {
                    return Ok(Outcome::Done);
                }
                if (!run.source.starts_with("discord:") && run.chat.is_none())
                    || !control_delivery::DELIVERABLE.contains(&status)
                    || outbound.delivered.contains(&receipt)
                {
                    return Ok(Outcome::Done);
                }
                // Policy files or a DM route can be unavailable for a moment.
                if authorize(actor, action).is_err()
                    || !routes
                        .iter()
                        .any(|r| r.channel == channel && r.recipient.is_some() == direct)
                {
                    return Ok(Outcome::Park);
                }
                let decision = (status == "waiting").then(|| design_report(&run.question)).flatten();
                let report = if let Some(report) = decision.as_deref() {
                    report
                } else if action == Action::Improve && !direct {
                    "Architect report: open the authenticated operator website."
                } else if run.report.is_empty() {
                    "No report was produced."
                } else {
                    run.report.as_str()
                };
                let link = discord::session_link(actor, run.chat.as_deref()).unwrap_or_default();
                if !self.attempt(
                    &receipt,
                    channel,
                    &delivery_message(run.change.as_ref(), status, &link, report),
                    outbound,
                ) {
                    return Ok(Outcome::Stop);
                }
                outbound.delivered.insert(receipt);
                outbound.unsaved = true;
                let _ = outbound.save_receipts();
                Ok(Outcome::Done)
            }
        }
    }
    /// Worker-queued notices (for example a DM that could not become a task).
    fn outbox(&self, routes: &[Route], outbound: &mut Outbound) -> Result<(), &'static str> {
        let directory = config::state("discord-outbox")?;
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for entry in entries.flatten().take(64) {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_symlink())
                || path.extension().and_then(|s| s.to_str()) != Some("json")
            {
                continue;
            }
            let notice: Value = load_json(&path);
            let (Some(channel), Some(user), Some(text)) = (
                notice["channel_id"].as_str().and_then(|s| s.parse::<DiscordId>().ok()),
                notice["user_id"].as_str().and_then(|s| s.parse::<DiscordId>().ok()),
                notice["text"].as_str(),
            ) else {
                let _ = fs::remove_file(&path);
                continue;
            };
            if !routes.iter().any(|r| r.channel == channel && r.recipient == Some(user)) {
                continue;
            }
            let receipt = format!("outbox:{}", entry.file_name().to_string_lossy());
            if self.attempt(&receipt, channel, text, outbound) {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }
}
/// Deliveries kept for retry while authorization or a route is unavailable.
const PARKED: usize = 256;
/// What a delivery attempt left to do.
#[derive(PartialEq, Eq)]
enum Outcome {
    /// Skipped, already delivered, delivered now or refused for good.
    Done,
    /// Not deliverable right now (authorization or route unavailable): retry.
    Park,
    /// The send failed transiently: retry from this event.
    Stop,
}
#[derive(Default)]
struct Outbound {
    /// Position in the delivery outbox; starts at the beginning on launch and
    /// relies on receipts to skip what was already sent.
    cursor: control_delivery::Cursor,
    /// Events waiting for authorization or a route, at most `PARKED`.
    parked: Vec<control_delivery::Delivery>,
    /// Delivered receipts not yet saved; saving is retried every poll.
    unsaved: bool,
    delivered: HashSet<String>,
    undelivered: HashSet<String>,
    backoff: HashMap<String, (u64, u32)>,
}
impl Outbound {
    fn save_receipts(&mut self) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(&self.delivered).map_err(|_| "Could not encode delivery progress.")?;
        checkpoint(config::state("discord-delivered.json")?, &bytes)?;
        self.unsaved = false;
        Ok(())
    }
}
/// Bounded deduplication set for gateway guild messages so reconnects never replay a turn.
#[derive(Default)]
struct SeenMessages {
    set: HashSet<DiscordId>,
    order: VecDeque<DiscordId>,
}
impl SeenMessages {
    const LIMIT: usize = 1024;
    fn insert(&mut self, id: DiscordId) -> bool {
        if !self.set.insert(id) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > Self::LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        true
    }
}
fn run(spawner: &control_effect::spawn::Spawner, check_only: bool) -> Result<(), &'static str> {
    Policy::load()?;
    fs::create_dir_all(config::state("discord-inbox")?).map_err(|_| "Could not create bridge inbox.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(config::state_directory()?, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not restrict local bridge storage.")?;
    }
    let bridge = Bridge::connect(spawner)?;
    let mut routes = bridge.routes(&[])?;
    let initial_settings = channel::settings(CHANNEL);
    if routes.is_empty() && initial_settings.bindings.is_empty() {
        return Err("No accessible bound Discord DM recipients or channel bindings.");
    }
    println!(
        "Discord bot: {} / {}. DM conversations: {}. Bound channels: {}.",
        bridge.bot_name,
        bridge.bot_id,
        routes.iter().filter(|r| r.recipient.is_some()).count(),
        initial_settings.bindings.len()
    );
    if check_only {
        bridge.status(
            &routes,
            initial_settings.bindings.len(),
            false,
            "Connection checked; bridge not started.",
        );
        return Ok(());
    }
    let mut cursors: HashMap<String, String> = load_json(config::state("discord-cursors.json")?);
    let mut outbound = Outbound {
        delivered: load_json(config::state("discord-delivered.json")?),
        undelivered: load_json(config::state("discord-undelivered.json")?),
        ..Default::default()
    };
    let desired_intents = Arc::new(AtomicU64::new(desired_gateway_intents(&initial_settings)));
    let events = gateway::spawn(
        spawner,
        bridge.token.clone(),
        bridge.tag.clone(),
        bridge.bot_id,
        Arc::clone(&desired_intents),
    );
    let mut seen_guild = SeenMessages::default();
    let mut refresh = now();
    loop {
        if now().saturating_sub(refresh) >= 60 {
            match bridge.routes(&routes) {
                Ok(updated) => routes = updated,
                Err(m) => eprintln!("{m}"),
            };
            refresh = now();
        }
        let mut ready = false;
        for route in &routes {
            match bridge.receive(route, &mut cursors) {
                Ok(ok) => ready |= ok,
                Err(m) => eprintln!("{m}"),
            };
        }
        // Transient storage or Discord failures are logged; the bridge keeps polling.
        if let Err(m) = save_cursors(&cursors) {
            eprintln!("{m}");
        }
        if let Err(m) = bridge
            .deliver(&routes, &mut outbound)
            .and_then(|()| bridge.outbox(&routes, &mut outbound))
        {
            eprintln!("{m}");
        }
        let (settings, recipients) = operators(&routes);
        desired_intents.store(desired_gateway_intents(&settings), Ordering::Relaxed);
        if routes.is_empty() && !settings.bindings.is_empty() {
            ready = true;
        }
        if let Err(m) = bridge.channel.borrow_mut().follow(&bridge, &settings, &recipients) {
            eprintln!("{m}");
        }
        bridge.status(
            &routes,
            settings.bindings.len(),
            ready,
            if ready {
                if settings.bindings.is_empty() {
                    "Listening for DMs from bound users."
                } else {
                    "Listening for DMs and bound channels."
                }
            } else {
                "Discord read unavailable; retrying."
            },
        );
        // Wait for the next poll, handling button presses and guild messages as they arrive.
        let next = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match events.recv_timeout(next.saturating_duration_since(std::time::Instant::now())) {
                Ok(gateway::GatewayEvent::Press(press)) => bridge.press(&routes, &press),
                Ok(gateway::GatewayEvent::GuildMessage(message)) => bridge.guild_message(&mut seen_guild, &message),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(next.saturating_duration_since(std::time::Instant::now()));
                    break;
                }
            }
        }
    }
}
/// `spawner` starts the gateway service.
pub fn command(spawner: &control_effect::spawn::Spawner, args: &[String]) {
    if args.iter().any(|a| a == "--audit-server-permissions") {
        if let Err(m) = Bridge::connect(spawner).and_then(|bridge| bridge.audit_permissions()) {
            eprintln!("{m}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--channel") {
        eprintln!(
            "Use `control channels bind CHANNEL_ID --mode post_only|mention_only|respond_all` to bind a server channel."
        );
        std::process::exit(1);
    }
    if args.iter().any(|a| a == "--diagnose") {
        if let Err(m) = Bridge::connect(spawner).and_then(|bridge| bridge.diagnose()) {
            eprintln!("{m}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--bind") {
        let result = (|| -> Result<(), &'static str> {
            let mut policy = Policy::load()?;
            policy.bind(
                args.get(2).ok_or("Missing principal label")?,
                args.get(3).ok_or("Missing Discord ID")?.parse()?,
            )?;
            policy.save()
        })();
        if let Err(m) = result {
            eprintln!("{m}");
            std::process::exit(1);
        }
        println!("Discord policy updated. No .env file was read.");
        return;
    }
    let check = args.iter().any(|s| s == "--check");
    if !check && !args.iter().any(|s| s == "--enable") {
        println!(
            "Discord bridge is off. Use --check to verify bot access or --enable to listen for DMs. No .env file was read."
        );
        return;
    }
    if let Err(message) = run(spawner, check) {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
