use super::*;
use crate::pages::shell_with;

#[test]
fn cookie_and_sidebar_parse_case_insensitively() {
    let header =
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nCoOkIe: a=1; control_sidebar=closed; control_conversations=open\r\n";
    assert_eq!(cookie(header, "control_sidebar"), Some("closed"));
    assert_eq!(cookie(header, "control_conversations"), Some("open"));
    assert_eq!(cookie(header, "missing"), None);
    assert_eq!(Sidebar::of(header), Sidebar::Closed);
    assert_eq!(
        Sidebar::of("GET / HTTP/1.1\r\nCookie: control_sidebar=open\r\n"),
        Sidebar::Open
    );
    assert_eq!(
        Sidebar::of("GET / HTTP/1.1\r\nCookie: control_sidebar=closed'><script>\r\n"),
        Sidebar::Open
    );
    assert_eq!(Sidebar::of("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n"), Sidebar::Open);
}

#[test]
fn shell_with_sets_sidebar_state_without_touching_content() {
    let snippet = "<pre><details class=\"sidebar-toggle\" open></pre>";
    let open = shell_with("monitor", snippet, Sidebar::Open);
    assert_eq!(crate::pages::shell("monitor", snippet), open);
    assert_eq!(open.matches("<details class=\"sidebar-toggle\" open>").count(), 2);

    let closed = shell_with("monitor", snippet, Sidebar::Closed);
    assert_eq!(closed.matches("<details class=\"sidebar-toggle\">").count(), 1);
    assert!(
        closed.contains(snippet),
        "content carrying the literal sidebar tag must never be altered"
    );
    assert_eq!(closed.matches("<details class=\"sidebar-toggle\" open>").count(), 1);
}

#[test]
fn respond_applies_sidebar_preference_on_shell_pages_and_never_rewrites_non_shell_html() {
    let mut initial = State::default();
    let chat = crate::chat::create(&mut initial);
    crate::chat::send(
        &mut initial,
        &chat,
        "literal tag <details class=\"sidebar-toggle\" open> stays untouched",
        "test",
    )
    .unwrap();
    let store = Store::new(initial);
    let access = access::Access::for_tests("route-test-session");
    let spawner = crate::test_support::threads();

    let fetch = |target: &str, extra_cookie: &str| {
        let header = format!(
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nCookie: control_operator=route-test-session{extra_cookie}\r\n"
        );
        let req = Request::parse(&header);
        let mut effects = Vec::new();
        String::from_utf8(respond(&req, b"", &store, &access, &spawner, &mut effects).into_bytes()).unwrap()
    };

    // Shell pages (WASM DM page and non-WASM Manage/Vault pages) respect control_sidebar=closed.
    for target in [format!("/dm/{chat}"), "/?view=monitor".into(), "/secrets".into()] {
        let default_page = fetch(&target, "");
        assert!(
            default_page.contains("<details class=\"sidebar-toggle\" open>"),
            "{target}"
        );

        let open_page = fetch(&target, "; control_sidebar=open");
        assert_eq!(open_page, default_page, "{target}");

        let closed_page = fetch(&target, "; control_sidebar=closed");
        assert!(closed_page.contains("<details class=\"sidebar-toggle\">"), "{target}");
        assert!(
            !closed_page.contains("<details class=\"sidebar-toggle\" open>"),
            "{target}"
        );
        let (head, body) = closed_page.split_once("\r\n\r\n").unwrap();
        let declared: usize = head
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse().ok())
            })
            .unwrap();
        assert_eq!(declared, body.len(), "{target}");
    }

    // Non-shell HTML (DM transcript iframe) is byte-for-byte identical regardless of cookie.
    let transcript = format!("/dm/{chat}/transcript");
    assert_eq!(
        fetch(&transcript, ""),
        fetch(&transcript, "; control_sidebar=closed"),
        "non-shell HTML must never be altered by control_sidebar"
    );
}
