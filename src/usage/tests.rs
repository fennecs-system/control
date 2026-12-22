use super::*;
#[test]
fn heatmap_spans_whole_weeks_and_shades_relative_to_the_busiest_day() {
    // 2026-11-03 is a Tuesday: 25 full weeks plus Sunday..Tuesday.
    let today = 20_760;
    assert_eq!(day_label(today * 86400), "2026-11-03");
    let daily = BTreeMap::from([(today, 400), (today - 1, 100), (today - 400, 9_999)]);
    let html = heatmap(&daily, today);
    assert_eq!(
        html.matches("<span class='l").count() - 5,
        25 * 7 + 3,
        "cells excluding the legend"
    );
    assert!(html.contains("title='2026-11-03: 400 tokens'") && html.contains("class='l4' title='2026-11-03"));
    assert!(
        html.contains("class='l1' title='2026-11-02: 100 tokens'"),
        "older out-of-range days do not set the scale"
    );
    assert!(
        html.contains("<span class='l0' title='2026-05-10"),
        "the first column starts on a Sunday"
    );
}
#[test]
fn outcomes_keep_statuses_exact_and_bound_visible_models() {
    let mut models = BTreeMap::<String, Summary>::new();
    for status in [
        "completed",
        "completed",
        "failed",
        "interrupted",
        "running",
        "blocked",
        "unknown",
    ] {
        models.entry("Claude · '<model>'".into()).or_default().add(&Attempt {
            status: serde_json::from_value(status.into()).unwrap(),
            ..Attempt::default()
        });
    }
    let html = outcomes(&models);
    assert!(html.contains("2 completed, 1 failed, 1 interrupted, 3 other attempts"));
    assert_eq!(html.matches("<rect ").count(), 4);
    assert!(html.contains("Claude · &#39;&lt;model&gt;&#39;"));
    assert!(!html.contains("<model>"));
    assert!(html.contains("not verified task success"));
    for index in 0..10 {
        models
            .entry(format!("model-{index}"))
            .or_default()
            .add(&Attempt::default());
    }
    let html = outcomes(&models);
    assert_eq!(html.matches("<svg ").count(), 6);
    assert!(html.contains("Six most-used models"));
    assert!(outcomes(&BTreeMap::new()).contains("No recorded attempts yet"));
}

#[test]
#[ignore = "local bounded outcome rendering measurement"]
fn profile_outcome_rendering() {
    let models: BTreeMap<_, _> = (0..64)
        .map(|model| {
            (
                format!("provider · model-{model}"),
                Summary {
                    attempts: 100,
                    completed: 80,
                    failed: 10,
                    interrupted: 5,
                    ..Summary::default()
                },
            )
        })
        .collect();
    let start = std::time::Instant::now();
    for _ in 0..10_000 {
        std::hint::black_box(outcomes(std::hint::black_box(&models)));
    }
    eprintln!(
        "Six outcome bars / 64 models: {:?} per render",
        start.elapsed() / 10_000
    );
}

