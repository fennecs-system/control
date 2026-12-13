use super::*;
use serde_json::json;

#[test]
fn history_search_matches_room_posts_claims_and_filters_by_kind() {
    let mut state = State::default();
    state.collective.posts.push(
        crate::rooms::Post {
            room: "engineering".into(),
            text: "Reflink clonefile optimization reduced disk usage on Elixir builds".into(),
            chat: None,
            run: None,
            key: String::new(),
            delivery: crate::rooms::Delivery::Notify,
        }
        .into(),
    );
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: "engineering".into(),
            key: "elixir-cleanup".into(),
            owner: "chat-1".into(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: "Pruning old Elixir workspace checkpoints".into(),
            revision: 7,
            incarnation: 1,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );

    let all = history_search(&state, &json!({"query": "Elixir"})).expect("search succeeds");
    assert_eq!(all["count"], 2);

    let rooms_only = history_search(
        &state,
        &json!({"query": "Elixir", "kind": "room", "scope": "engineering"}),
    )
    .unwrap();
    assert_eq!(rooms_only["count"], 1);
    assert_eq!(rooms_only["hits"][0]["kind"], "room");

    let claims_only = history_search(&state, &json!({"query": "checkpoints", "kind": "claim"})).unwrap();
    assert_eq!(claims_only["count"], 1);
    assert_eq!(claims_only["hits"][0]["kind"], "claim");

    assert!(history_search(&state, &json!({"query": ""})).is_err());
    assert!(history_search(&state, &json!({"query": "Elixir", "kind": "bogus"})).is_err());
}

#[test]
fn blueprint_dry_run_and_idempotent_apply_and_factory_graph() {
    let tx = Tx::at(1_700_000_000_000_000_000);
    let mut state = State::default();
    let blueprint = json!({
        "dry_run": true,
        "blueprint": {
            "rooms": [{"name": "engineering/factory-ops", "notice": "Factory online"}],
            "bots": [{
                "key": "nightly-audit",
                "title": "Nightly Audit",
                "objective": "Audit open claims and report blockers.",
                "every_minutes": 60,
                "room": "engineering/factory-ops",
                "priority": "opportunistic",
                "surface_threshold": 45
            }]
        }
    });

    // Dry run plans creations without mutating state.
    let (dry, effects) = apply(&mut state, &blueprint, tx).expect("dry run");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["actions"].as_array().unwrap().len(), 2);
    assert_eq!(dry["actions"][0]["action"], "create");
    assert_eq!(dry["actions"][1]["action"], "create");
    assert!(state.chats.is_empty());
    assert!(state.collective.posts.is_empty());
    assert_eq!(effects, Effects::none());

    // Real apply creates room and opportunistic bot.
    let mut real = blueprint.clone();
    real["dry_run"] = json!(false);
    let (applied, effects) = apply(&mut state, &real, tx).expect("apply");
    assert_eq!(applied["applied"], true);
    assert_eq!(effects, Effects::wake());
    assert_eq!(state.chats.len(), 1);
    let chat_id = state.chats[0].id.clone();
    assert_eq!(state.chats[0].room.as_deref(), Some("engineering/factory-ops"));

    // Factory graph reflects machine, room belt, priority, and surface threshold.
    let graph = graph_of(&state, "", crate::bots::now_ms());
    assert_eq!(graph.power.satisfaction_pct, 100);
    assert_eq!(graph.machines.len(), 1);
    assert_eq!(graph.machines[0].id, chat_id);
    assert_eq!(graph.machines[0].priority, Priority::Opportunistic);
    assert_eq!(graph.machines[0].surface_threshold, 45);
    assert!(
        graph
            .belts
            .iter()
            .any(|b| b.from == "room:engineering/factory-ops" && b.kind == "hears")
    );

    // SVG floor renders pan/zoom canvas with machine link and priority tag.
    let html = svg::render_page(&graph, "");
    assert!(html.contains("data-canvas='center' data-canvas-grid"));
    assert!(html.contains(&format!("/dm/{chat_id}")));
    assert!(html.contains(">opp<"));

    // Re-applying identical blueprint reports unchanged.
    let (recheck, _) = apply(&mut state, &blueprint, tx).expect("recheck");
    assert_eq!(recheck["actions"][0]["action"], "unchanged");
    assert_eq!(recheck["actions"][1]["action"], "unchanged");

    // Updating priority and threshold plans an update and applies cleanly.
    real["blueprint"]["bots"][0]["priority"] = json!("immediate");
    real["blueprint"]["bots"][0]["surface_threshold"] = json!(80);
    let (updated, _) = apply(&mut state, &real, tx).expect("update");
    assert_eq!(updated["actions"][1]["action"], "update");
    let graph2 = graph_of(&state, "", crate::bots::now_ms());
    assert_eq!(graph2.machines[0].priority, Priority::Immediate);
    assert_eq!(graph2.machines[0].surface_threshold, 80);
}

#[test]
fn empty_factory_floor_renders_clear_guidance() {
    let state = State::default();
    let graph = graph_of(&state, "", 1_000);
    let html = svg::render_page(&graph, "");
    assert!(html.contains("No active bots or running workers"));
    assert!(!html.contains("data-canvas-controls='factory-floor'"));
}

