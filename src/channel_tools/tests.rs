use super::*;
use crate::State;
use crate::runtime::RunStatus;
use crate::store::Store;
use control_protocol::channel::{BindingMode, ChannelBinding, OutboundPost, Settings};
use std::collections::BTreeMap;

fn binding(channel_id: &str, mode: BindingMode, chat_id: Option<&str>, label: Option<&str>) -> ChannelBinding {
    ChannelBinding {
        channel_id: channel_id.into(),
        mode,
        chat_id: chat_id.map(str::to_owned),
        label: label.map(str::to_owned),
        allowed_senders: vec!["external-user-99".into()],
    }
}

fn setup_state_with_team() -> (State, String, String, String) {
    let mut state = State::default();
    let root = crate::chat::create(&mut state);
    let other = crate::chat::create(&mut state);
    let child = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == child).unwrap().parent_chat = Some(root.clone());
    (state, root, child, other)
}

fn sample_settings(root_chat: &str, other_chat: &str) -> BTreeMap<String, Settings> {
    let mut discord = Settings::default();
    discord
        .upsert_binding(binding("100", BindingMode::PostOnly, None, Some("#feed")))
        .unwrap();
    discord
        .upsert_binding(binding("200", BindingMode::MentionOnly, Some(root_chat), Some("#team")))
        .unwrap();
    discord
        .upsert_binding(binding(
            "300",
            BindingMode::RespondAll,
            Some(other_chat),
            Some("#other-team"),
        ))
        .unwrap();
    BTreeMap::from([("discord".to_owned(), discord)])
}

