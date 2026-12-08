use super::*;
#[test]
fn bridge_checkpoint_preserves_existing_progress_on_temporary_file_conflict() {
    let root = std::env::temp_dir().join(format!(
        "control-bridge-write-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let path = root.join("progress.json");
    checkpoint(&path, b"old").unwrap();
    let temporary = root.join(format!("progress.json.{}.tmp", std::process::id()));
    std::os::unix::fs::symlink(&path, &temporary).unwrap();
    assert!(checkpoint(&path, b"new").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"old");
    fs::remove_file(temporary).unwrap();
    checkpoint(&path, b"new").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new");
    fs::remove_dir_all(root).unwrap();
}
fn id(s: &str) -> DiscordId {
    s.parse().unwrap()
}
#[test]
fn delivery_reserves_space_for_actual_changes_without_greening_or_losing_link() {
    let change = control_delivery::Change {
        text: "1 file · +1 −1".into(),
        output: "@@ -1 +1 @@\n-old\n+new\n".into(),
    };
    let message = delivery_message(
        Some(&change),
        "completed",
        "http://localhost/dm/test",
        &"reply ".repeat(1000),
    );
    assert!(message.chars().count() <= 1800);
    assert!(message.contains("http://localhost/dm/test") && message.contains("```text\n"));
    assert!(message.contains("-old\n+new") && message.ends_with("```"));
    assert!(!delivery_message(Some(&change), "waiting", "link", "Question").contains("```"));
}
#[test]
fn design_reports_keep_answer_identity_and_all_options_within_dm_budget() {
    let report = design_report(&json!({"id":"q-test","input":{"question":"q".repeat(1000),"options":["a".repeat(200),"b".repeat(200),"c".repeat(200),"d".repeat(200)],"recommended":3}})).unwrap();
    assert!(report.starts_with("Reply /answer q-test"));
    assert!(report.contains("4. ") && report.contains("(recommended)"));
    assert!(report.chars().count() < 1500);
    assert!(design_report(&json!({"id":"bad\nidentity"})).is_none());
}
#[test]
fn dm_setup_checks_type_and_recipient() {
    assert_eq!(
        dm_channel(&json!({"id":"100","type":1,"recipients":[{"id":"2"}]}), id("2")),
        Some(id("100"))
    );
    for row in [
        json!({"id":"100","type":3,"recipients":[{"id":"2"}]}),
        json!({"id":"100","type":1,"recipients":[{"id":"3"}]}),
    ] {
        assert!(dm_channel(&row, id("2")).is_none());
    }
}
#[test]
fn direct_messages_cannot_impersonate_another_recipient() {
    let route = Route {
        channel: id("100"),
        recipient: Some(id("2")),
    };
    let mut row = json!({"id":"10","channel_id":"100","author":{"id":"2"},"content":"hello"});
    assert!(incoming(&row, &route, id("99")).unwrap().direct);
    row["author"]["id"] = json!("1");
    assert!(incoming(&row, &route, id("99")).is_none());
    row["author"]["id"] = json!("2");
    row["author"]["bot"] = json!(true);
    assert!(incoming(&row, &route, id("99")).is_none());
}
#[test]
fn oversized_and_attachment_only_dms_get_a_reason() {
    let route = Route {
        channel: id("100"),
        recipient: Some(id("2")),
    };
    let mut row = json!({"id":"10","channel_id":"100","author":{"id":"2"},"content":"x".repeat(2001)});
    assert!(incoming(&row, &route, id("99")).is_none());
    assert!(rejected(&row, &route, id("99")).unwrap().contains("2000"));
    row["content"] = json!("");
    row["attachments"] = json!([{"id":"1"}]);
    assert!(rejected(&row, &route, id("99")).unwrap().contains("attachments"));
    row["author"]["id"] = json!("3");
    assert!(rejected(&row, &route, id("99")).is_none());
}
#[test]
fn state_cache_reparses_only_after_the_file_changes() {
    let root = std::env::temp_dir().join(format!("control-bridge-cache-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let (path, log) = (root.join("state.json"), root.join("state.log"));
    fs::write(&path, br#"{"discord_seen":["1"]}"#).unwrap();
    let mut cache = StateCache::default();
    let first = cache.load(&root);
    assert!(first.discord_seen.contains("1"));
    assert!(std::rc::Rc::ptr_eq(&first, &cache.load(&root)));
    fs::write(&path, br#"{"discord_seen":["22"]}"#).unwrap();
    assert!(cache.load(&root).discord_seen.contains("22"));
    // A save that only appends to the patch log is seen too.
    fs::write(&path, br#"{"_snapshot":"n","discord_seen":["22"]}"#).unwrap();
    let mut text = b"{\"snapshot\":\"n\"}\n".to_vec();
    text.extend(control_journal::snapshot::commit(
        br#"[["a",["discord_seen"],1,0,["33"]]]"#,
    ));
    text.push(b'\n');
    fs::write(&log, text).unwrap();
    assert!(cache.load(&root).discord_seen.contains("33"));
    fs::remove_file(&log).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(cache.load(&root).discord_seen.is_empty());
    fs::remove_dir_all(&root).unwrap();
}
#[test]
fn state_cache_detects_atomic_replacement_and_refuses_symlinks() {
    let root = std::env::temp_dir().join(format!("control-bridge-replace-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("state.json");
    let replacement = root.join("replacement.json");
    fs::write(&path, br#"{"discord_seen":["1"]}"#).unwrap();
    let stamp = fs::metadata(&path).unwrap().modified().unwrap();
    let mut cache = StateCache::default();
    assert!(cache.load(&root).discord_seen.contains("1"));
    fs::write(&replacement, br#"{"discord_seen":["2"]}"#).unwrap();
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(stamp))
        .unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(cache.load(&root).discord_seen.contains("2"));
    fs::rename(&path, &replacement).unwrap();
    std::os::unix::fs::symlink(&replacement, &path).unwrap();
    assert!(cache.load(&root).discord_seen.is_empty());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn server_messages_are_rejected_even_with_a_prefix() {
    let route = Route {
        channel: id("100"),
        recipient: None,
    };
    let mut row = json!({"id":"10","channel_id":"100","author":{"id":"2"},"content":"hello"});
    assert!(incoming(&row, &route, id("99")).is_none());
    row["content"] = json!("!control inspect this conversation");
    assert!(incoming(&row, &route, id("99")).is_none());
    assert!(route.actor(id("2")).is_none());
}
#[test]
fn operators_are_chosen_by_identity_not_by_the_forwarding_toggle() {
    let policy: Policy = serde_json::from_str(r#"{"channel_id":null,"principals":[{"label":"arch","user_id":"1","role":"architect"},{"label":"guest","user_id":"2","role":"user"}]}"#).unwrap();
    let dms: DmBindings = serde_json::from_str(
        r#"{"recipients":[{"user_id":"1","channel_id":"101"},{"user_id":"2","channel_id":"102"}]}"#,
    )
    .unwrap();
    let route = |user: &str, channel: &str| Route {
        channel: id(channel),
        recipient: Some(id(user)),
    };
    // `operating` takes no channel settings: forwarding off still lets the
    // architect use commands, while a user-role DM keeps the DM-only path.
    let operating = operating(
        &policy,
        &dms,
        &[route("1", "101"), route("2", "102"), route("1", "102")],
    );
    assert_eq!(operating, vec![recipient(id("1"), id("101"))]);
}

#[test]
fn guild_intents_and_channel_write_allowance_stay_fail_closed_for_unbound_channels() {
    let policy: Policy =
        serde_json::from_str(r#"{"channel_id":null,"principals":[{"label":"arch","user_id":"1","role":"architect"}]}"#)
            .unwrap();
    let dms: DmBindings = serde_json::from_str(r#"{"recipients":[{"user_id":"1","channel_id":"101"}]}"#).unwrap();

    let mut settings = channel::Settings::default();
    assert_eq!(desired_gateway_intents(&settings), 0);
    assert!(channel_write_allowed(id("101"), &settings, &dms, &policy));
    assert!(!channel_write_allowed(id("500"), &settings, &dms, &policy));

    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "500".into(),
            mode: channel::BindingMode::PostOnly,
            chat_id: Some("chat-feed".into()),
            label: Some("#feed".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();
    assert_eq!(desired_gateway_intents(&settings), 0);
    assert!(channel_write_allowed(id("500"), &settings, &dms, &policy));
    assert!(!channel_write_allowed(id("501"), &settings, &dms, &policy));

    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "501".into(),
            mode: channel::BindingMode::MentionOnly,
            chat_id: None,
            label: Some("#ops".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();
    assert_eq!(desired_gateway_intents(&settings), gateway::GUILD_MESSAGE_INTENTS);
}

#[test]
fn guild_message_routing_enforces_bindings_mentions_operator_policy_and_loop_prevention() {
    let policy: Policy = serde_json::from_str(
        r#"{"channel_id":null,"principals":[{"label":"arch","user_id":"1","role":"architect"},{"label":"guest","user_id":"2","role":"user"}]}"#,
    )
    .unwrap();
    let mut settings = channel::Settings::default();
    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "500".into(),
            mode: channel::BindingMode::PostOnly,
            chat_id: Some("chat-feed".into()),
            label: None,
            allowed_senders: Vec::new(),
        })
        .unwrap();
    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "501".into(),
            mode: channel::BindingMode::MentionOnly,
            chat_id: Some("chat-pinned".into()),
            label: None,
            allowed_senders: Vec::new(),
        })
        .unwrap();
    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "502".into(),
            mode: channel::BindingMode::RespondAll,
            chat_id: Some("chat-team".into()),
            label: None,
            allowed_senders: vec!["2".into()],
        })
        .unwrap();

    let bot_id = id("99");
    let mk =
        |channel: &str, author: &str, content: &str, mentions_bot: bool, author_is_bot: bool| gateway::GuildMessage {
            channel_id: id(channel),
            message_id: id("777"),
            author_id: id(author),
            author_is_bot,
            content: content.into(),
            mentions_bot,
        };

    // Unbound channel is always ignored.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("999", "1", "<@99> hi", true, false)),
        GuildAction::Ignore
    );
    // PostOnly channel ignores inbound even from operator with mention.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("500", "1", "<@99> hi", true, false)),
        GuildAction::Ignore
    );
    // MentionOnly ignores unmentioned operator message and strangers even when mentioned.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("501", "1", "hi", false, false)),
        GuildAction::Ignore
    );
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("501", "2", "<@99> hi", true, false)),
        GuildAction::Ignore
    );
    // MentionOnly routes mentioned operator message to binding.chat_id with mention stripped.
    assert_eq!(
        plan_guild_message(
            &settings,
            &policy,
            bot_id,
            &mk("501", "1", "<@!99> summarize logs", true, false)
        ),
        GuildAction::SendChat {
            chat_id: "chat-pinned".into(),
            text: "summarize logs".into(),
            allow_commands: true,
        }
    );
    // Scoped operator commands (!help, !use, !rename) route strictly to binding.chat_id.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("501", "1", "<@99> !help", true, false)),
        GuildAction::OperatorCommand {
            to: Recipient {
                person: "1".into(),
                conversation: "501".into(),
                home: Some("chat-pinned".into()),
            },
            routed: channel::Routed::Help,
            text: "!help".into(),
        }
    );
    assert_eq!(
        plan_guild_message(
            &settings,
            &policy,
            bot_id,
            &mk("501", "1", "<@99> !rename Daily Ops", true, false)
        ),
        GuildAction::OperatorCommand {
            to: Recipient {
                person: "1".into(),
                conversation: "501".into(),
                home: Some("chat-pinned".into()),
            },
            routed: channel::Routed::Navigate(chats::Navigation::Rename("Daily Ops".into())),
            text: "!rename Daily Ops".into(),
        }
    );
    // Even for operators, cross-chat navigation and gate decisions are blocked in guild channels.
    for cross_chat in [
        "<@99> !chats",
        "<@99> !resume private-dm",
        "<@99> !new",
        "<@99> !delete private-dm",
        "<@99> !port allow p-1",
        "<@99> !bot allow b-1",
    ] {
        assert_eq!(
            plan_guild_message(&settings, &policy, bot_id, &mk("501", "1", cross_chat, true, false)),
            GuildAction::Ignore,
            "operator cross-chat command must be blocked in guild channel: {cross_chat}"
        );
    }
    // RespondAll with pinned chat_id lets allowlisted non-operator send plain literal text only.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("502", "2", "check build", false, false)),
        GuildAction::SendChat {
            chat_id: "chat-team".into(),
            text: "check build".into(),
            allow_commands: false,
        }
    );
    // Stranger (not operator and not in allowed_senders) is rejected.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("502", "3", "check build", true, false)),
        GuildAction::Ignore
    );
    // Bot-authored and self-authored messages are ignored.
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("502", "1", "loop", true, true)),
        GuildAction::Ignore
    );
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &mk("502", "99", "loop", true, false)),
        GuildAction::Ignore
    );
}