#[test]
fn factory_http_and_mcp_routes_answer_graph_and_search() {
    let mut state = State::default();
    state.collective.posts.push(
        crate::rooms::Post {
            room: "engineering".into(),
            text: "Factory conveyor throughput reached steady state".into(),
            chat: None,
            run: None,
            key: String::new(),
            delivery: crate::rooms::Delivery::Notify,
        }
        .into(),
    );

    let blueprint_reply = FACTORY_JSON.reply(&state, ());
    assert_eq!(blueprint_reply.status, "200 OK");
    assert_eq!(blueprint_reply.mime, "application/json");
    let parsed_blueprint: Value = serde_json::from_str(&blueprint_reply.body).expect("valid factory blueprint json");
    assert_eq!(parsed_blueprint, export(&state).expect("export matches"));
    let _: Blueprint = serde_json::from_value(parsed_blueprint).expect("conforms to Blueprint schema");

    let graph_reply = FACTORY_GRAPH_JSON.reply(&state, String::new());
    assert_eq!(graph_reply.status, "200 OK");
    assert_eq!(graph_reply.mime, "application/json");
    let parsed_graph: Value = serde_json::from_str(&graph_reply.body).expect("valid factory graph json");
    assert_eq!(parsed_graph["power"]["satisfaction_pct"], 100);

    let page_reply = FACTORY_PAGE.reply(&state, (String::new(), crate::Sidebar::Open));
    assert_eq!(page_reply.status, "200 OK");
    assert_eq!(page_reply.policy, control_http::Policy::Client);
    assert!(page_reply.body.contains("/bots/factory.json"));
    assert!(page_reply.body.contains("/bots/factory/graph.json"));
    assert!(!page_reply.body.contains("Cooling"));
    assert!(!page_reply.body.contains("Rate-limited"));
    assert!(page_reply.body.contains(
        "<a href='/?view=agents'>Bots</a><span class='slash' aria-hidden='true'>/</span><span>Factory</span>"
    ));

    let search_rpc = crate::session_http::rpc(
        &mut state,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "control_history_search",
                "arguments": {"query": "conveyor throughput"}
            }
        }),
    );
    assert_eq!(search_rpc["result"]["isError"], json!(false));
    let payload: Value = serde_json::from_str(
        search_rpc["result"]["content"][0]["text"]
            .as_str()
            .expect("text result"),
    )
    .expect("json result");
    assert_eq!(payload["count"], 1);
}

