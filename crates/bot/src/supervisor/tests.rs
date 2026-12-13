use super::*;

/// Test messages: posts that fold, counters that add, exits kept apart.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
enum Msg {
    Post,
    Lines(u64),
    Exit(Option<i32>),
    Kind(String),
    Direct,
    Quiet,
}
impl Info for Msg {
    fn urgent(&self) -> bool {
        matches!(self, Self::Exit(_))
    }
    fn direct(&self) -> bool {
        matches!(self, Self::Direct)
    }
    fn deferred(&self) -> bool {
        matches!(self, Self::Quiet)
    }
    fn merge(&mut self, newer: &Self) -> bool {
        match (self, newer) {
            (Msg::Post, Msg::Post) => true,
            (Msg::Lines(held), Msg::Lines(more)) => {
                *held = held.saturating_add(*more);
                true
            }
            (Msg::Exit(held), Msg::Exit(code)) => {
                *held = *code;
                true
            }
            (Msg::Kind(held), Msg::Kind(kind)) => held == kind,
            (Msg::Direct, Msg::Direct) => true,
            (Msg::Quiet, Msg::Quiet) => true,
            _ => false,
        }
    }
}
type S = Supervisor<Msg>;
type R = Reason<Msg>;

#[test]
fn priority_orders_wakes_and_preserves_bot_id_order_within_each_priority() {
    let mut s = S::default();
    for (name, priority) in [
        ("z-immediate", Priority::Immediate),
        ("a-background", Priority::Opportunistic),
        ("b-normal", Priority::Normal),
        ("a-normal", Priority::Normal),
        ("a-immediate", Priority::Immediate),
        ("z-background", Priority::Opportunistic),
    ] {
        define(&mut s, name, vec![room("general")], budget(0, 60_000, 10), 0);
        s.bots.get_mut(&bot(name)).unwrap().definition.priority = priority;
    }
    assert!(Priority::Immediate > Priority::Normal);
    assert!(Priority::Normal > Priority::Opportunistic);
    let planned = s.step(message(None, 1), Now(1));
    let names: Vec<_> = turns(&planned).iter().map(|(name, _, _)| *name).collect();
    assert_eq!(
        names,
        [
            "a-immediate",
            "z-immediate",
            "a-normal",
            "b-normal",
            "a-background",
            "z-background"
        ]
    );
}

#[test]
fn immediate_work_can_preempt_only_the_newest_outstanding_opportunistic_turn() {
    let mut s = S::default();
    assert_eq!(s.preemptible_turn(Priority::Immediate), None);
    for name in ["a-old", "z-new", "normal", "immediate"] {
        define(&mut s, name, vec![room("general")], budget(0, 60_000, 10), 0);
    }
    for name in ["a-old", "z-new"] {
        s.bots.get_mut(&bot(name)).unwrap().definition.priority = Priority::Opportunistic;
    }
    s.bots.get_mut(&bot("immediate")).unwrap().definition.priority = Priority::Immediate;
    assert_eq!(
        s.preemptible_turn(Priority::Immediate),
        None,
        "idle bots are not candidates"
    );
    s.step(message(None, 1), Now(1));
    let newest = s.bots[&bot("z-new")].turn.as_ref().unwrap().0;
    let older = s.bots[&bot("a-old")].turn.as_ref().unwrap().0;
    assert_eq!(s.preemptible_turn(Priority::Normal), None);
    assert_eq!(s.preemptible_turn(Priority::Opportunistic), None);
    assert_eq!(s.preemptible_turn(Priority::Immediate), Some((&bot("z-new"), &newest)));
    s.step(done("z-new", newest), Now(2));
    assert_eq!(s.preemptible_turn(Priority::Immediate), Some((&bot("a-old"), &older)));
    s.step(done("a-old", older), Now(3));
    assert_eq!(
        s.preemptible_turn(Priority::Immediate),
        None,
        "normal and immediate turns remain"
    );
    // A later start wins even when its BotId sorts first.
    let later = turns(&s.step(Event::Continue(bot("a-old")), Now(4)))[0].1;
    s.step(Event::Continue(bot("z-new")), Now(5));
    assert_eq!(s.preemptible_turn(Priority::Immediate).unwrap().0, &bot("z-new"));
    s.step(done("a-old", later), Now(6));
    let latest = turns(&s.step(Event::Continue(bot("a-old")), Now(7)))[0].1;
    assert_eq!(s.preemptible_turn(Priority::Immediate), Some((&bot("a-old"), &latest)));
}

#[test]
fn surface_threshold_gates_confidence_and_validates_the_percentage_range() {
    let mut s = S::default();
    assert!(!s.should_surface(&bot("missing"), 100));
    define(&mut s, "agent", vec![room("general")], budget(0, 60_000, 10), 0);
    assert!(s.should_surface(&bot("agent"), 0));
    let mut definition = s.bots[&bot("agent")].definition.clone();
    definition.surface_threshold = 75;
    s.step(Event::Define(definition.clone()), Now(1));
    assert!(!s.should_surface(&bot("agent"), 74));
    assert!(s.should_surface(&bot("agent"), 75));
    assert!(s.should_surface(&bot("agent"), 100));
    definition.surface_threshold = 100;
    assert!(definition.validate().is_ok());
    definition.surface_threshold = 101;
    assert!(definition.validate().is_err());
    definition.surface_threshold = u8::MAX;
    assert!(definition.validate().is_err());
}

#[cfg(feature = "serde")]
#[test]
fn legacy_definition_json_defaults_new_fields_and_keeps_default_serialization() {
    let legacy = serde_json::json!({
        "bot": "agent",
        "chat": "chat-agent",
        "sources": [{"Timer": {"every_ms": 100}}],
        "budget": {"cooldown_ms": 0, "window_ms": 60000, "turns_per_window": 10},
        "restart": "permanent"
    });
    let mut definition: Definition = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(definition.priority, Priority::Normal);
    assert_eq!(definition.surface_threshold, 0);
    assert_eq!(serde_json::to_value(&definition).unwrap(), legacy);
    for (priority, name) in [
        (Priority::Immediate, "immediate"),
        (Priority::Normal, "normal"),
        (Priority::Opportunistic, "opportunistic"),
    ] {
        assert_eq!(serde_json::to_value(priority).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<Priority>(serde_json::json!(name)).unwrap(),
            priority
        );
    }
    definition.priority = Priority::Opportunistic;
    definition.surface_threshold = 80;
    let encoded = serde_json::to_value(&definition).unwrap();
    assert_eq!(encoded["priority"], "opportunistic");
    assert_eq!(encoded["surface_threshold"], 80);
    assert_eq!(serde_json::from_value::<Definition>(encoded).unwrap(), definition);
}

