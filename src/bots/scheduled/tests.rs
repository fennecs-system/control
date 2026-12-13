use super::*;
use crate::bots::{reconcile_at_ms, status};
use control_bot::DAY_MS;
use serde_json::json;

#[test]
fn daily_at_parsing_and_utc_offset_conversion_handle_all_boundaries() {
    assert_eq!(parse_daily_at("00:00"), Ok((0, 0)));
    assert_eq!(parse_daily_at("08:30"), Ok((8, 30)));
    assert_eq!(parse_daily_at("23:59"), Ok((23, 59)));
    assert_eq!(parse_daily_at(" 08:00 "), Ok((8, 0)));
    for bad in [
        "", "8:00", "08:0", "24:00", "23:60", "-1:00", "08-00", "ab:cd", "08:00:00",
    ] {
        assert!(parse_daily_at(bad).is_err(), "expected error for {bad:?}");
    }

    // 08:00 +11:00 (Sydney AEDT) = 21:00 UTC previous day (minute 1260).
    assert_eq!(daily_at_minute_utc(8, 0, 660), 21 * 60);
    // 08:00 -05:00 (EST) = 13:00 UTC (minute 780).
    assert_eq!(daily_at_minute_utc(8, 0, -300), 13 * 60);
    // 22:00 -05:00 = 03:00 UTC next day (minute 180).
    assert_eq!(daily_at_minute_utc(22, 0, -300), 3 * 60);
    // 08:00 +05:30 (IST) = 02:30 UTC (minute 150).
    assert_eq!(daily_at_minute_utc(8, 0, 330), 2 * 60 + 30);
    // 00:00 +14:00 (Line Islands) = 10:00 UTC.
    assert_eq!(daily_at_minute_utc(0, 0, 840), 10 * 60);
    // 23:59 -12:00 = 11:59 UTC.
    assert_eq!(daily_at_minute_utc(23, 59, -720), 11 * 60 + 59);
    // 00:00 UTC = 0.
    assert_eq!(daily_at_minute_utc(0, 0, 0), 0);

    assert_eq!(format_utc_offset(660), "+11:00");
    assert_eq!(format_utc_offset(330), "+05:30");
    assert_eq!(format_utc_offset(0), "+00:00");
    assert_eq!(format_utc_offset(-300), "-05:00");
    assert_eq!(format_utc_offset(-570), "-09:30");
}