#[test]
fn expanded_blueprint_applies_lambdas_defaults_windows_hooks_and_models_idempotently() {
    let tx = Tx::at(1_700_000_000_000_000_000);
    let mut state = State::default();
    let blueprint = json!({
        "dry_run": false,
        "blueprint": {
            "lambdas": [
                {
                    "name": "quota-router",
                    "runtime": "sh",
                    "code": "echo '{\"model\":\"codex:gpt-6.1-sol\"}'",
                    "description": "Route turns by quota"
                },
                {
                    "name": "ocr-fetch",
                    "runtime": "python",
                    "code": "print('{}')",
                    "allowed_origins": ["https://api.example.com"],
                    "secret_headers": [{
                        "origin": "https://api.example.com",
                        "header": "Authorization",
                        "secret": "ocr-key",
                        "prefix": "Bearer "
                    }]
                }
            ],
            "defaults": {
                "pre_turn": "quota-router",
                "signal_room": "engineering"
            },
            "rooms": [{"name": "engineering/desk", "notice": "Desk online"}],
            "bots": [{
                "key": "morning-news",
                "title": "Morning News",
                "objective": "Summarize daily feeds.",
                "daily_at": "08:30",
                "utc_offset_minutes": 600,
                "window_start": "08:00",
                "window_end": "22:00",
                "room": "engineering/desk",
                "model": "codex:gpt-6.1-sol",
                "pre_turn": "quota-router"
            }]
        }
    });

    let (applied, effects) = apply(&mut state, &blueprint, tx).expect("apply expanded");
    assert_eq!(applied["applied"], true);
    assert_eq!(effects, Effects::wake());
    assert!(state.hooks.lambdas.contains_key("quota-router"));
    assert_eq!(state.hooks.lambdas["ocr-fetch"].secret_headers.len(), 1);
    assert_eq!(state.hooks.default_pre_turn.as_deref(), Some("quota-router"));
    assert_eq!(state.hooks.signal_room.as_deref(), Some("engineering"));
    assert_eq!(state.chats.len(), 1);
    assert_eq!(
        state.chats[0].hooks.as_ref().and_then(|h| h.pre_turn.as_deref()),
        Some("quota-router")
    );
    let sched = serde_json::to_value(state.chats[0].scheduled_task.as_ref().expect("scheduled")).unwrap();
    assert_eq!(sched["window_start"], "08:00");
    assert_eq!(sched["window_end"], "22:00");

    // Re-planning identical blueprint reports unchanged across every resource.
    let mut dry = blueprint.clone();
    dry["dry_run"] = json!(true);
    let (recheck, _) = apply(&mut state, &dry, tx).expect("recheck");
    let actions = recheck["actions"].as_array().unwrap();
    assert!(
        actions.iter().all(|a| a["action"] == "unchanged"),
        "expected all unchanged: {actions:?}"
    );

    // Updating an existing bot's schedule & active window plans "update" and mutates both task and supervisor timer.
    let mut updated = blueprint.clone();
    updated["blueprint"]["bots"][0]["daily_at"] = json!("09:15");
    updated["blueprint"]["bots"][0]["window_start"] = json!("09:00");
    updated["blueprint"]["bots"][0]["window_end"] = json!("18:00");
    let mut updated_dry = updated.clone();
    updated_dry["dry_run"] = json!(true);
    let (plan_upd, _) = apply(&mut state, &updated_dry, tx).expect("plan schedule update");
    assert!(
        plan_upd["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["resource"] == "bot" && a["action"] == "update")
    );
    let (_, _) = apply(&mut state, &updated, tx).expect("apply schedule update");
    let sched2 = serde_json::to_value(state.chats[0].scheduled_task.as_ref().unwrap()).unwrap();
    assert_eq!(sched2["daily_at"], "09:15");
    assert_eq!(sched2["window_start"], "09:00");
    assert_eq!(sched2["window_end"], "18:00");

    // Omitting policy_bounds in a blueprint preserves existing custom operator bounds instead of resetting them.
    let custom_bounds = control_policy::SafetyBounds {
        hard_overflow_pct: 92,
        ..control_policy::SafetyBounds::default()
    };
    state.hooks.policy_bounds = Some(custom_bounds);
    let policy_bundle = control_policy::PolicyBundle {
        should_compact: control_policy::HookPolicy::new(
            vec![control_policy::Rule::new(
                control_policy::Expr::cmp("context_used_pct", control_policy::CmpOp::Ge, 92),
                true,
            )],
            false,
        ),
        compact_action: control_policy::HookPolicy::new(
            vec![],
            control_policy::CompactAction::SummarizeOlder { keep_recent: 4 },
        ),
        choose_effort: control_policy::HookPolicy::new(
            vec![control_policy::Rule::new(
                control_policy::Expr::cmp("budget_remaining_pct", control_policy::CmpOp::Lt, 10),
                control_policy::EffortLevel::Low,
            )],
            control_policy::EffortLevel::Medium,
        ),
        choose_provider: control_policy::HookPolicy::new(vec![], control_policy::ProviderChoice::Fallback),
        stop_check: control_policy::HookPolicy::new(vec![], control_policy::StopDecision::AllowStop),
    };
    let (_, _) = apply(
        &mut state,
        &json!({"dry_run": false, "blueprint": {"policy": policy_bundle}}),
        tx,
    )
    .expect("apply policy preserving bounds");
    assert_eq!(state.hooks.policy_bounds.as_ref(), Some(&custom_bounds));

    // Dry-run rejects every_minutes + utc_offset_minutes without an active window (matching live creation).
    assert!(
        apply(
            &mut state,
            &json!({
                "dry_run": true,
                "blueprint": {
                    "bots": [{
                        "key": "bad-offset",
                        "title": "Bad Offset",
                        "objective": "Invalid schedule.",
                        "every_minutes": 15,
                        "utc_offset_minutes": 600
                    }]
                }
            }),
            tx,
        )
        .is_err()
    );
}

#[test]
fn worker_factory_propose_forbids_secrets_and_applies_only_on_operator_approval() {
    let tx = Tx::at(1_700_000_000_000_000_000);
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);

    // Worker cannot propose secret_headers.
    let bad = propose_worker(
        &mut state,
        &chat,
        &json!({
            "blueprint": {
                "lambdas": [{
                    "name": "bad-net",
                    "runtime": "sh",
                    "code": "true",
                    "allowed_origins": ["https://api.example.com"],
                    "secret_headers": [{
                        "origin": "https://api.example.com",
                        "header": "Authorization",
                        "secret": "vault-secret"
                    }]
                }]
            }
        }),
        |_| Ok(()),
    );
    assert!(bad.is_err());
    assert!(state.factory_proposals.is_empty());

    let blueprint = json!({
        "lambdas": [{
            "name": "router-proposal",
            "runtime": "sh",
            "code": "echo '{}'"
        }],
        "bots": [{
            "key": "proposed-bot",
            "title": "Proposed Bot",
            "objective": "Run periodic checks.",
            "every_minutes": 30,
            "window_start": "09:00",
            "window_end": "17:00",
            "pre_turn": "router-proposal"
        }]
    });

    // dry_run validates and returns actions without queueing a gate.
    let dry = propose_worker(
        &mut state,
        &chat,
        &json!({"dry_run": true, "blueprint": blueprint}),
        |_| Ok(()),
    )
    .expect("dry run");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["valid"], true);
    assert!(state.factory_proposals.is_empty());

    // Live proposal queues an operator gate without mutating live bots/lambdas yet.
    let queued = propose_worker(
        &mut state,
        &chat,
        &json!({"summary": "Deploy router and bot", "blueprint": blueprint}),
        |_| Ok(()),
    )
    .expect("queued");
    assert_eq!(queued["approval_required"], true);
    let proposal_id = queued["proposal_id"].as_str().unwrap().to_owned();
    assert_eq!(state.factory_proposals.len(), 1);
    assert!(!state.hooks.lambdas.contains_key("router-proposal"));
    assert_eq!(state.chats.len(), 1);

    // Pending proposal shows up in operator Gates::of under kind="factory".
    let gates = crate::inference::Gates::of(&state, crate::design::UnixSeconds::now()).authorized();
    assert!(
        gates["gates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "factory" && g["request"] == proposal_id)
    );

    // Operator denies -> removed cleanly, nothing applied.
    let (denied, _) = decide_operator(&mut state, &proposal_id, false, tx).expect("deny");
    assert_eq!(denied["decision"], "deny");
    assert!(state.factory_proposals.is_empty());
    assert!(!state.hooks.lambdas.contains_key("router-proposal"));

    // Queue again and approve -> atomically creates lambda + bot.
    let queued2 = propose_worker(
        &mut state,
        &chat,
        &json!({"summary": "Deploy router and bot", "blueprint": blueprint}),
        |_| Ok(()),
    )
    .expect("queued2");
    let proposal_id2 = queued2["proposal_id"].as_str().unwrap().to_owned();
    let (approved, effects) = decide_operator(&mut state, &proposal_id2, true, tx).expect("allow");
    assert_eq!(approved["decision"], "allow");
    assert_eq!(effects, Effects::wake());
    assert!(state.factory_proposals.is_empty());
    assert!(state.hooks.lambdas.contains_key("router-proposal"));
    assert_eq!(state.chats.len(), 2);
}

