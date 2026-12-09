use super::*;

fn watch() -> Watch {
    Watch {
        id: "w-1".into(),
        name: "chat".into(),
        chat: "c".into(),
        service: "svc".into(),
        generation: 1,
        permanent: false,
        command: "tail -F log".into(),
        stopped: false,
        wake_mode: Default::default(),
        wake_policy: Default::default(),
        notification_channel: false,
        notifications: None,
        suppressed_notifications: 0,
        salience: None,
        created_by: None,
        seen: 0,
        lines: 0,
        line_seq: 0,
        wake_seq: None,
        gap: None,
        exits: Vec::new(),
        last_exit: None,
        recent: Vec::new(),
    }
}

#[test]
fn notification_pages_do_not_spend_context_on_logs_or_hide_source_loss() {
    let mut frames = (1..=1000)
        .map(|seq| {
            (
                Frame {
                    seq,
                    event: Event::Line(b"diagnostic".to_vec()),
                },
                false,
            )
        })
        .collect::<Vec<_>>();
    frames.push((
        Frame {
            seq: 1001,
            event: Event::Notification(b"task-54 completed".to_vec()),
        },
        false,
    ));
    let page = select_page(frames.clone(), 0, 1001, false, 200);
    assert_eq!((page.events.len(), page.cursor, page.gap), (1, 1001, false));
    assert!(matches!(page.events[0].0.event, Event::Notification(_)));
    let logs = select_page(frames.clone(), 0, 1001, true, 200);
    assert_eq!((logs.events.len(), logs.cursor, logs.gap), (200, 200, false));
    frames.remove(400);
    assert!(
        select_page(frames, 0, 1001, false, 200).gap,
        "a missing frame could have been a notification"
    );
    let page = select_page(
        vec![(
            Frame {
                seq: 1,
                event: Event::Notification(vec![b'x'; 4096]),
            },
            true,
        )],
        0,
        1,
        false,
        200,
    );
    assert!(page.gap, "truncated notification evidence requires resynchronisation");
}

#[test]
fn selection_survives_restart_without_moving_evidence_or_selected_cursor() {
    let mut watch = watch();
    watch.wake_policy = WakePolicy::Prefixes {
        prefixes: vec!["event:".into()],
    };
    for (seq, text) in [
        (1, "status: unchanged"),
        (2, "event: ready"),
        (3, "status: still unchanged"),
    ] {
        watch.observe(&Frame {
            seq,
            event: Event::Line(text.as_bytes().to_vec()),
        });
    }
    assert_eq!(
        (watch.seen, watch.line_seq, watch.wake_seq, watch.lines),
        (3, 3, Some(2), 1)
    );
    assert_eq!(watch.recent, ["event: ready"]);
    let mut restored: Watch = serde_json::from_slice(&serde_json::to_vec(&watch).unwrap()).unwrap();
    assert!(!restored.observe(&Frame {
        seq: 2,
        event: Event::Line(b"event: ready".to_vec())
    }));
    restored.observe(&Frame {
        seq: 4,
        event: Event::Line(b"status: unchanged".to_vec()),
    });
    restored.observe_for_test(5, Some(0));
    assert_eq!(
        (restored.lines, restored.wake_seq, restored.exits.len()),
        (1, Some(2), 1)
    );
    assert!(!restored.active());

    let mut legacy = serde_json::to_value(watch).unwrap();
    for key in ["wake_policy", "wake_seq", "gap", "created_by"] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    let mut legacy: Watch = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.wake_policy, WakePolicy::AnyLine {});
    legacy.observe_for_test(4, None);
    assert_eq!(legacy.lines, 2, "old state retains any-line behavior");
}

