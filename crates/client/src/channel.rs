//! Operator messaging channels: Discord now, and Telegram, WhatsApp or Slack as
//! further adapters. An adapter implements [`Transport`] (posting into its
//! service) and pushes each inbound message to [`Channel::route`] and
//! [`Channel::run`]. A push suits both polling services and webhook services.
//! Everything else is written once here: request forwarding, the routing table,
//! reply-to-decision commands, chat navigation and steering, and relaying replies.
//! The core reaches Control only through the operator interface the TUI uses
//! (`client::operator` and `client::chats` over [`Hive`]). Platform IDs are
//! opaque strings, so no service's types appear here.
//!
//! Configuration is per channel in the configuration directory's `channels.json`:
//! `{"discord":{"enabled":true,"kinds":["question","bot","port"],"chats":[]}}`.
//! Forwarding is opt-in: a channel without `"enabled":true` forwards no
//! requests. Commands and steering (`help`, `chats`, `resume`, `new`, `use`)
//! do not depend on it; the adapter decides who may use them by identity.
//! Each channel's routing table is `channels/NAME.json` in the state directory.
use super::chats::{self, Navigation, navigation};
use super::operator::{self, Kind, Pending};
use super::{Hive, updates::Updates};
use control_effect::spawn::Spawner;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub mod request;
pub use request::{Refusal, Request, Settled};

/// What a messaging service supports; the core degrades to plain text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// A message can reply to an earlier one (reply-to routing).
    pub replies: bool,
    pub threads: bool,
    /// Structured requests with actions ([`Transport::post_request`]).
    pub buttons: bool,
    pub edits: bool,
    pub attachments: bool,
    /// Only one-to-one conversations are used.
    pub direct_only: bool,
    /// The longest message text, in characters.
    pub max_text: usize,
}

/// One person in one conversation, both as the service names them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recipient {
    pub person: String,
    pub conversation: String,
    /// The chat this conversation already owns, if the adapter keeps one (a
    /// Discord DM's own chat); `/resume` with it returns there.
    pub home: Option<String>,
}

/// An inbound message from a recipient. A button press arrives as its label
/// in reply to the message that carried it.
#[derive(Clone, Copy, Debug)]
pub struct Inbound<'a> {
    pub replied: Option<&'a str>,
    pub text: &'a str,
}

/// The outcome of posting a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Posted {
    /// Posted, with the service's message ID when it returns one.
    Sent(Option<String>),
    /// A transient failure; it is retried later with the same key.
    Retry,
    /// A permanent refusal; it is not retried.
    Refused,
}

/// Transport and rendering for one messaging service.
pub trait Transport {
    fn capabilities(&self) -> Capabilities;
    /// Post `text` to `to`, as a reply to `reply_to` when given. `key` is the
    /// same for retries of one message, so a service with idempotency keys or
    /// nonces can drop duplicates.
    fn post(&self, to: &Recipient, text: &str, reply_to: Option<&str>, key: &str) -> Posted;
    /// Replace an earlier message's text, where `capabilities().edits`.
    fn edit(&self, _to: &Recipient, _message: &str, _text: &str) -> Posted {
        Posted::Refused
    }
    /// Post an operator request, where `capabilities().buttons`, as a
    /// structured message whose actions come back through
    /// [`Channel::press`]. `text` is the plain rendering, which the default
    /// posts for services without rich messages.
    fn post_request(&self, to: &Recipient, _request: &Request, text: &str, key: &str) -> Posted {
        self.post(to, text, None, key)
    }
    /// Mark a request's message decided or closed (for example by removing
    /// its buttons), where `capabilities().edits`.
    fn settle(&self, _to: &Recipient, _message: &str, _settled: &Settled) -> Posted {
        Posted::Refused
    }
}

pub use control_protocol::channel::{
    ADAPTERS, BindingMode, ChannelBinding, MAX_ALLOWED_SENDERS, MAX_BINDINGS, MAX_OUTBOUND_MESSAGE_CHARS,
    MAX_OUTBOUND_QUEUE, OutboundPost, Settings, all_settings, brief_due, enqueue_outbound, has_outbound_bindings,
    known_adapter, outbound_dir, save_settings, settings, split, utc_date, validate_outbound_message,
};

/// Notifications and relayed replies kept for reply routing; older ones age out.
const LIMIT: usize = 512;
/// Recent chats listed by `/chats`.
pub const RECENT: usize = 15;

/// A request notification: which message stands for which request in which chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    pub person: String,
    pub conversation: String,
    pub message: String,
    /// The top-level chat the decision is sent to.
    pub chat: String,
    pub kind: Kind,
    pub id: String,
    #[serde(default)]
    pub loopback: bool,
    /// Decided through this message, or seen no longer pending; its actions
    /// are refused (typed replies still reach the server, which rechecks).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled: bool,
    /// Posted as a structured request with actions, so settling edits it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub actions: bool,
}
/// Every pending request in a `control.requests.list` view, as (chat, kind, ID).
fn open_requests(groups: &Value) -> std::collections::HashSet<(&str, Kind, &str)> {
    groups
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| Some((group["chat_id"].as_str()?, group)))
        .flat_map(|(chat, group)| operator::pending(group).into_iter().map(move |p| (chat, p.kind, p.id)))
        .collect()
}
impl Notice {
    pub fn pending(&self) -> Pending<'_> {
        Pending {
            kind: self.kind,
            id: &self.id,
            heading: Default::default(),
            body: "",
            usage: None,
            loopback: self.loopback,
        }
    }
}
/// The chat a conversation talks to after `/resume ID`, and how far its
/// replies have been relayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Active {
    pub person: String,
    pub conversation: String,
    pub chat: String,
    /// The next message index whose finished reply is relayed.
    pub delivered: usize,
    /// The chat's `control.chats.list` revision when last read.
    #[serde(default)]
    pub revision: Value,
}
/// A relayed chat reply, so replying to it continues that chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relayed {
    pub person: String,
    pub conversation: String,
    pub message: String,
    pub chat: String,
}