#[test]
fn allowlisted_non_operators_cannot_execute_operator_or_slash_commands_in_guild_channels() {
    let policy: Policy = serde_json::from_str(
        r#"{"channel_id":null,"principals":[{"label":"arch","user_id":"1","role":"architect"},{"label":"guest","user_id":"2","role":"user"}]}"#,
    )
    .unwrap();
    let mut settings = channel::Settings::default();
    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "502".into(),
            mode: channel::BindingMode::RespondAll,
            chat_id: Some("chat-team".into()),
            label: None,
            allowed_senders: vec!["2".into()],
        })
        .unwrap();

    let bot_id = id("99");
    for command in [
        "!delete c-1",
        "!resume c-1",
        "!chats",
        "!new",
        "!port allow p-1",
        "!bot allow b-1",
        "!help",
        "!use engineering",
        "!rename hijacked",
        "/delete c-1",
        "/resume c-1",
        "/cancel",
        "/answer q-1 1",
        "/improve on",
        "<@99> !delete c-1",
        "<@!99> /cancel",
    ] {
        let msg = gateway::GuildMessage {
            channel_id: id("502"),
            message_id: id("801"),
            author_id: id("2"),
            author_is_bot: false,
            content: command.into(),
            mentions_bot: true,
        };
        assert_eq!(
            plan_guild_message(&settings, &policy, bot_id, &msg),
            GuildAction::Ignore,
            "allowlisted non-operator must never execute command: {command}"
        );
    }

    // Plain literal text from the allowlisted non-operator still routes strictly to chat-team.
    let plain = gateway::GuildMessage {
        channel_id: id("502"),
        message_id: id("802"),
        author_id: id("2"),
        author_is_bot: false,
        content: "<@99> summarize today's alerts".into(),
        mentions_bot: true,
    };
    assert_eq!(
        plan_guild_message(&settings, &policy, bot_id, &plain),
        GuildAction::SendChat {
            chat_id: "chat-team".into(),
            text: "summarize today's alerts".into(),
            allow_commands: false,
        }
    );
}