#[test]
fn structured_activity_keeps_tools_bounded_and_excludes_reasoning() {
    let events = format!(
        "{}\n{}\n{}\n{}",
        serde_json::json!({"type":"item.started","item":{"id":"cmd1","type":"command_execution","command":"cargo check","status":"in_progress"}}),
        serde_json::json!({"type":"item.completed","item":{"id":"cmd1","type":"command_execution","command":"cargo check","status":"completed","aggregated_output":format!("done\u{1b}[31m{}", "x".repeat(5000))}}),
        serde_json::json!({"type":"item.completed","item":{"id":"thought","type":"reasoning","text":"private reasoning"}}),
        serde_json::json!({"type":"turn.completed","usage":{"input_tokens":12,"cached_input_tokens":4,"output_tokens":8}})
    );
    let mut activity = Vec::new();
    let tokens = control_codex::capture_codex(events.as_bytes(), |event| activity.push(event))
        .0
        .tokens
        .unwrap();
    assert_eq!(tokens.output_tokens, 8);
    assert_eq!(activity.len(), 2);
    assert_eq!(activity[0].text, "cargo check");
    assert_eq!(activity[1].output.chars().count(), 4000);
    assert!(!activity[1].output.contains('\u{1b}'));
    let message=control_ai::codex::activity(&serde_json::json!({"type":"item.completed","item":{"id":"visible-message","type":"agent_message","text":"Checking the bot connection."}})).unwrap();
    assert_eq!(message.kind, "message");
    assert_eq!(message.text, "Checking the bot connection.");
    let failed = control_ai::codex::activity(&serde_json::json!({"type":"item.completed","item":{"id":"mcp1","type":"mcp_tool_call","server":"control","tool":"control_port_request","arguments":{},"error":{"message":"Egress requires exactly one of target or peer_port_id"},"status":"failed"}})).unwrap();
    assert_eq!(
        (failed.text.as_str(), failed.status.as_str()),
        ("control_port_request", "failed")
    );
    assert!(failed.output.contains("peer_port_id"));
    let ok = control_ai::codex::activity(&serde_json::json!({"type":"item.completed","item":{"id":"mcp2","type":"mcp_tool_call","server":"control","tool":"control_port_status","arguments":{},"result":{"content":[{"type":"text","text":"ready"},{"type":"image","data":"x"},{"type":"text","text":"127.0.0.1:25565\u{1b}"}],"structured_content":{"ready":true}},"error":null,"status":"completed"}})).unwrap();
    assert_eq!(
        (ok.status.as_str(), ok.output.as_str()),
        ("completed", "ready\n127.0.0.1:25565")
    );
    let rejected = control_ai::codex::activity(&serde_json::json!({"type":"item.completed","item":{"id":"mcp3","type":"mcp_tool_call","server":"control","tool":"control_port_request","arguments":{},"result":{"content":[{"type":"text","text":"Peer ingress is not owned by this chat"}],"structured_content":null},"error":null,"status":"failed"}})).unwrap();
    assert_eq!(
        (rejected.status.as_str(), rejected.output.as_str()),
        ("failed", "Peer ingress is not owned by this chat")
    );
    let large = "y".repeat(10_000);
    let bounded = control_ai::codex::activity(&serde_json::json!({"type":"item.completed","item":{"id":"mcp4","type":"mcp_tool_call","server":"control","tool":"control_service_exec_status","arguments":{},"result":{"content":[{"type":"text","text":large}]},"status":"completed"}})).unwrap();
    assert_eq!(bounded.output.chars().count(), 1000);
    let started = control_ai::codex::activity(&serde_json::json!({"type":"item.started","item":{"id":"mcp5","type":"mcp_tool_call","server":"control","tool":"control_port_status","arguments":{},"result":null,"error":null,"status":"in_progress"}})).unwrap();
    assert_eq!(started.output, "");
}
#[test]
fn aggregates_retries_preserves_legacy_runs_and_escapes_content() {
    let mut state = crate::State::default();
    let mut run: crate::runtime::Run = serde_json::from_value(serde_json::json!({
            "id":"sample", "objective":"Review <script>bad</script>", "kind":"task", "status":"completed", "source":"website", "result":""
        })).unwrap();
    assert!(run.attempts.is_empty());
    run.actor = Actor::LocalOperator;
    run.attempts = vec![
        Attempt {
            model: "gpt-6.1-sol".into(),
            provider: "OpenAI / Codex".into(),
            tokens: Some(Tokens {
                input_tokens: 100,
                cached_input_tokens: 80,
                output_tokens: 20,
            }),
            status: crate::usage::AttemptStatus::Failed,
            ..Attempt::default()
        },
        Attempt {
            model: "gpt-6.1-sol".into(),
            provider: "OpenAI / Codex".into(),
            tokens: Some(Tokens {
                input_tokens: 50,
                cached_input_tokens: 10,
                output_tokens: 5,
            }),
            status: crate::usage::AttemptStatus::Completed,
            ..Attempt::default()
        },
    ];
    state.runtime.runs.push(run);
    let html = render(&state);
    assert!(html.contains("<b>150</b><span>INPUT"));
    assert!(html.contains("<b>25</b><span>OUTPUT"));
    assert!(html.contains("2/2"));
    assert!(
        !html.contains("script&gt;bad") && !html.contains("<script>bad"),
        "run objectives stay in History"
    );
    assert!(html.contains("href='/bots/history?expand=1'"));
    if let Ok(directory) = std::env::var("CONTROL_PREVIEW_DIR") {
        std::fs::create_dir_all(&directory).unwrap();
        for (view, file) in [
            ("monitor", "usage.html"),
            ("hub", "overview.html"),
            ("agents", "agents.html"),
            ("lenses", "lenses.html"),
            ("rooms", "rooms.html"),
            ("session-list", "chat.html"),
        ] {
            let channel = if view == "session-list" {
                crate::chat::landing(&state, "research", Some("knowledge"))
            } else {
                "general".into()
            };
            let page = crate::render(&state, view, "research", &channel)
                .replace(
                    "<link rel=\"stylesheet\" href=\"/style.css\">",
                    &format!("<style>{}</style>", include_str!("../../assets/style.css")),
                )
                .replace(
                    "<link rel='stylesheet' href='/collective.css'>",
                    &format!("<style>{}</style>", include_str!("../../assets/collective.css")),
                )
                .replace(
                    "<link rel='stylesheet' href='/runtime.css'>",
                    &format!("<style>{}</style>", include_str!("../../assets/runtime.css")),
                );
            std::fs::write(std::path::Path::new(&directory).join(file), page).unwrap();
        }
    }
}
#[test]
fn accounting_ignores_chat_malformed_events_and_counts_cache_once() {
    let events = b"{\"type\":\"item.completed\",\"usage\":{\"input_tokens\":999}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":100,\"cached_input_tokens\":80,\"output_tokens\":20}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":50,\"cached_input_tokens\":10,\"output_tokens\":5}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":-5}}";
    let tokens = capture(&events[..]).unwrap();
    assert_eq!(
        tokens,
        Tokens {
            input_tokens: 150,
            cached_input_tokens: 90,
            output_tokens: 25
        }
    );
    assert!(capture(&b"broken\n{\"type\":\"turn.failed\"}"[..]).is_none());
}
#[test]
fn days_and_legacy_attempts_keep_unknown_distinct_from_zero() {
    assert_eq!(day_label(0), "1970-01-01");
    assert_eq!(day_label(1793145600), "2026-10-28");
    let mut sum = Summary::default();
    sum.add(&Attempt::default());
    sum.add(&Attempt {
        tokens: Some(Tokens::default()),
        ..Attempt::default()
    });
    assert_eq!((sum.attempts, sum.measured), (2, 1));
}
#[test]
fn context_pressure_is_optional_and_independent_of_token_reports() {
    let mut attempt: Attempt = serde_json::from_str(r#"{"status":"completed"}"#).unwrap();
    assert!(attempt.context_pressure.is_none());
    assert!(
        serde_json::to_value(&attempt)
            .unwrap()
            .get("context_pressure")
            .is_none()
    );
    attempt.context_pressure = Some(Box::new(control_ai::ContextPressure {
        peak_estimated_tokens: 8100,
        input_budget: 8000,
        summary_folds: 2,
        elision_passes: 4,
        emergency_passes: 1,
    }));
    let decoded: Attempt = serde_json::from_value(serde_json::to_value(&attempt).unwrap()).unwrap();
    assert_eq!(decoded.context_pressure, attempt.context_pressure);
    assert!(decoded.tokens.is_none());
}

/// Every ending records its provenance: provider totals, a lower bound from
/// per-call reports, unknown when the provider reported nothing, and no model
/// call when the provider never started. Unknown never becomes zero.
#[test]
fn attempts_record_usage_provenance_for_every_ending() {
    let tokens = Some(Tokens {
        input_tokens: 10,
        cached_input_tokens: 4,
        output_tokens: 2,
    });
    let mut attempt = Attempt::default();
    attempt.record_usage(control_ai::Usage {
        tokens,
        complete: true,
        model: Some("claude-x".into()),
    });
    assert_eq!(
        (attempt.accounting, attempt.tokens, attempt.reported_model.as_deref()),
        (Accounting::Reported, tokens, Some("claude-x"))
    );
    attempt.record_usage(control_ai::Usage {
        tokens,
        complete: false,
        model: None,
    });
    assert_eq!(
        (attempt.accounting, attempt.reported_model.as_deref()),
        (Accounting::Partial, Some("claude-x")),
        "a model already reported is kept"
    );
    attempt.record_usage(control_ai::Usage::default());
    assert_eq!((attempt.accounting, attempt.tokens), (Accounting::Unknown, None));
    let json = serde_json::to_value(&attempt).unwrap();
    assert_eq!(json["accounting"], "unknown");
    let legacy: Attempt = serde_json::from_value(serde_json::json!({"status":"completed"})).unwrap();
    assert!(legacy.accounting.is_unrecorded() && serde_json::to_value(&legacy).unwrap().get("accounting").is_none());

    let mut sum = Summary::default();
    for accounting in [
        Accounting::Reported,
        Accounting::Partial,
        Accounting::Unknown,
        Accounting::NotLaunched,
        Accounting::Unrecorded,
    ] {
        let measured = matches!(accounting, Accounting::Reported | Accounting::Partial);
        sum.add(&Attempt {
            accounting,
            tokens: measured.then_some(tokens).flatten(),
            ..Attempt::default()
        });
    }
    assert_eq!((sum.attempts, sum.measured, sum.partial, sum.no_call), (5, 3, 1, 1));
    assert_eq!(sum.tokens.input_tokens, 20);
}

#[test]
fn attempt_statuses_save_as_the_strings_older_builds_wrote() {
    let table = [
        (AttemptStatus::Unset, ""),
        (AttemptStatus::Running, "running"),
        (AttemptStatus::Completed, "completed"),
        (AttemptStatus::Waiting, "waiting"),
        (AttemptStatus::Blocked, "blocked"),
        (AttemptStatus::Failed, "failed"),
        (AttemptStatus::Interrupted, "interrupted"),
        (AttemptStatus::Cancelled, "cancelled"),
    ];
    for (status, saved) in table.clone() {
        assert_eq!(serde_json::to_string(&status).unwrap(), format!("\"{saved}\""));
        assert_eq!(status.to_string(), saved);
        assert_eq!(
            serde_json::from_str::<AttemptStatus>(&format!("\"{saved}\"")).unwrap(),
            status
        );
    }
    // A record without a status loads as unset and saves the empty string, as before.
    let missing: Attempt = serde_json::from_str("{}").unwrap();
    assert_eq!(missing.status, AttemptStatus::Unset);
    // Statuses no current code writes (none appears in fixtures) survive a load and save.
    for saved in table
        .clone()
        .map(|(_, saved)| saved)
        .into_iter()
        .chain(["queued", "timed_out-by-an-older-build"])
    {
        let attempt: Attempt = serde_json::from_value(serde_json::json!({ "status": saved })).unwrap();
        let text = serde_json::to_string(&attempt).unwrap();
        let again: Attempt = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&again).unwrap(), text);
        assert!(text.contains(&format!(",\"status\":\"{saved}\",")), "{text}");
    }
}

