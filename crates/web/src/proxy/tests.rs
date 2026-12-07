use super::*;
use std::io::{BufRead, BufReader};

#[test]
fn proxy_forwards_authenticated_requests_and_streams_sse() {
    let remote_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote_addr = remote_listener.local_addr().unwrap();
    let token = "a".repeat(64);
    let expected_bearer = format!("Bearer {token}");
    let expected_origin = format!("http://{remote_addr}");

    let remote_thread = std::thread::spawn(move || {
        // 1) Handle a POST request checking injected Bearer + rewritten Origin.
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
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        assert!(saw_bearer, "proxy must inject Authorization: Bearer");
        assert!(saw_origin, "proxy must rewrite Origin to remote backend");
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
        token,
    };
    let client = build_client(&config.remote).unwrap();

    // Test 1: POST through local web proxy
    let proxy_config = config.clone();
    let proxy_client = client.clone();
    let proxy_thread = std::thread::spawn(move || {
        for _ in 0..2 {
            let (stream, _) = local_listener.accept().unwrap();
            handle_connection(stream, &proxy_client, &proxy_config).unwrap();
        }
    });

    let mut browser = TcpStream::connect(local_addr).unwrap();
    let req = format!(
        "POST /dm/c-1/messages HTTP/1.1\r\nHost: {local_addr}\r\nOrigin: http://{local_addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 13\r\n\r\nmessage=hello"
    );
    browser.write_all(req.as_bytes()).unwrap();
    let mut reply = String::new();
    browser.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("200 OK") && reply.contains(r#"{"ok":true}"#), "{reply}");

    // Test 2: SSE /events relay through local web proxy
    let mut sse_browser = TcpStream::connect(local_addr).unwrap();
    let sse_req = format!("GET /events HTTP/1.1\r\nHost: {local_addr}\r\nAccept: text/event-stream\r\n\r\n");
    sse_browser.write_all(sse_req.as_bytes()).unwrap();
    let mut sse_reply = String::new();
    sse_browser.read_to_string(&mut sse_reply).unwrap();
    assert!(
        sse_reply.contains("text/event-stream") && sse_reply.contains("data: changed"),
        "{sse_reply}"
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