#[test]
fn unlinked_guild_channel_fails_closed_and_never_routes_to_operator_private_dm() {
    let policy: Policy = serde_json::from_str(
        r#"{"channel_id":null,"principals":[{"label":"arch","user_id":"1","role":"architect"},{"label":"guest","user_id":"2","role":"user"}]}"#,
    )
    .unwrap();
    let mut settings = channel::Settings::default();
    settings
        .upsert_binding(channel::ChannelBinding {
            channel_id: "600".into(),
            mode: channel::BindingMode::RespondAll,
            chat_id: None,
            label: Some("#unlinked".into()),
            allowed_senders: vec!["2".into()],
        })
        .unwrap();

    let bot_id = id("99");
    for (author, content) in [
        ("1", "hello"),
        ("1", "<@99> hello"),
        ("1", "<@99> !help"),
        ("1", "<@99> !chats"),
        ("2", "hello"),
        ("2", "<@99> status"),
    ] {
        let msg = gateway::GuildMessage {
            channel_id: id("600"),
            message_id: id("900"),
            author_id: id(author),
            author_is_bot: false,
            content: content.into(),
            mentions_bot: true,
        };
        assert_eq!(
            plan_guild_message(&settings, &policy, bot_id, &msg),
            GuildAction::Ignore,
            "unlinked guild channel must fail closed for author={author} content={content:?}"
        );
    }
}