#[test]
fn list_scopes_channels_to_broadcast_and_matching_team_without_leaking_senders() {
    let (state, root, child, other) = setup_state_with_team();
    let all = sample_settings(&root, &other);

    // Child worker sees broadcast (#feed, chat_id: None) and its team_root's channel (#team),
    // but never #other-team and never allowed_senders.
    let plan = prepare_list(&state, Some(&child), false, &json!({})).unwrap();
    let listed = execute_list_with(plan, || all.clone()).unwrap();
    assert_eq!(listed["count"], 2);
    let rows = listed["channels"].as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r["channel_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["100", "200"]);
    assert_eq!(rows[0]["label"], "#feed");
    assert_eq!(rows[0]["mode"], "post_only");
    assert!(rows[0]["chat_id"].is_null());
    assert_eq!(rows[1]["chat_id"], root);
    for row in rows {
        assert!(row.get("allowed_senders").is_none(), "must not expose sender allowlist");
    }

    // Unrelated chat sees only broadcast (#feed) and its own bound channel (#other-team).
    let plan = prepare_list(&state, Some(&other), false, &json!({"adapter": "discord"})).unwrap();
    let listed = execute_list_with(plan, || all.clone()).unwrap();
    let ids: Vec<&str> = listed["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["channel_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["100", "300"]);

    // Unknown adapter, unknown fields, and judges fail closed.
    assert!(prepare_list(&state, Some(&root), false, &json!({"adapter": "slack"})).is_err());
    assert!(prepare_list(&state, Some(&root), false, &json!({"extra": 1})).is_err());
    assert!(prepare_list(&state, Some(&root), true, &json!({})).is_err());
}

#[test]
fn post_allows_broadcast_and_team_bound_channels_and_fails_closed_otherwise() {
    let (state, root, child, other) = setup_state_with_team();
    let all = sample_settings(&root, &other);
    let discord = all.get("discord").unwrap().clone();

    // 1. Broadcast post_only channel (chat_id: None) succeeds for any non-judge worker; adapter defaults to discord.
    let mut queued: Vec<(String, OutboundPost)> = Vec::new();
    let plan = prepare_post(
        &state,
        PostContext {
            run_id: "run-1",
            generation: Some("gen-1"),
            nonce: Some("nonce-1"),
            chat_id: Some(&other),
            judge: false,
            now: 1_700_000_000,
        },
        &json!({"channel_id": "100", "message": "  Daily HN briefing\n- Story 1  "}),
    )
    .unwrap();
    let result = execute_post_with(
        plan,
        |_| discord.clone(),
        |adapter, post| {
            queued.push((adapter.to_owned(), post.clone()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["queued"], true);
    assert_eq!(result["adapter"], "discord");
    assert_eq!(result["channel_id"], "100");
    assert_eq!(result["label"], "#feed");
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].0, "discord");
    assert_eq!(queued[0].1.channel_id, "100");
    assert_eq!(queued[0].1.message, "Daily HN briefing\n- Story 1");
    assert_eq!(queued[0].1.chat_id.as_deref(), Some(other.as_str()));

    // 2. Child worker posting to a channel bound to its team_root succeeds.
    let plan = prepare_post(
        &state,
        PostContext {
            run_id: "run-2",
            generation: Some("gen-2"),
            nonce: Some("nonce-2"),
            chat_id: Some(&child),
            judge: false,
            now: 1_700_000_001,
        },
        &json!({"adapter": "discord", "channel_id": "200", "message": "Team milestone done"}),
    )
    .unwrap();
    let result = execute_post_with(
        plan,
        |_| discord.clone(),
        |adapter, post| {
            queued.push((adapter.to_owned(), post.clone()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(queued.len(), 2);

    // 3. Unrelated chat trying to post to team_root's pinned channel FAILS CLOSED.
    let plan = prepare_post(
        &state,
        PostContext {
            run_id: "run-3",
            generation: None,
            nonce: None,
            chat_id: Some(&other),
            judge: false,
            now: 1_700_000_002,
        },
        &json!({"channel_id": "200", "message": "Cross-team spam"}),
    )
    .unwrap();
    let err = execute_post_with(plan, |_| discord.clone(), |_, _| panic!("must not enqueue")).unwrap_err();
    assert!(err.contains("not authorized"), "{err}");

    // 4. Unbound channel FAILS CLOSED.
    let plan = prepare_post(
        &state,
        PostContext {
            run_id: "run-4",
            generation: None,
            nonce: None,
            chat_id: Some(&root),
            judge: false,
            now: 1_700_000_003,
        },
        &json!({"channel_id": "999999", "message": "Unbound target"}),
    )
    .unwrap();
    let err = execute_post_with(plan, |_| discord.clone(), |_, _| panic!("must not enqueue")).unwrap_err();
    assert!(err.contains("not explicitly bound"), "{err}");

    // 5. Read-only Judge FAILS CLOSED.
    assert!(
        prepare_post(
            &state,
            PostContext {
                run_id: "run-5",
                generation: None,
                nonce: None,
                chat_id: Some(&root),
                judge: true,
                now: 1_700_000_004,
            },
            &json!({"channel_id": "100", "message": "Judge attempt"}),
        )
        .is_err()
    );

    // 6. Invalid inputs (unknown field, unknown adapter, empty message, control char, oversized) fail closed.
    for bad in [
        json!({"channel_id": "100", "message": "hi", "extra": true}),
        json!({"adapter": "telegram", "channel_id": "100", "message": "hi"}),
        json!({"channel_id": "100", "message": "   "}),
        json!({"channel_id": "100", "message": "bad\u{0000}nul"}),
        json!({"channel_id": "100", "message": "x".repeat(MAX_OUTBOUND_MESSAGE_CHARS + 1)}),
        json!({"channel_id": "../escape", "message": "hi"}),
    ] {
        assert!(
            prepare_post(
                &state,
                PostContext {
                    run_id: "run-6",
                    generation: None,
                    nonce: None,
                    chat_id: Some(&root),
                    judge: false,
                    now: 1_700_000_005,
                },
                &bad,
            )
            .is_err(),
            "expected failure for {bad}"
        );
    }
}

#[test]
fn judge_worker_is_refused_by_full_worker_dispatch_for_both_channel_tools() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Review only", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.persona = Some(crate::delegation::Persona {
        role: crate::delegation::Role::Judge,
        root: chat.clone(),
        depth: 1,
        parent: None,
        bundle: None,
    });
    run.attempts = vec![crate::usage::Attempt {
        review_only: true,
        ..Default::default()
    }];
    let run_id = run.id().as_str().to_owned();
    let shared = Store::new(state);
    let spawner = crate::test_support::threads();
    for (tool, args) in [
        ("control_channels_list", json!({})),
        ("control_channel_post", json!({"channel_id": "100", "message": "hi"})),
    ] {
        let envelope = json!({
            "nonce": "judge-1",
            "request": {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": tool, "arguments": args}
            }
        });
        let (reply, _) = crate::worker_tools::dispatch_at(&spawner, &shared, &run_id, &envelope, None);
        assert_eq!(reply["result"]["isError"], true, "{tool}: {reply}");
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Judge policy"),
            "{tool}: {reply}"
        );
    }
}