/// Delivery cursor for an explicitly bound external channel linked to a Control chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundCursor {
    pub channel_id: String,
    pub chat_id: String,
    /// The next message index whose finished reply will be delivered.
    pub delivered: usize,
    /// The chat's `control.chats.list` revision when last read.
    #[serde(default)]
    pub revision: Value,
}

/// One channel's routing table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ledger {
    pub notices: Vec<Notice>,
    pub active: Vec<Active>,
    pub relayed: Vec<Relayed>,
    /// Delivery cursors for explicitly bound channels (`ChannelBinding::chat_id`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound: Vec<BoundCursor>,
    /// The UTC date (`YYYY-MM-DD`) of the last intel brief delivered.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub briefed: String,
}
fn mine<'a>(to: &'a Recipient) -> impl Fn(&str, &str) -> bool + 'a {
    move |person, conversation| person == to.person && conversation == to.conversation
}
impl Ledger {
    pub fn sent(&self, to: &Recipient, chat: &str, kind: Kind, id: &str) -> bool {
        self.notices
            .iter()
            .any(|n| mine(to)(&n.person, &n.conversation) && n.chat == chat && n.kind == kind && n.id == id)
    }
    /// Keeps at most `LIMIT` notices, dropping settled ones first: an open
    /// request's notice is what stops it from being announced again.
    pub fn record(&mut self, notice: Notice) {
        self.notices.push(notice);
        let excess = self.notices.len().saturating_sub(LIMIT);
        let mut settled = self.notices.iter().filter(|n| n.settled).count().min(excess);
        self.notices.retain(|n| {
            let evict = n.settled && settled > 0;
            settled -= usize::from(evict);
            !evict
        });
        let excess = self.notices.len().saturating_sub(LIMIT);
        self.notices.drain(..excess);
    }
    /// The request a message refers to: a reply to its notification, or a
    /// typed command naming it. Only that recipient's notifications match.
    pub fn target(&self, to: &Recipient, inbound: Inbound<'_>) -> Option<&Notice> {
        let notices = self
            .notices
            .iter()
            .rev()
            .filter(|n| mine(to)(&n.person, &n.conversation));
        match inbound.replied {
            Some(message) => notices.into_iter().find(|n| n.message == message),
            None => {
                let (kind, id) = operator::named(inbound.text)?;
                notices.into_iter().find(|n| n.kind == kind && n.id == id)
            }
        }
    }
    pub fn active(&self, to: &Recipient) -> Option<&Active> {
        self.active.iter().find(|a| mine(to)(&a.person, &a.conversation))
    }
    /// Talk to `chat` from now on, relaying replies from message `delivered`;
    /// `None` returns to the conversation's own chat.
    pub fn select(&mut self, to: &Recipient, chat: Option<(String, usize)>) {
        self.active.retain(|a| !mine(to)(&a.person, &a.conversation));
        if let Some((chat, delivered)) = chat {
            self.active.push(Active {
                person: to.person.clone(),
                conversation: to.conversation.clone(),
                chat,
                delivered,
                revision: Value::Null,
            });
        }
    }
    pub fn bound_cursor(&self, channel_id: &str, chat_id: &str) -> Option<&BoundCursor> {
        self.bound
            .iter()
            .find(|cursor| cursor.channel_id == channel_id && cursor.chat_id == chat_id)
    }
    pub fn bound_cursor_mut(&mut self, channel_id: &str, chat_id: &str) -> &mut BoundCursor {
        if let Some(position) = self
            .bound
            .iter()
            .position(|cursor| cursor.channel_id == channel_id && cursor.chat_id == chat_id)
        {
            return &mut self.bound[position];
        }
        self.bound.push(BoundCursor {
            channel_id: channel_id.into(),
            chat_id: chat_id.into(),
            delivered: 0,
            revision: Value::Null,
        });
        self.bound.last_mut().expect("just pushed bound cursor")
    }
    pub fn relay(&mut self, relayed: Relayed) {
        self.relayed.push(relayed);
        let excess = self.relayed.len().saturating_sub(LIMIT);
        self.relayed.drain(..excess);
    }
    /// Where a message goes, in order: a decision for a notified request
    /// (only while `forwarding`), navigation, a reply to a relayed chat
    /// message, the selected chat. `None` leaves it to the adapter (a Discord
    /// DM's own chat).
    pub fn route(&self, to: &Recipient, inbound: Inbound<'_>, forwarding: bool) -> Option<Routed> {
        if forwarding && let Some(notice) = self.target(to, inbound) {
            return Some(Routed::Decide(notice.clone()));
        }
        if let Some(navigation) = navigation(inbound.text) {
            return Some(Routed::Navigate(navigation));
        }
        let relayed = inbound.replied.and_then(|message| {
            self.relayed
                .iter()
                .rev()
                .find(|r| mine(to)(&r.person, &r.conversation) && r.message == message)
        });
        relayed
            .map(|r| &r.chat)
            .or(self.active(to).map(|a| &a.chat))
            .map(|chat| Routed::Chat(chat.clone()))
    }
}