#[test]
fn credential_reads_everyday_vault_secret_first_and_falls_back_to_legacy_env() {
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(format!(
        "control-discord-credential-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_dir = root.join("config");
    let state_dir = root.join("state");
    fs::create_dir_all(&config_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();

    // Neither vault nor discord.env present.
    assert!(credential_in(&config_dir, &state_dir).is_err());

    // Legacy discord.env fallback works when vault is absent.
    let env_path = config_dir.join("discord.env");
    fs::write(&env_path, "DISCORD_TOKEN=\"legacy-token-123\"\n").unwrap();
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        credential_in(&config_dir, &state_dir).unwrap().as_str(),
        "legacy-token-123"
    );

    // Initialized vault without the secret still falls back cleanly.
    let paths = vault_paths(&config_dir, &state_dir);
    let mut rng = control_secrets::system_rng();
    let store = control_secrets::Store::init(paths, &root.join("recovery.key"), None, &mut rng).unwrap();
    assert_eq!(
        credential_in(&config_dir, &state_dir).unwrap().as_str(),
        "legacy-token-123"
    );

    // Everyday vault secret takes precedence over legacy discord.env.
    let name = control_secrets::SecretName::try_from(DISCORD_TOKEN_SECRET).unwrap();
    let secret = control_secrets::Secret::read_from(&b"vault-token-456\n"[..]).unwrap();
    store
        .put(
            name.clone(),
            control_secrets::Tier::Everyday,
            &secret,
            control_secrets::Expect::Absent,
            control_secrets::UnixSeconds(1_800_000_000),
            &mut rng,
        )
        .unwrap();
    assert_eq!(
        credential_in(&config_dir, &state_dir).unwrap().as_str(),
        "vault-token-456"
    );

    // Works with vault alone (no discord.env).
    fs::remove_file(&env_path).unwrap();
    assert_eq!(
        credential_in(&config_dir, &state_dir).unwrap().as_str(),
        "vault-token-456"
    );

    // Removing vault secret without legacy file errors cleanly.
    store.remove(&name).unwrap();
    assert!(credential_in(&config_dir, &state_dir).is_err());

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn credential_refuses_fallback_on_wrong_tier_corrupt_vault_or_invalid_utf8() {
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(format!(
        "control-discord-vault-errors-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_dir = root.join("config");
    let state_dir = root.join("state");
    fs::create_dir_all(&config_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();

    // Place a valid legacy discord.env so any accidental fallback is caught.
    let env_path = config_dir.join("discord.env");
    fs::write(&env_path, "DISCORD_TOKEN=\"stale-legacy-token\"\n").unwrap();
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();

    let paths = vault_paths(&config_dir, &state_dir);
    let mut rng = control_secrets::system_rng();
    let store = control_secrets::Store::init(paths.clone(), &root.join("recovery.key"), None, &mut rng).unwrap();
    let name = control_secrets::SecretName::try_from(DISCORD_TOKEN_SECRET).unwrap();

    // Standard-tier secret must fail explicitly and never fall back to stale discord.env.
    let standard_secret = control_secrets::Secret::read_from(&b"standard-token"[..]).unwrap();
    store
        .put(
            name.clone(),
            control_secrets::Tier::Standard,
            &standard_secret,
            control_secrets::Expect::Absent,
            control_secrets::UnixSeconds(1_800_000_000),
            &mut rng,
        )
        .unwrap();
    let tier_err = credential_in(&config_dir, &state_dir).unwrap_err();
    assert!(tier_err.contains("everyday"), "{tier_err}");

    // Invalid UTF-8 secret must fail explicitly and never fall back to discord.env.
    store.remove(&name).unwrap();
    let bad_utf8 = control_secrets::Secret::read_from(&[0xffu8, 0xfeu8][..]).unwrap();
    store
        .put(
            name.clone(),
            control_secrets::Tier::Everyday,
            &bad_utf8,
            control_secrets::Expect::Absent,
            control_secrets::UnixSeconds(1_800_000_000),
            &mut rng,
        )
        .unwrap();
    let utf8_err = credential_in(&config_dir, &state_dir).unwrap_err();
    assert!(utf8_err.contains("UTF-8"), "{utf8_err}");

    // Corrupt vault anchor/key must fail explicitly and never fall back to discord.env.
    fs::write(&paths.anchor, b"corrupt-anchor").unwrap();
    let corrupt_err = credential_in(&config_dir, &state_dir).unwrap_err();
    assert!(corrupt_err.contains("secrets vault"), "{corrupt_err}");

    fs::remove_dir_all(&root).unwrap();
}