fn bot(name: &str) -> BotId {
    BotId(name.into())
}
fn budget(cooldown_ms: u64, window_ms: u64, turns_per_window: u32) -> Budget {
    Budget {
        cooldown_ms,
        window_ms,
        turns_per_window,
    }
}
fn define(s: &mut S, name: &str, sources: Vec<Source>, budget: Budget, now: u64) {
    let definition = Definition {
        bot: bot(name),
        chat: ChatId(format!("chat-{name}")),
        sources,
        budget,
        restart: Restart::Permanent,
        defer_ms: None,
        priority: Default::default(),
        surface_threshold: 0,
    };
    assert!(s.step(Event::Define(definition), Now(now)).is_empty());
}
fn topic(kind: &str, name: &str) -> Topic {
    Topic::new(kind, name)
}
fn room(name: &str) -> Source {
    Source::Topic(topic("room", name))
}
fn message(from: Option<&str>, cursor: u64) -> Event<Msg> {
    Event::Info {
        topic: topic("room", "general"),
        cursor,
        from: from.map(|name| ChatId(format!("chat-{name}"))),
        info: Msg::Post,
    }
}
fn posted(through: u64) -> R {
    Reason::Info {
        topic: topic("room", "general"),
        through,
        info: Msg::Post,
    }
}
fn turns(planned: &[Planned<BotId, Effect<Msg>>]) -> Vec<(&str, TurnId, &[R])> {
    planned
        .iter()
        .filter_map(|p| match &p.effect {
            Effect::RequestTurn { bot, turn, reasons, .. } => Some((bot.0.as_str(), *turn, reasons.as_slice())),
            _ => None,
        })
        .collect()
}
fn done(name: &str, turn: TurnId) -> Event<Msg> {
    Event::TurnCompleted { bot: bot(name), turn }
}

#[test]
fn messages_request_turns_coalesce_and_ignore_own_posts_and_replays() {
    let mut s = S::default();
    define(&mut s, "alice", vec![room("general")], budget(0, 60_000, 10), 0);
    define(&mut s, "cass", vec![room("general")], budget(0, 60_000, 10), 0);
    let first = s.step(message(Some("alice"), 1), Now(10));
    let [(name, cass_turn, reasons)] = turns(&first)[..] else {
        panic!("one turn")
    };
    assert_eq!((name, reasons), ("cass", &[posted(1)][..]));
    assert_eq!(first[0].durability, Durability::Intent);
    assert!(matches!(&first[0].effect, Effect::RequestTurn { chat, .. } if chat.0 == "chat-cass"));
    assert_eq!(s.status(&bot("cass")), Some(Status::WaitingTurn));
    let alice = turns(&s.step(message(None, 2), Now(20)))[0].1;
    assert!(s.step(message(None, 3), Now(30)).is_empty(), "both bots are mid-turn");
    assert!(s.step(message(None, 3), Now(31)).is_empty(), "replayed cursor");
    assert!(s.step(message(None, 4), Now(40)).is_empty());
    let resumed = s.step(done("cass", cass_turn), Now(50));
    assert_eq!(turns(&resumed)[0].2, [posted(4)]);
    assert!(
        s.step(message(None, 2), Now(60)).is_empty(),
        "an older cursor is a replay"
    );
    assert!(s.eligible(&bot("alice"), &alice));
    assert_eq!(s.outstanding().count(), 2);
}
#[test]
fn active_turns_are_not_restarted_by_callbacks_or_clock_ticks() {
    let mut s = S::default();
    define(&mut s, "agent", vec![room("general")], budget(0, 3_600_000, 60), 0);
    let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
    for cursor in 2..100 {
        assert!(turns(&s.step(message(None, cursor), Now(cursor * 10_000))).is_empty());
        assert!(turns(&s.step(Event::Tick, Now(cursor * 10_000))).is_empty());
        assert!(s.eligible(&bot("agent"), &active));
    }
    s.step(
        Event::Processed {
            bot: bot("agent"),
            topic: topic("room", "general"),
            through: 99,
        },
        Now(1_000_000),
    );
    s.step(Event::Continue(bot("agent")), Now(1_000_001));
    let successor = s.step(done("agent", active), Now(1_000_002));
    assert_eq!(turns(&successor).len(), 1);
    assert_eq!(
        turns(&successor)[0].2,
        [Reason::Continue],
        "processed callbacks do not create another wake"
    );
}
#[test]
fn idle_waits_coalesce_noise_and_resume_on_relevant_events_or_recheck() {
    let mut s = S::default();
    define(
        &mut s,
        "agent",
        vec![room("general"), room("work")],
        budget(0, 60_000, 10),
        0,
    );
    let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![topic("room", "work")],
            until: Some(10_000),
        },
        Now(2),
    );
    assert!(s.step(done("agent", active), Now(3)).is_empty());
    for cursor in 2..50 {
        assert!(
            s.step(message(None, cursor), Now(cursor * 100)).is_empty(),
            "irrelevant telemetry remains pending without model churn"
        );
    }
    assert_eq!(s.next_deadline(Now(5000)), Some(Now(10_000)));
    let relevant = s.step(
        Event::Info {
            topic: topic("room", "work"),
            cursor: 1,
            from: None,
            info: Msg::Post,
        },
        Now(5001),
    );
    let next = turns(&relevant)[0].1;
    assert_eq!(turns(&relevant).len(), 1);
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![],
            until: Some(6000),
        },
        Now(5002),
    );
    s.step(done("agent", next), Now(5003));
    assert!(s.step(Event::Tick, Now(5999)).is_empty());
    let recheck = s.step(Event::Tick, Now(6000));
    assert_eq!(turns(&recheck)[0].2, [Reason::Timer]);
}
#[test]
fn idle_waits_suspend_periodic_checks_but_preserve_deadlines_failures_and_pause() {
    for urgent in [false, true] {
        let mut s = S::default();
        define(
            &mut s,
            "agent",
            vec![room("general"), Source::Timer { every_ms: 100 }],
            budget(0, 60_000, 10),
            0,
        );
        let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
        s.step(
            Event::Wait {
                bot: bot("agent"),
                topics: vec![],
                until: Some(1000),
            },
            Now(2),
        );
        s.step(done("agent", active), Now(3));
        let wake = if urgent {
            s.step(
                Event::Info {
                    topic: topic("room", "general"),
                    cursor: 2,
                    from: None,
                    info: Msg::Exit(Some(1)),
                },
                Now(4),
            )
        } else {
            assert_eq!(s.next_deadline(Now(4)), Some(Now(1000)));
            assert!(s.step(Event::Tick, Now(100)).is_empty());
            s.step(Event::Tick, Now(1000))
        };
        let active = turns(&wake)[0].1;
        s.step(
            Event::Wait {
                bot: bot("agent"),
                topics: vec![],
                until: Some(2000),
            },
            Now(1001),
        );
        s.step(Event::Pause(bot("agent")), Now(1002));
        s.step(done("agent", active), Now(1003));
        assert!(s.step(Event::Tick, Now(3000)).is_empty());
        assert_eq!(s.status(&bot("agent")), Some(Status::Paused));
        assert_eq!(turns(&s.step(Event::Resume(bot("agent")), Now(3001))).len(), 1);
    }
}
#[test]
fn event_only_wait_sleeps_for_days_and_retains_new_events_without_preemption() {
    let mut s = S::default();
    define(
        &mut s,
        "agent",
        vec![room("general"), room("dependency"), Source::Timer { every_ms: 100 }],
        budget(0, 60_000, 10),
        0,
    );
    let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
    // A periodic check accumulated while work was active must not defeat wait.
    assert!(s.step(Event::Tick, Now(100)).is_empty());
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![topic("room", "dependency")],
            until: None,
        },
        Now(101),
    );
    assert!(s.step(done("agent", active), Now(102)).is_empty());
    #[cfg(feature = "serde")]
    let mut s: S = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    for now in [300_000, 86_400_000, 604_800_000] {
        assert!(s.step(Event::Tick, Now(now)).is_empty());
        assert_eq!(s.next_deadline(Now(now)), None);
    }
    let event = |cursor| Event::Info {
        topic: topic("room", "dependency"),
        cursor,
        from: None,
        info: Msg::Post,
    };
    let wake = s.step(event(1), Now(604_800_001));
    assert_eq!(turns(&wake).len(), 1);
    let active = turns(&wake)[0].1;
    assert!(s.step(event(2), Now(604_800_002)).is_empty());
    assert!(s.eligible(&bot("agent"), &active));
    s.step(
        Event::Processed {
            bot: bot("agent"),
            topic: topic("room", "dependency"),
            through: 1,
        },
        Now(604_800_003),
    );
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![topic("room", "dependency")],
            until: None,
        },
        Now(604_800_004),
    );
    assert_eq!(
        turns(&s.step(done("agent", active), Now(604_800_005))).len(),
        1,
        "newer unprocessed callback survives"
    );
    s.step(Event::Stop(bot("agent")), Now(604_800_006));
    assert!(s.step(Event::Tick, Now(700_000_000)).is_empty());
}
#[test]
fn runnable_continuations_coalesce_obey_budget_and_do_not_resurrect_temporary_bots() {
    let mut s = S::default();
    define(&mut s, "agent", vec![room("general")], budget(0, 60_000, 2), 0);
    let first = turns(&s.step(message(None, 1), Now(1)))[0].1;
    assert!(s.step(Event::Continue(bot("agent")), Now(2)).is_empty());
    assert!(s.step(Event::Continue(bot("agent")), Now(3)).is_empty());
    s.step(message(None, 2), Now(4));
    let next = s.step(done("agent", first), Now(5));
    assert_eq!(turns(&next).len(), 1);
    assert_eq!(turns(&next)[0].2, [Reason::Continue, posted(2)]);
    let second = turns(&next)[0].1;
    s.step(Event::Continue(bot("agent")), Now(6));
    assert!(
        turns(&s.step(done("agent", second), Now(7))).is_empty(),
        "continuations cannot bypass the two-turn budget"
    );
    assert_eq!(turns(&s.step(Event::Tick, Now(60_001))).len(), 1);
    s.step(Event::Stop(bot("agent")), Now(60_002));
    assert!(turns(&s.step(Event::Continue(bot("agent")), Now(60_003))).is_empty());

    let mut once = S::default();
    once.step(
        Event::Define(Definition {
            bot: bot("once"),
            chat: ChatId("once-chat".into()),
            sources: vec![room("general")],
            budget: budget(0, 60_000, 10),
            restart: Restart::Temporary,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        }),
        Now(0),
    );
    let first = turns(&once.step(message(None, 1), Now(1)))[0].1;
    once.step(Event::Continue(bot("once")), Now(2));
    assert!(once.step(done("once", first), Now(3)).is_empty());
    assert_eq!(
        once.status(&bot("once")),
        None,
        "temporary callbacks still need explicit rearm"
    );
}
#[test]
fn published_processing_can_precede_supervisor_ingestion_without_replaying_it() {
    let mut s = S::default();
    define(&mut s, "agent", vec![room("general")], budget(0, 60_000, 10), 0);
    s.step(
        Event::Processed {
            bot: bot("agent"),
            topic: topic("room", "general"),
            through: 8,
        },
        Now(1),
    );
    for cursor in 1..=8 {
        assert!(s.step(message(None, cursor), Now(cursor + 1)).is_empty());
    }
    assert_eq!(turns(&s.step(message(None, 9), Now(10)))[0].2, [posted(9)]);
}
#[test]
fn committed_processing_retires_only_matching_pending_watermarks() {
    for (newest, expect_next) in [(2, false), (3, true)] {
        let mut s = S::default();
        define(&mut s, "agent", vec![room("general")], budget(0, 60_000, 10), 0);
        let first = turns(&s.step(message(None, 1), Now(1)))[0].1;
        s.step(message(None, 2), Now(2));
        if newest == 3 {
            s.step(message(None, 3), Now(3));
        }
        s.step(
            Event::Processed {
                bot: bot("agent"),
                topic: topic("room", "general"),
                through: 2,
            },
            Now(4),
        );
        let next = s.step(done("agent", first), Now(5));
        assert_eq!(
            !turns(&next).is_empty(),
            expect_next,
            "newer events survive a racing acknowledgement"
        );
        if expect_next {
            assert_eq!(turns(&next)[0].2, [posted(3)]);
        }
    }
}