/// What an operator's message asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Routed {
    /// A decision for a notified request.
    Decide(Notice),
    /// `/chats`, `/resume ID` or `/new`.
    Navigate(Navigation),
    /// A message to a chat through `control.chat.send`.
    Chat(String),
    /// The command list.
    Help,
}

/// What became of an action pressed on a request message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Not one of the recipient's request messages from this node: say nothing.
    Ignored,
    /// Decided; the edited message shows the outcome.
    Settled,
    /// Tell the recipient this (an error, or the outcome when the message
    /// could not be edited).
    Reply(String),
}

/// `/chats`: the recent chats in a `control.chats.list` view, with how to
/// select one and how to return to this conversation's own chat.
pub fn chat_list(to: &Recipient, list: &Value) -> String {
    let recent = chats::recent(
        &chats::entries(list.as_array().map(Vec::as_slice).unwrap_or(&[])),
        RECENT,
    );
    let back = to
        .home
        .as_ref()
        .map(|home| format!(", /resume {home} for this conversation's own DM"))
        .unwrap_or_default();
    format!(
        "Recent DMs. Reply /resume ID to talk to one, /new for a new DM{back}.\n\n{}",
        chats::resume_list(&recent)
    )
}

/// One line for the design questions `settings` forwards that are still open
/// in `groups` (`control.requests.list`), with the oldest one's age; `None`
/// when none are. Sent once when a channel starts following again, instead of
/// announcing each question a second time.
pub fn still_open(settings: &Settings, groups: &Value) -> Option<String> {
    let ages = groups
        .as_array()
        .into_iter()
        .flatten()
        .filter(|group| {
            group["chat_id"]
                .as_str()
                .is_some_and(|chat| settings.forwards(chat, Kind::Question))
        })
        .flat_map(|group| group["pending_questions"].as_array().into_iter().flatten())
        .map(|question| question["age"].as_u64())
        .collect::<Vec<_>>();
    let oldest = ages
        .iter()
        .flatten()
        .max()
        .map(|seconds| format!(", the oldest for {}", operator::age(*seconds)))
        .unwrap_or_default();
    match ages.len() {
        0 => None,
        1 => Some(format!("Control · 1 decision still open{oldest}.")),
        n => Some(format!("Control · {n} decisions still open{oldest}.")),
    }
}
/// The notification for one pending request.
pub fn notice_text(title: &str, link: &str, pending: &Pending<'_>) -> String {
    let mut text = format!(
        "Control · {}\n{}",
        title.chars().take(100).collect::<String>(),
        pending.heading
    );
    if !pending.body.is_empty() {
        text.push_str(&format!("\n{}", pending.body.chars().take(1200).collect::<String>()));
    }
    if let Some(usage) = &pending.usage {
        text.push_str(&format!("\n{usage}"));
    }
    text.push_str(&format!("\nReply to this message to decide, or open {link}"));
    text
}
/// A finished chat reply, within the service's length.
pub fn reply_text(title: &str, status: &str, link: &str, reply: &str, max: usize) -> String {
    let head = format!(
        "Control · {} · {status}\n{link}\n\n",
        title.chars().take(100).collect::<String>()
    );
    let reply = if reply.is_empty() {
        "No report was produced."
    } else {
        reply
    };
    let budget = max.saturating_sub(head.chars().count());
    if reply.chars().count() > budget {
        format!(
            "{head}{}\n… Full reply in chat.",
            reply.chars().take(budget.saturating_sub(22)).collect::<String>()
        )
    } else {
        format!("{head}{reply}")
    }
}

