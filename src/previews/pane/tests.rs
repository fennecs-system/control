//! The Preview drawer's rules, proven through the whole request handler: it
//! lists only this chat's previews, gives an address only to a running one
//! and only at the origin its start produced, and the DM page may frame
//! only such origins.
use super::super::{Preview, PreviewStatus, name, origin};
use crate::artifacts::pane::tests::{exchange, get};
use crate::{State, store::Store, usage::Attempt};
use control_context::preview_view::{Address, Listing, State as View};

fn preview(chat: &str, workspace: &str, status: PreviewStatus, url: Option<String>) -> Preview {
    let attempt = Attempt {
        workspace_id: Some(workspace.into()),
        ..Default::default()
    };
    let id = name(&attempt).unwrap();
    Preview {
        id,
        chat: chat.into(),
        attempt,
        port: 3000,
        command_hash: "hash".into(),
        container_id: Some("a".repeat(64)),
        url,
        status,
        stopped: Default::default(),
    }
}
/// Chat `chat` with one preview in each state (and one whose saved URL is
/// not its own origin), and chat `other` with a running preview.
struct Seeded {
    state: State,
    chat: String,
    other: String,
}
fn seeded() -> Seeded {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let other = crate::chat::create(&mut state);
    let own = |workspace: &str, port| Some(origin(&format!("control-{workspace}-preview"), port));
    [
        preview(&chat, "live", PreviewStatus::Running, own("live", 41001)),
        preview(&chat, "booting", PreviewStatus::Preparing, own("booting", 41002)),
        preview(&chat, "broken", PreviewStatus::Failed, own("broken", 41003)),
        preview(&chat, "lost", PreviewStatus::Unavailable, own("lost", 41004)),
        preview(&chat, "done", PreviewStatus::Stopped, own("done", 41005)),
        // A record whose URL an agent could have shaped is never framed.
        preview(
            &chat,
            "forged",
            PreviewStatus::Running,
            Some("http://127.0.0.1:8080/dm/x".into()),
        ),
        preview(&chat, "borrowed", PreviewStatus::Running, own("live", 41001)),
        preview(&other, "theirs", PreviewStatus::Running, own("theirs", 41006)),
    ]
    .into_iter()
    .for_each(|preview| state.previews.push(preview));
    Seeded { state, chat, other }
}
fn listing(state: &Store, chat: &str) -> Listing {
    let answer = get(state, &format!("/dm/{chat}/previews/list"));
    assert_eq!(answer.status(), "HTTP/1.1 200 OK");
    assert_eq!(answer.header("content-type"), Some("application/json"));
    // Data, not a page: nothing in it runs or frames.
    assert_eq!(
        answer.header("content-security-policy"),
        Some("default-src 'none'; frame-ancestors 'none'")
    );
    serde_json::from_slice(&answer.body).unwrap()
}

#[test]
fn document_snapshots_are_scoped_to_their_conversation() {
    let Seeded { mut state, chat, other } = seeded();
    state
        .chats
        .iter_mut()
        .find(|session| session.id == chat)
        .unwrap()
        .document_previews
        .push(control_context::preview_view::Document {
            id: "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd".into(),
            title: "Plan".into(),
            text: "<script>untrusted text</script>".into(),
            truncated: false,
        });
    let shared = Store::new(state);
    assert_eq!(
        listing(&shared, &chat).documents[0].text,
        "<script>untrusted text</script>"
    );
    assert!(listing(&shared, &other).documents.is_empty());
}

#[test]
fn only_this_chats_running_previews_get_an_address_and_only_their_own() {
    let seeded = seeded();
    let state = Store::new(seeded.state);
    let listed = listing(&state, &seeded.chat)
        .endpoints
        .into_iter()
        .map(|endpoint| (endpoint.id, endpoint.state))
        .collect::<Vec<_>>();
    let address = |url: &str| View::Running {
        address: Address::try_from(url.to_owned()).unwrap(),
    };
    assert_eq!(
        listed,
        [
            (
                "control-live-preview".to_owned(),
                address("http://control-live-preview.localhost:41001/")
            ),
            ("control-booting-preview".to_owned(), View::Preparing),
            ("control-broken-preview".to_owned(), View::Failed),
            ("control-lost-preview".to_owned(), View::Unavailable),
            // Running, but its URL is not the preview proxy's origin for it.
            ("control-forged-preview".to_owned(), View::Unavailable),
            ("control-borrowed-preview".to_owned(), View::Unavailable),
        ],
        "stopped previews and the other chat's are not listed"
    );
    let theirs = listing(&state, &seeded.other);
    assert_eq!(theirs.endpoints.len(), 1);
    assert_eq!(theirs.endpoints[0].id, "control-theirs-preview");
}

