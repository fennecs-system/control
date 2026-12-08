use super::*;

fn id(s: &str) -> DiscordId {
    s.parse().unwrap()
}

/// Network check (no credential): the TLS WebSocket reaches Discord's
/// gateway and receives Hello with a heartbeat interval.
#[test]
#[ignore = "connects to Discord"]
fn the_gateway_says_hello() {
    let (mut socket, _) = tungstenite::connect(GATEWAY).expect("gateway connection");
    let Message::Text(text) = socket.read().expect("hello") else {
        panic!("expected text")
    };
    let hello: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(hello["op"], 10);
    assert!(hello["d"]["heartbeat_interval"].as_u64().is_some());
}

#[test]
fn guild_intent_bitflags_and_identify_payload_match_discord_spec() {
    assert_eq!(INTENT_GUILDS, 1);
    assert_eq!(INTENT_GUILD_MESSAGES, 512);
    assert_eq!(INTENT_MESSAGE_CONTENT, 32768);
    assert_eq!(GUILD_MESSAGE_INTENTS, 1 | 512 | 32768);

    let payload = identify_payload("secret-token", GUILD_MESSAGE_INTENTS);
    assert_eq!(payload["op"], 2);
    assert_eq!(payload["d"]["token"], "secret-token");
    assert_eq!(payload["d"]["intents"], GUILD_MESSAGE_INTENTS);
    assert_eq!(payload["d"]["properties"]["browser"], "control");

    let zero = identify_payload("secret-token", 0);
    assert_eq!(zero["d"]["intents"], 0);
}

#[test]
fn close_code_4014_falls_back_to_zero_intents_when_guild_intents_were_requested() {
    assert_eq!(classify_close(4014, GUILD_MESSAGE_INTENTS), End::FallbackToZeroIntents);
    assert!(matches!(classify_close(4014, 0), End::Stop(_)));
    assert!(matches!(classify_close(4004, GUILD_MESSAGE_INTENTS), End::Stop(_)));
    assert!(matches!(classify_close(1006, GUILD_MESSAGE_INTENTS), End::Failed(_)));

    let desired = AtomicU64::new(GUILD_MESSAGE_INTENTS);
    assert_eq!(effective_intents(&desired, false), GUILD_MESSAGE_INTENTS);
    assert_eq!(effective_intents(&desired, true), 0);
}

#[test]
fn parse_guild_message_filters_bots_self_webhooks_and_dms_and_detects_mentions() {
    let bot = id("99");

    // DM message (no guild_id) is ignored by the guild gateway parser.
    let dm = json!({
        "id": "10",
        "channel_id": "200",
        "author": {"id": "1", "bot": false},
        "content": "<@99> hello"
    });
    assert!(parse_guild_message(&dm, bot).is_none());

    // Bot author and self author are ignored to prevent reply loops.
    let from_bot = json!({
        "id": "11",
        "guild_id": "500",
        "channel_id": "200",
        "author": {"id": "77", "bot": true},
        "content": "<@99> loop"
    });
    assert!(parse_guild_message(&from_bot, bot).is_none());

    let from_self = json!({
        "id": "12",
        "guild_id": "500",
        "channel_id": "200",
        "author": {"id": "99", "bot": false},
        "content": "my own reply"
    });
    assert!(parse_guild_message(&from_self, bot).is_none());

    let webhook = json!({
        "id": "13",
        "guild_id": "500",
        "channel_id": "200",
        "webhook_id": "88",
        "author": {"id": "1"},
        "content": "hook"
    });
    assert!(parse_guild_message(&webhook, bot).is_none());

    // Mention via mentions array.
    let via_array = json!({
        "id": "14",
        "guild_id": "500",
        "channel_id": "200",
        "author": {"id": "1"},
        "content": "check status",
        "mentions": [{"id": "99"}]
    });
    let parsed = parse_guild_message(&via_array, bot).unwrap();
    assert_eq!(parsed.channel_id, id("200"));
    assert_eq!(parsed.message_id, id("14"));
    assert_eq!(parsed.author_id, id("1"));
    assert!(!parsed.author_is_bot);
    assert!(parsed.mentions_bot);

    // Mention via content `<@!BOT_ID>`.
    let via_nick = json!({
        "id": "15",
        "guild_id": "500",
        "channel_id": "200",
        "author": {"id": "1"},
        "content": "<@!99> run check",
        "mentions": []
    });
    let parsed = parse_guild_message(&via_nick, bot).unwrap();
    assert!(parsed.mentions_bot);

    // Plain unmentioned guild message.
    let plain = json!({
        "id": "16",
        "guild_id": "500",
        "channel_id": "200",
        "author": {"id": "1"},
        "content": "status",
        "mentions": []
    });
    let parsed = parse_guild_message(&plain, bot).unwrap();
    assert!(!parsed.mentions_bot);
}

#[test]
fn strip_bot_mention_removes_leading_plain_and_nickname_mentions_cleanly() {
    let bot = id("99");
    assert_eq!(strip_bot_mention("<@99> hello", bot), "hello");
    assert_eq!(strip_bot_mention("<@!99>   !help", bot), "!help");
    assert_eq!(strip_bot_mention("  <@99>  <@!99>  run tests  ", bot), "run tests");
    assert_eq!(strip_bot_mention("<@99>", bot), "");
    assert_eq!(strip_bot_mention("<@100> hello", bot), "<@100> hello");
    assert_eq!(strip_bot_mention("plain text", bot), "plain text");
}