/// One channel's connection to Control and its routing table.
pub struct Channel {
    name: String,
    hive: Option<(Hive, Updates)>,
    /// Starts the update stream's reader.
    spawner: Spawner,
    refreshed: Option<Instant>,
    revisions: Value,
    /// The "still open" summary was considered since this process started.
    reopened: bool,
    pub ledger: Ledger,
}
impl Channel {
    fn path(name: &str) -> Result<PathBuf, &'static str> {
        control_config::state(&format!("channels/{name}.json"))
    }
    /// Channel `name` with its saved routing table.
    pub fn open(name: &str, spawner: &Spawner) -> Self {
        let ledger = Self::path(name)
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            name: name.into(),
            hive: None,
            spawner: spawner.clone(),
            refreshed: None,
            revisions: Value::Null,
            reopened: false,
            ledger,
        }
    }
    fn save(&self) {
        let saved = Self::path(&self.name).and_then(|path| {
            let directory = path.parent().ok_or("Invalid channel path")?;
            std::fs::create_dir_all(directory).map_err(|_| "Could not create channel state.")?;
            let bytes = serde_json::to_vec(&self.ledger).map_err(|_| "Could not encode channel routing.")?;
            control_config::write_in(directory, &format!("{}.json", self.name), &bytes)
                .map_err(|_| "Could not save channel routing.")
        });
        if let Err(message) = saved {
            eprintln!("{message}");
        }
    }
    /// The operator interface, connected on first use and after a failure.
    fn hive(&mut self) -> Result<&mut Hive, &'static str> {
        if self.hive.is_none() {
            let hive =
                Hive::connect_configured().map_err(|_| "Operator interface unavailable; is control serve running?")?;
            let updates = hive
                .updates(&self.spawner)
                .map_err(|_| "Operator update stream unavailable.")?;
            self.hive = Some((hive, updates));
            self.refreshed = None;
        }
        Ok(&mut self.hive.as_mut().unwrap().0)
    }
    pub fn disconnect(&mut self) {
        self.hive = None;
    }
    fn link(chat: &str) -> String {
        format!("{}/dm/{chat}", control_config::server_url())
    }

    /// Whether the core handles this message; the adapter consumes it before
    /// calling [`Channel::run`], so a crash cannot repeat it. Only operators
    /// reach here (the adapter checks identity); forwarding only gates
    /// decisions, since without it there is no request to reply to.
    pub fn route(&self, settings: &Settings, to: &Recipient, inbound: Inbound<'_>) -> Option<Routed> {
        let text = settings.command(inbound.text);
        if text == "/help" {
            return Some(Routed::Help);
        }
        self.ledger.route(
            to,
            Inbound {
                replied: inbound.replied,
                text: &text,
            },
            settings.enabled,
        )
    }
    /// Carries out a routed message and returns the reply for the recipient,
    /// in this channel's command spelling.
    pub fn run(
        &mut self,
        transport: &impl Transport,
        settings: &Settings,
        to: &Recipient,
        routed: Routed,
        text: &str,
    ) -> String {
        let text = settings.command(text);
        let result = match routed {
            Routed::Help => Ok(settings.help()),
            Routed::Decide(notice) => {
                let result = self.decide(&notice, &text);
                if result.is_ok() {
                    self.settle(
                        transport,
                        &notice,
                        &Settled {
                            text: "Decided by you".into(),
                            severity: request::Severity::Success,
                        },
                    );
                }
                result
            }
            Routed::Navigate(navigation) => self.navigate(to, navigation),
            Routed::Chat(chat) if text.is_empty() => {
                Ok(format!("Control: send the message as text.\n{}", Self::link(&chat)))
            }
            Routed::Chat(chat) => self
                .hive()
                .map_err(str::to_owned)
                .and_then(|hive| {
                    operator::execute(hive, &chat, &operator::Command::Send(text.as_ref().into()))
                        .map_err(|e| e.to_string())
                })
                .map(|()| format!("Sent.\n{}", Self::link(&chat))),
        };
        self.answer(settings, result)
    }
    /// Saves the routing table and returns `result` for the recipient.
    fn answer(&mut self, settings: &Settings, result: Result<String, String>) -> String {
        self.save();
        settings.present(&result.unwrap_or_else(|error| {
            if error.starts_with("Control is unavailable") {
                self.hive = None;
            }
            format!("Control: {error}")
        }))
    }
    /// Carries out action `action` pressed on request message `message` (with
    /// prompted `text` for `answer`) as the reply it stands for, through the
    /// same decision path as a typed reply, then settles the message. `None`
    /// means the message is not one of `to`'s request notifications from this
    /// node: the adapter ignores the press.
    pub fn press(
        &mut self,
        transport: &impl Transport,
        settings: &Settings,
        to: &Recipient,
        message: &str,
        action: &str,
        text: Option<&str>,
    ) -> Pressed {
        let (notice, reply) = match self.ledger.press(to, message, action, text) {
            Err(Refusal::Unknown) => return Pressed::Ignored,
            Err(Refusal::Settled) => {
                return Pressed::Reply("Control: that request was already decided or is no longer pending.".into());
            }
            Err(Refusal::Invalid) => {
                return Pressed::Reply("Control: that action does not apply to this request.".into());
            }
            Ok(pressed) => pressed,
        };
        if !settings.enabled {
            return Pressed::Reply(
                "Control: request forwarding is off, so decide this request on the website or in the TUI.".into(),
            );
        }
        let result = self.decide(&notice, &settings.command(&reply));
        let edited = match &result {
            Ok(_) => self.settle(transport, &notice, &request::decided(action)),
            // A refusal for a request that is gone closes its message.
            Err(_) if self.pending_now(&notice) == Some(false) => self.settle(transport, &notice, &request::closed()),
            Err(_) => false,
        };
        let answer = self.answer(settings, result);
        // The edited message already shows a successful decision.
        if edited && !answer.starts_with("Control: ") {
            Pressed::Settled
        } else {
            Pressed::Reply(answer)
        }
    }
    /// Marks `notice` settled and, if it carries actions, edits its message.
    /// Returns whether the message was edited.
    fn settle(&mut self, transport: &impl Transport, notice: &Notice, settled: &Settled) -> bool {
        let Some(slot) = self.ledger.notices.iter_mut().find(|n| {
            n.person == notice.person && n.conversation == notice.conversation && n.message == notice.message
        }) else {
            return false;
        };
        slot.settled = true;
        if !slot.actions {
            return false;
        }
        let to = Recipient {
            person: notice.person.clone(),
            conversation: notice.conversation.clone(),
            home: None,
        };
        match transport.settle(&to, &notice.message, settled) {
            Posted::Sent(_) => true,
            Posted::Retry => {
                eprintln!("A channel could not update a decided request's message.");
                false
            }
            Posted::Refused => false,
        }
    }
    /// Whether `notice`'s request is still pending, when that can be read.
    fn pending_now(&mut self, notice: &Notice) -> Option<bool> {
        let groups = self.hive().ok()?.tool("control.requests.list", json!({})).ok()?;
        Some(open_requests(&groups).contains(&(notice.chat.as_str(), notice.kind, notice.id.as_str())))
    }
    /// A reply to `notice`, as the TUI would decide it in that chat; the
    /// server rechecks that it is still pending.
    fn decide(&mut self, notice: &Notice, text: &str) -> Result<String, String> {
        let command = operator::reply(&notice.pending(), text).map_err(str::to_owned)?;
        let hive = self.hive()?;
        operator::execute(hive, &notice.chat, &command).map_err(|e| format!("could not apply that decision: {e}"))?;
        Ok(format!("Decision sent.\n{}", Self::link(&notice.chat)))
    }
    /// `/chats`, `/resume ID` and `/new`, with the TUI's meaning.
    fn navigate(&mut self, to: &Recipient, navigation: Navigation) -> Result<String, String> {
        let home = to.home.as_deref().unwrap_or("");
        if matches!(&navigation, Navigation::Open(id) if id == home) {
            self.ledger.select(to, None);
            return Ok("Back to this conversation's own DM.".into());
        }
        // `/use` applies to the selected chat, else the conversation's own chat.
        let target = self
            .ledger
            .active(to)
            .map(|a| a.chat.clone())
            .or_else(|| to.home.clone());
        let hive = self.hive()?;
        let fail = |e: std::io::Error| e.to_string();
        match navigation {
            // Naming no gene changes nothing; say how to use it.
            Navigation::Use(None) => {
                Ok("Usage: /use GENE… (space or comma separated), or /use none to clear. /genes lists them.".into())
            }
            Navigation::Genes => {
                let library = hive.tool("control.lenses.list", json!({})).map_err(fail)?;
                Ok(chats::gene_list(&library))
            }
            Navigation::Use(Some(lenses)) => {
                let chat = target.ok_or("Select a DM with /chats first.")?;
                let detail = chats::use_lenses(hive, &chat, &lenses).map_err(fail)?;
                let names = if lenses.is_empty() {
                    "no genes".to_owned()
                } else {
                    lenses.join(" + ")
                };
                Ok(format!(
                    "Future messages in {}: {names}.\n{}",
                    detail["title"].as_str().unwrap_or("this DM"),
                    Self::link(&chat)
                ))
            }
            Navigation::Personas => {
                let library = hive.tool("control.personas.list", json!({})).map_err(fail)?;
                Ok(chats::persona_list(&library))
            }
            Navigation::Persona(persona) => {
                let chat = target.ok_or("Select a DM with /chats first.")?;
                let detail = chats::use_persona(hive, &chat, &persona).map_err(fail)?;
                let named = detail["persona"].as_str().map_or("no persona".to_owned(), |p| {
                    format!(
                        "persona {p} (DNA {})",
                        detail["lenses"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" + "))
                            .unwrap_or_default()
                    )
                });
                Ok(format!(
                    "Future messages in {}: {named}.\n{}",
                    detail["title"].as_str().unwrap_or("this DM"),
                    Self::link(&chat)
                ))
            }
            Navigation::Rename(name) => {
                let chat = target.ok_or("Select a DM with /chats first.")?;
                let detail = chats::rename(hive, &chat, &name).map_err(fail)?;
                Ok(format!(
                    "Renamed this DM to {}.\n{}",
                    detail["title"].as_str().unwrap_or(&name),
                    Self::link(&chat)
                ))
            }
            Navigation::Delete(id) => {
                let chat = id.or(target).ok_or("Select a DM with /chats or pass /delete ID.")?;
                let result = chats::delete(hive, &chat).map_err(fail)?;
                if self.ledger.active(to).map(|a| a.chat.as_str()) == Some(chat.as_str()) {
                    self.ledger.select(to, None);
                }
                Ok(format!(
                    "Deleted DM {} ({} DM(s), {} run(s) removed).",
                    chat,
                    result["deleted_chats"].as_u64().unwrap_or(1),
                    result["deleted_runs"].as_u64().unwrap_or(0)
                ))
            }
            Navigation::List => {
                let list = hive.tool("control.chats.list", json!({})).map_err(fail)?;
                Ok(chat_list(to, &list))
            }
            Navigation::Open(id) => {
                let detail = hive.tool("control.chat.read", json!({"id":id})).map_err(fail)?;
                let count = detail["messages"].as_array().map_or(0, Vec::len);
                self.ledger.select(to, Some((id.clone(), count)));
                Ok(format!(
                    "Now talking to {}. Messages go to that DM and its replies come here; /chats to switch.\n{}",
                    detail["title"].as_str().unwrap_or("Chat"),
                    Self::link(&id)
                ))
            }
            Navigation::New => {
                let detail = hive.tool("control.chat.create", json!({})).map_err(fail)?;
                let id = detail["id"].as_str().unwrap_or("").to_owned();
                self.ledger.select(to, Some((id.clone(), 0)));
                Ok(format!(
                    "New DM started. Messages go to it and its replies come here.\n{}",
                    Self::link(&id)
                ))
            }
        }
    }

    /// Sends a message from an explicitly bound external channel strictly to
    /// its pinned `chat_id`. Never writes to `ledger.active` (replies for bound
    /// channels come exclusively from [`Channel::deliver_bound_chat`]). When
    /// `allow_commands` is `false`, command-prefix translation is disabled and
    /// slash/prefix commands are refused as defense in depth.
    pub fn send_bound_chat(&mut self, settings: &Settings, chat_id: &str, text: &str, allow_commands: bool) -> String {
        let payload = if allow_commands {
            settings.command(text)
        } else {
            let trimmed = text.trim();
            if trimmed.starts_with('/') || settings.command(trimmed).starts_with('/') {
                return settings.present("Control: commands are restricted to node operators.");
            }
            std::borrow::Cow::Borrowed(trimmed)
        };
        let result = if payload.is_empty() {
            Ok(format!("Control: send the message as text.\n{}", Self::link(chat_id)))
        } else {
            self.hive()
                .map_err(str::to_owned)
                .and_then(|hive| {
                    operator::execute(hive, chat_id, &operator::Command::Send(payload.as_ref().into()))
                        .map_err(|e| e.to_string())
                })
                .map(|()| format!("Sent.\n{}", Self::link(chat_id)))
        };
        self.answer(settings, result)
    }

    /// Follows the node as the TUI does: on the server's change hints (or
    /// every 10 s while they are disconnected) it reads `control.chats.list`,
    /// then re-reads only what moved: pending requests when a decision revision
    /// changed and forwarding is on, selected DM chats, and chats explicitly
    /// bound via `settings.bindings` (`chat_id`).
    pub fn follow(
        &mut self,
        transport: &impl Transport,
        settings: &Settings,
        recipients: &[Recipient],
    ) -> Result<(), &'static str> {
        self.drain_outbound(transport, settings);
        let has_bound_chats = settings.bindings.iter().any(|binding| binding.chat_id.is_some());
        if (recipients.is_empty() && !has_bound_chats)
            || (!settings.enabled && !settings.brief && self.ledger.active.is_empty() && !has_bound_chats)
        {
            self.hive = None;
            return Ok(());
        }
        self.hive()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        if !recipients.is_empty()
            && let Some(today) = brief_due(settings, &self.ledger.briefed, now)
            && let Some((hive, _)) = self.hive.as_mut()
            && let Ok(brief) = hive.tool("control.intel.brief", json!({"save":true}))
            && self.brief(transport, recipients, &today, brief["markdown"].as_str().unwrap_or(""))
        {
            self.ledger.briefed = today;
            self.save();
        }
        let stale = self.refreshed.is_none_or(|at| at.elapsed() >= Duration::from_secs(10));
        let first = self.refreshed.is_none();
        let Some((hive, updates)) = self.hive.as_mut() else {
            return Ok(());
        };
        if !(updates.changed() || first || (stale && !updates.connected())) {
            return Ok(());
        }
        let Ok(list) = hive.tool("control.chats.list", json!({})) else {
            self.hive = None;
            return Err("Could not read the chat list; retrying.");
        };
        self.refreshed = Some(Instant::now());
        let mut retry = false;
        let revisions = json!([
            list[0]["decision_revision"],
            list[0]["port_revision"],
            list[0]["bot_revision"]
        ]);
        if !settings.enabled || recipients.is_empty() {
            // Turning forwarding on later reads the pending requests afresh.
            self.revisions = Value::Null;
        } else if first || revisions != self.revisions {
            match hive.tool("control.requests.list", json!({})) {
                Ok(groups) => {
                    self.revisions = revisions;
                    retry |= self.forward(transport, settings, recipients, &groups);
                }
                Err(_) => retry = true,
            }
        }
        let entries = chats::entries(list.as_array().map(Vec::as_slice).unwrap_or(&[]));
        let mut details: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
        for index in 0..self.ledger.active.len() {
            let active = self.ledger.active[index].clone();
            // Active-DM relay never posts into bound server channels; bound
            // channels only receive deliveries from their explicitly pinned chat_id.
            if settings.allows_outbound(&active.conversation) {
                continue;
            }
            let Some(to) = recipients
                .iter()
                .find(|to| mine(to)(&active.person, &active.conversation))
            else {
                continue;
            };
            let Some(entry) = entries.iter().find(|entry| entry.id == active.chat) else {
                continue;
            };
            if *entry.revision == active.revision {
                continue;
            }
            let detail = if let Some(cached) = details.get(&active.chat) {
                cached.clone()
            } else {
                let Some((hive, _)) = self.hive.as_mut() else { break };
                let Ok(detail) = hive.tool("control.chat.read", json!({"id":active.chat})) else {
                    retry = true;
                    continue;
                };
                details.insert(active.chat.clone(), detail.clone());
                detail
            };
            retry |= self.relay(transport, to, index, entry.title, entry.revision, &detail);
        }
        // Prune cursors for bindings that were removed or pointed elsewhere.
        self.ledger.bound.retain(|cursor| {
            settings
                .binding(&cursor.channel_id)
                .is_some_and(|b| b.chat_id.as_deref() == Some(cursor.chat_id.as_str()))
        });
        for binding in &settings.bindings {
            let Some(chat_id) = binding.chat_id.as_deref() else {
                continue;
            };
            let Some(entry) = entries.iter().find(|entry| entry.id == chat_id) else {
                continue;
            };
            if self
                .ledger
                .bound_cursor(&binding.channel_id, chat_id)
                .is_some_and(|cursor| cursor.revision == *entry.revision)
            {
                continue;
            }
            let detail = if let Some(cached) = details.get(chat_id) {
                cached.clone()
            } else {
                let Some((hive, _)) = self.hive.as_mut() else { break };
                let Ok(detail) = hive.tool("control.chat.read", json!({"id": chat_id})) else {
                    retry = true;
                    continue;
                };
                details.insert(chat_id.to_owned(), detail.clone());
                detail
            };
            retry |= self.deliver_bound_chat(
                transport,
                &binding.channel_id,
                chat_id,
                entry.title,
                entry.revision,
                &detail,
            );
        }
        self.save();
        if retry {
            self.refreshed = None;
        }
        Ok(())
    }
    /// Posts one day's intel brief to every recipient, split to the service's
    /// longest message. Returns whether every part was sent; a failed day is
    /// retried on the next pass, and the per-day key lets services drop
    /// duplicates.
    pub fn brief(&mut self, transport: &impl Transport, recipients: &[Recipient], day: &str, markdown: &str) -> bool {
        let parts = split(markdown, transport.capabilities().max_text.max(200));
        let mut sent = true;
        for to in recipients {
            for (index, part) in parts.iter().enumerate() {
                let key = format!("{}:brief:{}:{}:{day}:{index}", self.name, to.person, to.conversation);
                match transport.post(to, part, None, &key) {
                    Posted::Sent(_) => {}
                    Posted::Retry => {
                        sent = false;
                        break;
                    }
                    Posted::Refused => {
                        eprintln!("A channel refused the intel brief.");
                        break;
                    }
                }
            }
        }
        sent
    }
    /// Forwards the pending requests in `groups`. The first time after this
    /// process starts it also posts one [`still_open`] summary to each
    /// recipient; requests announced before a restart are in the saved ledger
    /// and are not posted again. Returns whether a send should be retried.
    pub fn forward(
        &mut self,
        transport: &impl Transport,
        settings: &Settings,
        recipients: &[Recipient],
        groups: &Value,
    ) -> bool {
        if !std::mem::replace(&mut self.reopened, true)
            && let Some(text) = still_open(settings, groups)
        {
            for to in recipients {
                let key = format!("{}:open:{}:{}:{text}", self.name, to.person, to.conversation);
                if transport.post(to, &settings.present(&text), None, &key) == Posted::Refused {
                    eprintln!("A channel refused the open decisions summary.");
                }
            }
        }
        self.notify(transport, settings, recipients, groups)
    }
    /// Sends each forwarded pending request in `groups` (`control.requests.list`)
    /// once per recipient. Returns whether a send should be retried.
    pub fn notify(
        &mut self,
        transport: &impl Transport,
        settings: &Settings,
        recipients: &[Recipient],
        groups: &Value,
    ) -> bool {
        let mut retry = false;
        let actions = transport.capabilities().buttons;
        for group in groups.as_array().into_iter().flatten() {
            let (Some(chat), title) = (group["chat_id"].as_str(), group["title"].as_str().unwrap_or("Chat")) else {
                continue;
            };
            for pending in operator::pending(group) {
                if pending.id.is_empty()
                    || !settings.forwards(chat, pending.kind)
                    || recipients
                        .iter()
                        .all(|to| self.ledger.sent(to, chat, pending.kind, pending.id))
                {
                    continue;
                }
                let link = Self::link(chat);
                let text = settings.present(&notice_text(title, &link, &pending));
                let rich = actions.then(|| request::request(settings, title, &link, &pending, group));
                for to in recipients {
                    if self.ledger.sent(to, chat, pending.kind, pending.id) {
                        continue;
                    }
                    let key = format!(
                        "{}:request:{}:{}:{chat}:{}:{}",
                        self.name,
                        to.person,
                        to.conversation,
                        pending.kind.as_str(),
                        pending.id
                    );
                    let posted = match &rich {
                        Some(rich) => transport.post_request(to, rich, &text, &key),
                        None => transport.post(to, &text, None, &key),
                    };
                    match posted {
                        Posted::Sent(Some(message)) => {
                            self.ledger.record(Notice {
                                person: to.person.clone(),
                                conversation: to.conversation.clone(),
                                message,
                                chat: chat.into(),
                                kind: pending.kind,
                                id: pending.id.into(),
                                loopback: pending.loopback,
                                settled: false,
                                actions,
                            });
                            self.save();
                        }
                        // Without a message ID a reply could not be routed: retry.
                        Posted::Sent(None) | Posted::Retry => retry = true,
                        Posted::Refused => eprintln!("A channel refused an operator notification."),
                    }
                }
            }
        }
        // Requests decided elsewhere (the website, the TUI, another recipient)
        // or expired: their messages stop offering actions.
        let open = open_requests(groups);
        let closed = self
            .ledger
            .notices
            .iter()
            .filter(|n| {
                !n.settled
                    && recipients.iter().any(|to| mine(to)(&n.person, &n.conversation))
                    && !open.contains(&(n.chat.as_str(), n.kind, n.id.as_str()))
            })
            .cloned()
            .collect::<Vec<_>>();
        for notice in &closed {
            self.settle(transport, notice, &request::closed());
        }
        if !closed.is_empty() {
            self.save();
        }
        retry
    }
    /// Relays the finished replies of selection `index` from a `control.chat.read`
    /// view, in order. Returns whether a send should be retried.
    pub fn relay(
        &mut self,
        transport: &impl Transport,
        to: &Recipient,
        index: usize,
        title: &str,
        revision: &Value,
        detail: &Value,
    ) -> bool {
        let active = self.ledger.active[index].clone();
        let (replies, next) = chats::replies(detail, active.delivered);
        let link = Self::link(&active.chat);
        let max = transport.capabilities().max_text.max(200);
        let mut delivered = next;
        for reply in replies {
            let key = format!(
                "{}:reply:{}:{}:{}:{}",
                self.name, to.person, to.conversation, active.chat, reply.index
            );
            match transport.post(to, &reply_text(title, reply.status, &link, reply.text, max), None, &key) {
                Posted::Sent(message) => {
                    if let Some(message) = message {
                        self.ledger.relay(Relayed {
                            person: to.person.clone(),
                            conversation: to.conversation.clone(),
                            message,
                            chat: active.chat.clone(),
                        });
                    }
                }
                Posted::Refused => eprintln!("A channel refused a chat reply."),
                Posted::Retry => {
                    delivered = reply.index;
                    break;
                }
            }
        }
        let slot = &mut self.ledger.active[index];
        slot.delivered = delivered;
        if delivered == next {
            slot.revision = revision.clone();
        }
        delivered != next
    }
    /// Delivers newly finished replies of `chat_id` to an explicitly bound
    /// `channel_id` using Markdown chunking, updating the persistent
    /// [`BoundCursor`] so restarts and retries never double-post.
    pub fn deliver_bound_chat(
        &mut self,
        transport: &impl Transport,
        channel_id: &str,
        chat_id: &str,
        title: &str,
        revision: &Value,
        detail: &Value,
    ) -> bool {
        let from = self
            .ledger
            .bound_cursor(channel_id, chat_id)
            .map_or(0, |cursor| cursor.delivered);
        let (replies, next) = chats::replies(detail, from);
        let link = Self::link(chat_id);
        let max = transport.capabilities().max_text.max(200);
        let to = Recipient {
            person: String::new(),
            conversation: channel_id.into(),
            home: Some(chat_id.into()),
        };
        let mut delivered = next;
        for reply in replies {
            let full = full_reply_text(title, reply.status, &link, reply.text);
            let parts = split(&full, max);
            let mut failed = false;
            for (part_index, part) in parts.iter().enumerate() {
                let key = format!(
                    "{}:bound:{channel_id}:{chat_id}:{}:{part_index}",
                    self.name, reply.index
                );
                match transport.post(&to, part, None, &key) {
                    Posted::Sent(_) => {}
                    Posted::Refused => {
                        eprintln!(
                            "Channel {} refused bound chat delivery to {channel_id} (chat {chat_id}).",
                            self.name
                        );
                        break;
                    }
                    Posted::Retry => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                delivered = reply.index;
                break;
            }
        }
        let cursor = self.ledger.bound_cursor_mut(channel_id, chat_id);
        cursor.delivered = delivered;
        if delivered == next {
            cursor.revision = revision.clone();
        }
        delivered != next
    }
    /// Drains explicitly queued outbound channel posts (`channels/<name>-outbox`)
    /// through `transport`, re-verifying `settings.allows_outbound` fail-closed
    /// before every send. Runs independently of Hive so `post_only` broadcast
    /// channels deliver even with no active DM sessions.
    pub fn drain_outbound(&self, transport: &impl Transport, settings: &Settings) {
        let Ok(dir) = outbound_dir(&self.name) else {
            return;
        };
        self.drain_outbound_in(&dir, transport, settings);
    }
    /// Drains queued outbound posts from `dir`.
    pub fn drain_outbound_in(&self, dir: &std::path::Path, transport: &impl Transport, settings: &Settings) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths = entries
            .flatten()
            .filter_map(|entry| {
                if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                    return None;
                }
                let path = entry.path();
                (path.extension().and_then(|s| s.to_str()) == Some("json")).then_some(path)
            })
            .collect::<Vec<_>>();
        paths.sort();
        let max = transport.capabilities().max_text.max(200);
        for path in paths.into_iter().take(MAX_OUTBOUND_QUEUE) {
            let Ok(bytes) = control_config::read_regular(&path, 65536, false) else {
                continue;
            };
            let Ok(post) = serde_json::from_slice::<OutboundPost>(&bytes) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let Some(binding) = settings.binding(&post.channel_id) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            if post.validate().is_err()
                || !settings.allows_outbound(&post.channel_id)
                || !binding.permits_chat(post.chat_id.as_deref(), post.team_root.as_deref())
            {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let to = Recipient {
                person: String::new(),
                conversation: post.channel_id.clone(),
                home: post.chat_id.clone(),
            };
            let parts = split(&post.message, max);
            let mut retry = false;
            for (part_index, part) in parts.iter().enumerate() {
                let key = format!("{}:outbound:{}:{}:{part_index}", self.name, post.channel_id, post.id);
                match transport.post(&to, part, None, &key) {
                    Posted::Sent(_) => {}
                    Posted::Refused => {
                        eprintln!(
                            "Channel {} refused queued outbound post to {} (id {}).",
                            self.name, post.channel_id, post.id
                        );
                        break;
                    }
                    Posted::Retry => {
                        retry = true;
                        break;
                    }
                }
            }
            if !retry {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Formats a finished chat reply in full for Markdown chunked delivery.
fn full_reply_text(title: &str, status: &str, link: &str, reply: &str) -> String {
    let body = if reply.is_empty() {
        "No report was produced."
    } else {
        reply
    };
    format!(
        "Control · {} · {status}\n{link}\n\n{body}",
        title.chars().take(100).collect::<String>()
    )
}

#[cfg(test)]
mod tests;