#[test]
fn factory_schema_json_matches_blueprint_serde_and_examples_validate() {
    use std::collections::BTreeSet;

    let raw = include_str!("../../docs/factory.schema.json");
    let schema: Value = serde_json::from_str(raw).expect("valid factory.schema.json");
    assert_eq!(schema["x-spec"], "control-factory/v1");

    let assert_keys = |obj: &Value, expected: &[&str], label: &str| {
        let actual: BTreeSet<&str> = obj
            .as_object()
            .unwrap_or_else(|| panic!("{label} missing properties object"))
            .keys()
            .map(String::as_str)
            .collect();
        let want: BTreeSet<&str> = expected.iter().copied().collect();
        assert_eq!(actual, want, "schema property mismatch for {label}");
    };

    assert_keys(
        &schema["properties"],
        &[
            "lambdas",
            "policy",
            "policy_file",
            "policy_bounds",
            "defaults",
            "rooms",
            "bots",
        ],
        "Blueprint",
    );
    let root_all_of = schema["allOf"].as_array().expect("root allOf");
    assert_eq!(root_all_of[0]["not"]["required"], json!(["policy", "policy_file"]));
    assert_eq!(root_all_of[1]["if"]["required"], json!(["policy_bounds"]));

    let defs = &schema["$defs"];
    assert_keys(
        &defs["LambdaSpec"]["properties"],
        &[
            "name",
            "runtime",
            "code",
            "code_file",
            "timeout_seconds",
            "memory_mb",
            "description",
            "allowed_origins",
            "secret_headers",
        ],
        "LambdaSpec",
    );
    assert_eq!(
        defs["LambdaSpec"]["oneOf"],
        json!([{"required": ["code"]}, {"required": ["code_file"]}])
    );
    assert_keys(
        &defs["SecretHeader"]["properties"],
        &["origin", "header", "secret", "prefix"],
        "SecretHeader",
    );
    assert_keys(
        &defs["DefaultsSpec"]["properties"],
        &["pre_turn", "post_turn", "signal_room"],
        "DefaultsSpec",
    );
    assert_keys(&defs["RoomSpec"]["properties"], &["name", "notice"], "RoomSpec");
    assert_keys(
        &defs["BotSpec"]["properties"],
        &[
            "key",
            "title",
            "objective",
            "context",
            "every_minutes",
            "daily_at",
            "cron",
            "timezone",
            "concurrency_policy",
            "starting_deadline_seconds",
            "run_now",
            "utc_offset_minutes",
            "window_start",
            "window_end",
            "model",
            "pre_turn",
            "post_turn",
            "genes",
            "room",
            "priority",
            "surface_threshold",
        ],
        "BotSpec",
    );
    assert_keys(
        &defs["SafetyBounds"]["properties"],
        &[
            "hard_overflow_pct",
            "min_compact_cooldown",
            "min_pinned_turns",
            "low_budget_pct",
            "max_stop_refusals",
        ],
        "SafetyBounds",
    );
    assert_keys(
        &defs["PolicyBundle"]["properties"],
        &[
            "should_compact",
            "compact_action",
            "choose_effort",
            "choose_provider",
            "stop_check",
        ],
        "PolicyBundle",
    );

    // Check exact numeric bounds match compiled Rust validation constants.
    let lambda_props = &defs["LambdaSpec"]["properties"];
    assert_eq!(lambda_props["name"]["pattern"], "^[a-z][a-z0-9_-]{0,63}$");
    assert_eq!(lambda_props["code"]["maxLength"], crate::lambdas::MAX_CODE_BYTES);
    assert_eq!(
        lambda_props["timeout_seconds"]["minimum"],
        crate::lambdas::MIN_LAMBDA_TIMEOUT_SECONDS
    );
    assert!(lambda_props["timeout_seconds"].get("maximum").is_none());
    assert_eq!(
        lambda_props["memory_mb"]["minimum"],
        crate::lambdas::MIN_SCRIPT_LAMBDA_MEMORY_MB
    );
    assert!(lambda_props["memory_mb"].get("maximum").is_none());
    assert_eq!(
        defs["LambdaSpec"]["then"]["properties"]["memory_mb"]["minimum"],
        control_program::MIN_RUST_LAMBDA_MEMORY_MB
    );
    assert!(
        defs["LambdaSpec"]["then"]["properties"]["memory_mb"]
            .get("maximum")
            .is_none()
    );
    assert_eq!(
        lambda_props["description"]["maxLength"],
        crate::hooks::MAX_DESCRIPTION_CHARS
    );
    assert_eq!(
        lambda_props["allowed_origins"]["maxItems"],
        crate::lambdas::MAX_ALLOWED_ORIGINS
    );
    assert_eq!(
        lambda_props["secret_headers"]["maxItems"],
        crate::lambdas::MAX_SECRET_HEADERS
    );
    assert_eq!(
        defs["BotSpec"]["properties"]["title"]["maxLength"],
        crate::callsigns::MAX_NAME
    );
    // Verify structural relationship rules inside BotSpec.allOf (not just entry count).
    let bot_all_of = defs["BotSpec"]["allOf"].as_array().expect("BotSpec.allOf");
    assert_eq!(bot_all_of.len(), 4);
    assert_eq!(bot_all_of[0]["oneOf"][0]["required"], json!(["every_minutes"]));
    assert_eq!(bot_all_of[0]["oneOf"][1]["required"], json!(["daily_at"]));
    assert_eq!(bot_all_of[0]["oneOf"][2]["required"], json!(["cron"]));
    assert_eq!(bot_all_of[1]["if"]["required"], json!(["window_start"]));
    assert_eq!(bot_all_of[1]["then"]["required"], json!(["window_end"]));
    assert_eq!(bot_all_of[2]["if"]["required"], json!(["window_end"]));
    assert_eq!(bot_all_of[2]["then"]["required"], json!(["window_start"]));
    assert_eq!(bot_all_of[3]["if"]["required"], json!(["utc_offset_minutes"]));
    assert_eq!(bot_all_of[3]["then"]["anyOf"][0]["required"], json!(["daily_at"]));
    assert_eq!(bot_all_of[3]["then"]["anyOf"][1]["required"], json!(["cron"]));
    assert_eq!(bot_all_of[3]["then"]["anyOf"][2]["required"], json!(["window_start"]));
    assert!(
        defs["DefaultsSpec"]["properties"]["signal_room"]["description"]
            .as_str()
            .unwrap()
            .contains(&format!("latest {} posts", crate::hooks::MAX_SIGNAL_POSTS))
    );

    // Check serialized Rust types match their schema property sets (including nested PolicyBundle hook rules).
    let serialized_bounds = serde_json::to_value(control_policy::SafetyBounds::default()).unwrap();
    let bounds_keys: Vec<&str> = serialized_bounds
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_keys(
        &defs["SafetyBounds"]["properties"],
        &bounds_keys,
        "serialized SafetyBounds",
    );

    let serialized_policy = serde_json::to_value(control_policy::PolicyBundle::default_safe()).unwrap();
    let policy_keys: Vec<&str> = serialized_policy
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_keys(
        &defs["PolicyBundle"]["properties"],
        &policy_keys,
        "serialized PolicyBundle",
    );
    for hook in &policy_keys {
        let hook_schema = &defs["PolicyBundle"]["properties"][*hook];
        assert_keys(&hook_schema["properties"], &["rules", "default"], hook);
        assert_keys(
            &hook_schema["properties"]["rules"]["items"]["properties"],
            &["when", "then"],
            hook,
        );
    }

    let serialized_secret = serde_json::to_value(crate::lambdas::SecretHeader {
        origin: crate::web_access::Origin::try_from("https://api.example.com".to_owned()).unwrap(),
        header: "Authorization".into(),
        secret: "k".into(),
        prefix: "Bearer ".into(),
    })
    .unwrap();
    let secret_keys: Vec<&str> = serialized_secret
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_keys(
        &defs["SecretHeader"]["properties"],
        &secret_keys,
        "serialized SecretHeader",
    );

    // Verify every serialized variant of Expr (including cmp), CompactAction, ProviderChoice, and StopDecision
    // matches an object/const branch in its $defs oneOf schema.
    let assert_matches_one_of = |def_name: &str, samples: Vec<Value>| {
        let branches = defs[def_name]["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("{def_name} missing oneOf"));
        for sample in samples {
            let matched = branches.iter().any(|branch| match &sample {
                Value::String(s) => branch["const"].as_str() == Some(s.as_str()),
                Value::Object(map) => {
                    let Some(props) = branch["properties"].as_object() else {
                        return false;
                    };
                    if !(map.len() == props.len() && map.keys().all(|k| props.contains_key(k))) {
                        return false;
                    }
                    let consts_match = props.iter().all(|(k, v)| match v.get("const") {
                        Some(c) => map.get(k) == Some(c),
                        None => true,
                    });
                    let nested_match = map.iter().all(|(k, val)| {
                        match (val.as_object(), props[k].get("properties").and_then(Value::as_object)) {
                            (Some(inner), Some(inner_props)) => {
                                inner.len() == inner_props.len() && inner.keys().all(|ik| inner_props.contains_key(ik))
                            }
                            _ => true,
                        }
                    });
                    consts_match && nested_match
                }
                _ => false,
            });
            assert!(matched, "{def_name} schema missing serialized variant: {sample}");
        }
    };

    assert_matches_one_of(
        "Expr",
        vec![
            serde_json::to_value(control_policy::Expr::True).unwrap(),
            serde_json::to_value(control_policy::Expr::False).unwrap(),
            serde_json::to_value(control_policy::Expr::cmp("x", control_policy::CmpOp::Ge, 1)).unwrap(),
            serde_json::to_value(control_policy::Expr::bool_field("b")).unwrap(),
            serde_json::to_value(control_policy::Expr::and(vec![control_policy::Expr::True])).unwrap(),
            serde_json::to_value(control_policy::Expr::or(vec![control_policy::Expr::False])).unwrap(),
            serde_json::to_value(control_policy::Expr::negate(control_policy::Expr::True)).unwrap(),
        ],
    );
    assert_matches_one_of(
        "CompactAction",
        vec![
            serde_json::to_value(control_policy::CompactAction::KeepRecent { turns: 4 }).unwrap(),
            serde_json::to_value(control_policy::CompactAction::SummarizeOlder { keep_recent: 4 }).unwrap(),
            serde_json::to_value(control_policy::CompactAction::DropStaleArtifacts { keep_recent: 4 }).unwrap(),
            serde_json::to_value(control_policy::CompactAction::NoOp).unwrap(),
        ],
    );
    assert_matches_one_of(
        "ProviderChoice",
        vec![
            serde_json::to_value(control_policy::ProviderChoice::Prefer("codex:gpt-6.1-sol".into())).unwrap(),
            serde_json::to_value(control_policy::ProviderChoice::Fallback).unwrap(),
            serde_json::to_value(control_policy::ProviderChoice::CheapestAvailable).unwrap(),
            serde_json::to_value(control_policy::ProviderChoice::LowestLatency).unwrap(),
        ],
    );
    assert_matches_one_of(
        "StopDecision",
        vec![
            serde_json::to_value(control_policy::StopDecision::AllowStop).unwrap(),
            serde_json::to_value(control_policy::StopDecision::Continue {
                reason: "keep going".into(),
            })
            .unwrap(),
        ],
    );

    // Deserialize and validate every embedded example against Blueprint & validate_blueprint_for.
    let examples = schema["examples"].as_array().expect("examples array");
    assert!(examples.len() >= 2);
    let state = State::default();
    for (idx, example) in examples.iter().enumerate() {
        let blueprint: Blueprint = serde_json::from_value(example.clone())
            .unwrap_or_else(|err| panic!("example[{idx}] failed Blueprint deserialization: {err}"));
        validate_blueprint_for(&state, &blueprint, true, false)
            .unwrap_or_else(|err| panic!("example[{idx}] failed operator validation: {err}"));
        let has_secrets = blueprint.lambdas.iter().any(|l| !l.secret_headers.is_empty());
        assert_eq!(
            validate_blueprint_for(&state, &blueprint, false, false).is_ok(),
            !has_secrets,
            "example[{idx}] worker validation mismatch (has_secrets={has_secrets})"
        );
    }
}

#[test]
fn factory_export_round_trips_idempotently_and_destroy_and_prune_work_atomically() {
    let mut state = State::default();
    let tx = crate::application::runs::Tx::at(1_700_000_000_000);
    let bp = json!({
        "lambdas": [
            {
                "name": "route_quota",
                "runtime": "python",
                "code": "import json\nprint(json.dumps({}))\n",
                "timeout_seconds": 15,
                "description": "Route by quota"
            },
            {
                "name": "extra_helper",
                "runtime": "sh",
                "code": "echo ok\n",
                "timeout_seconds": 10
            }
        ],
        "policy": serde_json::to_value(control_policy::PolicyBundle::default_safe()).unwrap(),
        "defaults": {
            "pre_turn": "route_quota",
            "signal_room": "general"
        },
        "rooms": [
            {"name": "general"}
        ],
        "bots": [
            {
                "key": "news-worker",
                "title": "News",
                "objective": "Summarize updates",
                "every_minutes": 30,
                "window_start": "09:00",
                "window_end": "17:00",
                "utc_offset_minutes": 600,
                "pre_turn": "route_quota",
                "room": "general",
                "priority": "normal",
                "surface_threshold": 40
            },
            {
                "key": "extra-bot",
                "title": "Extra",
                "objective": "Extra job",
                "every_minutes": 60,
                "pre_turn": "extra_helper"
            }
        ]
    });

    let (applied, _) = apply(&mut state, &json!({"blueprint": bp}), tx).unwrap();
    assert_eq!(applied["applied"], true);

    // Export live state and confirm re-planning against the same state is 100% unchanged.
    let exported = export(&state).unwrap();
    let re_plan = plan_only(&state, &json!({"blueprint": exported})).unwrap();
    let actions = re_plan["actions"].as_array().unwrap();
    assert!(!actions.is_empty());
    assert!(
        actions.iter().all(|a| a["action"] == "unchanged"),
        "expected all unchanged on export round-trip, got: {actions:?}"
    );

    // Exported blueprint applies cleanly into a fresh State and reproduces identical resources.
    let mut fresh = State::default();
    let _ = apply(&mut fresh, &json!({"blueprint": exported}), tx).unwrap();
    assert_eq!(export(&fresh).unwrap(), exported);

    // Apply with prune=true shrinks to a subset (dropping extra-bot, extra_helper, policy, defaults).
    let subset = json!({
        "lambdas": [
            {
                "name": "route_quota",
                "runtime": "python",
                "code": "import json\nprint(json.dumps({}))\n",
                "timeout_seconds": 15,
                "description": "Route by quota"
            }
        ],
        "bots": [
            {
                "key": "news-worker",
                "title": "News",
                "objective": "Summarize updates",
                "every_minutes": 30,
                "window_start": "09:00",
                "window_end": "17:00",
                "utc_offset_minutes": 600,
                "pre_turn": "route_quota",
                "room": "general",
                "priority": "normal",
                "surface_threshold": 40
            }
        ]
    });
    let prune_plan = plan_only(&state, &json!({"blueprint": subset, "prune": true})).unwrap();
    let prune_actions = prune_plan["actions"].as_array().unwrap();
    assert!(
        prune_actions
            .iter()
            .any(|a| a["resource"] == "bot" && a["key"] == "extra-bot" && a["action"] == "prune")
    );
    assert!(
        prune_actions
            .iter()
            .any(|a| a["resource"] == "lambda" && a["key"] == "extra_helper" && a["action"] == "delete")
    );
    assert!(
        prune_actions
            .iter()
            .any(|a| a["resource"] == "policy" && a["action"] == "clear")
    );
    assert!(
        prune_actions
            .iter()
            .any(|a| a["resource"] == "defaults" && a["action"] == "clear")
    );

    let _ = apply(&mut state, &json!({"blueprint": subset, "prune": true}), tx).unwrap();
    assert!(!state.hooks.lambdas.contains_key("extra_helper"));
    assert!(state.hooks.lambdas.contains_key("route_quota"));
    assert!(state.hooks.policy.is_none());
    assert!(state.hooks.default_pre_turn.is_none());
    assert!(
        !state
            .chats
            .iter()
            .any(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == "extra-bot"))
    );

    // Destroy dry-run previews teardown without mutating state.
    let dplan = destroy_plan_only(&state, &json!({"blueprint": subset})).unwrap();
    assert_eq!(dplan["dry_run"], true);
    assert!(state.hooks.lambdas.contains_key("route_quota"));

    // Destroy tears down the remaining bot and lambda cleanly.
    let (destroyed, _) = destroy(&mut state, &json!({"blueprint": subset}), tx).unwrap();
    assert_eq!(destroyed["destroyed"], true);
    assert!(state.hooks.lambdas.is_empty());
    assert!(
        !state
            .chats
            .iter()
            .any(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == "news-worker"))
    );
}

