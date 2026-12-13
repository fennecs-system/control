use super::*;
use serde_json::json;

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn tool_discovery_lists_and_selects_schemas() {
    let result = json!({"tools":[{"name":"control_example","description":"One\n concise description", "inputSchema":{"type":"object"}}]});
    assert_eq!(
        ToolDiscovery::parse(&words(&["--list"]))
            .unwrap()
            .render(&result)
            .unwrap(),
        "control_example\tOne concise description"
    );
    let output = ToolDiscovery::parse(&words(&["--list", "--json"]))
        .unwrap()
        .render(&result)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        result["tools"]
    );
    let output = ToolDiscovery::parse(&words(&["--schema", "control_example"]))
        .unwrap()
        .render(&result)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        result["tools"][0]["inputSchema"]
    );
    assert!(
        ToolDiscovery::parse(&words(&["--schema", "missing"]))
            .unwrap()
            .render(&result)
            .is_err()
    );
    for args in [
        vec!["--schema"],
        vec!["--list", "unexpected"],
        vec!["--schema", "name", "extra"],
    ] {
        assert!(ToolDiscovery::parse(&words(&args)).is_err());
    }
}

#[test]
fn global_flags_extract_server_origin_before_subcommand() {
    let args = words(&["control", "--server", "https://studio.local:8443", "status"]);
    let (flags, rest) = GlobalFlags::extract(&args).unwrap();
    assert_eq!(flags.server.as_deref(), Some("https://studio.local:8443"));
    assert_eq!(rest, &words(&["status"])[..]);
}

#[test]
fn thin_cli_subcommands_map_to_canonical_mcp_tools() {
    assert_eq!(
        parse_gate_command(&words(&[
            "decide",
            "port",
            "p-1",
            "allow",
            "--chat",
            "c-1",
            "--loopback"
        ]))
        .unwrap(),
        (
            "control_gate_decide",
            json!({"kind":"port","request":"p-1","decision":"allow","chat":"c-1","loopback":true})
        )
    );
    assert_eq!(
        parse_gate_command(&words(&[
            "decide",
            "grant",
            "g-1",
            "allow",
            "--chat",
            "c-1",
            "--standing"
        ]))
        .unwrap(),
        (
            "control_gate_decide",
            json!({"kind":"grant","request":"g-1","decision":"allow","chat":"c-1","seconds":-1})
        )
    );
    assert_eq!(
        parse_gate_command(&words(&[
            "decide",
            "grant",
            "g-1",
            "allow",
            "--chat",
            "c-1",
            "--seconds",
            "1800"
        ]))
        .unwrap(),
        (
            "control_gate_decide",
            json!({"kind":"grant","request":"g-1","decision":"allow","chat":"c-1","seconds":1800})
        )
    );
    assert_eq!(
        parse_bots_command(&words(&["pause", "c-bot"])).unwrap(),
        ("control_bot_manage", json!({"id":"c-bot","action":"pause"}))
    );
    assert_eq!(
        parse_rooms_command(&words(&["claims", "engineering"])).unwrap(),
        ("control_room_claims", json!({"room":"engineering"}))
    );
    assert_eq!(
        parse_knowledge_command(&words(&["graph"])).unwrap(),
        ("control_knowledge_graph", json!({}))
    );
    assert_eq!(
        parse_runs_command(&words(&["list", "--chat", "c-1", "--limit", "5"])).unwrap(),
        ("control_runs_list", json!({"chat":"c-1","limit":5}))
    );
    assert_eq!(
        parse_limits_command(&words(&["set", "--max-parallel", "6", "--steps", "48"])).unwrap(),
        (
            "control_limits_set",
            json!({"max_parallel_runs":6,"local_agent_steps":48})
        )
    );
}

#[test]
fn mcp_stdio_parses_scopes_and_server_flags() {
    assert_eq!(
        crate::mcp_stdio::parse_args(&words(&["--chat"])).unwrap().0,
        crate::mcp_stdio::Scope::Chat
    );
    assert_eq!(
        crate::mcp_stdio::parse_args(&words(&["--scope", "operator", "--server", "http://127.0.0.1:8080"])).unwrap(),
        (
            crate::mcp_stdio::Scope::Operator,
            None,
            Some("http://127.0.0.1:8080".into())
        )
    );
    assert!(crate::mcp_stdio::parse_args(&words(&["--scope", "invalid"])).is_err());
}

