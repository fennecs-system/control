//! Canonical links and retired paths through the whole request handler.
use super::*;
use crate::server::socket::handle;
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::Arc,
};

const SESSION: &str = "url-names-operator-session";

fn request(state: &Store, method: &str, target: &str, body: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let (server, _) = listener.accept().unwrap();
    let (state, access) = (state.clone(), Arc::new(access::Access::for_tests(SESSION)));
    let handler = std::thread::spawn(move || handle(server, state, access, &crate::test_support::threads()));
    let form = if body.is_empty() {
        String::new()
    } else {
        "Content-Type: application/x-www-form-urlencoded\r\n".to_owned()
    };
    write!(
        client,
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nCookie: control_operator={SESSION}\r\n{form}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    handler.join().unwrap();
    response
}

fn status_and_location(response: &str) -> (&str, Option<&str>) {
    let head = response.split("\r\n\r\n").next().unwrap();
    let status = head.lines().next().unwrap().split_once(' ').unwrap().1;
    let location = head.lines().find_map(|line| {
        line.split_once(':')
            .filter(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.trim())
    });
    (status, location)
}

/// Every `href`, `action`, `src` and refresh `url` in `html` that is a local path.
fn local_links(html: &str) -> Vec<String> {
    let mut links = Vec::new();
    for marker in ["href=", "action=", "src=", "url="] {
        for piece in html.split(marker).skip(1) {
            let piece = piece.trim_start_matches(['\'', '"']);
            let link: String = piece
                .chars()
                .take_while(|c| !matches!(c, '\'' | '"' | ' ' | '>'))
                .collect();
            if link.starts_with('/') {
                links.push(link);
            }
        }
    }
    links
}

fn fixture() -> (Store, String) {
    let mut state = State::default();
    let id = chat::create(&mut state);
    (crate::store::Store::new(state), id)
}

#[test]
fn retired_paths_do_not_redirect_or_accept_writes() {
    let (state, id) = fixture();
    for path in ["/chats", "/lenses", "/bots/history/runs", &format!("/chat/{id}")] {
        let response = request(&state, "GET", path, "");
        assert_eq!(status_and_location(&response), ("404 Not Found", None), "{path}");
    }
    for path in ["/chat", "/lenses/save", "/unknown", &format!("/chat/{id}/messages")] {
        let response = request(&state, "POST", path, "message=hello");
        assert_eq!(status_and_location(&response), ("404 Not Found", None), "{path}");
    }
}

#[test]
fn root_lands_on_a_new_dm_and_retired_queries_do_not_redirect() {
    let (state, _) = fixture();
    for target in ["/", "/?lens=research"] {
        let response = request(&state, "GET", target, "");
        assert_eq!(status_and_location(&response), ("303 See Other", Some("/dms?new=1")));
    }
    for view in ["session", "evolution", "hub", "overview", "runs", "lenses"] {
        let response = request(&state, "GET", &format!("/?view={view}&channel=..%2Ftools%0D%0A"), "");
        assert_eq!(status_and_location(&response).1, None, "{view}");
    }
}
#[test]
fn current_names_serve_and_pages_link_only_to_current_names() {
    let (state, id) = fixture();
    let pages = [
        "/?view=monitor".to_owned(),
        "/?view=agents".to_owned(),
        "/?view=rooms".to_owned(),
        "/?view=tools".to_owned(),
        "/?view=models".to_owned(),
        "/?view=providers".to_owned(),
        "/knowledge".to_owned(),
        "/bots/history".to_owned(),
        "/dms?new=1".to_owned(),
        "/dms?discuss=tools".to_owned(),
        "/dna".to_owned(),
        "/dna?new=1".to_owned(),
        format!("/dm/{id}"),
        format!("/dm/{id}/transcript"),
        format!("/dm/{id}/requests"),
        format!("/dm/{id}/artifacts"),
        format!("/dm/{id}/memory"),
        format!("/dm/{id}/memory/node"),
        format!("/dm/{id}/project"),
    ];
    for page in &pages {
        let response = request(&state, "GET", page, "");
        assert_eq!(status_and_location(&response).0, "200 OK", "GET {page}: {response}");
        let links = local_links(&response);
        assert!(
            !links.is_empty() || page.ends_with("/requests") || page.ends_with("/transcript"),
            "{page} has no links"
        );
        for link in links {
            let path = link.split(['?', '#']).next().unwrap();
            let root = path.split('/').nth(1).unwrap_or_default();
            assert!(!matches!(root, "chat" | "chats" | "lenses"), "{page} links to {link}");
            assert_ne!(path, "/bots/history/runs");
        }
    }
    let dm = request(&state, "GET", &format!("/dm/{id}"), "");
    assert!(
        dm.contains(&format!("src='/dm/{id}/transcript#latest'"))
            && dm.contains(&format!("action='/dm/{id}/messages'"))
    );
    let dna = request(&state, "GET", "/dna", "");
    assert!(dna.contains("action='/dna/save'") && dna.contains("href='/dna/export'"));
    // A new DM posted to the current list lands on its `/dm/ID` page.
    let created = request(&state, "POST", "/dms", "message=");
    assert!(
        status_and_location(&created)
            .1
            .is_some_and(|location| location.starts_with("/dm/c-")),
        "{created}"
    );
}
