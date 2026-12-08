//! Discord gateway session for `INTERACTION_CREATE` (button presses & modal
//! answers) and, when guild channel bindings request inbound routing,
//! `MESSAGE_CREATE` on explicitly bound guild channels.
//!
//! Direct messages stay on REST polling. When no inbound guild bindings are
//! configured, the gateway identifies with `intents: 0`; when inbound guild
//! bindings are enabled, it reconnects cleanly with `GUILD_MESSAGE_INTENTS`.
//! If Discord rejects privileged intents with close code `4014`, it logs an
//! actionable message and falls back cleanly to `intents: 0` so DMs and buttons
//! keep working.
use super::components::{self, Press};
use control_effect::spawn::{Spawner, Start};
use control_identity::DiscordId;
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tungstenite::{Message, stream::MaybeTlsStream};

const GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";

pub(super) const INTENT_GUILDS: u64 = 1 << 0;
pub(super) const INTENT_GUILD_MESSAGES: u64 = 1 << 9;
pub(super) const INTENT_MESSAGE_CONTENT: u64 = 1 << 15;
pub(super) const GUILD_MESSAGE_INTENTS: u64 = INTENT_GUILDS | INTENT_GUILD_MESSAGES | INTENT_MESSAGE_CONTENT;

/// A guild channel `MESSAGE_CREATE` dispatch event from Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GuildMessage {
    pub channel_id: DiscordId,
    pub message_id: DiscordId,
    pub author_id: DiscordId,
    pub author_is_bot: bool,
    pub content: String,
    pub mentions_bot: bool,
}

/// Events delivered from the gateway task to the bridge loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GatewayEvent {
    Press(Press),
    GuildMessage(GuildMessage),
}