#[test]
fn temporary_bots_end_after_their_first_turn_and_redefinition_can_make_them_permanent() {
    let mut s = S::default();
    let once = Definition {
        bot: bot("once"),
        chat: ChatId("chat-once".into()),
        sources: vec![room("general")],
        budget: budget(0, 60_000, 1),
        restart: Restart::Temporary,
        defer_ms: None,
        priority: Default::default(),
        surface_threshold: 0,
    };
    assert!(s.step(Event::Define(once.clone()), Now(0)).is_empty());
    let turn = turns(&s.step(message(None, 1), Now(1)))[0].1;
    assert!(s.step(message(None, 2), Now(2)).is_empty());
    assert!(
        s.step(done("once", turn), Now(3)).is_empty(),
        "pending messages after the wake are not a second turn"
    );
    assert_eq!(s.status(&bot("once")), None);
    s.step(Event::Define(once.clone()), Now(4));
    s.step(
        Event::Define(Definition {
            restart: Restart::Permanent,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
            ..once
        }),
        Now(5),
    );
    let turn = turns(&s.step(message(None, 3), Now(6)))[0].1;
    s.step(done("once", turn), Now(7));
    assert_eq!(s.status(&bot("once")), Some(Status::Ready));
}

#[test]
fn stale_or_duplicate_completions_never_release_a_newer_turn() {
    let mut s = S::default();
    define(&mut s, "bot", vec![room("general")], budget(0, 60_000, 10), 0);
    let first = turns(&s.step(message(None, 1), Now(1)))[0].1;
    assert!(s.step(message(None, 2), Now(2)).is_empty());
    let second = turns(&s.step(done("bot", first), Now(3)))[0].1;
    assert_ne!(first, second);
    assert!(s.step(message(None, 3), Now(4)).is_empty());
    assert!(
        s.step(done("bot", first), Now(5)).is_empty(),
        "a duplicate completion is stale"
    );
    assert_eq!(s.status(&bot("bot")), Some(Status::WaitingTurn));
    assert!(!s.eligible(&bot("bot"), &first) && s.eligible(&bot("bot"), &second));
    assert_eq!(turns(&s.step(done("bot", second), Now(6))).len(), 1);
}

#[test]
fn explicit_rearm_keeps_exactly_one_next_callback_and_stop_still_wins() {
    let mut s = S::default();
    let once = Definition {
        bot: bot("once"),
        chat: ChatId("chat-once".into()),
        sources: vec![room("general")],
        budget: budget(0, 60_000, 1),
        restart: Restart::Temporary,
        defer_ms: None,
        priority: Default::default(),
        surface_threshold: 0,
    };
    s.step(Event::Define(once.clone()), Now(0));
    let first = turns(&s.step(message(None, 1), Now(1)))[0].1;
    assert!(s.retains(&Topic::new("room", "general")));
    s.step(Event::Rearm(bot("once")), Now(2));
    s.step(Event::Rearm(bot("once")), Now(2));
    assert!(s.step(message(None, 2), Now(3)).is_empty());
    let effects = s.step(done("once", first), Now(4));
    let next = turns(&effects);
    assert_eq!(next.len(), 1, "an explicit request survives the previous callback");
    assert!(s.step(done("once", next[0].1), Now(5)).is_empty());
    assert_eq!(s.status(&bot("once")), None);
    assert!(!s.retains(&Topic::new("room", "general")));

    s.step(Event::Define(once), Now(6));
    let turn = turns(&s.step(message(None, 3), Now(7)))[0].1;
    s.step(Event::Rearm(bot("once")), Now(8));
    s.step(Event::Stop(bot("once")), Now(9));
    s.step(done("once", turn), Now(10));
    assert_eq!(s.status(&bot("once")), None);
}