#[test]
fn serve_policy_enforces_loopback_by_default_and_allows_private_lan_opt_in() {
    assert!(parse_serve_command(&words(&["--listen", "0.0.0.0:8080"]), false).is_err());
    assert!(parse_serve_command(&words(&["--listen", "8.8.8.8:8080", "--allow-lan"]), false).is_err());
    let (addr, policy) = parse_serve_command(
        &words(&[
            "--listen",
            "0.0.0.0:8080",
            "--allow-lan",
            "--headless",
            "--allowed-origin",
            "https://studio.ts.net",
        ]),
        false,
    )
    .unwrap();
    assert_eq!(addr, "0.0.0.0:8080");
    assert!(policy.allow_lan);
    assert!(policy.headless);
    assert_eq!(policy.allowed_origins, vec!["https://studio.ts.net"]);
    assert!(policy.allows_host("192.168.1.50:8080"));
    assert!(policy.allows_host("mac-studio.local:8080"));
    assert!(!policy.allows_host("evil.example.com:8080"));
    assert!(policy.allows_origin("192.168.1.50:8080", "http://192.168.1.50:8080", false));
    assert!(policy.allows_origin("studio.ts.net", "https://studio.ts.net", false));

    let access = crate::access::Access::for_tests(&"a".repeat(64));
    assert!(policy.allows_target("POST", "/mcp", &access));
    assert!(policy.allows_target("GET", "/events", &access));
    assert!(policy.allows_target("GET", "/health", &access));
    assert!(!policy.allows_target("GET", "/", &access));
}

#[test]
fn web_command_parses_listen_server_and_lan_flags() {
    let args = words(&[
        "--listen",
        "127.0.0.1:9000",
        "--server",
        "http://192.168.1.50:8080",
        "--allow-lan",
    ]);
    let (listen, server, allow_lan) = parse_web_command(&args).unwrap();
    assert_eq!(listen, "127.0.0.1:9000");
    assert_eq!(server, Some("http://192.168.1.50:8080"));
    assert!(allow_lan);
}