#[test]
fn prune_replaces_lambdas_at_full_capacity_and_checkpoint_restores_abandoned_claims() {
    let mut state = State::default();
    let tx = crate::application::runs::Tx::at(1_700_000_000_000);

    // Fill the lambda registry to MAX_NAMED_LAMBDAS (64).
    for i in 0..crate::hooks::MAX_NAMED_LAMBDAS {
        let name = format!("old_{i:02}");
        let _ = crate::hooks::lambda_set(
            &mut state,
            &json!({"name": name, "runtime": "sh", "code": "echo old\n"}),
        )
        .unwrap();
    }
    assert_eq!(state.hooks.lambdas.len(), crate::hooks::MAX_NAMED_LAMBDAS);

    // Prune all 64 old lambdas and install a brand-new lambda in one atomic apply.
    let replacement = json!({
        "lambdas": [
            {"name": "fresh_only", "runtime": "sh", "code": "echo fresh\n"}
        ],
        "bots": [
            {
                "key": "claimer",
                "title": "Claimer",
                "objective": "Hold a claim",
                "every_minutes": 30,
                "room": "general"
            }
        ]
    });
    let _ = apply(&mut state, &json!({"blueprint": replacement, "prune": true}), tx).unwrap();
    assert_eq!(state.hooks.lambdas.len(), 1);
    assert!(state.hooks.lambdas.contains_key("fresh_only"));

    // Give the bot a room claim, capture a chat::Checkpoint (as session_http::staged does),
    // run destroy (which abandons the claim and bumps claim_seq), then restore to simulate save failure.
    let bot_chat_id = state
        .chats
        .iter()
        .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == "claimer"))
        .unwrap()
        .id
        .clone();
    crate::rooms::claims::call(
        &mut state,
        &bot_chat_id,
        "general",
        &json!({"key": "work-item", "action": "acquire", "note": "holding item"}),
    )
    .unwrap();
    let claim_seq_before = state.collective.claim_seq;
    let claims_before = state.collective.claims.clone();

    let targets: HashSet<&str> = [bot_chat_id.as_str()].into_iter().collect();
    let checkpoint = crate::chat::Checkpoint::capture(&state, &targets);
    let _ = destroy(&mut state, &json!({"blueprint": replacement}), tx).unwrap();
    assert_ne!(state.collective.claim_seq, claim_seq_before);

    checkpoint.restore(&mut state);
    assert_eq!(state.collective.claim_seq, claim_seq_before);
    assert_eq!(*state.collective.claims, *claims_before);
    assert!(state.hooks.lambdas.contains_key("fresh_only"));
    assert!(
        state
            .chats
            .iter()
            .any(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == "claimer"))
    );
}