#[test]
fn a_paused_temporary_callback_keeps_its_mailbox_until_explicit_resume() {
    let mut s = S::default();
    s.step(
        Event::Define(Definition {
            bot: bot("once"),
            chat: ChatId("chat-once".into()),
            sources: vec![room("general")],
            budget: budget(0, 60_000, 1),
            restart: Restart::Temporary,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        }),
        Now(0),
    );
    let first = turns(&s.step(message(None, 1), Now(1)))[0].1;
    s.step(Event::Pause(bot("once")), Now(2));
    s.step(message(None, 2), Now(3));
    assert!(s.step(done("once", first), Now(4)).is_empty());
    assert_eq!(s.status(&bot("once")), Some(Status::Paused));
    assert_eq!(turns(&s.step(Event::Resume(bot("once")), Now(5))).len(), 1);
}

#[test]
fn budgets_bound_turns_survive_redefinition_and_report_exhaustion_once() {
    let mut s = S::default();
    define(&mut s, "bot", vec![room("general")], budget(1_000, 10_000, 2), 0);
    let t1 = turns(&s.step(message(None, 1), Now(0)))[0].1;
    s.step(done("bot", t1), Now(100));
    assert!(s.step(message(None, 2), Now(200)).is_empty(), "cooldown");
    assert_eq!(s.next_deadline(Now(200)), Some(Now(1_000)));
    let t2 = turns(&s.step(Event::Tick, Now(1_000)))[0].1;
    s.step(done("bot", t2), Now(1_100));
    define(&mut s, "bot", vec![room("general")], budget(1_000, 10_000, 2), 1_200);
    let exhausted = s.step(message(None, 3), Now(2_000));
    assert!(
        matches!(
            &exhausted[..],
            [Planned {
                effect: Effect::BudgetExhausted { until: 10_000, .. },
                durability: Durability::None,
                ..
            }]
        ),
        "redefinition keeps budget accounting"
    );
    assert!(
        s.step(message(None, 4), Now(3_000)).is_empty(),
        "exhaustion is reported once per window"
    );
    assert_eq!(s.next_deadline(Now(3_000)), Some(Now(10_000)));
    assert_eq!(turns(&s.step(Event::Tick, Now(10_000)))[0].2, [posted(4)]);
}

#[test]
fn timers_wake_idle_bots_and_set_the_next_deadline() {
    let mut s = S::default();
    define(
        &mut s,
        "scout",
        vec![Source::Timer { every_ms: 5_000 }],
        budget(0, 60_000, 100),
        1_000,
    );
    assert_eq!(s.next_deadline(Now(1_000)), Some(Now(6_000)));
    for now in [1_000, 2_001, 5_999] {
        assert_eq!(s.next_runs(&bot("scout"), Now(now), 3), [6_000, 11_000, 16_000]);
    }
    assert!(s.next_runs(&bot("scout"), Now(5_999), 0).is_empty());
    assert_eq!(s.next_runs(&bot("scout"), Now(6_000), 1), [11_000]);
    assert!(s.step(Event::Tick, Now(5_999)).is_empty());
    let turn = turns(&s.step(Event::Tick, Now(6_000)))[0].1;
    assert!(
        s.step(Event::Tick, Now(11_000)).is_empty(),
        "a running turn defers the timer"
    );
    let scheduled = Reason::Scheduled(OccurrenceId {
        definition_revision: 1,
        scheduled_ms: 11_000,
    });
    assert_eq!(turns(&s.step(done("scout", turn), Now(11_500)))[0].2, [scheduled]);
    assert_eq!(s.next_deadline(Now(11_500)), Some(Now(16_000)));
}

#[test]
fn deadlines_beyond_the_clock_never_fire_or_loop() {
    let mut s = S::default();
    define(
        &mut s,
        "late",
        vec![Source::Timer { every_ms: 10 }],
        budget(0, 60_000, 10),
        u64::MAX - 5,
    );
    assert_eq!(
        s.next_deadline(Now(u64::MAX - 5)),
        None,
        "the first timer is unrepresentable"
    );
    assert!(s.step(Event::Tick, Now(u64::MAX)).is_empty());
    define(&mut s, "edge", vec![room("general")], budget(10, u64::MAX, 1), 0);
    let turn = turns(&s.step(message(None, 1), Now(u64::MAX - 1)))[0].1;
    s.step(done("edge", turn), Now(u64::MAX));
    let blocked = s.step(message(None, 2), Now(u64::MAX));
    assert!(matches!(
        &blocked[..],
        [Planned {
            effect: Effect::BudgetExhausted { until: u64::MAX, .. },
            ..
        }]
    ));
    assert!(s.step(Event::Tick, Now(u64::MAX)).is_empty());
    assert_eq!(s.next_deadline(Now(u64::MAX)), None);
}

#[test]
fn messages_reach_only_subscribers_and_overflow_names_topics_to_resync() {
    let mut s = S::default();
    let service = |name: &str| topic("service", name);
    let observed = |name: &str, cursor: u64, kind: &str| Event::Info {
        topic: service(name),
        cursor,
        from: None,
        info: Msg::Kind(kind.into()),
    };
    define(
        &mut s,
        "alice",
        vec![Source::Topic(service("svc-alice"))],
        budget(0, 60_000, 10),
        0,
    );
    let turn = turns(&s.step(observed("svc-alice", 1, "started"), Now(0)))[0].1;
    assert!(s.step(observed("svc-cass", 2, "died"), Now(1)).is_empty());
    for cursor in 2..42 {
        assert!(
            s.step(observed("svc-alice", cursor, &format!("event-{}", cursor % 20)), Now(2))
                .is_empty()
        );
    }
    assert!(s.step(observed("svc-alice", 41, "replayed"), Now(3)).is_empty());
    let woke = s.step(done("alice", turn), Now(4));
    let (second, reasons) = (turns(&woke)[0].1, turns(&woke)[0].2.to_vec());
    assert_eq!(
        reasons.len(),
        PENDING + 1,
        "the first sixteen distinct reasons plus an overflow marker"
    );
    assert_eq!(
        reasons.last(),
        Some(&Reason::Overflow {
            dropped: 8,
            topics: vec![service("svc-alice")]
        })
    );
    assert!(
        reasons[..PENDING]
            .iter()
            .all(|r| matches!(r, Reason::Info { topic, .. } if topic.name == "svc-alice"))
    );
    assert!(
        !reasons
            .iter()
            .any(|r| matches!(r, Reason::Info { info: Msg::Kind(kind), .. } if kind == "replayed"))
    );
    assert!(
        s.step(observed("svc-alice", 18, "event-18"), Now(5)).is_empty(),
        "dropped messages are acknowledged, not replayed"
    );
    assert!(s.step(done("alice", second), Now(6)).is_empty());
}