#[test]
fn the_listing_is_served_only_to_an_admitted_operator_of_a_known_authorized_chat() {
    let admitted = seeded();
    let target = format!("/dm/{}/previews/list", admitted.chat);
    let state = Store::new(admitted.state);
    let refused = String::from_utf8(exchange(&state, &target, None, false)).unwrap();
    assert!(refused.starts_with("HTTP/1.1 401"), "no operator cookie: {refused}");
    assert!(!refused.contains("localhost:41001"));
    let foreign = String::from_utf8(exchange(&state, &target, Some("example.com"), true)).unwrap();
    assert!(foreign.starts_with("HTTP/1.1 403"), "a non-loopback host: {foreign}");
    let missing = get(&state, "/dm/c-404/previews/list");
    assert!(missing.status().starts_with("HTTP/1.1 404"));
    let mut seeded = seeded();
    seeded.state.chats[0].actor = crate::identity::Actor::Unknown;
    let unauthorized = get(&Store::new(seeded.state), &format!("/dm/{}/previews/list", seeded.chat));
    assert!(unauthorized.status().starts_with("HTTP/1.1 404"));
    assert!(!String::from_utf8_lossy(&unauthorized.body).contains("41001"));
}

#[test]
fn a_started_preview_has_an_origin_apart_from_controls_that_the_drawer_accepts() {
    let attempt = Attempt {
        workspace_id: Some("w1".into()),
        ..Default::default()
    };
    let id = name(&attempt).unwrap();
    let url = origin(&id, 43210);
    assert_eq!(Address::of(&id, &url).map(String::from), Some(url.clone()));
    let parsed = reqwest::Url::parse(&url).unwrap();
    // A different host from any Control page (served on 127.0.0.1, localhost
    // or a node name), so the frame is cross-origin to the operator pages
    // even before the sandbox makes its origin opaque.
    assert_eq!(parsed.host_str(), Some("control-w1-preview.localhost"));
    for control in ["127.0.0.1", "localhost"] {
        assert_ne!(parsed.host_str(), Some(control));
    }
}

/// The `frame-src` directive of the page at `target`, if it has one.
fn frame_src(state: &Store, target: &str) -> Option<String> {
    let page = get(state, target);
    assert_eq!(page.status(), "HTTP/1.1 200 OK", "{target}");
    let policy = page.header("content-security-policy").unwrap();
    assert!(!policy.contains('*'), "no wildcard on {target}: {policy}");
    assert!(!policy.contains("child-src"), "{target}");
    policy
        .split("; ")
        .find(|d| d.starts_with("frame-src"))
        .map(str::to_owned)
}

#[test]
fn a_dm_page_frames_exactly_its_running_previews_origins() {
    let seeded = seeded();
    let state = Store::new(seeded.state);
    // Of this chat's previews only `live` runs at its own origin; the
    // forged and borrowed records and the other chat's preview are absent.
    assert_eq!(
        frame_src(&state, &format!("/dm/{}", seeded.chat)).as_deref(),
        Some("frame-src 'self' http://control-live-preview.localhost:41001")
    );
    assert_eq!(
        frame_src(&state, &format!("/dm/{}", seeded.other)).as_deref(),
        Some("frame-src 'self' http://control-theirs-preview.localhost:41006")
    );
    let page = get(&state, &format!("/dm/{}", seeded.chat));
    let html = String::from_utf8(page.body).unwrap();
    assert!(html.contains(&format!(
        "<details class='chat-artifacts' name='chat-drawer' data-artifacts='/dm/{0}/artifacts' data-previews='/dm/{0}/previews'>",
        seeded.chat
    )));
    assert!(!html.contains("chat-previews"));
    // The page itself never frames a preview; only the client does, from
    // the listing.
    assert!(!html.contains("localhost:41001"));
}

#[test]
fn a_dm_page_without_a_running_preview_frames_only_its_own_panes() {
    let mut seeded = seeded();
    // Stop `live`, the only one running at its own origin.
    seeded.state.previews.iter_mut().for_each(|preview| {
        if preview.id == "control-live-preview" {
            preview.status = PreviewStatus::Stopped;
        }
    });
    let state = Store::new(seeded.state);
    // 'self' is its transcript and Requests panes (`/dm/{id}/transcript`,
    // `/dm/{id}/requests`); no other origin.
    assert_eq!(
        frame_src(&state, &format!("/dm/{}", seeded.chat)).as_deref(),
        Some("frame-src 'self'")
    );
}

#[test]
fn pages_other_than_a_dm_page_may_frame_no_preview() {
    let seeded = seeded();
    let state = Store::new(seeded.state);
    // The DMs landing shares the DM page's client but frames nothing.
    assert_eq!(frame_src(&state, "/dms?new=1").as_deref(), Some("frame-src 'none'"));
    for target in [
        format!("/dm/{}/transcript", seeded.chat),
        format!("/dm/{}/requests", seeded.chat),
        format!("/dm/{}/artifacts", seeded.chat),
        "/dna".to_owned(),
        "/knowledge".to_owned(),
        format!("/dm/{}/memory", seeded.chat),
        "/?view=nodes".to_owned(),
    ] {
        let page = get(&state, &target);
        let policy = page.header("content-security-policy").unwrap_or_default();
        assert!(
            !policy.contains("localhost") && !policy.contains('*'),
            "{target}: {policy}"
        );
        assert!(
            frame_src(&state, &target).is_none_or(|frames| frames == "frame-src 'none'"),
            "{target}"
        );
    }
}
