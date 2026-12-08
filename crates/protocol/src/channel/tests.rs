use super::*;

fn binding(channel_id: &str, mode: BindingMode) -> ChannelBinding {
    ChannelBinding {
        channel_id: channel_id.into(),
        mode,
        chat_id: None,
        label: None,
        allowed_senders: Vec::new(),
    }
}

#[test]
fn settings_serde_is_backward_compatible_and_omits_empty_bindings() {
    let legacy = r#"{"enabled":true,"kinds":["question"],"chats":[],"prefix":"!","brief":false,"brief_hour":8}"#;
    let decoded: Settings = serde_json::from_str(legacy).unwrap();
    assert!(decoded.enabled);
    assert!(decoded.bindings.is_empty());
    assert!(!decoded.needs_guild_intents());

    let encoded = serde_json::to_string(&decoded).unwrap();
    assert!(
        !encoded.contains("bindings"),
        "empty bindings must be omitted: {encoded}"
    );

    let mut with_binding = decoded;
    with_binding
        .upsert_binding(ChannelBinding {
            channel_id: "123456789012345678".into(),
            mode: BindingMode::MentionOnly,
            chat_id: Some("chat-daily".into()),
            label: Some("#updates".into()),
            allowed_senders: vec!["42".into()],
        })
        .unwrap();
    let round_trip: Settings = serde_json::from_str(&serde_json::to_string(&with_binding).unwrap()).unwrap();
    assert_eq!(round_trip, with_binding);
    assert!(round_trip.needs_guild_intents());
}

#[test]
fn allows_inbound_fails_closed_for_unbound_channels_strangers_and_modes() {
    let mut settings = Settings::default();
    settings.upsert_binding(binding("100", BindingMode::PostOnly)).unwrap();
    settings
        .upsert_binding(binding("200", BindingMode::MentionOnly))
        .unwrap();
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "300".into(),
            mode: BindingMode::RespondAll,
            chat_id: None,
            label: None,
            allowed_senders: vec!["77".into()],
        })
        .unwrap();

    // Unbound channel is always rejected for inbound and outbound.
    assert!(!settings.allows_outbound("999"));
    assert!(!settings.allows_inbound("999", "1", true, true));

    // PostOnly allows outbound but rejects every inbound message, even operator mentions.
    assert!(settings.allows_outbound("100"));
    assert!(!settings.allows_inbound("100", "1", true, true));
    assert!(!settings.allows_inbound("100", "1", true, false));

    // MentionOnly requires explicit mention AND operator (since allowed_senders is empty).
    assert!(settings.allows_outbound("200"));
    assert!(!settings.allows_inbound("200", "1", true, false));
    assert!(settings.allows_inbound("200", "1", true, true));
    assert!(!settings.allows_inbound("200", "2", false, true));
    assert!(!settings.allows_inbound("200", "", true, true));

    // RespondAll accepts operator and explicitly listed allowed_senders, never strangers.
    assert!(settings.allows_inbound("300", "1", true, false));
    assert!(settings.allows_inbound("300", "77", false, false));
    assert!(!settings.allows_inbound("300", "88", false, true));
}

