use super::*;
const PREVIEW: &str = "http://control-w1-preview.localhost:41001";
/// Every policy, the DM page's with no preview and with one.
fn policies() -> [Policy; 12] {
    [
        Policy::Page,
        Policy::Embedded,
        Policy::Chat,
        Policy::Dm(Frames::default()),
        Policy::Dm(Frames::new([PREVIEW])),
        Policy::Client,
        Policy::Restricted,
        Policy::RestrictedEmbedded,
        Policy::Access,
        Policy::Asset,
        Policy::ToolWindow,
        artifact(),
    ]
}
fn artifact() -> Policy {
    Policy::Artifact(Within::new("127.0.0.1:8080", "/dm/c-1/artifacts/render/ab12/o-1/").unwrap())
}
fn frame_src(policy: &Policy) -> Option<String> {
    policy
        .csp()
        .split("; ")
        .find(|d| d.starts_with("frame-src"))
        .map(str::to_owned)
}
#[test]
fn response_policy_and_binary_lengths_are_independent_of_routes() {
    for policy in policies() {
        let mut bytes = Vec::new();
        respond(
            &mut bytes,
            "200 OK",
            "application/octet-stream",
            &[0, 255, 1],
            "Set-Cookie: first=1\r\nSet-Cookie: second=2\r\n",
            policy.clone(),
        )
        .unwrap();
        let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let header = std::str::from_utf8(&bytes[..split]).unwrap();
        assert_eq!(&bytes[split..], &[0, 255, 1]);
        assert!(header.contains("Content-Length: 3\r\n") && header.contains("Cache-Control: no-store"));
        assert!(header.contains(&*policy.csp()));
        assert_eq!(header.matches("set-cookie:").count(), 2);
        assert_eq!(
            header.contains("'unsafe-inline'"),
            matches!(policy, Policy::ToolWindow | Policy::Artifact(_))
        );
        assert_eq!(
            header.contains("'wasm-unsafe-eval'"),
            matches!(
                policy,
                Policy::ToolWindow | Policy::Chat | Policy::Dm(_) | Policy::Client
            )
        );
        // Control still refuses to be framed by anything but itself, and
        // top-level pages not even by itself.
        assert_eq!(
            header.contains("frame-ancestors 'none'"),
            matches!(
                policy,
                Policy::Page | Policy::Client | Policy::Restricted | Policy::Access
            )
        );
        assert!(header.contains("frame-ancestors 'self'") || header.contains("frame-ancestors 'none'"));
        assert!(!policy.csp().contains('*'), "no wildcard: {}", policy.csp());
    }
}
#[test]
fn only_a_dm_page_frames_a_preview_and_only_the_origins_it_was_given() {
    for policy in policies() {
        let frames = frame_src(&policy);
        match &policy {
            Policy::Dm(given) if *given == Frames::default() => {
                assert_eq!(frames.as_deref(), Some("frame-src 'self'"), "its own panes only")
            }
            Policy::Dm(_) => assert_eq!(frames, Some(format!("frame-src 'self' {PREVIEW}"))),
            // The DMs landing frames nothing at all.
            Policy::Chat => assert_eq!(frames.as_deref(), Some("frame-src 'none'")),
            // Others keep their default-src fallback ('self' or 'none').
            _ => assert_eq!(frames, None),
        }
        if !matches!(policy, Policy::Dm(_)) {
            assert!(!policy.csp().contains("localhost"), "{policy:?}");
        }
    }
    // Another local origin, even under the same suffix or on the same host,
    // is not in the list.
    let one = Policy::Dm(Frames::new([PREVIEW])).csp().into_owned();
    for other in [
        "http://control-w2-preview.localhost:41001",
        "http://control-w1-preview.localhost:41002",
        "http://evil.localhost:41001",
        "http://localhost:41001",
    ] {
        assert!(!one.split([' ', ';']).any(|source| source == other), "{other}");
    }
}
#[test]
fn a_frame_origin_cannot_widen_or_break_the_policy() {
    for bad in [
        "http://*.localhost:41001",
        "http://x.localhost:*",
        "*",
        "'self'",
        "'unsafe-inline'",
        "https://x.localhost:1",
        "http://x.localhost:1/path",
        "http://x.localhost:1; script-src *",
        "http://x.localhost:1 http://y.localhost:2",
        "http://X.localhost:1",
        "http://x.localhost:0",
        "http://x.localhost:01",
        "http://x.localhost",
        "data:",
        "",
    ] {
        assert_eq!(Frames::new([bad]), Frames::default(), "{bad}");
    }
}
#[test]
fn the_landing_and_dm_policies_change_only_framing() {
    let before = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'";
    for (policy, frames) in [
        (Policy::Chat, " frame-src 'none';".to_owned()),
        (Policy::Dm(Frames::default()), " frame-src 'self';".to_owned()),
        (
            Policy::Dm(Frames::new([PREVIEW])),
            format!(" frame-src 'self' {PREVIEW};"),
        ),
    ] {
        assert_eq!(policy.csp().replacen(&frames, "", 1), before, "{policy:?}");
    }
}
#[test]
fn malformed_or_conflicting_headers_are_rejected_before_writing() {
    for extra in [
        "Location: /safe\nInjected: yes",
        "Content-Length: 99\r\n",
        "Bad name: x\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Content-Security-Policy: unsafe\r\n",
    ] {
        let mut bytes = Vec::new();
        assert!(respond(&mut bytes, "200 OK", "text/plain", b"body", extra, Policy::Page).is_err());
        assert!(bytes.is_empty());
    }
    let mut bytes = Vec::new();
    respond(
        &mut bytes,
        "304 Not Modified",
        "text/plain",
        b"",
        "ETag: \"revision\"\r\n",
        Policy::Embedded,
    )
    .unwrap();
    let header = String::from_utf8(bytes).unwrap();
    assert!(!header.contains("Content-Length:"));
}
#[test]
fn a_rendered_artifact_is_sandboxed_and_never_reaches_control() {
    let csp = artifact().csp().into_owned();
    let directives = csp.split("; ").collect::<Vec<_>>();
    // An opaque origin: scripts run, but no same-origin, top navigation,
    // popups, forms or modals.
    assert_eq!(directives[0], "sandbox allow-scripts");
    assert_eq!(directives[1], "default-src 'none'");
    let own = "http://127.0.0.1:8080/dm/c-1/artifacts/render/ab12/o-1/";
    for directive in &directives[2..] {
        let sources = directive.split(' ').skip(1).collect::<Vec<_>>();
        // Control is reachable only below the artifact's own files, never as 'self'.
        assert!(
            !sources.contains(&"'self'") || directive.starts_with("frame-ancestors"),
            "{directive}"
        );
        assert!(
            sources.iter().all(|s| !s.starts_with("http:") || *s == own),
            "{directive}"
        );
    }
    // Fetch, XHR, EventSource and WebSocket reach Control only below its own
    // files (a ws: URL there finds no socket), and anything else over https.
    assert!(
        directives.contains(&format!("connect-src {own} https:").as_str()),
        "{csp}"
    );
    assert!(directives.contains(&"form-action 'none'"));
    assert!(directives.contains(&"base-uri 'none'"));
    assert!(directives.contains(&"frame-ancestors 'self'"));
    let mut bytes = Vec::new();
    respond(&mut bytes, "200 OK", "text/html", b"", "", artifact()).unwrap();
    let header = String::from_utf8(bytes).unwrap();
    assert!(header.contains("Referrer-Policy: no-referrer\r\n"));
    assert!(header.contains("X-Content-Type-Options: nosniff\r\n"));
    // Readable to the opaque origin only, never with credentials, and only
    // as a simple request.
    let cors = header
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("access-control-"))
        .collect::<Vec<_>>();
    assert_eq!(cors, ["Access-Control-Allow-Origin: null"]);
}
#[test]
fn only_a_rendered_artifact_carries_a_cors_header() {
    for policy in policies() {
        let mut bytes = Vec::new();
        respond(&mut bytes, "200 OK", "text/plain", b"", "", policy.clone()).unwrap();
        let header = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
        assert_eq!(
            header.contains("access-control-"),
            matches!(policy, Policy::Artifact(_)),
            "{policy:?}"
        );
        assert!(!header.contains("access-control-allow-credentials"));
    }
    // No route can add one, for any policy.
    for extra in [
        "Access-Control-Allow-Origin: *\r\n",
        "access-control-allow-credentials: true\r\n",
        "Access-Control-Allow-Methods: POST\r\n",
        "Access-Control-Allow-Headers: x-a\r\n",
    ] {
        for policy in policies() {
            let mut bytes = Vec::new();
            assert!(
                respond(&mut bytes, "200 OK", "text/plain", b"", extra, policy).is_err(),
                "{extra}"
            );
        }
    }
}
#[test]
fn an_artifact_scope_is_an_exact_loopback_path() {
    for (host, path) in [("127.0.0.1:8080", "/a/b-1/"), ("localhost", "/a/"), ("[::1]:9", "/a/")] {
        assert!(Within::new(host, path).is_some(), "{host}{path}");
    }
    for (host, path) in [
        ("example.com", "/a/"),
        ("127.0.0.1:0", "/a/"),
        ("127.0.0.1:08", "/a/"),
        ("127.0.0.1:1 https:", "/a/"),
        ("127.0.0.1", "/"),
        ("127.0.0.1", "/a"),
        ("127.0.0.1", "/a//"),
        ("127.0.0.1", "/a;b/"),
        ("127.0.0.1", "/a b/"),
        ("127.0.0.1", "/a*/"),
        ("127.0.0.1", "/a%2e/"),
        ("127.0.0.1", "/'self'/"),
    ] {
        assert!(Within::new(host, path).is_none(), "{host}{path}");
    }
}