#[test]
fn filtering_keeps_raw_spool_and_reports_missing_evidence() {
    let dir = crate::test_support::scratch("control-watch-policy");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("w.log");
    let mut watch = watch();
    watch.wake_policy = WakePolicy::ExitOnly {};
    let input = [(1, "status: unchanged"), (2, "event: inspectable")].map(|(seq, text)| Frame {
        seq,
        event: Event::Line(text.as_bytes().to_vec()),
    });
    fs::write(&path, input.iter().flat_map(Frame::encode).collect::<Vec<_>>()).unwrap();
    for frame in &input {
        watch.observe(frame);
    }
    assert_eq!(watch.lines, 0);
    let page = read_frames(&path, 0, 1);
    assert_eq!(page[0].0, input[0]);
    assert!(!source_gap(&page, 0, watch.seen, 1), "a full page is not a gap");
    assert!(source_gap(&page, 0, watch.seen, 200), "a missing tail is a gap");
    assert_eq!(read_frames(&path, 1, 200)[0].0, input[1]);
    assert_eq!(watch.lines, 0, "reading neither selects nor acknowledges events");
    fs::remove_file(&path).unwrap();
    assert!(source_gap(&read_frames(&path, 0, 200), 0, watch.seen, 200));
    assert!(!source_gap(&[], watch.seen, watch.seen, 200));
    watch.observe(&Frame {
        seq: 5,
        event: Event::Line(b"status: silent gap".to_vec()),
    });
    assert_eq!(watch.gap, Some(Gap { after: 2, through: 4 }));
    watch.observe_for_test(6, Some(1));
    assert_eq!(
        (watch.lines, watch.exits.len()),
        (0, 1),
        "gaps and exits bypass line selection"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn observed_frames_advance_once_and_a_transient_exit_ends_the_watch() {
    let mut watch = watch();
    assert!(watch.observe(&Frame {
        seq: 1,
        event: Event::Line(b"hello".to_vec())
    }));
    assert!(
        !watch.observe(&Frame {
            seq: 1,
            event: Event::Line(b"hello".to_vec())
        }),
        "replays are ignored"
    );
    assert!(watch.observe(&Frame {
        seq: 2,
        event: Event::Line(b"bye".to_vec())
    }));
    assert!(watch.active());
    assert!(watch.observe(&Frame {
        seq: 3,
        event: Event::Exit {
            code: Some(0),
            signal: None,
            restarts: 0,
            gave_up: false
        }
    }));
    assert_eq!(
        (watch.seen, watch.lines, watch.line_seq, watch.exits.len()),
        (3, 2, 2, 1)
    );
    assert!(!watch.active(), "a transient watch ends with its exit");
    let mut permanent = self::watch();
    permanent.permanent = true;
    permanent.observe(&Frame {
        seq: 1,
        event: Event::Exit {
            code: Some(1),
            signal: None,
            restarts: 0,
            gave_up: false,
        },
    });
    assert!(permanent.active(), "a permanent watch restarts");
    permanent.observe(&Frame {
        seq: 2,
        event: Event::Exit {
            code: Some(1),
            signal: None,
            restarts: 10,
            gave_up: true,
        },
    });
    assert!(!permanent.active(), "until it gives up");
}

/// Run -121's record spam: every routine status became a model wake. With a
/// salience filter the same evidence stays readable but only changes wake.
#[test]
fn filtered_notifications_stay_readable_without_waking_and_survive_restart() {
    let filter = serde_json::from_value(
        serde_json::json!({"rules":[[{"kind":"change","field":"/record"},{"kind":"debounce","seconds":5}]]}),
    )
    .unwrap();
    let mut watch = Watch {
        notification_channel: true,
        salience: Some(Box::new(Salience::new(filter))),
        ..watch()
    };
    let notification = |seq: u64, record: &str| Frame {
        seq,
        event: Event::Notification(format!(r#"{{"record":"{record}"}}"#).into_bytes()),
    };
    let frames = (1..=50)
        .map(|seq| notification(seq, "unchanged"))
        .chain([notification(51, "new")])
        .collect::<Vec<_>>();
    for (index, frame) in frames.iter().enumerate() {
        watch.observe_at(frame, index as u64 * 10);
    }
    assert_eq!(
        (watch.pending_notifications(), watch.held_notifications()),
        (0, 1),
        "held until quiet"
    );
    let mut restored: Watch = serde_json::from_slice(&serde_json::to_vec(&watch).unwrap()).unwrap();
    assert!(!restored.release(5_000));
    assert!(restored.release(5_500), "the debounce releases after restart");
    let notifications = restored.notifications.as_deref().unwrap();
    assert_eq!(
        (notifications.pending, notifications.through),
        (1, 51),
        "one wake with the latest record"
    );
    assert_eq!(notifications.recent, [r#"{"record":"new"}"#]);
    // A change that reverts within the quiet period never wakes.
    restored.observe_at(&notification(52, "unchanged"), 6_000);
    restored.observe_at(&notification(53, "new"), 6_010);
    assert!(!restored.release(20_000));
    assert_eq!(restored.pending_notifications(), 1);
    let summary = restored.summary();
    assert_eq!(
        (
            summary["salience"]["woke"].clone(),
            summary["salience"]["retained"].clone()
        ),
        (1.into(), 53.into())
    );
    // Every notification remains in the readable event view.
    let spooled = frames.into_iter().map(|frame| (frame, false)).collect::<Vec<_>>();
    assert_eq!(select_page(spooled, 0, 51, false, 200).events.len(), 51);
    // Unfiltered and legacy watches keep waking on every notification.
    let mut plain = Watch {
        notification_channel: true,
        ..self::watch()
    };
    plain.observe(&notification(1, "a"));
    plain.observe(&notification(2, "a"));
    assert_eq!(plain.pending_notifications(), 2);
    assert!(serde_json::to_value(&plain).unwrap().get("salience").is_none());
}

#[test]
fn start_and_stop_return_a_brief_while_status_keeps_provenance() {
    let watch = Watch {
        notification_channel: true,
        created_by: Some(Creator {
            run: "r".into(),
            attempt: "a".into(),
        }),
        ..self::watch()
    };
    let (summary, brief) = (watch.summary(), watch.brief());
    assert_eq!(
        (
            summary["created_by"]["run"].as_str(),
            summary["service_generation"].as_u64()
        ),
        (Some("r"), Some(1))
    );
    assert!(
        brief.get("created_by").is_none() && brief.get("service_generation").is_none(),
        "{brief}"
    );
    // The channel's fixed environment and format live in the tool description.
    assert_eq!(
        brief["notification_channel"],
        serde_json::json!({"fd":3,"max_bytes":crate::watch_frame::MAX_LINE})
    );
    assert_eq!(
        (brief["watch_id"].as_str(), brief["active"].as_bool()),
        (Some("w-1"), Some(true))
    );
    assert_eq!(brief["wake_mode"], serde_json::json!("terminal"));
    assert_eq!(brief["suppressed_notifications"], serde_json::json!(0));
}

#[test]
fn watch_serde_backwards_compatibility_defaults_wake_mode_and_suppressed_count() {
    let mut legacy = serde_json::to_value(watch()).unwrap();
    for key in ["wake_mode", "suppressed_notifications"] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    let restored: Watch = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.wake_mode, WakeMode::Terminal);
    assert_eq!(restored.suppressed_notifications, 0);
}

#[test]
fn exit_only_suppresses_stdout_and_notifications_while_still_waking_on_crash_and_gap() {
    let mut daemon = Watch {
        permanent: true,
        wake_mode: WakeMode::ExitOnly,
        wake_policy: WakePolicy::AnyLine {},
        notification_channel: false,
        ..watch()
    };
    for seq in 1..=10 {
        assert!(daemon.observe(&Frame {
            seq,
            event: Event::Line(format!("gateway request {seq} 200 OK").into_bytes()),
        }));
    }
    assert!(daemon.observe(&Frame {
        seq: 11,
        event: Event::Notification(br#"{"status":"completed","urgent":true}"#.to_vec()),
    }));
    assert_eq!(daemon.lines, 0, "exit_only suppresses stdout lines");
    assert_eq!(
        daemon.pending_notifications(),
        0,
        "exit_only suppresses even urgent notifications"
    );
    assert_eq!(daemon.suppressed_notifications, 1);
    assert_eq!(daemon.seen, 11);

    // Source gap still wakes.
    assert!(daemon.observe(&Frame {
        seq: 15,
        event: Event::Line(b"after gap".to_vec()),
    }));
    assert_eq!(daemon.gap, Some(Gap { after: 11, through: 14 }));
    assert_eq!(daemon.lines, 0);

    // Crash / exit still wakes.
    daemon.observe_for_test(16, Some(137));
    assert_eq!(daemon.exits.len(), 1);
    assert_eq!(daemon.exits[0].code, Some(137));
}

#[test]
fn terminal_default_suppresses_progress_heartbeats_while_waking_on_terminal_urgent_and_exit() {
    let mut routine = Watch {
        notification_channel: true,
        wake_mode: WakeMode::Terminal,
        wake_policy: WakePolicy::ExitOnly {},
        ..watch()
    };
    let frames = vec![
        Frame {
            seq: 1,
            event: Event::Notification(br#"{"status":"running","progress":25}"#.to_vec()),
        },
        Frame {
            seq: 2,
            event: Event::Notification(br#"{"type":"heartbeat","uptime_s":30}"#.to_vec()),
        },
        Frame {
            seq: 3,
            event: Event::Notification(b"progress: 50%".to_vec()),
        },
    ];
    for frame in &frames {
        assert!(routine.observe(frame));
    }
    assert_eq!(
        (routine.pending_notifications(), routine.suppressed_notifications),
        (0, 3),
        "intermediate progress heartbeats do not wake"
    );
    // Retained in spool and readable via select_page / control_watch_events.
    let spooled = frames.into_iter().map(|f| (f, false)).collect::<Vec<_>>();
    assert_eq!(select_page(spooled, 0, 3, false, 200).events.len(), 3);

    // Explicit urgent/escalation wakes immediately even on a progress event.
    assert!(routine.observe(&Frame {
        seq: 4,
        event: Event::Notification(br#"{"event":"progress","urgent":true,"msg":"rate limited"}"#.to_vec()),
    }));
    assert_eq!(routine.pending_notifications(), 1);

    // Terminal completion wakes.
    assert!(routine.observe(&Frame {
        seq: 5,
        event: Event::Notification(br#"{"status":"completed","progress":100}"#.to_vec()),
    }));
    assert_eq!(routine.pending_notifications(), 2);

    // Process exit wakes.
    routine.observe_for_test(6, Some(0));
    assert_eq!(routine.exits.len(), 1);
    assert_eq!(routine.summary()["suppressed_notifications"], serde_json::json!(3));
}

#[test]
fn all_mode_opts_into_waking_on_every_notification() {
    let mut verbose = Watch {
        notification_channel: true,
        wake_mode: WakeMode::All,
        wake_policy: WakePolicy::ExitOnly {},
        ..watch()
    };
    for (seq, payload) in [
        (1, br#"{"status":"running","progress":10}"#.as_slice()),
        (2, br#"{"type":"heartbeat"}"#.as_slice()),
        (3, b"progress: 80%".as_slice()),
    ] {
        assert!(verbose.observe(&Frame {
            seq,
            event: Event::Notification(payload.to_vec()),
        }));
    }
    assert_eq!(verbose.pending_notifications(), 3);
    assert_eq!(verbose.suppressed_notifications, 0);
}

mod profile;