#[test]
fn application_merge_rules_decide_coalescing_per_topic() {
    let mut s = S::default();
    let watch = |name: &str| topic("watch", name);
    let info = |name: &str, cursor: u64, info: Msg| Event::Info {
        topic: watch(name),
        cursor,
        from: None,
        info,
    };
    define(
        &mut s,
        "alice",
        vec![Source::Topic(watch("w-alice"))],
        budget(0, 60_000, 10),
        0,
    );
    assert!(
        s.step(info("w-cass", 5, Msg::Lines(3)), Now(1)).is_empty(),
        "other topics are not this bot's messages"
    );
    let woke = s.step(info("w-alice", 10, Msg::Lines(2)), Now(2));
    let (_, turn, reasons) = turns(&woke)[0];
    assert_eq!(
        reasons,
        [Reason::Info {
            topic: watch("w-alice"),
            through: 10,
            info: Msg::Lines(2)
        }]
    );
    assert!(s.step(info("w-alice", 15, Msg::Lines(4)), Now(3)).is_empty());
    assert!(
        s.step(info("w-alice", 15, Msg::Lines(4)), Now(3)).is_empty(),
        "replays at or below the cursor are ignored"
    );
    assert!(s.step(info("w-alice", 20, Msg::Lines(1)), Now(4)).is_empty());
    assert!(s.step(info("w-alice", 21, Msg::Exit(Some(137))), Now(5)).is_empty());
    assert!(s.step(info("w-alice", 22, Msg::Exit(Some(0))), Now(5)).is_empty());
    let next = s.step(done("alice", turn), Now(6));
    let (_, _, reasons) = turns(&next)[0];
    assert_eq!(
        reasons,
        [
            Reason::Info {
                topic: watch("w-alice"),
                through: 20,
                info: Msg::Lines(5)
            },
            Reason::Info {
                topic: watch("w-alice"),
                through: 22,
                info: Msg::Exit(Some(0))
            },
        ],
        "lines add up; exits fold separately with the latest code"
    );
}

#[test]
fn topics_with_colons_keep_separate_cursors() {
    let mut s = S::default();
    let (left, right) = (topic("a:b", "c"), topic("a", "b:c"));
    define(
        &mut s,
        "bot",
        vec![Source::Topic(left.clone()), Source::Topic(right.clone())],
        budget(0, 60_000, 10),
        0,
    );
    let turn = turns(&s.step(
        Event::Info {
            topic: left,
            cursor: 5,
            from: None,
            info: Msg::Post,
        },
        Now(1),
    ))[0]
        .1;
    assert!(
        s.step(
            Event::Info {
                topic: right.clone(),
                cursor: 3,
                from: None,
                info: Msg::Post
            },
            Now(2)
        )
        .is_empty()
    );
    let next = s.step(done("bot", turn), Now(3));
    assert_eq!(
        turns(&next)[0].2,
        [Reason::Info {
            topic: right,
            through: 3,
            info: Msg::Post
        }]
    );
}

#[test]
fn pause_stop_and_validation_follow_the_command_contract() {
    let mut s = S::default();
    for definition in [
        Definition {
            bot: bot("x"),
            chat: ChatId("c".into()),
            sources: vec![],
            budget: budget(0, 1, 1),
            restart: Restart::Permanent,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        },
        Definition {
            bot: bot("x"),
            chat: ChatId("c".into()),
            sources: vec![room("general")],
            budget: budget(0, 0, 1),
            restart: Restart::Permanent,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        },
        Definition {
            bot: bot("x"),
            chat: ChatId("c".into()),
            sources: vec![Source::Timer { every_ms: 0 }],
            budget: budget(0, 1, 1),
            restart: Restart::Permanent,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        },
        Definition {
            bot: bot("x"),
            chat: ChatId("c".into()),
            sources: vec![room("general")],
            budget: budget(0, 1, 257),
            restart: Restart::Permanent,
            defer_ms: None,
            priority: Default::default(),
            surface_threshold: 0,
        },
    ] {
        assert!(definition.validate().is_err());
        assert!(s.step(Event::Define(definition), Now(0)).is_empty());
    }
    assert_eq!(s.definitions().count(), 0);
    define(&mut s, "bot", vec![room("general")], budget(0, 60_000, 10), 0);
    assert!(s.step(Event::Pause(bot("bot")), Now(1)).is_empty());
    assert!(s.step(message(None, 1), Now(2)).is_empty());
    assert_eq!(s.status(&bot("bot")), Some(Status::Paused));
    let turn = turns(&s.step(Event::Resume(bot("bot")), Now(3)))[0].1;
    assert!(s.step(Event::Stop(bot("bot")), Now(4)).is_empty());
    assert_eq!(
        s.status(&bot("bot")),
        Some(Status::Stopping),
        "stop waits for the running turn"
    );
    assert!(
        !s.eligible(&bot("bot"), &turn),
        "a stopping bot's turn is not re-queued"
    );
    define(&mut s, "bot", vec![room("general")], budget(0, 60_000, 10), 5);
    assert!(
        s.step(message(None, 2), Now(6)).is_empty(),
        "a stopping bot admits nothing"
    );
    assert!(s.step(done("bot", turn), Now(7)).is_empty());
    assert_eq!(s.status(&bot("bot")), None);
    assert_eq!(s.next_deadline(Now(8)), None);
}

#[cfg(feature = "serde")]
#[test]
fn restored_state_round_trips_and_definitions_outside_the_contract_never_produce_turns() {
    let mut s = S::default();
    define(&mut s, "bot", vec![room("general")], budget(0, 60_000, 10), 0);
    let turn = turns(&s.step(message(None, 1), Now(1)))[0].1;
    for i in 0..20 {
        s.step(
            Event::Info {
                topic: topic("watch", &format!("w{i}")),
                cursor: 1,
                from: None,
                info: Msg::Exit(None),
            },
            Now(2),
        );
    }
    s.step(message(None, 2), Now(2));
    let mut restored: S = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(
        turns(&restored.step(done("bot", turn), Now(3)))[0].2,
        [posted(2)],
        "only subscribed topics were admitted"
    );
    let mut snapshot = serde_json::to_value(&restored).unwrap();
    snapshot["bots"]["bot"]["definition"]["budget"]["turns_per_window"] = 1000.into();
    let mut invalid: S = serde_json::from_value(snapshot).unwrap();
    assert!(
        turns(&invalid.step(message(None, 9), Now(9))).is_empty(),
        "an invalid restored budget fails closed"
    );
    assert_eq!(invalid.next_deadline(Now(9)), None);
}

#[test]
fn outstanding_turns_keep_their_destination_stops_clear_timers_and_cursor_zero_counts() {
    let mut s = S::default();
    define(
        &mut s,
        "bot",
        vec![room("general"), Source::Timer { every_ms: 100 }],
        budget(0, 60_000, 10),
        0,
    );
    let turn = turns(&s.step(message(None, 0), Now(1)))[0].1;
    let moved = Definition {
        bot: bot("bot"),
        chat: ChatId("chat-moved".into()),
        sources: vec![room("general"), Source::Timer { every_ms: 100 }],
        budget: budget(0, 60_000, 10),
        restart: Restart::Permanent,
        defer_ms: None,
        priority: Default::default(),
        surface_threshold: 0,
    };
    assert!(s.step(Event::Define(moved), Now(2)).is_empty());
    assert_eq!(
        s.outstanding()
            .map(|(_, chat, t)| (chat.0.as_str(), *t))
            .collect::<Vec<_>>(),
        [("chat-bot", turn)],
        "recovery uses the chat the turn was requested for"
    );
    assert!(s.step(Event::Stop(bot("bot")), Now(3)).is_empty());
    assert_eq!(
        s.next_deadline(Now(500)),
        None,
        "a stopping bot leaves no timer deadline"
    );
    assert!(s.step(Event::Tick, Now(500)).is_empty());
    assert!(s.step(done("bot", turn), Now(501)).is_empty());
    assert_eq!(s.status(&bot("bot")), None);
}

