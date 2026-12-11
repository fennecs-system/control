use super::*;
use crate::test_support::threads;
use serde_json::json;

/// Sends one request through the `/mcp` route: (handled, status line, body).
fn send(shared: &Store, method: &str, header: &str, body: &[u8]) -> (bool, String, String) {
    let response = handle(shared, &threads(), method, "/mcp", header, body);
    let handled = response.is_some();
    let response = String::from_utf8(response.unwrap_or_default()).unwrap();
    let status = response.lines().next().unwrap_or("").to_owned();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (handled, status, body)
}

/// The operator route's own framing answers before any tool runs.
#[test]
fn operator_mcp_http_framing_is_pinned() {
    let shared = crate::store::Store::new(State::default());
    let cases: [(&str, &str, &[u8], &str, &str); 7] = [
        (
            "GET",
            "",
            b"",
            "HTTP/1.1 405 Method Not Allowed",
            "Use MCP POST requests.",
        ),
        (
            "POST",
            "MCP-Protocol-Version: 1999-01-01\r\n",
            b"not json",
            "HTTP/1.1 400 Bad Request",
            "Unsupported MCP protocol version.",
        ),
        (
            "POST",
            "",
            b"not json",
            "HTTP/1.1 400 Bad Request",
            r#"{"error":{"code":-32700,"message":"Invalid JSON."},"id":null,"jsonrpc":"2.0"}"#,
        ),
        (
            "POST",
            "",
            br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "HTTP/1.1 202 Accepted",
            "",
        ),
        (
            "POST",
            "",
            br#"{"jsonrpc":"2.0","method":"tools/call"}"#,
            "HTTP/1.1 400 Bad Request",
            "A request ID is required.",
        ),
        (
            "POST",
            "",
            br#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
            "HTTP/1.1 400 Bad Request",
            "A request ID is required.",
        ),
        (
            "POST",
            "mcp-protocol-version: 2025-03-26\r\n",
            br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            "HTTP/1.1 200 OK",
            r#"{"id":1,"jsonrpc":"2.0","result":{}}"#,
        ),
    ];
    for (method, header, body, status, expected) in cases {
        assert_eq!(
            send(&shared, method, header, body),
            (true, status.to_owned(), expected.to_owned()),
            "{method} {header}"
        );
    }
    assert!(handle(&shared, &threads(), "POST", "/mcp/x", "", b"{}").is_none());
}

/// Toolbox calls are refused, not passed on, when they are unacknowledged
/// or name an unsupported version; packages pass such calls to the operator
/// MCP, which declines package tools.
#[test]
fn unlocked_tools_keep_their_own_checks() {
    let shared = crate::store::Store::new(State::default());
    let invalid = (
        true,
        "HTTP/1.1 400 Bad Request".to_owned(),
        "Invalid MCP request.".to_owned(),
    );
    for (header, body) in [
        (
            "",
            json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"control_web_search"}}),
        ),
        (
            "",
            json!({"jsonrpc":"1.0","id":1,"method":"tools/call","params":{"name":"control_web_search"}}),
        ),
        (
            "Mcp-Protocol-Version: 1999-01-01\r\n",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"control_web_search","arguments":{}}}),
        ),
    ] {
        assert_eq!(
            send(&shared, "POST", header, body.to_string().as_bytes()),
            invalid,
            "{body}"
        );
    }
    let (handled, status, body) = send(
        &shared,
        "POST",
        "",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"control_web_search","arguments":{}}})
            .to_string()
            .as_bytes(),
    );
    assert_eq!((handled, status.as_str()), (true, "HTTP/1.1 200 OK"));
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"Expected query and optional limit"}],"isError":true}})
    );
    let (_, status, body) = send(&shared, "POST", "", json!({"jsonrpc":"1.0","id":3,"method":"tools/call","params":{"name":"control_packages_search","arguments":{}}}).to_string().as_bytes());
    assert_eq!(
        (status.as_str(), serde_json::from_str::<Value>(&body).unwrap()),
        (
            "HTTP/1.1 200 OK",
            json!({"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"Invalid request."}})
        )
    );
    // A GitHub call by GET is not a tool call; the operator MCP refuses the method.
    let (_, status, _) = send(
        &shared,
        "GET",
        "",
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"control_github_open_pr"}})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(status, "HTTP/1.1 405 Method Not Allowed");
}

/// The whole response of a refused method, so a change to how the route
/// responds cannot move a byte.
#[test]
fn refused_method_response_bytes_are_pinned() {
    let shared = crate::store::Store::new(State::default());
    let out = handle(&shared, &threads(), "GET", "/mcp", "", b"").expect("served");
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "HTTP/1.1 405 Method Not Allowed\r\nContent-Type: text/plain\r\nContent-Length: 22\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\nContent-Security-Policy: default-src 'self'; script-src 'none'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'\r\nallow: POST\r\n\r\nUse MCP POST requests."
    );
}

/// Which operator MCP calls take the read path (`READ_TOOLS`): the state is
/// copied under the lock and the reply finished and encoded after it, behind
/// the reply gate. `chat_team` and `chat_requests` call two of them through
/// `Hive`. Tools that write stay on the locked path.
#[test]
fn read_only_tools_take_the_read_path() {
    let call = |name: &str, arguments: Value| {
        let request =
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        ReadCall::of("POST", None, &request).is_some()
    };
    for name in [
        "control_chats_list",
        "control_chat_read",
        "control_requests_list",
        "control_run_scores",
        "control_services_list",
        "control_personas_list",
        "control_persona_read",
        "control_lenses_list",
        "control_lens_read",
        "control_lenses_resolve",
        "control_knowledge_search",
        "control_knowledge_read",
        "control_knowledge_search",
        "control_rooms_list",
        "control_room_read",
        "control_artifacts_list",
        "control_artifact_read",
    ] {
        assert!(call(name, json!({})), "{name} takes the read path");
    }
    assert!(
        call("control_services_list", json!({"id":"c-1","team":true})),
        "chat_team"
    );
    // `control.intel.brief` saves the brief with `save: true`.
    for name in [
        "control_intel_brief",
        "control_services_stop",
        "control_chat_send",
        "control_chat_persona",
        "control_knowledge_propose",
        "control_room_post",
        "control_github_read",
        "unknown",
    ] {
        assert!(!call(name, json!({})), "{name} stays off the read path");
    }
    let unchecked = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"control_rooms_list"}});
    assert!(ReadCall::of("GET", None, &unchecked).is_none());
    assert!(ReadCall::of("POST", Some("1999-01-01"), &unchecked).is_none());
    assert!(ReadCall::of("POST", None, &json!({"jsonrpc":"2.0","method":"tools/call"})).is_none());
}

/// `tools/list` reads no state and takes no lock; a poisoned state still
/// answers 503, as it did under the lock.
#[test]
fn the_tool_list_needs_no_lock() {
    let shared = crate::store::Store::new(State::default());
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let held = shared.guard().unwrap();
    let out = handle(&shared, &threads(), "POST", "/mcp", "", body).expect("served");
    drop(held);
    assert!(String::from_utf8(out).unwrap().starts_with("HTTP/1.1 200 OK\r\n"));
    let _ = std::panic::catch_unwind(|| {
        let _guard = shared.guard().unwrap();
        panic!("simulate interrupted state mutation");
    });
    let (_, status, _) = send(&shared, "POST", "", body);
    assert_eq!(status, "HTTP/1.1 503 Service Unavailable");
}