#[test]
fn auth_connect_stores_remote_credential_by_origin_without_touching_local_session() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let root = crate::test_support::scratch("auth-connect");
    let config_dir = root.join("config");
    let state_dir = root.join("state");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state_dir)
        .unwrap();

    let local_session_path = state_dir.join("operator-session");
    let local_token = "1".repeat(64);
    std::fs::write(&local_session_path, &local_token).unwrap();
    std::fs::set_permissions(&local_session_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let remote_token = "f".repeat(64);
    let parsed = connect_auth_in(&config_dir, "http://192.168.1.50:8080", true, &remote_token).unwrap();
    assert_eq!(parsed.to_string(), "http://192.168.1.50:8080");

    // Local node's operator-session is completely untouched.
    assert_eq!(std::fs::read_to_string(&local_session_path).unwrap(), local_token);

    // Remote origin resolves its own saved credential; local loopback resolves local_token.
    assert_eq!(
        control_client::credentials::load_for_in(None, &config_dir, Some(&local_session_path), &parsed).unwrap(),
        remote_token
    );
    let loopback = ServerAddress::Loopback("127.0.0.1:8080".parse().unwrap());
    assert_eq!(
        control_client::credentials::load_for_in(None, &config_dir, Some(&local_session_path), &loopback).unwrap(),
        local_token
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn usage_and_knowledge_save_cli_parsers_map_to_canonical_mcp_tools() {
    assert_eq!(
        parse_usage_command(&words(&["--window", "24h", "--provider", "claude", "--chat", "c-1"])).unwrap(),
        (
            "control_usage_stats",
            json!({"window": "24h", "provider": "claude", "chat": "c-1"})
        )
    );
    assert!(parse_usage_command(&words(&["--unknown"])).is_err());

    let (tool, args) = parse_knowledge_command(&words(&[
        "save",
        "battle-royale-notes",
        "--type",
        "project",
        "--folder",
        "evals",
        "--description",
        "Minecraft test",
        "--base-revision",
        "2",
        "--body",
        "Hello world",
    ]))
    .unwrap();
    assert_eq!(tool, "control_knowledge_save");
    assert_eq!(
        args,
        json!({
            "name": "battle-royale-notes",
            "type": "project",
            "folder": "evals",
            "description": "Minecraft test",
            "base_revision": 2,
            "body": "Hello world",
        })
    );
}

#[test]
fn github_dispatch_and_models_list_cli_parsers_map_to_canonical_mcp_tools() {
    assert_eq!(
        parse_models_list_command(&words(&[])).unwrap(),
        ("control_models_list", json!({}))
    );
    assert!(parse_models_list_command(&words(&["extra"])).is_err());

    assert_eq!(
        parse_github_dispatch_command(&words(&["ci.yml"])).unwrap(),
        ("control_github_workflow_dispatch", json!({"workflow": "ci.yml"}))
    );
    assert_eq!(
        parse_github_dispatch_command(&words(&[
            "deploy.yml",
            "--repo",
            "fennecs-system/infra",
            "--ref",
            "release/v2",
            "--input",
            "env=prod",
            "--input",
            "flags=a=b",
        ]))
        .unwrap(),
        (
            "control_github_workflow_dispatch",
            json!({
                "workflow": "deploy.yml",
                "repository": "fennecs-system/infra",
                "ref": "release/v2",
                "inputs": {
                    "env": "prod",
                    "flags": "a=b",
                }
            })
        )
    );

    for bad in [
        vec![],
        vec!["--repo", "owner/repo"],
        vec!["ci.yml", "--input", "missing-equals"],
        vec!["ci.yml", "--input", "=no-key"],
        vec!["ci.yml", "--unknown", "x"],
    ] {
        assert!(parse_github_dispatch_command(&words(&bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn github_open_pr_cli_parser_maps_to_canonical_mcp_tool() {
    assert_eq!(
        parse_github_open_pr_command(&words(&["--head", "feat/demo", "--title", "Add demo"])).unwrap(),
        (
            "control_github_create_pr",
            json!({"head": "feat/demo", "title": "Add demo"})
        )
    );
    assert_eq!(
        parse_github_open_pr_command(&words(&[
            "--head",
            "feat/open-pr",
            "--title",
            "feat(github): open PR",
            "--body",
            "Summary body",
            "--base",
            "release/v2",
            "--draft",
            "--repo",
            "fennecs-system/control",
        ]))
        .unwrap(),
        (
            "control_github_create_pr",
            json!({
                "head": "feat/open-pr",
                "title": "feat(github): open PR",
                "body": "Summary body",
                "base": "release/v2",
                "draft": true,
                "repository": "fennecs-system/control",
            })
        )
    );
    assert_eq!(
        parse_github_open_pr_command(&words(&[
            "--head",
            "fix/bug",
            "--title",
            "Fix bug",
            "--repository",
            "fennecs-system/infra",
        ]))
        .unwrap(),
        (
            "control_github_create_pr",
            json!({
                "head": "fix/bug",
                "title": "Fix bug",
                "repository": "fennecs-system/infra",
            })
        )
    );

    for bad in [
        vec![],
        vec!["--head", "feat/x"],
        vec!["--title", "Only title"],
        vec!["--head", "", "--title", "Empty head"],
        vec!["--head", "feat/x", "--title", "   "],
        vec!["--head", "feat/x", "--title", "Ok", "--base"],
        vec!["--head", "feat/x", "--title", "Ok", "--unknown", "x"],
        vec!["positional", "--head", "feat/x", "--title", "Ok"],
    ] {
        assert!(parse_github_open_pr_command(&words(&bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn knowledge_graph_query_cli_parsers_map_to_canonical_mcp_tools() {
    assert_eq!(
        parse_knowledge_command(&words(&[
            "neighbors",
            "Auth",
            "--depth",
            "2",
            "--kind",
            "depends_on",
            "--kind",
            "supersedes",
        ]))
        .unwrap(),
        (
            "control_knowledge_neighbors",
            json!({"target": "Auth", "depth": 2, "kinds": ["depends_on", "supersedes"]})
        )
    );
    assert_eq!(
        parse_knowledge_command(&words(&["neighbors", "Auth"])).unwrap(),
        ("control_knowledge_neighbors", json!({"target": "Auth"}))
    );
    assert!(parse_knowledge_command(&words(&["neighbors"])).is_err());
    assert!(parse_knowledge_command(&words(&["neighbors", "Auth", "--depth", "0"])).is_err());
    assert!(parse_knowledge_command(&words(&["neighbors", "Auth", "--kind", "invalid"])).is_err());

    assert_eq!(
        parse_knowledge_command(&words(&["subgraph", "Auth", "Audit", "--max-nodes", "15"])).unwrap(),
        (
            "control_knowledge_subgraph",
            json!({"seeds": ["Auth", "Audit"], "max_nodes": 15})
        )
    );
    assert!(parse_knowledge_command(&words(&["subgraph"])).is_err());
    assert!(parse_knowledge_command(&words(&["subgraph", "Auth", "--max-nodes", "0"])).is_err());

    assert_eq!(
        parse_knowledge_command(&words(&["stale"])).unwrap(),
        ("control_knowledge_stale", json!({}))
    );
    assert!(parse_knowledge_command(&words(&["stale", "extra"])).is_err());
}

#[test]
fn channels_cli_parsers_map_to_canonical_mcp_tools() {
    assert_eq!(
        parse_channels_command(&words(&["bindings"])).unwrap(),
        ("control_channels_bindings", json!({}))
    );
    assert_eq!(
        parse_channels_command(&words(&["bindings", "--adapter", "discord"])).unwrap(),
        ("control_channels_bindings", json!({"adapter": "discord"}))
    );
    assert_eq!(
        parse_channels_command(&words(&[
            "bind",
            "123456789",
            "--mode",
            "mention_only",
            "--chat",
            "chat-daily",
            "--label",
            "#briefs",
            "--adapter",
            "discord",
            "--allow-sender",
            "42",
        ]))
        .unwrap(),
        (
            "control_channel_bind",
            json!({
                "channel_id": "123456789",
                "mode": "mention_only",
                "chat_id": "chat-daily",
                "label": "#briefs",
                "adapter": "discord",
                "allowed_senders": ["42"],
            })
        )
    );
    assert_eq!(
        parse_channels_command(&words(&["unbind", "123456789", "--adapter", "discord"])).unwrap(),
        (
            "control_channel_unbind",
            json!({"channel_id": "123456789", "adapter": "discord"})
        )
    );

    for bad in [
        vec![],
        vec!["unknown"],
        vec!["bindings", "--unknown", "x"],
        vec!["bind"],
        vec!["bind", "123456789"],
        vec!["bind", "123456789", "--mode", "bogus"],
        vec!["unbind"],
        vec!["unbind", "123456789", "--extra"],
    ] {
        assert!(parse_channels_command(&words(&bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn hooks_defaults_cli_parser_maps_to_canonical_mcp_tool() {
    assert_eq!(
        parse_hooks_command(&words(&[
            "defaults",
            "--pre",
            "router",
            "--post",
            "none",
            "--signal-room",
            "engineering",
        ]))
        .unwrap(),
        (
            "control_hooks_defaults",
            json!({
                "pre_turn": "router",
                "post_turn": null,
                "signal_room": "engineering",
            })
        )
    );
    assert_eq!(
        parse_hooks_command(&words(&["defaults", "--signal-room", "none"])).unwrap(),
        ("control_hooks_defaults", json!({"signal_room": null}))
    );
    assert!(parse_hooks_command(&words(&["defaults"])).is_err());
    assert!(parse_hooks_command(&words(&["defaults", "--pre"])).is_err());
    assert!(parse_hooks_command(&words(&["defaults", "--bogus", "x"])).is_err());
}

#[test]
fn lambda_and_hooks_networking_cli_parsers_validate_origins_and_secret_headers() {
    assert_eq!(
        parse_lambda_command(&words(&["run", "--list-named"])).unwrap(),
        ("control_lambda_run", json!({"list_named": true}))
    );
    assert_eq!(
        parse_lambda_command(&words(&["run", "--named", "ocr-ingest", "--input", r#"{"page":1}"#])).unwrap(),
        (
            "control_lambda_run",
            json!({"named": "ocr-ingest", "input": {"page": 1}})
        )
    );
    assert_eq!(
        parse_hooks_command(&words(&[
            "set-lambda",
            "ocr-ingest",
            "--runtime",
            "python",
            "--code",
            "print(1)",
            "--allow-origin",
            "https://api.example.com",
            "--secret-header",
            "https://api.example.com|Authorization=ocr-key|Bearer ",
        ]))
        .unwrap(),
        (
            "control_hooks_lambda_set",
            json!({
                "name": "ocr-ingest",
                "runtime": "python",
                "code": "print(1)",
                "allowed_origins": ["https://api.example.com"],
                "secret_headers": [{
                    "origin": "https://api.example.com",
                    "header": "Authorization",
                    "secret": "ocr-key",
                    "prefix": "Bearer ",
                }],
            })
        )
    );
    // Secret header without matching --allow-origin is rejected upfront.
    assert!(
        parse_hooks_command(&words(&[
            "set-lambda",
            "bad",
            "--runtime",
            "sh",
            "--code",
            "true",
            "--secret-header",
            "https://api.example.com|Authorization=ocr-key|Bearer ",
        ]))
        .is_err()
    );
}

#[test]
fn github_issues_cli_parsers_map_to_control_github_read() {
    assert_eq!(
        parse_github_issues_command(&words(&[])).unwrap(),
        (
            "control_github_read",
            json!({"query": {"section": "issues", "page": 1}})
        )
    );
    assert_eq!(
        parse_github_issues_command(&words(&["--state", "closed", "--page", "2"])).unwrap(),
        (
            "control_github_read",
            json!({"query": {"section": "issues", "state": "closed", "page": 2}})
        )
    );
    assert_eq!(
        parse_github_issue_command(&words(&["503"])).unwrap(),
        (
            "control_github_read",
            json!({"query": {"section": "issue", "issue": 503, "page": 1}})
        )
    );
    assert_eq!(
        parse_github_issue_command(&words(&["503", "--comments", "--page", "2"])).unwrap(),
        (
            "control_github_read",
            json!({"query": {"section": "issue-comments", "issue": 503, "page": 2}})
        )
    );
    assert!(parse_github_issues_command(&words(&["--state", "bogus"])).is_err());
    assert!(parse_github_issues_command(&words(&["--page", "0"])).is_err());
    assert!(parse_github_issue_command(&words(&[])).is_err());
    assert!(parse_github_issue_command(&words(&["0"])).is_err());
    assert!(parse_github_issue_command(&words(&["503", "--page", "2"])).is_err());
}

#[test]
fn factory_and_apply_cli_parsers_support_bundles_prune_export_and_destroy() {
    assert_eq!(
        parse_apply_command(&words(&["./my-factory"])).unwrap(),
        ("./my-factory", false, false)
    );
    assert_eq!(
        parse_apply_command(&words(&["./my-factory", "--dry-run", "--prune"])).unwrap(),
        ("./my-factory", true, true)
    );
    assert!(parse_apply_command(&words(&[])).is_err());

    assert_eq!(
        parse_factory_command(&words(&["export"])).unwrap(),
        FactoryCommand::Export { out: None, dir: None }
    );
    assert_eq!(
        parse_factory_command(&words(&["export", "--dir", "./out"])).unwrap(),
        FactoryCommand::Export {
            out: None,
            dir: Some("./out")
        }
    );
    assert_eq!(
        parse_factory_command(&words(&["export", "--out", "factory.json"])).unwrap(),
        FactoryCommand::Export {
            out: Some("factory.json"),
            dir: None
        }
    );
    assert!(parse_factory_command(&words(&["export", "--out", "a.json", "--dir", "./b"])).is_err());
    assert_eq!(
        parse_factory_command(&words(&["destroy", "./my-factory", "--dry-run"])).unwrap(),
        FactoryCommand::Destroy {
            path: "./my-factory",
            dry_run: true
        }
    );
    assert_eq!(
        parse_factory_command(&words(&["graph", "--search", "news"])).unwrap(),
        FactoryCommand::Graph { search: Some("news") }
    );
    assert!(parse_factory_command(&words(&["destroy"])).is_err());
}

#[test]
fn program_cli_parser_maps_status_cancel_signal_and_remove() {
    assert_eq!(
        parse_program_command(&words(&["status"])).unwrap(),
        ("control_program_status", json!({}))
    );
    assert_eq!(
        parse_program_command(&words(&["status", "wf-1"])).unwrap(),
        ("control_program_status", json!({"id": "wf-1"}))
    );
    assert_eq!(
        parse_program_command(&words(&["cancel", "wf-1", "--node", "step-a"])).unwrap(),
        (
            "control_program_control",
            json!({"id": "wf-1", "action": "cancel", "node": "step-a"})
        )
    );
    assert_eq!(
        parse_program_command(&words(&["signal", "wf-1", "watch", "--payload", r#"{"ok":true}"#])).unwrap(),
        (
            "control_program_control",
            json!({"id": "wf-1", "action": "signal", "node": "watch", "payload": {"ok": true}})
        )
    );
    assert_eq!(
        parse_program_command(&words(&["remove", "wf-1"])).unwrap(),
        ("control_program_control", json!({"id": "wf-1", "action": "remove"}))
    );
    assert!(parse_program_command(&words(&["submit"])).is_err());
    assert!(parse_program_command(&words(&["remove"])).is_err());
}

#[test]
fn server_distribution_controls_default_route_policy() {
    let args = words(&["--listen", "127.0.0.1:8080"]);
    let (_, policy) = parse_serve_command(&args, false).unwrap();
    assert_eq!(policy.headless, !cfg!(feature = "standard"));
    #[cfg(not(feature = "standard"))]
    assert!(crate::web_assets::ASSETS.is_empty());
}