#[test]
fn pause_intent_is_observable_without_discarding_an_outstanding_turn() {
    let mut s = S::default();
    define(&mut s, "bot", vec![room("general")], budget(0, 60_000, 10), 0);
    let turn = turns(&s.step(message(None, 1), Now(1)))[0].1;
    assert!(!s.paused(&bot("bot")));
    s.step(Event::Pause(bot("bot")), Now(2));
    let mut restored: S = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert!(restored.paused(&bot("bot")));
    assert_eq!(restored.status(&bot("bot")), Some(Status::WaitingTurn));
    assert!(restored.eligible(&bot("bot"), &turn));
    assert!(!restored.may_start(&bot("bot"), &turn));
    restored.step(Event::Resume(bot("bot")), Now(3));
    assert!(!restored.paused(&bot("bot")));
    assert!(restored.may_start(&bot("bot"), &turn));
}
#[test]
fn selective_waits_retain_direct_input_while_open_waits_and_early_input_release() {
    let direct = |cursor| Event::Info {
        topic: topic("conversation", "chat-agent"),
        cursor,
        from: None,
        info: Msg::Direct,
    };
    let wait = |topics: Vec<Topic>| Event::Wait {
        bot: bot("agent"),
        topics,
        until: None,
    };
    let mut s = S::default();
    define(
        &mut s,
        "agent",
        vec![room("dependency"), Source::Topic(topic("conversation", "chat-agent"))],
        budget(0, 60_000, 10),
        0,
    );
    let active = turns(&s.step(direct(1), Now(1)))[0].1;
    s.step(wait(vec![topic("room", "dependency")]), Now(2));
    s.step(done("agent", active), Now(3));
    assert!(
        s.step(direct(2), Now(4)).is_empty(),
        "unselected direct input is retained, not a wake"
    );
    let released = s.step(
        Event::Info {
            topic: topic("room", "dependency"),
            cursor: 1,
            from: None,
            info: Msg::Post,
        },
        Now(5),
    );
    let (_, active, reasons) = turns(&released)[0];
    assert_eq!(reasons.len(), 2, "retained input arrives with the release");

    // An open wait still wakes for direct input.
    s.step(wait(vec![]), Now(6));
    s.step(done("agent", active), Now(7));
    let woken = s.step(direct(3), Now(8));
    let active = turns(&woken)[0].1;

    // Input admitted during the turn releases a wait registered afterwards.
    s.step(direct(4), Now(9));
    s.step(wait(vec![]), Now(10));
    assert_eq!(turns(&s.step(done("agent", active), Now(11))).len(), 1);
}

fn quiet(cursor: u64) -> Event<Msg> {
    Event::Info {
        topic: topic("conversation", "chat-agent"),
        cursor,
        from: None,
        info: Msg::Quiet,
    }
}
fn deferring(s: &mut S, defer_ms: Option<u64>) {
    let definition = Definition {
        bot: bot("agent"),
        chat: ChatId("chat-agent".into()),
        sources: vec![room("general"), Source::Topic(topic("conversation", "chat-agent"))],
        budget: budget(0, 60_000, 10),
        restart: Restart::Permanent,
        defer_ms,
        priority: Default::default(),
        surface_threshold: 0,
    };
    assert!(s.step(Event::Define(definition), Now(0)).is_empty());
}
#[test]
fn deferred_input_rides_with_the_next_wake_and_never_starts_one_alone() {
    let mut s = S::default();
    deferring(&mut s, None);
    assert!(s.step(quiet(1), Now(1)).is_empty(), "deferred input is not a wake");
    assert!(s.step(quiet(2), Now(2)).is_empty());
    assert!(
        s.step(Event::Tick, Now(10_000_000)).is_empty(),
        "without a bound it waits for another reason"
    );
    assert_eq!(
        s.next_deadline(Now(3)),
        None,
        "a sleeping bot with only deferred input sets no deadline"
    );
    let woken = s.step(message(None, 1), Now(10_000_001));
    let (_, _, reasons) = turns(&woken)[0];
    assert_eq!(
        reasons.len(),
        2,
        "the post wakes and carries the coalesced deferred input"
    );
    assert!(reasons.iter().any(|r| matches!(
        r,
        Reason::Info {
            info: Msg::Quiet,
            through: 2,
            ..
        }
    )));
    assert!(
        !woken.iter().any(|p| matches!(p.effect, Effect::BudgetExhausted { .. })),
        "no budget notice for deferred input"
    );
}
#[test]
fn deferred_input_starts_a_turn_after_its_bound_from_the_oldest_admission() {
    let mut s = S::default();
    deferring(&mut s, Some(1_000));
    assert!(s.step(quiet(1), Now(100)).is_empty());
    assert!(
        s.step(quiet(2), Now(900)).is_empty(),
        "newer input does not restart the clock"
    );
    assert_eq!(s.next_deadline(Now(901)), Some(Now(1_100)));
    assert!(s.step(Event::Tick, Now(1_099)).is_empty());
    let due = s.step(Event::Tick, Now(1_100));
    let (_, turn, reasons) = turns(&due)[0];
    assert!(matches!(
        reasons,
        [Reason::Info {
            info: Msg::Quiet,
            through: 2,
            ..
        }]
    ));
    // The clock restarts with the next deferred input after that turn.
    s.step(done("agent", turn), Now(1_200));
    assert!(s.step(quiet(3), Now(1_300)).is_empty());
    assert_eq!(s.next_deadline(Now(1_301)), Some(Now(2_300)));
    // Processing it before the bound clears the clock.
    s.step(
        Event::Processed {
            bot: bot("agent"),
            topic: topic("conversation", "chat-agent"),
            through: 3,
        },
        Now(1_400),
    );
    assert_eq!(s.next_deadline(Now(1_401)), None);
    assert!(s.step(Event::Tick, Now(5_000)).is_empty());
}
#[test]
fn deferred_input_releases_only_waits_that_select_it_or_open_waits_past_the_bound() {
    let mut s = S::default();
    deferring(&mut s, Some(1_000));
    let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![],
            until: None,
        },
        Now(2),
    );
    s.step(done("agent", active), Now(3));
    assert!(
        s.step(quiet(1), Now(10)).is_empty(),
        "an open wait is not released by deferred input"
    );
    assert_eq!(s.next_deadline(Now(11)), Some(Now(1_010)));
    let (_, active, _) = turns(&s.step(Event::Tick, Now(1_010)))[0];
    // A selective wait on the conversation is an explicit wait for messages.
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![topic("conversation", "chat-agent")],
            until: None,
        },
        Now(1_011),
    );
    s.step(done("agent", active), Now(1_012));
    assert_eq!(turns(&s.step(quiet(2), Now(1_013))).len(), 1);
}
#[test]
fn deferral_state_survives_serialization() {
    let mut s = S::default();
    deferring(&mut s, Some(1_000));
    s.step(quiet(1), Now(100));
    let mut restored: S = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(restored.next_deadline(Now(101)), Some(Now(1_100)));
    assert_eq!(turns(&restored.step(Event::Tick, Now(1_100))).len(), 1);
}