#[test]
fn task_serde_preserves_legacy_every_minutes_and_roundtrips_daily_at() {
    let legacy = json!({
        "key": "legacy-job",
        "title": "Legacy",
        "objective": "Check status",
        "context": "",
        "every_minutes": 1440,
        "genes": []
    });
    let parsed: Task = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(parsed.schedule(), &Schedule::EveryMinutes(1440));
    let encoded = serde_json::to_value(&parsed).unwrap();
    assert_eq!(encoded, legacy);
    assert!(encoded.get("daily_at").is_none());
    assert!(encoded.get("utc_offset_minutes").is_none());

    let daily = json!({
        "key": "morning-brief",
        "title": "Morning brief",
        "objective": "Summarize overnight updates",
        "context": "Post to #daily",
        "daily_at": "08:00",
        "utc_offset_minutes": 660,
        "genes": ["coordination"]
    });
    let parsed_daily: Task = serde_json::from_value(daily.clone()).unwrap();
    assert_eq!(
        parsed_daily.schedule(),
        &Schedule::DailyAt {
            hour: 8,
            minute: 0,
            utc_offset_minutes: 660,
        }
    );
    assert_eq!(serde_json::to_value(&parsed_daily).unwrap(), daily);

    // Reject missing or conflicting schedule fields.
    assert!(
        serde_json::from_value::<Task>(json!({
            "key": "bad",
            "title": "Bad",
            "objective": "Check",
            "context": "",
            "genes": []
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Task>(json!({
            "key": "bad",
            "title": "Bad",
            "objective": "Check",
            "context": "",
            "every_minutes": 60,
            "daily_at": "08:00",
            "genes": []
        }))
        .is_err()
    );
}

#[test]
fn daily_at_schedule_waits_for_wall_clock_by_default_and_supports_run_now_and_validation() {
    let mut state = State::default();
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    // 14:00 UTC = 01:00 +11:00 (7 hours before 08:00 +11:00 = 21:00 UTC).
    let created_ms = day_0 + 14 * 3_600_000;
    let first_wake_ms = day_0 + 21 * 3_600_000;
    let tx = Tx::at(created_ms * 1_000_000);

    // Validation errors.
    for invalid in [
        json!({"key":"k","title":"T","objective":"Do it"}),
        json!({"key":"k","title":"T","objective":"Do it","every_minutes":60,"daily_at":"08:00"}),
        json!({"key":"k","title":"T","objective":"Do it","every_minutes":60,"utc_offset_minutes":660}),
        json!({"key":"k","title":"T","objective":"Do it","daily_at":"8:00"}),
        json!({"key":"k","title":"T","objective":"Do it","daily_at":"24:00"}),
        json!({"key":"k","title":"T","objective":"Do it","daily_at":"08:00","utc_offset_minutes":-721}),
        json!({"key":"k","title":"T","objective":"Do it","daily_at":"08:00","utc_offset_minutes":841}),
        json!({"key":"k","title":"T","objective":"Do it","daily_at":"08:00","run_now":"yes"}),
    ] {
        assert!(
            create_with_offset(&mut state, &invalid, tx, 0).is_err(),
            "expected error for {invalid}"
        );
    }
    assert!(state.chats.is_empty());

    // Create daily_at 08:00 (+11:00) with default run_now=false.
    let args = json!({
        "key": "daily-digest",
        "title": "Daily digest",
        "objective": "Compile the morning briefing",
        "daily_at": "08:00",
        "utc_offset_minutes": 660
    });
    let (created, effects) = create_with_offset(&mut state, &args, tx, 0).unwrap();
    assert_eq!(effects, Effects::wake());
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["daily_at"], "08:00");
    assert_eq!(created["utc_offset_minutes"], 660);
    assert_eq!(created["next_wake_unix"], first_wake_ms / 1000);
    assert!(created.get("every_minutes").is_none());
    let status_text = created["status"].as_str().unwrap();
    assert!(status_text.contains("daily at 08:00 (+11:00)"), "{status_text}");
    assert!(status_text.contains("sleeping"), "{status_text}");
    assert_eq!(state.bots.requested_len(), 0, "run_now defaults to false for daily_at");
    assert!(state.runtime.runs.is_empty());

    // `control bots list` includes human-readable schedule and next_wake_unix.
    let listed = crate::operator_tools::bots_list(&state);
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["bots"][0]["schedule"], "daily at 08:00 (+11:00)");
    assert_eq!(listed["bots"][0]["next_wake_unix"], first_wake_ms / 1000);

    // Idempotent retry returns the same summary without effects; conflicting schedule is refused.
    let (retry, retry_effects) = create_with_offset(&mut state, &args, tx, 0).unwrap();
    assert_eq!(retry_effects, Effects::none());
    assert_eq!(retry, created);
    let mut conflict = args.clone();
    conflict["daily_at"] = json!("09:00");
    assert!(create_with_offset(&mut state, &conflict, tx, 0).is_err());

    // Reconciling 1 ms before 21:00 UTC keeps the bot asleep with zero runs.
    reconcile_at_ms(&mut state, first_wake_ms - 1).unwrap();
    assert!(state.runtime.runs.is_empty());

    // Reconciling at exact 21:00 UTC queues the first scheduled turn and re-arms for next day.
    reconcile_at_ms(&mut state, first_wake_ms).unwrap();
    assert_eq!(state.runtime.runs.len(), 1);
    assert_eq!(state.runtime.runs[0].chat_id.as_deref(), Some(id.as_str()));
    assert!(state.runtime.runs[0].objective.contains("Compile the morning briefing"));
    let (managed, _) = manage(&mut state, &json!({"id": id, "action": "status"}), tx).unwrap();
    assert_eq!(managed["daily_at"], "08:00");
    assert_eq!(managed["utc_offset_minutes"], 660);
    assert_eq!(managed["next_wake_unix"], (first_wake_ms + DAY_MS) / 1000);
    assert!(status(&state, &id).unwrap().contains("daily at 08:00 (+11:00)"));

    // daily_at with explicit run_now: true queues an immediate turn alongside the daily schedule.
    let (immediate, _) = create_with_offset(
        &mut state,
        &json!({
            "key": "daily-now",
            "title": "Daily now",
            "objective": "Run right away and daily",
            "daily_at": "08:00",
            "utc_offset_minutes": 0,
            "run_now": true
        }),
        tx,
        660,
    )
    .unwrap();
    assert_eq!(state.bots.requested_len(), 1);
    assert_eq!(immediate["daily_at"], "08:00");
    assert_eq!(immediate["utc_offset_minutes"], 0);
    assert!(
        immediate["status"]
            .as_str()
            .unwrap()
            .contains("daily at 08:00 (+00:00)")
    );

    // every_minutes with explicit run_now: false skips immediate turn.
    let requests_before = state.bots.requested_len();
    let (interval_deferred, _) = create_with_offset(
        &mut state,
        &json!({
            "key": "interval-later",
            "title": "Interval later",
            "objective": "Wait one interval first",
            "every_minutes": 30,
            "run_now": false
        }),
        tx,
        0,
    )
    .unwrap();
    assert_eq!(state.bots.requested_len(), requests_before);
    assert_eq!(interval_deferred["every_minutes"], 30);
    assert_eq!(interval_deferred["next_wake_unix"], (created_ms + 30 * 60_000) / 1000);
}

#[test]
fn omitted_utc_offset_retry_stays_idempotent_across_local_offset_changes() {
    let mut state = State::default();
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    let tx = Tx::at((day_0 + 14 * 3_600_000) * 1_000_000);
    let args = json!({
        "key": "dst-safe-daily",
        "title": "DST safe daily",
        "objective": "Send the daily morning summary",
        "daily_at": "08:00"
    });

    // Created during AEDT (+11:00 = 660) with omitted utc_offset_minutes.
    let (created, effects) = create_with_offset(&mut state, &args, tx, 660).unwrap();
    assert_eq!(effects, Effects::wake());
    assert_eq!(created["daily_at"], "08:00");
    assert_eq!(created["utc_offset_minutes"], 660);

    // Retried later after a DST change to AEST (+10:00 = 600), still omitting utc_offset_minutes:
    // must succeed idempotently without mutating the stored schedule.
    let (retried, retry_effects) = create_with_offset(&mut state, &args, tx, 600).unwrap();
    assert_eq!(retry_effects, Effects::none());
    assert_eq!(retried, created);
    assert_eq!(retried["utc_offset_minutes"], 660);
    assert_eq!(state.chats.len(), 1);

    // Retrying with an explicit matching offset also succeeds idempotently.
    let mut explicit_same = args.clone();
    explicit_same["utc_offset_minutes"] = json!(660);
    let (same, same_effects) = create_with_offset(&mut state, &explicit_same, tx, 600).unwrap();
    assert_eq!(same_effects, Effects::none());
    assert_eq!(same, created);

    // Retrying with an explicit DIFFERENT offset is still rejected as conflicting settings.
    let mut explicit_different = args.clone();
    explicit_different["utc_offset_minutes"] = json!(600);
    assert!(create_with_offset(&mut state, &explicit_different, tx, 600).is_err());

    // Retrying with omitted offset but a different daily_at time is also rejected.
    let mut different_time = args;
    different_time["daily_at"] = json!("09:00");
    assert!(create_with_offset(&mut state, &different_time, tx, 600).is_err());
}

#[test]
fn active_window_supports_daytime_and_overnight_ranges_and_validates_pairs() {
    let day = ActiveWindow::parse(Some("09:00"), Some("17:30"), 0).unwrap().unwrap();
    let day_0 = 1_700_000_000_000 / DAY_MS * DAY_MS;
    assert!(!day.contains(day_0 + 8 * 3_600_000 + 59 * 60_000));
    assert!(day.contains(day_0 + 9 * 3_600_000));
    assert!(day.contains(day_0 + 17 * 3_600_000 + 29 * 60_000));
    assert!(!day.contains(day_0 + 17 * 3_600_000 + 30 * 60_000));

    let night = ActiveWindow::parse(Some("22:00"), Some("06:00"), 0).unwrap().unwrap();
    assert!(night.contains(day_0 + 23 * 3_600_000));
    assert!(night.contains(day_0 + 2 * 3_600_000));
    assert!(!night.contains(day_0 + 12 * 3_600_000));

    assert!(ActiveWindow::parse(Some("09:00"), None, 0).is_err());
    assert!(ActiveWindow::parse(Some("09:00"), Some("09:00"), 0).is_err());

    let mut state = State::default();
    let (created, _) = create_with_offset(
        &mut state,
        &json!({
            "key": "windowed-job",
            "title": "Windowed job",
            "objective": "Run during business hours",
            "every_minutes": 60,
            "window_start": "09:00",
            "window_end": "17:00",
            "utc_offset_minutes": 660,
            "run_now": false
        }),
        Tx::at(day_0 * 1_000_000),
        0,
    )
    .unwrap();
    assert_eq!(created["window_start"], "09:00");
    assert_eq!(created["window_end"], "17:00");
    assert_eq!(created["utc_offset_minutes"], 660);
}