#[test]
fn upsert_remove_bindings_for_chat_and_needs_guild_intents() {
    let mut settings = Settings::default();
    assert!(!settings.needs_guild_intents());

    settings
        .upsert_binding(ChannelBinding {
            channel_id: "10".into(),
            mode: BindingMode::PostOnly,
            chat_id: Some("chat-a".into()),
            label: Some("#feed".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "20".into(),
            mode: BindingMode::PostOnly,
            chat_id: Some("chat-a".into()),
            label: None,
            allowed_senders: Vec::new(),
        })
        .unwrap();
    // PostOnly bindings do not require guild message intents.
    assert!(!settings.needs_guild_intents());
    assert_eq!(settings.bindings_for_chat("chat-a").len(), 2);
    assert!(settings.bindings_for_chat("chat-b").is_empty());

    // Updating an existing channel_id replaces it in place.
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "20".into(),
            mode: BindingMode::MentionOnly,
            chat_id: Some("chat-b".into()),
            label: Some("#ops".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();
    assert_eq!(settings.bindings.len(), 2);
    assert_eq!(settings.bindings_for_chat("chat-a").len(), 1);
    assert_eq!(settings.bindings_for_chat("chat-b").len(), 1);
    assert!(settings.needs_guild_intents());

    assert!(settings.remove_binding("20"));
    assert!(!settings.remove_binding("20"));
    assert!(!settings.needs_guild_intents());
}

#[test]
fn upsert_validates_fields_and_enforces_capacity_limit() {
    let mut settings = Settings::default();
    for bad in [
        binding("", BindingMode::PostOnly),
        binding("bad/id", BindingMode::PostOnly),
        binding(&"1".repeat(65), BindingMode::PostOnly),
        ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::PostOnly,
            chat_id: Some("../escape".into()),
            label: None,
            allowed_senders: Vec::new(),
        },
        ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::PostOnly,
            chat_id: None,
            label: Some(" leading".into()),
            allowed_senders: Vec::new(),
        },
        ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::PostOnly,
            chat_id: None,
            label: Some("line\nbreak".into()),
            allowed_senders: Vec::new(),
        },
        ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::RespondAll,
            chat_id: None,
            label: None,
            allowed_senders: vec!["5".into(), "5".into()],
        },
        ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::RespondAll,
            chat_id: None,
            label: None,
            allowed_senders: vec!["bad sender".into()],
        },
    ] {
        assert!(settings.upsert_binding(bad).is_err());
    }

    for i in 1..=MAX_BINDINGS {
        settings
            .upsert_binding(binding(&i.to_string(), BindingMode::PostOnly))
            .unwrap();
    }
    assert!(settings.upsert_binding(binding("999", BindingMode::PostOnly)).is_err());
    // Updating an existing channel at capacity still succeeds.
    settings.upsert_binding(binding("1", BindingMode::RespondAll)).unwrap();
    assert_eq!(settings.binding("1").unwrap().mode, BindingMode::RespondAll);
}

#[test]
fn outbound_post_queue_validates_bounds_and_is_idempotent() {
    let dir = std::env::temp_dir().join(format!(
        "control-channel-outbox-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let post = OutboundPost {
        id: "post-1".into(),
        channel_id: "123456".into(),
        message: "Daily HN briefing\n- Item A".into(),
        chat_id: Some("chat-hn".into()),
        team_root: Some("chat-hn".into()),
        created_at: 1_700_000_000,
    };
    enqueue_outbound_in(&dir, &post).unwrap();
    // Idempotent re-enqueue with the same ID succeeds without duplicating.
    enqueue_outbound_in(&dir, &post).unwrap();

    let saved: OutboundPost = serde_json::from_slice(&std::fs::read(dir.join("post-1.json")).unwrap()).unwrap();
    assert_eq!(saved, post);

    // Invalid posts fail closed.
    for bad in [
        OutboundPost {
            id: "../evil".into(),
            ..post.clone()
        },
        OutboundPost {
            channel_id: "bad/id".into(),
            ..post.clone()
        },
        OutboundPost {
            team_root: Some("bad/root".into()),
            ..post.clone()
        },
        OutboundPost {
            message: "   ".into(),
            ..post.clone()
        },
        OutboundPost {
            message: "x".repeat(MAX_OUTBOUND_MESSAGE_CHARS + 1),
            ..post.clone()
        },
        OutboundPost {
            message: "bad\u{0007}bell".into(),
            ..post.clone()
        },
    ] {
        assert!(enqueue_outbound_in(&dir, &bad).is_err());
    }

    // Queue capacity is enforced.
    for i in 2..=MAX_OUTBOUND_QUEUE {
        enqueue_outbound_in(
            &dir,
            &OutboundPost {
                id: format!("post-{i}"),
                ..post.clone()
            },
        )
        .unwrap();
    }
    assert!(
        enqueue_outbound_in(
            &dir,
            &OutboundPost {
                id: "post-overflow".into(),
                ..post.clone()
            },
        )
        .is_err()
    );

    let mut all = std::collections::BTreeMap::new();
    assert!(!has_outbound_bindings_in(&all));
    let mut discord = Settings::default();
    discord
        .upsert_binding(binding("123456", BindingMode::PostOnly))
        .unwrap();
    all.insert("discord".into(), discord);
    assert!(has_outbound_bindings_in(&all));

    let _ = std::fs::remove_dir_all(&dir);
}