#[test]
fn next_daily_at_computes_exact_utc_boundaries_and_day_rollover() {
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS; // exact UTC midnight
    let eight_am = day_0 + 8 * 3_600_000;
    let next_eight_am = eight_am + DAY_MS;

    // Strictly before target minute -> same day.
    assert_eq!(next_daily_at(eight_am - 1, 8 * 60), Some(eight_am));
    assert_eq!(next_daily_at(day_0, 8 * 60), Some(eight_am));
    // Exactly at target minute -> rolls over to next day.
    assert_eq!(next_daily_at(eight_am, 8 * 60), Some(next_eight_am));
    // After target minute -> next day.
    assert_eq!(next_daily_at(eight_am + 1, 8 * 60), Some(next_eight_am));
    assert_eq!(next_daily_at(day_0 + DAY_MS - 1, 8 * 60), Some(next_eight_am));

    // Midnight (00:00) and 23:59 boundaries.
    assert_eq!(next_daily_at(day_0, 0), Some(day_0 + DAY_MS));
    assert_eq!(next_daily_at(day_0 - 1, 0), Some(day_0));
    assert_eq!(
        next_daily_at(day_0 + 1_439 * 60_000 - 1, 1_439),
        Some(day_0 + 1_439 * 60_000)
    );
    assert_eq!(
        next_daily_at(day_0 + 1_439 * 60_000, 1_439),
        Some(day_0 + DAY_MS + 1_439 * 60_000)
    );

    // Invalid minutes and u64::MAX overflow return None without panicking.
    assert_eq!(next_daily_at(day_0, 1_440), None);
    assert_eq!(next_daily_at(day_0, u16::MAX), None);
    assert_eq!(next_daily_at(u64::MAX, 0), None);
    assert_eq!(next_daily_at(u64::MAX, 1_439), None);
}

#[test]
fn daily_at_wakes_on_wall_clock_without_drift_and_defers_behind_active_turn() {
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    let wake_utc = 21 * 60; // 21:00 UTC (e.g. 08:00 +11:00)
    let first_due = day_0 + u64::from(wake_utc) * 60_000;
    let second_due = first_due + DAY_MS;
    let third_due = second_due + DAY_MS;

    let mut s = S::default();
    define(
        &mut s,
        "daily",
        vec![Source::DailyAt {
            minute_of_day_utc: wake_utc,
        }],
        budget(1_000, 60_000, 10),
        day_0 + 14 * 3_600_000, // 14:00 UTC
    );
    assert_eq!(s.status(&bot("daily")), Some(Status::Ready));
    assert_eq!(s.timer_deadline(&bot("daily")), Some(first_due));
    assert_eq!(s.next_deadline(Now(day_0 + 14 * 3_600_000)), Some(Now(first_due)));

    // 1 ms before due: still sleeping.
    assert!(s.step(Event::Tick, Now(first_due - 1)).is_empty());
    assert_eq!(s.timer_deadline(&bot("daily")), Some(first_due));

    // Exact wall-clock wake: fires a scheduled occurrence and arms tomorrow's exact wall-clock minute.
    let fired = s.step(Event::Tick, Now(first_due));
    let (_, turn1, reasons) = turns(&fired)[0];
    let scheduled = |scheduled_ms| {
        R::Scheduled(OccurrenceId {
            definition_revision: 1,
            scheduled_ms,
        })
    };
    assert_eq!(reasons, &[scheduled(first_due)]);
    assert_eq!(s.status(&bot("daily")), Some(Status::WaitingTurn));
    assert_eq!(s.timer_deadline(&bot("daily")), Some(second_due));

    // Even if the turn finishes 5 minutes late, tomorrow's wake stays pinned to 21:00 UTC.
    assert!(s.step(done("daily", turn1), Now(first_due + 300_000)).is_empty());
    assert_eq!(s.status(&bot("daily")), Some(Status::Ready));
    assert_eq!(s.timer_deadline(&bot("daily")), Some(second_due));

    // Active turn running across day 2's wall-clock minute defers the daily wake until completion.
    let active = turns(&s.step(Event::Continue(bot("daily")), Now(second_due - 5_000)))[0].1;
    assert_eq!(s.status(&bot("daily")), Some(Status::WaitingTurn));
    assert!(
        s.step(Event::Tick, Now(second_due)).is_empty(),
        "daily wake must wait for active turn"
    );
    assert_eq!(s.pending_count(&bot("daily")), 1);
    assert_eq!(s.timer_deadline(&bot("daily")), Some(third_due));

    // Completing the active turn after cooldown dispatches the deferred daily turn.
    let resumed = s.step(done("daily", active), Now(second_due + 2_000));
    let (_, turn3, reasons3) = turns(&resumed)[0];
    assert_eq!(reasons3, &[scheduled(second_due)]);
    assert_eq!(s.timer_deadline(&bot("daily")), Some(third_due));
    s.step(done("daily", turn3), Now(second_due + 10_000));
    assert_eq!(s.next_deadline(Now(second_due + 10_000)), Some(Now(third_due)));
}

#[test]
fn daily_at_validation_rejects_out_of_range_minute_and_redefine_tracks_schedule_changes() {
    let invalid = Definition {
        bot: bot("bad"),
        chat: ChatId("chat-bad".into()),
        sources: vec![Source::DailyAt {
            minute_of_day_utc: 1_440,
        }],
        budget: budget(0, 60_000, 1),
        restart: Restart::Permanent,
        defer_ms: None,
        priority: Priority::Normal,
        surface_threshold: 0,
    };
    assert!(invalid.validate().is_err());

    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    let mut s = S::default();
    assert!(s.step(Event::Define(invalid), Now(day_0)).is_empty());
    assert_eq!(s.status(&bot("bad")), None);

    let mut def = Definition {
        bot: bot("daily"),
        chat: ChatId("chat-daily".into()),
        sources: vec![Source::DailyAt { minute_of_day_utc: 480 }],
        budget: budget(0, 60_000, 1),
        restart: Restart::Permanent,
        defer_ms: None,
        priority: Priority::Normal,
        surface_threshold: 0,
    };
    s.step(Event::Define(def.clone()), Now(day_0 + 60_000));
    let due_0800 = day_0 + 480 * 60_000;
    assert_eq!(s.timer_deadline(&bot("daily")), Some(due_0800));

    // Unrelated redefine (priority) preserves timer_due.
    def.priority = Priority::Immediate;
    s.step(Event::Define(def.clone()), Now(day_0 + 120_000));
    assert_eq!(s.timer_deadline(&bot("daily")), Some(due_0800));

    // Changing DailyAt updates timer_due immediately.
    def.sources = vec![Source::DailyAt { minute_of_day_utc: 540 }];
    s.step(Event::Define(def), Now(day_0 + 120_000));
    assert_eq!(s.timer_deadline(&bot("daily")), Some(day_0 + 540 * 60_000));
}

#[cfg(feature = "serde")]
#[test]
fn daily_at_serde_roundtrip_preserves_legacy_timer_and_topic_compatibility() {
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    let mut s = S::default();
    define(
        &mut s,
        "daily",
        vec![Source::DailyAt {
            minute_of_day_utc: 1_260,
        }],
        budget(0, 60_000, 5),
        day_0,
    );
    let bytes = serde_json::to_vec(&s).unwrap();
    let mut restored: S = serde_json::from_slice(&bytes).unwrap();
    let due = day_0 + 1_260 * 60_000;
    assert_eq!(restored.timer_deadline(&bot("daily")), Some(due));
    assert_eq!(turns(&restored.step(Event::Tick, Now(due))).len(), 1);

    // Existing serialized Timer / Topic variants continue deserializing unchanged.
    let legacy_timer: Source = serde_json::from_value(serde_json::json!({"Timer": {"every_ms": 60_000}})).unwrap();
    assert_eq!(legacy_timer, Source::Timer { every_ms: 60_000 });
    let legacy_topic: Source =
        serde_json::from_value(serde_json::json!({"Topic": {"kind": "room", "name": "general"}})).unwrap();
    assert_eq!(legacy_topic, Source::Topic(Topic::new("room", "general")));
}