#[test]
fn cron_bot_in_factory_blueprint_applies_exports_and_previews_next_runs() {
    let mut state = State::default();
    let tx = crate::application::runs::Tx::at(1_700_000_000_000);
    let bp = json!({
        "bots": [
            {
                "key": "weekday-standup",
                "title": "Standup",
                "objective": "Run weekday morning triage",
                "cron": "0 9 * * mon-fri",
                "timezone": "+10:00",
                "concurrency_policy": "allow",
                "starting_deadline_seconds": 300
            }
        ]
    });

    let (applied, _) = apply(&mut state, &json!({"blueprint": bp}), tx).unwrap();
    assert_eq!(applied["applied"], true);

    let exported = export(&state).unwrap();
    assert_eq!(exported["bots"][0]["cron"], "0 9 * * mon-fri");
    assert_eq!(exported["bots"][0]["timezone"], "+10:00");
    assert_eq!(exported["bots"][0]["concurrency_policy"], "allow");
    assert_eq!(exported["bots"][0]["starting_deadline_seconds"], 300);

    // Re-planning exported blueprint is 100% unchanged.
    let re_plan = plan_only(&state, &json!({"blueprint": exported})).unwrap();
    assert!(
        re_plan["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["action"] == "unchanged")
    );

    // control_bots_list exposes next_runs_unix (5 preview timestamps) & definition_revision.
    let listed = crate::operator_tools::bots_list(&state);
    let bot_entry = &listed["bots"][0];
    assert_eq!(bot_entry["next_runs_unix"].as_array().unwrap().len(), 5);
    assert_eq!(bot_entry["definition_revision"], 1);

    // Cron bot WITH an active window (nonzero utc_offset_minutes + timezone) round-trips
    // cleanly through both Task serde persistence and factory::export / plan_only.
    let bp_window = json!({
        "bots": [
            {
                "key": "cron-with-window",
                "title": "Windowed",
                "objective": "Run during window",
                "cron": "*/15 * * * *",
                "timezone": "+10:00",
                "window_start": "09:00",
                "window_end": "17:00",
                "utc_offset_minutes": 600
            }
        ]
    });
    let _ = apply(&mut state, &json!({"blueprint": bp_window}), tx).unwrap();
    let task_json = serde_json::to_value(
        state
            .chats
            .iter()
            .find(|c| {
                c.scheduled_task
                    .as_deref()
                    .is_some_and(|t| t.key() == "cron-with-window")
            })
            .unwrap()
            .scheduled_task
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    let _: crate::bots::scheduled::Task = serde_json::from_value(task_json).unwrap();
    // UTC cron bot WITH a nonzero active window offset preserves explicit "UTC" on export.
    let bp_utc_window = json!({
        "bots": [
            {
                "key": "utc-cron-window",
                "title": "UtcWin",
                "objective": "Run UTC cron in local window",
                "cron": "0 9 * * *",
                "timezone": "UTC",
                "window_start": "09:00",
                "window_end": "17:00",
                "utc_offset_minutes": 600
            }
        ]
    });
    let _ = apply(&mut state, &json!({"blueprint": bp_utc_window}), tx).unwrap();
    let exported_all = export(&state).unwrap();
    let utc_bot = exported_all["bots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["key"] == "utc-cron-window")
        .unwrap();
    assert_eq!(utc_bot["timezone"], "UTC");
    assert_eq!(utc_bot["utc_offset_minutes"], 600);
    let re_plan_all = plan_only(&state, &json!({"blueprint": exported_all})).unwrap();
    assert!(
        re_plan_all["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["action"] == "unchanged")
    );
}