#[test]
fn stats_json_groups_by_provider_model_account_and_chat_with_time_windows() {
    let mut state = crate::State::default();
    let claude_chat = crate::chat::create(&mut state);
    let codex_chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &claude_chat, "Claude castle", "test").unwrap();
    crate::chat::send(&mut state, &codex_chat, "Codex castle", "test").unwrap();

    let now = 1_800_000_000u64;
    // Recent Claude attempt (within 1h).
    let mut a1 = Attempt::new();
    a1.backend = crate::backend::Backend::Claude;
    a1.provider = "Anthropic / Claude".into();
    a1.model = "sonnet".into();
    a1.reported_model = Some("claude-sonnet-4-5".into());
    a1.started_unix = now - 600;
    a1.elapsed_ms = 4_200;
    a1.status = AttemptStatus::Completed;
    a1.tokens = Some(Tokens {
        input_tokens: 1_200,
        cached_input_tokens: 800,
        output_tokens: 300,
    });
    a1.accounting = Accounting::Reported;
    state.runtime.runs[0].attempts.push(a1);

    // Older Codex attempt (3 days ago: inside 7d, outside 24h) + one unrecorded failure.
    let mut a2 = Attempt::new();
    a2.backend = crate::backend::Backend::Codex;
    a2.provider = "OpenAI / Codex".into();
    a2.model = "gpt-5".into();
    a2.started_unix = now - 3 * 86_400;
    a2.elapsed_ms = 9_000;
    a2.status = AttemptStatus::Completed;
    a2.tokens = Some(Tokens {
        input_tokens: 4_000,
        cached_input_tokens: 1_000,
        output_tokens: 500,
    });
    a2.accounting = Accounting::Reported;
    let mut a3 = Attempt::new();
    a3.backend = crate::backend::Backend::Codex;
    a3.provider = "OpenAI / Codex".into();
    a3.model = "gpt-5".into();
    a3.started_unix = now - 120;
    a3.elapsed_ms = 1_500;
    a3.status = AttemptStatus::Failed;
    a3.tokens = None;
    a3.accounting = Accounting::Unrecorded;
    state.runtime.runs[1].attempts.push(a2);
    state.runtime.runs[1].attempts.push(a3);

    // Invalid window / chat rejected.
    assert!(stats_json(&state, &serde_json::json!({"window": "5m"}), now).is_err());
    assert!(stats_json(&state, &serde_json::json!({"chat": "../bad"}), now).is_err());

    // All-time totals include both providers and keep unrecorded distinct from measured.
    let all = stats_json(&state, &serde_json::json!({"window": "all"}), now).unwrap();
    assert_eq!(all["totals"]["runs"], 2);
    assert_eq!(all["totals"]["attempts"], 3);
    assert_eq!(all["totals"]["measured"], 2);
    assert_eq!(all["totals"]["unrecorded"], 1);
    assert_eq!(all["totals"]["input_tokens"], 5_200);
    assert_eq!(all["totals"]["output_tokens"], 800);
    assert_eq!(all["totals"]["total_tokens"], 6_000);
    assert_eq!(all["by_provider"].as_array().unwrap().len(), 2);
    assert_eq!(all["by_model"][0]["model"], "claude-sonnet-4-5");
    assert_eq!(all["by_chat"][0]["chat_id"], codex_chat);
    assert_eq!(all["totals"]["tasks"], 2);
    assert_eq!(all["by_task"][0]["attempts"], 2);
    assert_eq!(all["by_task"][0]["unrecorded"], 1);

    let root = crate::delegation::lineage(&state.runtime.runs[0]);
    state.runtime.runs[1].persona = Some(root);
    let grouped = stats_json(&state, &serde_json::json!({}), now).unwrap();
    assert_eq!(grouped["totals"]["tasks"], 1);
    let task = &grouped["by_task"][0];
    assert_eq!(task["task_id"], state.runtime.runs[0].id().as_str());
    assert_eq!(task["runs"], 2);
    assert_eq!(task["attempts"], 3);
    assert_eq!(task["total_tokens"], 6_000);
    assert_eq!(task["elapsed_ms"], 14_700);

    // 24h window excludes the 3-day-old Codex attempt.
    let day = stats_json(&state, &serde_json::json!({"window": "24h"}), now).unwrap();
    assert_eq!(day["by_task"][0]["attempts"], 2);
    assert_eq!(day["totals"]["attempts"], 2);
    assert_eq!(day["totals"]["input_tokens"], 1_200);
    assert_eq!(day["totals"]["unrecorded"], 1);

    // Provider filter narrows to Claude only.
    let claude_only = stats_json(&state, &serde_json::json!({"window": "all", "provider": "claude"}), now).unwrap();
    assert_eq!(claude_only["totals"]["attempts"], 1);
    assert_eq!(claude_only["by_provider"][0]["provider"], "claude");
}

