//! The channel core driven by an in-memory transport: no service types.
use super::*;
use crate::PortDecision;
use crate::operator::{Command, reply};
use std::cell::RefCell;

/// A fake messaging service: records posts, numbers messages, and can be told
/// to fail transiently or permanently.
#[derive(Default)]
struct Fake {
    posts: RefCell<Vec<(String, String, String)>>,
    keys: RefCell<std::collections::HashSet<String>>,
    failing: RefCell<Option<Posted>>,
}
impl Transport for Fake {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            replies: true,
            max_text: 400,
            ..Default::default()
        }
    }
    fn post(&self, to: &Recipient, text: &str, _reply_to: Option<&str>, key: &str) -> Posted {
        if let Some(failure) = self.failing.borrow().clone() {
            return failure;
        }
        // Like a nonce: a repeated key is not posted twice.
        if !self.keys.borrow_mut().insert(key.into()) {
            return Posted::Sent(None);
        }
        let mut posts = self.posts.borrow_mut();
        posts.push((to.conversation.clone(), text.into(), key.into()));
        Posted::Sent(Some(format!("m{}", posts.len())))
    }
}
fn me() -> Recipient {
    Recipient {
        person: "alice".into(),
        conversation: "dm-alice".into(),
        home: Some("home-chat".into()),
    }
}
fn other() -> Recipient {
    Recipient {
        person: "bob".into(),
        conversation: "dm-bob".into(),
        home: None,
    }
}
fn on() -> Settings {
    Settings {
        enabled: true,
        ..Default::default()
    }
}
fn channel() -> Channel {
    Channel {
        name: "fake".into(),
        hive: None,
        spawner: Spawner::new(std::sync::Arc::new(control_effect::threads::Threads)),
        refreshed: None,
        revisions: Value::Null,
        reopened: false,
        ledger: Ledger::default(),
    }
}
fn groups() -> Value {
    json!([{"chat_id":"c-lead","title":"Swarm lead",
        "pending_questions":[{"question":{"id":"q-1"},"summary":"Choose\n1. A\n2. B"}],
        "pending_bots":[{"request_id":"bot-1","chat_id":"c-child"}],
        "pending_ports":[{"port_id":"port-1","name":"relay","target":{"host":"127.0.0.1","port":1},"loopback_required":true}]}])
}
fn inbound<'a>(replied: Option<&'a str>, text: &'a str) -> Inbound<'a> {
    Inbound { replied, text }
}

#[test]
fn requests_are_posted_once_per_recipient_and_retried_until_routable() {
    let (fake, mut channel) = (Fake::default(), channel());
    let recipients = [me(), other()];
    assert!(!channel.notify(&fake, &on(), &recipients, &groups()));
    assert_eq!(
        fake.posts.borrow().len(),
        6,
        "three requests for each of two recipients"
    );
    assert!(
        fake.posts.borrow()[0]
            .1
            .starts_with("Control · Swarm lead\nDecision requested\nChoose")
    );
    // A later snapshot with the same requests posts nothing new.
    assert!(!channel.notify(&fake, &on(), &recipients, &groups()));
    assert_eq!(fake.posts.borrow().len(), 6);
    // Transient failures are retried; nothing is recorded until a message ID exists.
    let (fake, mut channel) = (Fake::default(), self::channel());
    *fake.failing.borrow_mut() = Some(Posted::Retry);
    assert!(channel.notify(&fake, &on(), &recipients, &groups()));
    assert!(channel.ledger.notices.is_empty());
    *fake.failing.borrow_mut() = None;
    assert!(!channel.notify(&fake, &on(), &recipients, &groups()));
    assert_eq!(channel.ledger.notices.len(), 6);
    // Settings filter kinds and chats; disabled forwards nothing.
    let (fake, mut channel) = (Fake::default(), self::channel());
    channel.notify(
        &fake,
        &Settings {
            kinds: vec![Kind::Bot],
            ..on()
        },
        &recipients,
        &groups(),
    );
    channel.notify(
        &fake,
        &Settings {
            chats: vec!["c-other".into()],
            ..on()
        },
        &recipients,
        &groups(),
    );
    channel.notify(&fake, &Settings::default(), &recipients, &groups());
    assert_eq!(fake.posts.borrow().len(), 2);
}