/// Why a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Reconnect now (Discord asked, desired intents changed, or session invalidated).
    Reconnect,
    /// Discord rejected privileged intents (`4014`); fall back to `intents: 0`.
    FallbackToZeroIntents,
    /// Reconnect after a backoff.
    Failed(&'static str),
    /// Do not reconnect: the bridge stopped listening or the credential was refused.
    Stop(&'static str),
}

/// Builds the Discord gateway op `2 IDENTIFY` payload for the given intents.
pub(super) fn identify_payload(token: &str, intents: u64) -> Value {
    json!({
        "op": 2,
        "d": {
            "token": token,
            "intents": intents,
            "properties": {
                "os": std::env::consts::OS,
                "browser": "control",
                "device": "control"
            }
        }
    })
}

/// Classifies a WebSocket close code into the gateway's recovery action.
fn classify_close(code: u16, intents: u64) -> End {
    match code {
        4004 => End::Stop("Discord rejected the bot credential on the gateway; buttons are unavailable."),
        4014 if intents != 0 => End::FallbackToZeroIntents,
        4010..=4014 => End::Stop("Discord refused the gateway session; buttons are unavailable."),
        _ => End::Failed("Discord closed the gateway connection."),
    }
}

/// Parses a `MESSAGE_CREATE` payload for a guild channel, ignoring DMs,
/// webhooks, bot authors, and the bot's own messages.
pub(super) fn parse_guild_message(data: &Value, bot_id: DiscordId) -> Option<GuildMessage> {
    // DMs are handled by the existing REST DM poller, not guild intents.
    if data["guild_id"].is_null() || !data["webhook_id"].is_null() {
        return None;
    }
    let channel_id: DiscordId = data["channel_id"].as_str()?.parse().ok()?;
    let message_id: DiscordId = data["id"].as_str()?.parse().ok()?;
    let author_id: DiscordId = data["author"]["id"].as_str()?.parse().ok()?;
    let author_is_bot = data["author"]["bot"].as_bool().unwrap_or(false);
    if author_is_bot || author_id == bot_id {
        return None;
    }
    let content = data["content"].as_str().unwrap_or("").to_owned();
    let mention_plain = format!("<@{bot_id}>");
    let mention_nick = format!("<@!{bot_id}>");
    let mentioned_in_array = data["mentions"].as_array().is_some_and(|list| {
        list.iter()
            .filter_map(|entry| entry["id"].as_str()?.parse::<DiscordId>().ok())
            .any(|id| id == bot_id)
    });
    let mentions_bot = mentioned_in_array || content.contains(&mention_plain) || content.contains(&mention_nick);
    Some(GuildMessage {
        channel_id,
        message_id,
        author_id,
        author_is_bot,
        content,
        mentions_bot,
    })
}

/// Strips leading `<@BOT_ID>` / `<@!BOT_ID>` mentions and surrounding
/// whitespace cleanly before routing a guild message.
pub(super) fn strip_bot_mention(content: &str, bot_id: DiscordId) -> String {
    let plain = format!("<@{bot_id}>");
    let nick = format!("<@!{bot_id}>");
    let mut rest = content.trim();
    loop {
        let next = rest
            .strip_prefix(&plain)
            .or_else(|| rest.strip_prefix(&nick))
            .map(str::trim_start);
        match next {
            Some(stripped) => rest = stripped,
            None => break,
        }
    }
    rest.trim().to_owned()
}

fn effective_intents(desired: &AtomicU64, disallowed_guild_intents: bool) -> u64 {
    if disallowed_guild_intents {
        0
    } else {
        desired.load(Ordering::Relaxed)
    }
}

/// Starts the gateway service; button presses and guild messages arrive on the returned receiver.
pub(super) fn spawn(
    spawner: &Spawner,
    token: zeroize::Zeroizing<String>,
    tag: String,
    bot_id: DiscordId,
    desired_intents: Arc<AtomicU64>,
) -> mpsc::Receiver<GatewayEvent> {
    let (sender, receiver) = mpsc::channel();
    let started = spawner.run(Start::service(Some("discord-gateway".into()), move || {
        let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
        else {
            eprintln!("Could not construct the Discord interaction client; buttons are unavailable.");
            return;
        };
        let mut backoff = 2u64;
        let mut disallowed_guild_intents = false;
        loop {
            if desired_intents.load(Ordering::Relaxed) == 0 {
                disallowed_guild_intents = false;
            }
            let intents = effective_intents(&desired_intents, disallowed_guild_intents);
            match session(
                &token,
                &tag,
                bot_id,
                intents,
                &desired_intents,
                disallowed_guild_intents,
                &client,
                &sender,
            ) {
                End::Reconnect => backoff = 2,
                End::FallbackToZeroIntents => {
                    eprintln!(
                        "Discord closed the gateway with 4014 (Disallowed intent(s)). Enable MESSAGE CONTENT INTENT \
                         under Bot -> Privileged Gateway Intents in the Discord Developer Portal to receive guild \
                         channel messages; falling back to intents=0 so DMs and buttons keep working."
                    );
                    disallowed_guild_intents = true;
                    backoff = 2;
                }
                End::Failed(message) => {
                    eprintln!("{message} Gateway reconnects in {backoff} s.");
                    std::thread::sleep(Duration::from_secs(backoff));
                    backoff = (backoff * 2).min(300);
                }
                End::Stop(message) => {
                    if !message.is_empty() {
                        eprintln!("{message}");
                    }
                    return;
                }
            }
        }
    }));
    if started.is_err() {
        eprintln!("Could not start the Discord gateway; buttons are unavailable.");
    }
    receiver
}

type Socket = tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>;

fn send(socket: &mut Socket, payload: &Value) -> Result<(), End> {
    socket
        .send(Message::text(payload.to_string()))
        .map_err(|_| End::Failed("The Discord gateway connection failed."))
}

#[allow(clippy::too_many_arguments)]
fn session(
    token: &str,
    tag: &str,
    bot_id: DiscordId,
    intents: u64,
    desired_intents: &AtomicU64,
    disallowed_guild_intents: bool,
    client: &reqwest::blocking::Client,
    sender: &mpsc::Sender<GatewayEvent>,
) -> End {
    match run(
        token,
        tag,
        bot_id,
        intents,
        desired_intents,
        disallowed_guild_intents,
        client,
        sender,
    ) {
        Ok(never) => match never {},
        Err(end) => end,
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    token: &str,
    tag: &str,
    bot_id: DiscordId,
    intents: u64,
    desired_intents: &AtomicU64,
    disallowed_guild_intents: bool,
    client: &reqwest::blocking::Client,
    sender: &mpsc::Sender<GatewayEvent>,
) -> Result<std::convert::Infallible, End> {
    let (mut socket, _) =
        tungstenite::connect(GATEWAY).map_err(|_| End::Failed("Could not reach the Discord gateway."))?;
    // Short reads interleave the heartbeat and intent-change checks with waiting for events.
    let stream = match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream,
        MaybeTlsStream::Rustls(stream) => &mut stream.sock,
        _ => return Err(End::Failed("Unexpected Discord gateway transport.")),
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|_| End::Failed("Could not configure the Discord gateway."))?;
    let mut interval = None;
    let mut sequence = Value::Null;
    let mut beat = Instant::now();
    let mut acknowledged = true;
    loop {
        if effective_intents(desired_intents, disallowed_guild_intents) != intents {
            let _ = socket.close(None);
            return Err(End::Reconnect);
        }
        if let Some(every) = interval
            && Instant::now() >= beat
        {
            if !acknowledged {
                return Err(End::Failed("The Discord gateway stopped acknowledging heartbeats."));
            }
            send(&mut socket, &json!({"op":1,"d":sequence}))?;
            acknowledged = false;
            beat = Instant::now() + every;
        }
        let text = match socket.read() {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(frame)) => {
                let code = frame.map(|f| u16::from(f.code)).unwrap_or(0);
                return Err(classify_close(code, intents));
            }
            Ok(_) => continue,
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(_) => return Err(End::Failed("The Discord gateway connection failed.")),
        };
        let Ok(event) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if !event["s"].is_null() {
            sequence = event["s"].clone();
        }
        match event["op"].as_u64() {
            // Hello: start heartbeating (the first after a jittered fraction) and identify.
            Some(10) => {
                let every = Duration::from_millis(
                    event["d"]["heartbeat_interval"]
                        .as_u64()
                        .unwrap_or(41250)
                        .clamp(1000, 120_000),
                );
                interval = Some(every);
                beat = Instant::now() + every.mul_f64(f64::from(std::process::id() % 100) / 100.0);
                send(&mut socket, &identify_payload(token, intents))?;
            }
            Some(1) => {
                send(&mut socket, &json!({"op":1,"d":sequence}))?;
            }
            Some(11) => acknowledged = true,
            Some(7) => return Err(End::Reconnect),
            Some(9) => {
                std::thread::sleep(Duration::from_secs(3));
                return Err(End::Reconnect);
            }
            Some(0) if event["t"] == "INTERACTION_CREATE" => {
                let Some(press) = components::press(&event["d"], tag) else {
                    continue;
                };
                let url = format!(
                    "{}/interactions/{}/{}/callback",
                    super::bridge::API,
                    press.id,
                    press.token
                );
                let acknowledged = client
                    .post(url)
                    .json(&press.response(tag))
                    .send()
                    .is_ok_and(|r| r.status().is_success());
                if !acknowledged {
                    eprintln!("Discord did not accept a button acknowledgement.");
                }
                if acknowledged && !press.prompts() && sender.send(GatewayEvent::Press(press)).is_err() {
                    return Err(End::Stop(""));
                }
            }
            Some(0) if event["t"] == "MESSAGE_CREATE" => {
                if let Some(message) = parse_guild_message(&event["d"], bot_id)
                    && sender.send(GatewayEvent::GuildMessage(message)).is_err()
                {
                    return Err(End::Stop(""));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