#[test]
fn chat_stats_page_and_slash_command_summarize_dm_models_and_spawned_children() {
    let mut state = crate::State::default();
    let parent = crate::chat::create(&mut state);
    let child = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == child).unwrap().parent_chat = Some(parent.clone());
    crate::chat::send(&mut state, &parent, "Lead work", "test").unwrap();
    crate::chat::send(&mut state, &child, "Child work", "test").unwrap();

    let mut lead_attempt = Attempt::new();
    lead_attempt.backend = crate::backend::Backend::Claude;
    lead_attempt.provider = "Anthropic / Claude".into();
    lead_attempt.model = "sonnet".into();
    lead_attempt.reported_model = Some("claude-sonnet-4-5".into());
    lead_attempt.elapsed_ms = 3_500;
    lead_attempt.status = AttemptStatus::Completed;
    lead_attempt.tokens = Some(Tokens {
        input_tokens: 2_000,
        cached_input_tokens: 1_200,
        output_tokens: 400,
    });
    lead_attempt.accounting = Accounting::Reported;

    let mut unrecorded_attempt = Attempt::new();
    unrecorded_attempt.backend = crate::backend::Backend::Codex;
    unrecorded_attempt.provider = "OpenAI / Codex".into();
    unrecorded_attempt.model = "gpt-5".into();
    unrecorded_attempt.elapsed_ms = 1_000;
    unrecorded_attempt.status = AttemptStatus::Failed;
    unrecorded_attempt.tokens = None;
    unrecorded_attempt.accounting = Accounting::Unrecorded;

    let mut child_attempt = Attempt::new();
    child_attempt.backend = crate::backend::Backend::Codex;
    child_attempt.provider = "OpenAI / Codex".into();
    child_attempt.model = "gpt-5".into();
    child_attempt.elapsed_ms = 2_000;
    child_attempt.status = AttemptStatus::Completed;
    child_attempt.tokens = Some(Tokens {
        input_tokens: 900,
        cached_input_tokens: 300,
        output_tokens: 100,
    });
    child_attempt.accounting = Accounting::Reported;

    state.runtime.runs[0].attempts.push(lead_attempt);
    state.runtime.runs[0].attempts.push(unrecorded_attempt);
    state.runtime.runs[1].attempts.push(child_attempt);

    // Lock-free FILE_PAGES serves GET /dm/{id}/stats with the DM / <Title> / Stats breadcrumb.
    let parent_title = crate::callsigns::name_or_id(&state.chats, &parent).into_owned();
    let response = crate::session_http::handle(&mut state, "GET", &chat_stats_url(&parent), "", "", b"")
        .unwrap()
        .into_bytes();
    let html = String::from_utf8(response).unwrap();
    assert!(html.starts_with("HTTP/1.1 200 OK\r\n"), "{html}");
    assert!(
        html.contains(&format!(
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><a class='header-context-dm' href='/dm/{parent}'>{}</a><span class='slash' aria-hidden='true'>/</span><span>Stats</span></span>",
            crate::escape(&parent_title)
        )),
        "GET /dm/{{id}}/stats must render DM / <Title> / Stats breadcrumb: {html}"
    );
    assert!(html.contains("<h2>Stats</h2>"), "{html}");
    assert!(!html.contains("Return to DM"), "{html}");
    assert!(!html.contains("<span>Artifacts</span>"), "{html}");
    assert!(!html.contains("class='eyebrow'"), "{html}");
    assert!(html.contains("<b>1/2</b><span>MEASURED ATTEMPTS</span>"), "{html}");
    assert!(html.contains("<b>2000</b><span>INPUT TOKENS</span>"), "{html}");
    assert!(html.contains("<b>1200</b><span>CACHED INPUT</span>"), "{html}");
    assert!(html.contains("<b>400</b><span>OUTPUT TOKENS</span>"), "{html}");
    assert!(html.contains("unrecorded: 1"), "{html}");
    assert!(html.contains("Anthropic / Claude · claude-sonnet-4-5"), "{html}");
    assert!(html.contains("Spawned team chats (1)"), "{html}");
    assert!(html.contains(&format!("href='/dm/{child}/stats'")), "{html}");

    // Memory Tree and Artifacts subpages also carry clickable DM / <Title> / <Section> breadcrumbs
    // without duplicated in-body Return/Back to DM links.
    for (suffix, section) in [("memory", "Memory Tree"), ("artifacts", "Artifacts")] {
        let subpage = crate::session_http::handle(&mut state, "GET", &format!("/dm/{parent}/{suffix}"), "", "", b"")
            .unwrap()
            .into_bytes();
        let subpage_html = String::from_utf8(subpage).unwrap();
        assert!(subpage_html.starts_with("HTTP/1.1 200 OK\r\n"), "{subpage_html}");
        assert!(
            subpage_html.contains(&format!(
                "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><a class='header-context-dm' href='/dm/{parent}'>{}</a><span class='slash' aria-hidden='true'>/</span><span>{section}</span></span>",
                crate::escape(&parent_title)
            )),
            "GET /dm/{{id}}/{suffix} must render DM / <Title> / {section} breadcrumb: {subpage_html}"
        );
        assert!(
            !subpage_html.contains("Return to DM") && !subpage_html.contains("Back to DM"),
            "GET /dm/{{id}}/{suffix} must not duplicate the clickable header breadcrumb: {subpage_html}"
        );
    }

    // Regression: a DM titled `{{content}}` must never trigger template double-substitution.
    state.chats.iter_mut().find(|c| c.id == parent).unwrap().name = Some("{{content}}".into());
    for (target, expected_crumb) in [
        (
            format!("/dm/{parent}"),
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>{{content}}</span></span>".to_owned(),
        ),
        (
            chat_stats_url(&parent),
            format!(
                "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><a class='header-context-dm' href='/dm/{parent}'>{{{{content}}}}</a><span class='slash' aria-hidden='true'>/</span><span>Stats</span></span>"
            ),
        ),
    ] {
        let reply = String::from_utf8(
            crate::session_http::handle(&mut state, "GET", &target, "", "", b"")
                .unwrap()
                .into_bytes(),
        )
        .unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{target}: {reply}");
        let header = reply
            .split_once("<header>")
            .and_then(|(_, rest)| rest.split_once("</header>"))
            .expect("rendered header")
            .0;
        assert!(
            header.contains(&expected_crumb),
            "{target} header must preserve literal {{{{content}}}} title: {header}"
        );
        assert!(
            !header.contains("<section class='chat-stats'>") && !header.contains("class='conversation'"),
            "{target} header must not contain substituted page body: {header}"
        );
    }
    state.chats.iter_mut().find(|c| c.id == parent).unwrap().name = None;

    // Unknown chat returns 404.
    let missing = crate::session_http::handle(&mut state, "GET", "/dm/c-999-0/stats", "", "", b"")
        .unwrap()
        .into_bytes();
    assert!(
        String::from_utf8(missing)
            .unwrap()
            .starts_with("HTTP/1.1 404 Not Found\r\n")
    );

    // DM header overflow menu links to /dm/{id}/stats next to Memory Tree.
    let controls = crate::chat::Page::of(&state, &parent).unwrap().header_controls();
    assert!(
        controls.contains(&format!(
            "<a href='/dm/{parent}/memory'>Memory Tree ↗</a><a href='/dm/{parent}/stats'>Stats ↗</a>"
        )),
        "{controls}"
    );

    // `/stats` slash command answers in-chat without queuing a run and rejects extra args.
    let runs_before = state.runtime.runs.len();
    assert!(crate::chat::send(&mut state, &parent, "/stats extra", "test").is_err());
    crate::chat::send(&mut state, &parent, "/stats", "test").unwrap();
    assert_eq!(state.runtime.runs.len(), runs_before);
    let reply = &state
        .chats
        .iter()
        .find(|c| c.id == parent)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .reply;
    assert!(
        reply.contains("1 run · 1/2 measured attempts (1 unrecorded)"),
        "{reply}"
    );
    assert!(reply.contains("2000 in (1200 cached) · 400 out"), "{reply}");
    assert!(reply.contains("4.5s elapsed"), "{reply}");
    assert!(reply.contains(&chat_stats_url(&parent)), "{reply}");
    assert!(reply.contains("Anthropic / Claude · claude-sonnet-4-5: 1/1"), "{reply}");
    assert!(reply.contains("Spawned team chats: 1"), "{reply}");
}