#[test]
fn waiting_topics_reports_active_wait_selection_until_released() {
    let mut s = S::default();
    define(
        &mut s,
        "agent",
        vec![room("general"), room("dependency")],
        budget(0, 60_000, 10),
        0,
    );
    assert_eq!(s.waiting_topics(&bot("agent")), None);
    let active = turns(&s.step(message(None, 1), Now(1)))[0].1;
    let dep = topic("room", "dependency");
    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![dep.clone()],
            until: None,
        },
        Now(2),
    );
    s.step(done("agent", active), Now(3));
    assert_eq!(s.waiting_topics(&bot("agent")), Some(std::slice::from_ref(&dep)));

    let woken = s.step(
        Event::Info {
            topic: dep,
            cursor: 1,
            from: None,
            info: Msg::Post,
        },
        Now(4),
    );
    let active = turns(&woken)[0].1;
    assert_eq!(s.waiting_topics(&bot("agent")), None);

    s.step(
        Event::Wait {
            bot: bot("agent"),
            topics: vec![],
            until: None,
        },
        Now(5),
    );
    s.step(done("agent", active), Now(6));
    assert_eq!(s.waiting_topics(&bot("agent")), Some(&[][..]));
}

#[test]
fn cron_forbid_skips_overlap_deadline_skips_stale_and_occurrence_id_prevents_duplicate_on_restart() {
    use crate::cron::{CronExpr, Timezone};

    let base = (1_700_000_000_000u64 / 3_600_000) * 3_600_000; // exact UTC hour
    let expr = CronExpr::parse("*/15 * * * *").unwrap();
    let mut s = S::default();
    define(
        &mut s,
        "cron-forbid",
        vec![Source::Cron {
            expr: expr.clone(),
            timezone: Timezone::Utc,
            concurrency: ConcurrencyPolicy::Forbid,
            starting_deadline_seconds: Some(120),
        }],
        budget(0, 3_600_000, 60),
        base,
    );
    assert_eq!(s.definition_revision(&bot("cron-forbid")), Some(1));
    let preview = s.next_runs(&bot("cron-forbid"), Now(base), 3);
    assert_eq!(preview, vec![base + 900_000, base + 1_800_000, base + 2_700_000]);

    // 1. First occurrence fires at +15m and records stable OccurrenceId.
    let first_eff = s.step(Event::Tick, Now(base + 900_000));
    let first_turns = turns(&first_eff);
    assert_eq!(first_turns.len(), 1);
    let first_turn = first_turns[0].1;
    assert_eq!(
        s.last_occurrence(&bot("cron-forbid")),
        Some(OccurrenceId {
            definition_revision: 1,
            scheduled_ms: base + 900_000,
        })
    );

    // 2. While turn 1 is still active, +30m occurrence is skipped under ConcurrencyPolicy::Forbid.
    let overlap_eff = s.step(Event::Tick, Now(base + 1_800_000));
    assert!(turns(&overlap_eff).is_empty());
    let skipped = s.skipped_occurrences(&bot("cron-forbid"));
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, SkipReason::ConcurrencyForbid);
    assert_eq!(skipped[0].scheduled_ms, base + 1_800_000);

    // Complete turn 1 -> no queued overlap turn should start.
    assert!(turns(&s.step(done("cron-forbid", first_turn), Now(base + 1_860_000))).is_empty());

    // 3. Downtime past starting_deadline_seconds (120s): +45m wakes at +45m + 180s -> MissedDeadline.
    let late_eff = s.step(Event::Tick, Now(base + 2_700_000 + 180_000));
    assert!(turns(&late_eff).is_empty());
    let skipped = s.skipped_occurrences(&bot("cron-forbid"));
    assert_eq!(skipped.last().unwrap().reason, SkipReason::MissedDeadline);

    // 4. Restart round-trip: serializing and deserializing preserves last_occurrence & definition_revision.
    let mut restored: S = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(restored.definition_revision(&bot("cron-forbid")), Some(1));
    assert_eq!(
        restored.last_occurrence(&bot("cron-forbid")),
        Some(OccurrenceId {
            definition_revision: 1,
            scheduled_ms: base + 900_000,
        })
    );
    // Next occurrence (+60m) fires cleanly after restore.
    let after_restore = restored.step(Event::Tick, Now(base + 3_600_000));
    assert_eq!(turns(&after_restore).len(), 1);
}

#[test]
fn cron_allow_queues_single_followup_without_interrupting_progressing_turn() {
    use crate::cron::{CronExpr, Timezone};

    let base = (1_700_000_000_000u64 / 3_600_000) * 3_600_000;
    let expr = CronExpr::parse("*/15 * * * *").unwrap();
    let mut s = S::default();
    define(
        &mut s,
        "cron-allow",
        vec![Source::Cron {
            expr,
            timezone: Timezone::Utc,
            concurrency: ConcurrencyPolicy::Allow,
            starting_deadline_seconds: None,
        }],
        budget(0, 3_600_000, 60),
        base,
    );

    let first_turn = turns(&s.step(Event::Tick, Now(base + 900_000)))[0].1;
    // Tick at +30m while first turn is running: does NOT restart progressing attempt, queues follow-up.
    assert!(turns(&s.step(Event::Tick, Now(base + 1_800_000))).is_empty());
    assert!(s.skipped_occurrences(&bot("cron-allow")).is_empty());
    // Completing first turn immediately dispatches the queued follow-up occurrence.
    let followup_eff = s.step(done("cron-allow", first_turn), Now(base + 1_860_000));
    assert_eq!(turns(&followup_eff).len(), 1);
}

#[test]
fn cron_allow_drops_queued_occurrence_if_deadline_expires_before_dispatch() {
    use crate::cron::{CronExpr, Timezone};

    let base = (1_700_000_000_000u64 / 3_600_000) * 3_600_000;
    let expr = CronExpr::parse("*/15 * * * *").unwrap();
    let mut s = S::default();
    define(
        &mut s,
        "cron-allow-dl",
        vec![Source::Cron {
            expr,
            timezone: Timezone::Utc,
            concurrency: ConcurrencyPolicy::Allow,
            starting_deadline_seconds: Some(10),
        }],
        budget(0, 3_600_000, 60),
        base,
    );

    let first_turn = turns(&s.step(Event::Tick, Now(base + 900_000)))[0].1;
    // Tick at +30m while turn 1 runs -> queued with deadline = +30m + 10s.
    assert!(turns(&s.step(Event::Tick, Now(base + 1_800_000))).is_empty());
    // Turn 1 finishes 60s later (past the 10s starting deadline) -> queued occurrence must be dropped!
    let after = s.step(done("cron-allow-dl", first_turn), Now(base + 1_860_000));
    assert!(turns(&after).is_empty());
    let skipped = s.skipped_occurrences(&bot("cron-allow-dl"));
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, SkipReason::MissedDeadline);
    assert_eq!(skipped[0].scheduled_ms, base + 1_800_000);
}
