use super::*;
use crate::store::legacy_tx;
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
    let (dry, effects) = apply(&mut state, &blueprint, legacy_tx()).expect("dry run");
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
    let (applied, effects) = apply(&mut state, &real, legacy_tx()).expect("apply");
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
    let (recheck, _) = apply(&mut state, &blueprint, legacy_tx()).expect("recheck");
    assert_eq!(recheck["actions"][0]["action"], "unchanged");
    assert_eq!(recheck["actions"][1]["action"], "unchanged");

    // Updating priority and threshold plans an update and applies cleanly.
    real["blueprint"]["bots"][0]["priority"] = json!("immediate");
    real["blueprint"]["bots"][0]["surface_threshold"] = json!(80);
    let (updated, _) = apply(&mut state, &real, legacy_tx()).expect("update");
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

    let graph_reply = FACTORY_JSON.reply(&state, String::new());
    assert_eq!(graph_reply.status, "200 OK");
    assert_eq!(graph_reply.mime, "application/json");
    let parsed: Value = serde_json::from_str(&graph_reply.body).expect("valid factory json");
    assert_eq!(parsed["power"]["satisfaction_pct"], 100);

    let page_reply = FACTORY_PAGE.reply(&state, (String::new(), crate::Sidebar::Open));
    assert_eq!(page_reply.status, "200 OK");
    assert_eq!(page_reply.policy, control_http::Policy::Client);
    assert!(page_reply.body.contains("/bots/factory.json"));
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
                "name": "control.history.search",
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