#[test]
fn stats_json_scoped_isolates_teams_and_grants_node_view_only_to_node_scope() {
    let mut state = crate::State::default();
    let team_a = crate::chat::create(&mut state);
    let team_a_child = crate::chat::create(&mut state);
    state
        .chats
        .iter_mut()
        .find(|c| c.id == team_a_child)
        .unwrap()
        .parent_chat = Some(team_a.clone());
    let team_b = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &team_a, "Team A root", "test").unwrap();
    crate::chat::send(&mut state, &team_a_child, "Team A child", "test").unwrap();
    crate::chat::send(&mut state, &team_b, "Team B secret", "test").unwrap();

    let now = 1_800_000_000u64;
    for (idx, input_tokens) in [(0usize, 1_000u64), (1, 500), (2, 9_000)] {
        let mut a = Attempt::new();
        a.started_unix = now - 60;
        a.status = AttemptStatus::Completed;
        a.accounting = Accounting::Reported;
        a.tokens = Some(Tokens {
            input_tokens,
            cached_input_tokens: 0,
            output_tokens: 100,
        });
        state.runtime.runs[idx].attempts.push(a);
    }

    let scoped = stats_json_scoped(&state, &serde_json::json!({}), now, UsageScope::Team(&team_a_child)).unwrap();
    assert_eq!(scoped["totals"]["input_tokens"], 1_500);
    assert_eq!(scoped["by_task"].as_array().unwrap().len(), 2);
    let chats = scoped["by_chat"].as_array().unwrap();
    assert_eq!(chats.len(), 2);
    assert!(chats.iter().all(|c| c["chat_id"] != team_b));

    assert!(
        stats_json_scoped(
            &state,
            &serde_json::json!({"chat": team_b}),
            now,
            UsageScope::Team(&team_a)
        )
        .is_err(),
        "ordinary team caller must not query unrelated chat usage"
    );

    let node = stats_json_scoped(&state, &serde_json::json!({}), now, UsageScope::Node).unwrap();
    assert_eq!(node["totals"]["input_tokens"], 10_500);
    assert_eq!(node["by_chat"].as_array().unwrap().len(), 3);
}

#[test]
fn independent_tasks_in_one_chat_have_bounded_rankings() {
    let mut state = crate::State::default();
    let chat = crate::chat::create(&mut state);
    for input_tokens in 1..=12 {
        state
            .runtime
            .enqueue("repeat".into(), crate::runtime::RunKind::Task, "test");
        let run = state.runtime.runs.last_mut().unwrap();
        run.chat_id = Some(chat.clone());
        run.attempts.push(Attempt {
            tokens: Some(Tokens {
                input_tokens,
                ..Tokens::default()
            }),
            accounting: Accounting::Reported,
            status: AttemptStatus::Completed,
            ..Attempt::default()
        });
    }
    let stats = stats_json(&state, &serde_json::json!({"chat": chat}), 0).unwrap();
    assert_eq!(stats["totals"]["tasks"], 12);
    let tasks = stats["by_task"].as_array().unwrap();
    assert_eq!(tasks.len(), 10);
    assert_eq!(tasks[0]["input_tokens"], 12);
    assert_eq!(tasks[9]["input_tokens"], 3);
}