#[test]
fn replies_route_to_the_notified_request_as_the_tui_command() {
    let (fake, mut channel) = (Fake::default(), channel());
    channel.notify(&fake, &on(), &[me()], &groups());
    let decide = |replied, text| match channel.route(&on(), &me(), inbound(Some(replied), text)) {
        Some(Routed::Decide(notice)) => reply(&notice.pending(), text).map(|command| (notice.chat.clone(), command)),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        decide("m1", "2"),
        Ok(("c-lead".into(), Command::Send("/answer q-1 2".into())))
    );
    assert!(decide("m2", "allow").unwrap_err().contains("--loopback"));
    assert_eq!(
        decide("m2", "allow --loopback").unwrap().1,
        Command::Port {
            id: "port-1".into(),
            decision: PortDecision::Allow,
            loopback: true
        }
    );
    assert_eq!(decide("m3", "yes").unwrap().1, Command::Send("/bot allow bot-1".into()));
    // A typed command naming a notified request routes without a reply.
    assert!(
        matches!(channel.route(&on(), &me(), inbound(None, "/bot deny bot-1")), Some(Routed::Decide(n)) if n.message == "m3")
    );
    // Other people, other conversations and a disabled channel do not match.
    assert_eq!(channel.route(&on(), &other(), inbound(Some("m1"), "2")), None);
    assert_eq!(
        channel.route(
            &on(),
            &Recipient {
                conversation: "elsewhere".into(),
                ..me()
            },
            inbound(Some("m1"), "2")
        ),
        None
    );
    assert_eq!(
        channel.route(&Settings::default(), &me(), inbound(Some("m1"), "2")),
        None
    );
    // Ordinary messages without a selection stay with the adapter.
    assert_eq!(channel.route(&on(), &me(), inbound(None, "hello")), None);
}

#[test]
fn navigation_selection_and_relayed_replies_steer_chats() {
    let (fake, mut channel) = (Fake::default(), channel());
    assert_eq!(
        channel.route(&on(), &me(), inbound(None, "/chats")),
        Some(Routed::Navigate(Navigation::List))
    );
    channel.ledger.select(&me(), Some(("c-lead".into(), 1)));
    assert_eq!(
        channel.route(&on(), &me(), inbound(None, "/steer use the cache")),
        Some(Routed::Chat("c-lead".into()))
    );
    assert_eq!(
        channel.route(&on(), &other(), inbound(None, "/steer")),
        None,
        "selection is per conversation"
    );
    // Finished replies after the selection point are relayed once and in order.
    let detail = json!({"messages":[
        {"status":"completed","reply":"before"},
        {"status":"completed","reply":"first"},
        {"status":"waiting","reply":"question"},
        {"status":"completed","reply":"later"}]});
    assert!(!channel.relay(&fake, &me(), 0, "Swarm lead", &json!(7), &detail));
    assert_eq!(fake.posts.borrow().len(), 1);
    assert!(fake.posts.borrow()[0].1.ends_with("\n\nfirst"));
    assert_eq!(channel.ledger.active[0].delivered, 2, "waits at the waiting question");
    // Replying to a relayed reply continues that chat even after switching.
    channel.ledger.select(&me(), Some(("c-other".into(), 0)));
    assert_eq!(
        channel.route(&on(), &me(), inbound(Some("m1"), "more")),
        Some(Routed::Chat("c-lead".into()))
    );
    // A transient failure keeps the reply for the next pass.
    let (fake, mut channel) = (Fake::default(), self::channel());
    channel.ledger.select(&me(), Some(("c-lead".into(), 1)));
    *fake.failing.borrow_mut() = Some(Posted::Retry);
    assert!(channel.relay(&fake, &me(), 0, "Swarm lead", &json!(7), &detail));
    assert_eq!(
        (channel.ledger.active[0].delivered, &channel.ledger.active[0].revision),
        (1, &Value::Null)
    );
    channel.ledger.select(&me(), None);
    assert!(channel.ledger.active.is_empty());
}

