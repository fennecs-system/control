use super::*;
use std::io::{BufRead, BufReader};

fn send_raw(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn proxy_requires_local_session_unlock_and_forwards_authenticated_requests_and_sse() {
    let remote_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote_addr = remote_listener.local_addr().unwrap();
    let remote_token = "a".repeat(64);
    let local_session = "b".repeat(64);
    let unlock_token = "c".repeat(64);
    let expected_bearer = format!("Bearer {remote_token}");
    let expected_origin = format!("http://{remote_addr}");

    let remote_thread = std::thread::spawn(move || {
        // 1) Handle a privileged POST request checking injected Bearer + rewritten Origin,
        //    and verifying the local proxy cookie never leaks upstream.
        let (mut stream, _) = remote_listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("POST /dm/c-1/messages "), "{line}");
        let mut saw_bearer = false;
        let mut saw_origin = false;
        let mut length = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("authorization") && v.trim() == expected_bearer {
                    saw_bearer = true;
                }
                if k.eq_ignore_ascii_case("origin") && v.trim() == expected_origin {
                    saw_origin = true;
                }
                if k.eq_ignore_ascii_case("cookie") {
                    assert!(
                        !v.contains(LOCAL_COOKIE_NAME),
                        "local proxy cookie must never be forwarded to backend"
                    );
                }
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        assert!(saw_bearer, "proxy must inject Authorization: Bearer");
        assert!(saw_origin, "proxy must rewrite same-origin to remote backend");
        assert_eq!(body, b"message=hello");
        control_http::respond(
            &mut stream,
            "200 OK",
            "application/json",
            br#"{"ok":true}"#,
            "",
            control_http::Policy::Embedded,
        )
        .unwrap();

        // 2) Handle SSE /events stream.
        let (mut sse, _) = remote_listener.accept().unwrap();
        let mut reader = BufReader::new(sse.try_clone().unwrap());
        line.clear();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /events "), "{line}");
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
        }
        sse.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: changed\n\n")
            .unwrap();
        sse.flush().unwrap();
    });

    let local_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let local_addr = local_listener.local_addr().unwrap();
    let config = Config {
        listen: local_addr,
        remote: ServerAddress::Loopback(remote_addr),
        token: remote_token,
        auth: Arc::new(LocalAuth::fixed(&local_session, &unlock_token)),
    };
    let client = build_client(&config.remote).unwrap();

    let proxy_config = config.clone();
    let proxy_client = client.clone();
    let proxy_thread = std::thread::spawn(move || {
        for _ in 0..6 {
            let (stream, _) = local_listener.accept().unwrap();
            handle_connection(stream, &proxy_client, &proxy_config).unwrap();
        }
    });

    // 1) Unauthenticated privileged request is rejected with 401 before contacting remote.
    let unauth = send_raw(
        local_addr,
        &format!(
            "POST /dm/c-1/messages HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: http://{local_addr}\r\nContent-Length: 13\r\n\r\nmessage=hello"
        ),
    );
    assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized"), "{unauth}");

    // 2) Unauthenticated SSE /events is also rejected with 401.
    let unauth_sse = send_raw(
        local_addr,
        &format!("GET /events HTTP/1.1\r\nHost: {local_addr}\r\nAccept: text/event-stream\r\n\r\n"),
    );
    assert!(unauth_sse.starts_with("HTTP/1.1 401 Unauthorized"), "{unauth_sse}");

    // 3) Single-use /unlock/<token> mints HttpOnly SameSite=Strict local session cookie.
    let unlock_reply = send_raw(
        local_addr,
        &format!("GET /unlock/{unlock_token} HTTP/1.1\r\nHost: {local_addr}\r\n\r\n"),
    );
    assert!(unlock_reply.starts_with("HTTP/1.1 303 See Other"), "{unlock_reply}");
    assert!(
        unlock_reply.to_ascii_lowercase().contains(&format!(
            "set-cookie: {LOCAL_COOKIE_NAME}={local_session}; path=/; httponly; samesite=strict"
        )),
        "{unlock_reply}"
    );

    // 4) Reusing the single-use unlock link without the cookie fails with 401.
    let replay_unlock = send_raw(
        local_addr,
        &format!("GET /unlock/{unlock_token} HTTP/1.1\r\nHost: {local_addr}\r\n\r\n"),
    );
    assert!(
        replay_unlock.starts_with("HTTP/1.1 401 Unauthorized"),
        "{replay_unlock}"
    );

    // 5) Authenticated same-origin POST reaches the backend with injected Bearer + remote Origin.
    let post_reply = send_raw(
        local_addr,
        &format!(
            "POST /dm/c-1/messages HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: http://{local_addr}\r\nCookie: {LOCAL_COOKIE_NAME}={local_session}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 13\r\n\r\nmessage=hello"
        ),
    );
    assert!(
        post_reply.contains("200 OK") && post_reply.contains(r#"{"ok":true}"#),
        "{post_reply}"
    );

    // 6) Authenticated SSE /events relays live updates.
    let sse_reply = send_raw(
        local_addr,
        &format!(
            "GET /events HTTP/1.1\r\nHost: {local_addr}\r\nCookie: {LOCAL_COOKIE_NAME}={local_session}\r\nAccept: text/event-stream\r\n\r\n"
        ),
    );
    assert!(
        sse_reply.contains("text/event-stream") && sse_reply.contains("data: changed"),
        "{sse_reply}"
    );

    proxy_thread.join().unwrap();
    remote_thread.join().unwrap();
}

