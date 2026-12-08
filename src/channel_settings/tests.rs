use super::*;
use std::collections::HashMap;

fn form(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn empty(_: &str) -> channel::Settings {
    channel::Settings::default()
}

#[test]
fn the_toggle_saves_enabled_and_prefix_for_known_channels_only() {
    let mut saved = None;
    update(
        "POST",
        &form(&[("channel", "discord"), ("enabled", "yes"), ("prefix", " ? ")]),
        empty,
        |name, settings| {
            saved = Some((name.to_owned(), settings));
            Ok(())
        },
    )
    .unwrap();
    let (name, settings) = saved.unwrap();
    assert_eq!(
        (name.as_str(), settings.enabled, settings.prefix.as_str()),
        ("discord", true, "?")
    );
    // An unchecked box turns forwarding off.
    let mut saved = None;
    update(
        "POST",
        &form(&[("channel", "discord"), ("prefix", "!")]),
        empty,
        |_, settings| {
            saved = Some(settings);
            Ok(())
        },
    )
    .unwrap();
    assert!(!saved.unwrap().enabled);
    let never = |_: &str, _| -> Result<(), &'static str> { panic!("must not save") };
    assert_eq!(
        update("POST", &form(&[("channel", "telegram")]), empty, never),
        Err("Unknown channel")
    );
    assert_eq!(
        update("GET", &form(&[("channel", "discord")]), empty, never),
        Err("Use POST")
    );
    assert_eq!(update("POST", &form(&[]), empty, never), Err("Missing channel"));
    // Prefix validation is the shared settings rule.
    let invalid = channel::save_settings(
        "discord",
        channel::Settings {
            prefix: "abc".into(),
            ..Default::default()
        },
    );
    assert!(invalid.unwrap_err().contains("prefix"));
}

#[test]
fn bind_and_unbind_web_actions_validate_and_reuse_settings_rules() {
    let mut saved = None;
    bind(
        "POST",
        &form(&[
            ("channel", "discord"),
            ("channel_id", "123456789"),
            ("mode", "mention_only"),
            ("chat_id", "chat-1"),
            ("label", "#ops"),
        ]),
        |id| id == "chat-1",
        empty,
        |name, settings| {
            saved = Some((name.to_owned(), settings));
            Ok(())
        },
    )
    .unwrap();
    let (name, settings) = saved.unwrap();
    assert_eq!(name, "discord");
    assert_eq!(settings.bindings.len(), 1);
    assert_eq!(settings.bindings[0].channel_id, "123456789");
    assert_eq!(settings.bindings[0].mode, channel::BindingMode::MentionOnly);
    assert_eq!(settings.bindings[0].chat_id.as_deref(), Some("chat-1"));
    assert_eq!(settings.bindings[0].label.as_deref(), Some("#ops"));

    // Rejects unknown chat_id, invalid mode, invalid channel_id, unknown adapter, and GET.
    let never = |_: &str, _| -> Result<(), &'static str> { panic!("must not save") };
    assert_eq!(
        bind(
            "POST",
            &form(&[
                ("channel", "discord"),
                ("channel_id", "123"),
                ("mode", "post_only"),
                ("chat_id", "missing")
            ]),
            |_| false,
            empty,
            never
        ),
        Err("Chat not found.")
    );
    assert!(
        bind(
            "POST",
            &form(&[("channel", "discord"), ("channel_id", "123"), ("mode", "invalid")]),
            |_| true,
            empty,
            never
        )
        .is_err()
    );
    assert!(
        bind(
            "POST",
            &form(&[("channel", "discord"), ("channel_id", "bad/id"), ("mode", "post_only")]),
            |_| true,
            empty,
            never
        )
        .is_err()
    );
    assert_eq!(
        bind("GET", &form(&[("channel", "discord")]), |_| true, empty, never),
        Err("Use POST")
    );

    // Unbind removes the channel and saves cleanly.
    let mut after_unbind = None;
    let initial = settings.clone();
    unbind(
        "POST",
        &form(&[("channel", "discord"), ("channel_id", "123456789")]),
        |_| initial.clone(),
        |_, updated| {
            after_unbind = Some(updated);
            Ok(())
        },
    )
    .unwrap();
    assert!(after_unbind.unwrap().bindings.is_empty());
}

#[test]
fn the_panel_offers_each_adapter_with_its_prefix_hint_and_bound_channel_forms() {
    let html = panel();
    assert!(html.contains("action='/tools/channels'") && html.contains("value='discord'"));
    assert!(html.contains("name='enabled'") && html.contains("name='prefix'") && html.contains("help in a DM"));
    // The toggle is about forwarding only; commands do not depend on it.
    assert!(html.contains("Forward operator requests to") && !html.contains("allow steering"));
    assert!(html.contains("forwarding on or off"));
    // Bound channels controls are pure HTML forms with zero JS or inline styles.
    assert!(html.contains("Bound channels") && html.contains("action='/tools/channels/bind'"));
    assert!(html.contains("name='channel_id'") && html.contains("name='mode'") && html.contains("mention_only"));
    assert!(html.contains("Discord channel ID"));
    assert!(html.contains("Linked Control DM (optional · only needed for mention/respond)"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("style="));

    // Bound channels render in a clean structured table with Remove action.
    let bindings = [control_web::browser::ChannelBindingRow {
        channel_id: "123456789012345678",
        mode: "mention_only",
        chat_id: Some("chat-1"),
        label: Some("#ops"),
        allowed_senders: 2,
    }];
    let row = control_web::browser::ChannelRow {
        name: "discord",
        title: "Discord",
        enabled: false,
        prefix: "!",
        bindings: &bindings,
    };
    let table = control_web::browser::channel_bindings_panel(&row);
    assert!(table.contains("<table class='vault-table'>"));
    assert!(table.contains("<th>Channel</th><th>Channel ID</th><th>Mode</th><th>Linked DM</th>"));
    assert!(table.contains("#ops") && table.contains("<code>123456789012345678</code>"));
    assert!(table.contains("<code>chat-1</code>") && table.contains("+2"));
    assert!(table.contains("action='/tools/channels/unbind'"));
    assert!(!table.contains("style="));
}