#[test]
fn routing_state_is_bounded_and_platform_neutral() {
    let mut ledger = Ledger::default();
    for n in 0..LIMIT + 5 {
        ledger.record(Notice {
            person: "alice".into(),
            conversation: "dm".into(),
            message: format!("m{n}"),
            chat: "c".into(),
            kind: Kind::Question,
            id: format!("q-{n}"),
            loopback: false,
            settled: false,
            actions: false,
        });
    }
    assert_eq!(ledger.notices.len(), LIMIT);
    assert_eq!(ledger.notices[0].message, "m5");
    let text = serde_json::to_string(&ledger).unwrap();
    assert_eq!(serde_json::from_str::<Ledger>(&text).unwrap(), ledger);
    assert!(serde_json::from_str::<Ledger>(r#"{"notices":[]}"#).is_ok());
    let long = reply_text("Lead", "completed", "http://x/dm/c", &"x".repeat(1000), 300);
    assert!(long.chars().count() <= 300 && long.ends_with("Full reply in chat."));
}

#[test]
fn settings_are_opt_in_with_a_bang_prefix_and_filter_requests() {
    let settings = Settings::default();
    assert!(!settings.enabled && settings.prefix == "!");
    assert!(!settings.forwards("c-1", Kind::Port), "opt-in");
    assert!(on().forwards("c-1", Kind::Port));
    let only = Settings {
        kinds: vec![Kind::Question],
        chats: vec!["c-1".into()],
        ..on()
    };
    assert!(
        only.forwards("c-1", Kind::Question)
            && !only.forwards("c-1", Kind::Bot)
            && !only.forwards("c-2", Kind::Question)
    );
    let parsed: Settings = serde_json::from_str(r#"{"enabled":true,"prefix":"/"}"#).unwrap();
    assert_eq!(
        parsed,
        Settings {
            prefix: "/".into(),
            ..on()
        }
    );
    assert!(serde_json::from_str::<Settings>(r#"{"chat":"c-1"}"#).is_err());
    assert!(Settings::valid_prefix("!") && Settings::valid_prefix("/") && Settings::valid_prefix("??"));
    assert!(
        !Settings::valid_prefix("")
            && !Settings::valid_prefix("a")
            && !Settings::valid_prefix("!!!!")
            && !Settings::valid_prefix(" ")
    );
}

#[test]
fn the_prefix_maps_to_control_commands_both_ways() {
    let bang = on();
    assert_eq!(bang.command(" !chats "), "/chats");
    assert_eq!(bang.command("!steer go left"), "/steer go left");
    assert_eq!(bang.command("!!"), "!!", "only a command word follows the prefix");
    assert_eq!(bang.command("/chats"), "/chats", "Control's own spelling still works");
    assert_eq!(
        bang.present("Reply /answer q-1 YOUR_ANSWER or /bot allow b"),
        "Reply !answer q-1 YOUR_ANSWER or !bot allow b"
    );
    assert_eq!(
        bang.present("see /usr/bin and http://x/dm/c and a/answer"),
        "see /usr/bin and http://x/dm/c and a/answer"
    );
    let slash = Settings {
        prefix: "/".into(),
        ..on()
    };
    assert_eq!(slash.present("/answer q"), "/answer q");
    // Routing understands the prefix, including help and decisions.
    let (fake, mut channel) = (Fake::default(), channel());
    channel.notify(&fake, &bang, &[me()], &groups());
    assert!(
        fake.posts.borrow()[0].1.contains("!answer q-1 YOUR_ANSWER")
            || fake.posts.borrow()[1].1.contains("!port allow")
    );
    assert_eq!(channel.route(&bang, &me(), inbound(None, "!help")), Some(Routed::Help));
    assert!(
        matches!(channel.route(&bang, &me(), inbound(None, "!bot deny bot-1")), Some(Routed::Decide(n)) if n.id == "bot-1")
    );
    assert_eq!(
        channel.route(&bang, &me(), inbound(None, "!use swarm, review")),
        Some(Routed::Navigate(Navigation::Use(Some(vec![
            "swarm".into(),
            "review".into()
        ]))))
    );
    assert_eq!(
        channel.route(&bang, &me(), inbound(None, "!rename Farm lead")),
        Some(Routed::Navigate(Navigation::Rename("Farm lead".into())))
    );
    assert!(bang.help().contains("!rename — Rename this DM"));
    assert_eq!(
        channel.route(&bang, &me(), inbound(None, "!genes")),
        Some(Routed::Navigate(Navigation::Genes))
    );
    assert!(bang.help().contains("!genes — List the genes !use can select"));
    // `!memory` reaches the DM as the shared `/memory` command; replies use `!`.
    assert_eq!(bang.command("!memory on local-qwen"), "/memory on local-qwen");
    assert_eq!(
        channel.route(&bang, &me(), inbound(None, "!memory off")),
        channel.route(&bang, &me(), inbound(None, "hello"))
    );
    assert_eq!(
        bang.present("Memory Tree off. /memory on opts back in. /dm/c-1/memory"),
        "Memory Tree off. !memory on opts back in. /dm/c-1/memory"
    );
    assert!(
        bang.help()
            .contains("!memory on — Opt this DM into the Memory Tree (operator)")
    );
}

#[test]
fn help_is_generated_from_the_shared_command_tables() {
    let help = on().help();
    for (usage, _) in chats::COMMANDS.iter().chain(operator::COMMANDS) {
        assert!(help.contains(&on().present(usage)), "{usage}");
    }
    for definition in control_context::commands::DEFINITIONS
        .iter()
        .filter(|d| d.id != "answer")
    {
        assert!(help.contains(&on().present(definition.text)), "{}", definition.text);
    }
    assert!(help.contains("!help") && !help.contains(" /chats"));
}

#[test]
fn commands_work_with_forwarding_off_and_only_decisions_need_it() {
    let off = Settings::default();
    assert!(!off.enabled);
    let (fake, mut channel) = (Fake::default(), channel());
    // `!help` answers with the command list instead of reaching the DM's chat.
    assert_eq!(channel.route(&off, &me(), inbound(None, "!help")), Some(Routed::Help));
    // `run` answers Help with `help()` (not called here: it saves channel state).
    let help = off.help();
    assert!(help.starts_with("Commands (anything else goes to the selected DM):") && help.contains("!chats"));
    // Navigation routes too, and `!chats` lists the recent chats.
    assert_eq!(
        channel.route(&off, &me(), inbound(None, "!chats")),
        Some(Routed::Navigate(Navigation::List))
    );
    assert_eq!(
        channel.route(&off, &me(), inbound(None, "!new")),
        Some(Routed::Navigate(Navigation::New))
    );
    let list = json!([{"id":"c-lead","title":"Swarm lead","revision":1},{"id":"c-two","title":"Second","revision":2}]);
    let listed = off.present(&chat_list(&me(), &list));
    assert!(
        listed.starts_with("Recent DMs. Reply !resume ID") && listed.contains("c-lead") && listed.contains("Second")
    );
    assert!(listed.contains("!resume home-chat"));
    // A selected chat is steered with forwarding off.
    channel.ledger.select(&me(), Some(("c-lead".into(), 0)));
    assert_eq!(
        channel.route(&off, &me(), inbound(None, "!steer go left")),
        Some(Routed::Chat("c-lead".into()))
    );
    channel.ledger.select(&me(), None);
    // Nothing is forwarded while off.
    assert!(!channel.notify(&fake, &off, &[me()], &groups()));
    assert!(fake.posts.borrow().is_empty() && channel.ledger.notices.is_empty());
    // With forwarding on, requests are forwarded and replies decide them.
    assert!(!channel.notify(&fake, &on(), &[me()], &groups()));
    assert_eq!(fake.posts.borrow().len(), 3);
    assert!(matches!(channel.route(&on(), &me(), inbound(Some("m1"), "2")), Some(Routed::Decide(n)) if n.id == "q-1"));
    // Turned off again, a reply to an old request is not a decision.
    assert_eq!(channel.route(&off, &me(), inbound(Some("m1"), "2")), None);
    assert_eq!(channel.route(&off, &me(), inbound(None, "!bot deny bot-1")), None);
}

#[test]
fn notices_are_forwarded_once_and_a_reply_steers_their_team() {
    let (fake, mut channel) = (Fake::default(), channel());
    let notices = json!([{"chat_id":"c-observer","title":"Immune system",
        "pending_notices":[{"notice_id":"notice-1","chat_id":"c-antibody","team":"c-lead","text":"Team c-lead keeps re-running a failing command"}]}]);
    assert!(!channel.notify(&fake, &on(), &[me()], &notices));
    assert!(!channel.notify(&fake, &on(), &[me()], &notices));
    let posts = fake.posts.borrow().clone();
    assert_eq!(posts.len(), 1, "forwarded once");
    assert!(
        posts[0].1.contains("Notice · c-antibody") && posts[0].1.contains("keeps re-running"),
        "{}",
        posts[0].1
    );
    let quiet = Settings {
        kinds: vec![Kind::Question],
        ..on()
    };
    assert!(!channel.notify(&fake, &quiet, &[other()], &notices));
    assert_eq!(fake.posts.borrow().len(), 1, "a channel may leave notices out");
    let notice = channel
        .ledger
        .target(&me(), inbound(Some("m1"), "Pause that team"))
        .unwrap()
        .clone();
    assert_eq!(
        reply(&notice.pending(), "Pause that team").unwrap(),
        Command::Send("Pause that team".into())
    );
    assert!(reply(&notice.pending(), "").is_err());
    let (pressed, text) = channel.ledger.press(&me(), "m1", "answer", Some("Look again")).unwrap();
    assert_eq!((pressed.kind, text.as_str()), (Kind::Notice, "Look again"));
}

#[test]
fn the_daily_brief_is_due_once_per_utc_day_after_its_hour_and_split_to_fit() {
    let day = 1_795_000_000 - 1_795_000_000 % 86_400;
    let settings = Settings {
        brief: true,
        brief_hour: 8,
        ..Default::default()
    };
    assert_eq!(brief_due(&settings, "", day + 7 * 3600), None, "before the hour");
    assert_eq!(brief_due(&settings, "", day + 8 * 3600).as_deref(), Some("2026-11-18"));
    assert_eq!(
        brief_due(&settings, "2026-11-18", day + 23 * 3600),
        None,
        "delivered today"
    );
    assert_eq!(brief_due(&Settings::default(), "", day + 9 * 3600), None, "opt-in");
    let markdown = (0..40)
        .map(|n| format!("- line {n} of the brief"))
        .collect::<Vec<_>>()
        .join("\n");
    let parts = split(&markdown, 200);
    assert!(parts.len() > 1 && parts.iter().all(|part| part.chars().count() <= 200));
    assert_eq!(parts.concat().lines().count(), 40);
    let (fake, mut channel) = (Fake::default(), channel());
    assert!(channel.brief(&fake, &[me(), other()], "2026-11-18", &markdown));
    let sent = fake.posts.borrow().len();
    assert_eq!(sent, split(&markdown, 400).len() * 2, "split to the service limit");
    assert!(
        channel.brief(&fake, &[me()], "2026-11-18", &markdown),
        "a retry is dropped by the per-day key"
    );
    assert_eq!(fake.posts.borrow().len(), sent);
    *fake.failing.borrow_mut() = Some(Posted::Retry);
    assert!(
        !channel.brief(&fake, &[me()], "2026-11-19", &markdown),
        "a failed day is retried"
    );
    assert!(
        save_settings(
            "fake",
            Settings {
                brief_hour: 24,
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn a_restart_sends_one_open_summary_and_repeats_no_announced_request() {
    let questions = |ages: &[u64]| {
        json!([{"chat_id":"c-desk","title":"Decisions","pending_questions":ages.iter().enumerate()
            .map(|(i, age)| json!({"question":{"id":format!("q-{i}")},"summary":"Pick\n1. A\n2. B","age":age}))
            .collect::<Vec<_>>()}])
    };
    let open = questions(&[30, 7200, 3 * 86400]);
    let (fake, mut channel) = (Fake::default(), channel());
    assert!(!channel.forward(&fake, &on(), &[me()], &open));
    assert_eq!(
        fake.posts.borrow().len(),
        4,
        "a first start: the summary and each question"
    );
    assert!(
        fake.posts.borrow()[0]
            .1
            .starts_with("Control · 3 decisions still open, the oldest for 3d.")
    );
    // A restart: the saved ledger comes back, the process state does not.
    let ledger = serde_json::from_slice(&serde_json::to_vec(&channel.ledger).unwrap()).unwrap();
    let (fake, mut channel) = (
        Fake::default(),
        Channel {
            ledger,
            ..self::channel()
        },
    );
    assert!(!channel.forward(&fake, &on(), &[me()], &open));
    assert!(!channel.forward(&fake, &on(), &[me()], &open));
    let posts = fake
        .posts
        .borrow()
        .iter()
        .map(|(_, text, _)| text.clone())
        .collect::<Vec<_>>();
    assert_eq!(posts, ["Control · 3 decisions still open, the oldest for 3d."]);
    // Withdrawn or answered elsewhere: the earlier message is closed, nothing new is sent.
    assert!(!channel.forward(&fake, &on(), &[me()], &questions(&[7200])));
    assert_eq!(fake.posts.borrow().len(), 1);
    assert_eq!(channel.ledger.notices.iter().filter(|n| n.settled).count(), 2);
    // Nothing open after a restart: no summary.
    let (fake, mut channel) = (Fake::default(), self::channel());
    assert!(!channel.forward(&fake, &on(), &[me()], &json!([])));
    assert!(fake.posts.borrow().is_empty());
    assert_eq!(
        still_open(&on(), &questions(&[5])).unwrap(),
        "Control · 1 decision still open, the oldest for 5s."
    );
}

#[test]
fn the_bounded_ledger_drops_settled_notices_before_an_open_requests_notice() {
    let notice = |n: usize, settled: bool| Notice {
        person: "alice".into(),
        conversation: "dm".into(),
        message: format!("m{n}"),
        chat: "c".into(),
        kind: if settled { Kind::Notice } else { Kind::Question },
        id: format!("r-{n}"),
        loopback: false,
        settled,
        actions: false,
    };
    let mut ledger = Ledger::default();
    ledger.record(notice(0, false));
    (1..LIMIT + 5).for_each(|n| ledger.record(notice(n, true)));
    assert_eq!(ledger.notices.len(), LIMIT);
    assert_eq!(
        ledger.notices[0],
        notice(0, false),
        "the open question keeps its notice"
    );
    assert_eq!(ledger.notices[1].message, "m6");
}

#[test]
fn bound_chat_delivery_chunks_markdown_and_survives_restarts_without_double_posting() {
    let fake = Fake::default();
    let mut channel = self::channel();
    let long_body = (0..12)
        .map(|i| format!("Line {i}: {}", "alpha ".repeat(10)))
        .collect::<Vec<_>>()
        .join("\n");
    let detail = json!({
        "messages": [
            {"status": "completed", "reply": long_body}
        ]
    });

    // Deliver to two channels bound to the same chat_id.
    assert!(!channel.deliver_bound_chat(&fake, "500", "chat-feed", "Briefing", &json!(1), &detail));
    assert!(!channel.deliver_bound_chat(&fake, "501", "chat-feed", "Briefing", &json!(1), &detail));
    let first_pass_count = fake.posts.borrow().len();
    assert!(
        first_pass_count >= 4,
        "long reply must split into multiple chunks per bound channel"
    );
    assert!(fake.posts.borrow().iter().any(|(ch, _, _)| ch == "500"));
    assert!(fake.posts.borrow().iter().any(|(ch, _, _)| ch == "501"));

    // Simulated restart: round-trip the persisted Ledger through JSON.
    let persisted = serde_json::to_vec(&channel.ledger).unwrap();
    let restored_ledger: Ledger = serde_json::from_slice(&persisted).unwrap();
    let mut restarted = Channel {
        ledger: restored_ledger,
        ..self::channel()
    };

    // Re-running with the same chat state must not double-post.
    assert!(!restarted.deliver_bound_chat(&fake, "500", "chat-feed", "Briefing", &json!(1), &detail));
    assert!(!restarted.deliver_bound_chat(&fake, "501", "chat-feed", "Briefing", &json!(1), &detail));
    assert_eq!(fake.posts.borrow().len(), first_pass_count);

    // A new finished reply delivers only the new reply, not the previous one.
    let updated = json!({
        "messages": [
            {"status": "completed", "reply": long_body},
            {"status": "completed", "reply": "Second briefing update."}
        ]
    });
    assert!(!restarted.deliver_bound_chat(&fake, "500", "chat-feed", "Briefing", &json!(2), &updated));
    assert_eq!(fake.posts.borrow().len(), first_pass_count + 1);
    assert!(
        fake.posts
            .borrow()
            .last()
            .unwrap()
            .1
            .contains("Second briefing update.")
    );
}

#[test]
fn bound_chat_delivery_holds_cursor_on_retry_and_recovers_cleanly() {
    let fake = Fake::default();
    let mut channel = self::channel();
    let detail = json!({
        "messages": [
            {"status": "completed", "reply": "First update"}
        ]
    });
    *fake.failing.borrow_mut() = Some(Posted::Retry);
    assert!(channel.deliver_bound_chat(&fake, "700", "chat-bot", "Bot", &json!(3), &detail));
    assert_eq!(channel.ledger.bound_cursor("700", "chat-bot").unwrap().delivered, 0);
    assert!(fake.posts.borrow().is_empty());

    *fake.failing.borrow_mut() = None;
    assert!(!channel.deliver_bound_chat(&fake, "700", "chat-bot", "Bot", &json!(3), &detail));
    assert_eq!(channel.ledger.bound_cursor("700", "chat-bot").unwrap().delivered, 1);
    assert_eq!(fake.posts.borrow().len(), 1);
}

#[test]
fn send_bound_chat_refuses_commands_for_non_operators_and_never_touches_active_dms() {
    let mut channel = self::channel();
    let settings = Settings::default();
    for bad in ["!delete c-1", "!resume c-1", "/cancel", "/answer q-1 1"] {
        let reply = channel.send_bound_chat(&settings, "chat-team", bad, false);
        assert!(
            reply.contains("restricted to node operators"),
            "unexpected reply for {bad}: {reply}"
        );
    }
    assert!(channel.ledger.active.is_empty());
}

#[test]
fn drain_outbound_delivers_bound_posts_retries_transient_errors_and_drops_unbound() {
    let dir = std::env::temp_dir().join(format!(
        "control-client-drain-outbound-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let mut settings = Settings::default();
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "100".into(),
            mode: BindingMode::PostOnly,
            chat_id: None,
            label: Some("#feed".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();

    control_protocol::channel::enqueue_outbound_in(
        &dir,
        &OutboundPost {
            id: "post-1".into(),
            channel_id: "100".into(),
            message: "Hello #feed!".into(),
            chat_id: Some("chat-hn".into()),
            team_root: Some("chat-hn".into()),
            created_at: 100,
        },
    )
    .unwrap();
    control_protocol::channel::enqueue_outbound_in(
        &dir,
        &OutboundPost {
            id: "post-2".into(),
            channel_id: "999".into(),
            message: "Unbound channel must never send".into(),
            chat_id: Some("chat-hn".into()),
            team_root: Some("chat-hn".into()),
            created_at: 101,
        },
    )
    .unwrap();

    let fake = Fake::default();
    let channel = self::channel();

    // Transient failure retains the bound post for retry while still dropping unbound ones.
    *fake.failing.borrow_mut() = Some(Posted::Retry);
    channel.drain_outbound_in(&dir, &fake, &settings);
    assert!(dir.join("post-1.json").exists(), "retry keeps bound post");
    assert!(!dir.join("post-2.json").exists(), "unbound post dropped fail-closed");
    assert!(fake.posts.borrow().is_empty());

    // Once transport recovers, bound post delivers and is removed.
    *fake.failing.borrow_mut() = None;
    channel.drain_outbound_in(&dir, &fake, &settings);
    assert!(!dir.join("post-1.json").exists(), "delivered post removed");
    assert_eq!(fake.posts.borrow().len(), 1);
    assert_eq!(fake.posts.borrow()[0].0, "100");
    assert_eq!(fake.posts.borrow()[0].1, "Hello #feed!\n");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn drain_outbound_revalidates_binding_chat_scope_after_rebind() {
    let dir = std::env::temp_dir().join(format!(
        "control-client-rebind-scope-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    // Enqueued while channel 200 was bound to chat-A (and channel 201 was broadcast None).
    control_protocol::channel::enqueue_outbound_in(
        &dir,
        &OutboundPost {
            id: "post-stale-a".into(),
            channel_id: "200".into(),
            message: "Stale message from chat-A".into(),
            chat_id: Some("chat-A".into()),
            team_root: Some("chat-A".into()),
            created_at: 100,
        },
    )
    .unwrap();
    control_protocol::channel::enqueue_outbound_in(
        &dir,
        &OutboundPost {
            id: "post-stale-broadcast".into(),
            channel_id: "201".into(),
            message: "Broadcast post from chat-A before channel pinned to chat-B".into(),
            chat_id: Some("chat-A".into()),
            team_root: Some("chat-A".into()),
            created_at: 101,
        },
    )
    .unwrap();
    // A child of chat-B remains authorized after channel 200 is bound to chat-B.
    control_protocol::channel::enqueue_outbound_in(
        &dir,
        &OutboundPost {
            id: "post-valid-b-child".into(),
            channel_id: "200".into(),
            message: "Authorized message from child of chat-B".into(),
            chat_id: Some("child-B1".into()),
            team_root: Some("chat-B".into()),
            created_at: 102,
        },
    )
    .unwrap();

    // Operator rebinds channel 200 from chat-A -> chat-B, and pins 201 from None -> chat-B.
    let mut settings = Settings::default();
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "200".into(),
            mode: BindingMode::MentionOnly,
            chat_id: Some("chat-B".into()),
            label: Some("#team-b".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();
    settings
        .upsert_binding(ChannelBinding {
            channel_id: "201".into(),
            mode: BindingMode::PostOnly,
            chat_id: Some("chat-B".into()),
            label: Some("#feed-b".into()),
            allowed_senders: Vec::new(),
        })
        .unwrap();

    let fake = Fake::default();
    let channel = self::channel();
    channel.drain_outbound_in(&dir, &fake, &settings);

    // Both stale posts from chat-A were discarded fail-closed; only chat-B's child delivered.
    assert!(!dir.join("post-stale-a.json").exists());
    assert!(!dir.join("post-stale-broadcast.json").exists());
    assert!(!dir.join("post-valid-b-child.json").exists());
    assert_eq!(fake.posts.borrow().len(), 1);
    assert_eq!(fake.posts.borrow()[0].0, "200");
    assert_eq!(fake.posts.borrow()[0].1, "Authorized message from child of chat-B\n");

    let _ = std::fs::remove_dir_all(&dir);
}