#[test]
fn proxy_restricts_opaque_origins_to_sealed_artifact_reads_without_credentials() {
    let remote_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote_addr = remote_listener.local_addr().unwrap();
    let remote_token = "a".repeat(64);
    let local_session = "b".repeat(64);
    let seal = "d".repeat(64);
    let sealed_path = format!("/dm/c-1/artifacts/render/{seal}/out-1/index.html");
    let expected_sealed_line = format!("GET {sealed_path} ");

    let remote_thread = std::thread::spawn(move || {
        // Only the sealed artifact read should ever reach the backend.
        let (mut stream, _) = remote_listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with(&expected_sealed_line), "{line}");
        let mut saw_null_origin = false;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                assert!(
                    !k.eq_ignore_ascii_case("authorization"),
                    "sealed artifact read must not carry operator Authorization"
                );
                assert!(
                    !k.eq_ignore_ascii_case("cookie"),
                    "sealed artifact read must not carry operator Cookie"
                );
                if k.eq_ignore_ascii_case("origin") {
                    assert_eq!(
                        v.trim(),
                        "null",
                        "opaque Origin: null must never be rewritten to backend origin"
                    );
                    saw_null_origin = true;
                }
            }
        }
        assert!(saw_null_origin, "Origin: null must be forwarded verbatim");
        control_http::respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            b"<p>sealed artifact</p>",
            "",
            control_http::Policy::Page,
        )
        .unwrap();
    });

    let local_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let local_addr = local_listener.local_addr().unwrap();
    let config = Config {
        listen: local_addr,
        remote: ServerAddress::Loopback(remote_addr),
        token: remote_token,
        auth: Arc::new(LocalAuth::fixed(&local_session, &"e".repeat(64))),
    };
    let client = build_client(&config.remote).unwrap();

    let proxy_config = config.clone();
    let proxy_client = client.clone();
    let proxy_thread = std::thread::spawn(move || {
        for _ in 0..4 {
            let (stream, _) = local_listener.accept().unwrap();
            handle_connection(stream, &proxy_client, &proxy_config).unwrap();
        }
    });

    // 1) Origin: null on POST /mcp is rejected with 403 even with a valid local cookie.
    let null_mcp = send_raw(
        local_addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: null\r\nCookie: {LOCAL_COOKIE_NAME}={local_session}\r\nContent-Length: 2\r\n\r\n{{}}"
        ),
    );
    assert!(null_mcp.starts_with("HTTP/1.1 403 Forbidden"), "{null_mcp}");

    // 2) Origin: null on GET / is rejected with 403 even with a valid local cookie.
    let null_home = send_raw(
        local_addr,
        &format!(
            "GET / HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: null\r\nCookie: {LOCAL_COOKIE_NAME}={local_session}\r\n\r\n"
        ),
    );
    assert!(null_home.starts_with("HTTP/1.1 403 Forbidden"), "{null_home}");

    // 3) Origin: null on GET /events is rejected with 403 even with a valid local cookie.
    let null_events = send_raw(
        local_addr,
        &format!(
            "GET /events HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: null\r\nCookie: {LOCAL_COOKIE_NAME}={local_session}\r\n\r\n"
        ),
    );
    assert!(null_events.starts_with("HTTP/1.1 403 Forbidden"), "{null_events}");

    // 4) Origin: null on a sealed artifact read succeeds WITHOUT a cookie,
    //    preserves Origin: null, and forwards NO operator credentials.
    let sealed_reply = send_raw(
        local_addr,
        &format!("GET {sealed_path} HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: null\r\n\r\n"),
    );
    assert!(
        sealed_reply.starts_with("HTTP/1.1 200 OK") && sealed_reply.contains("<p>sealed artifact</p>"),
        "{sealed_reply}"
    );

    proxy_thread.join().unwrap();
    remote_thread.join().unwrap();
}

#[test]
fn proxy_rejects_non_loopback_listen_address() {
    assert!(
        Config::load(
            "0.0.0.0:8081",
            ServerAddress::Loopback("127.0.0.1:8080".parse().unwrap())
        )
        .is_err()
    );
}
