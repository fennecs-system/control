//! The pane's security rules, proven through the whole request handler: who
//! is admitted, which files can be named, which types they are served as,
//! and how much of a file a preview holds.
use super::*;
use crate::{State, store::Store};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
};

const SESSION: &str = "artifact-pane-operator-session";

/// A raw request to the whole handler, as a browser on this host sends it.
pub(crate) fn exchange(state: &Store, target: &str, host: Option<&str>, cookie: bool) -> Vec<u8> {
    let cookie = if cookie {
        format!("Cookie: control_operator={SESSION}\r\n")
    } else {
        String::new()
    };
    exchange_as(state, "GET", target, host, &cookie)
}
/// A raw `method` request with extra `headers` (each ending in CRLF).
pub(crate) fn exchange_as(state: &Store, method: &str, target: &str, host: Option<&str>, headers: &str) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let (server, _) = listener.accept().unwrap();
    let (state, access) = (state.clone(), Arc::new(crate::access::Access::for_tests(SESSION)));
    let handler = std::thread::spawn(move || {
        crate::server::socket::handle(server, state, access, &crate::test_support::threads())
    });
    let host = host.map_or_else(|| address.to_string(), str::to_owned);
    write!(
        client,
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    client.read_to_end(&mut response).unwrap();
    handler.join().unwrap();
    response
}
pub(crate) struct Answer {
    pub(crate) head: String,
    pub(crate) body: Vec<u8>,
}
impl Answer {
    pub(crate) fn status(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }
}
pub(crate) fn get(state: &Store, target: &str) -> Answer {
    let response = exchange(state, target, None, true);
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    Answer {
        head: String::from_utf8(response[..end].to_vec()).unwrap(),
        body: response[end + 4..].to_vec(),
    }
}

/// A chat whose one turn published `files`, a second chat with its own
/// output, and the two output ids.
struct Seeded {
    state: State,
    chat: String,
    other: String,
    output: String,
    foreign: String,
}
fn seeded(files: &[(&str, &[u8])]) -> Seeded {
    let source = crate::test_support::scratch("control-pane-source");
    files.iter().for_each(|(path, bytes)| {
        let path = source.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    });
    let output = crate::test_support::unique("pane-output");
    super::super::publish(&source, &output).unwrap();
    let foreign_source = crate::test_support::scratch("control-pane-foreign");
    fs::create_dir_all(&foreign_source).unwrap();
    fs::write(foreign_source.join("secret.txt"), "another chat's file").unwrap();
    let foreign = crate::test_support::unique("pane-foreign");
    super::super::publish(&foreign_source, &foreign).unwrap();
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "make outputs", "test").unwrap();
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        artifact: Some(output.clone()),
        started_unix: 1_700_000_000,
        elapsed_ms: 5_000,
        ..Default::default()
    });
    let other = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &other, "other outputs", "test").unwrap();
    state.runtime.runs[1].attempts.push(crate::usage::Attempt {
        artifact: Some(foreign.clone()),
        ..Default::default()
    });
    fs::remove_dir_all(source).unwrap();
    fs::remove_dir_all(foreign_source).unwrap();
    Seeded {
        state,
        chat,
        other,
        output,
        foreign,
    }
}
fn file_url(chat: &str, artifact: &str, file: &str) -> String {
    format!(
        "/dm/{chat}/artifacts/file?artifact={artifact}&file={}",
        super::super::encode(file)
    )
}

#[test]
fn live_viewer_is_authenticated_and_keeps_published_markup_in_the_sandbox() {
    let seed = seeded(&[("index.html", b"<h1>Untrusted published site</h1>")]);
    let chat = seed.chat.clone();
    let state = Store::new(seed.state);
    let target = format!("/dm/{chat}/artifacts/live?file=index.html");
    let refused = exchange(&state, &target, None, false);
    assert!(refused.starts_with(b"HTTP/1.1 401"));
    let response = get(&state, &target);
    assert_eq!(response.status(), "HTTP/1.1 200 OK");
    assert!(
        response
            .header("content-security-policy")
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let page = String::from_utf8(response.body).unwrap();
    assert!(page.contains("data-live-file='index.html'") && page.contains("chat-bootstrap.js"));
    assert!(!page.contains("Untrusted published site"));
    assert_eq!(
        get(&state, &format!("/dm/{chat}/artifacts/live?file=../other")).status(),
        "HTTP/1.1 404 Not Found"
    );
    let escaped = live_page(&chat, "quotes' <&>.html");
    assert!(escaped.contains("quotes&#39; &lt;&amp;&gt;.html"));
}

#[test]
fn revision_check_reads_state_without_opening_artifact_manifests() {
    let mut seed = seeded(&[("index.html", b"site")]);
    seed.state.runtime.runs[0].attempts.last_mut().unwrap().artifact = Some("metadata-only-no-manifest".into());
    let response = get(
        &Store::new(seed.state),
        &format!("/dm/{}/artifacts/revision", seed.chat),
    );
    assert_eq!(response.status(), "HTTP/1.1 200 OK");
    let value: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(value, serde_json::json!({"artifact":"metadata-only-no-manifest"}));
}

#[test]
fn the_pane_is_served_only_to_an_admitted_operator_on_this_host() {
    let seeded = seeded(&[("notes.md", b"# Plan\n")]);
    let state = Store::new(seeded.state);
    let target = file_url(&seeded.chat, &seeded.output, "notes.md");
    let list = format!("/dm/{}/artifacts/list", seeded.chat);
    for target in [&target, &list] {
        let refused = String::from_utf8(exchange(&state, target, None, false)).unwrap();
        assert!(refused.starts_with("HTTP/1.1 401"), "no operator cookie: {refused}");
        assert!(!refused.contains("# Plan") && !refused.contains("notes.md"));
        let foreign = String::from_utf8(exchange(&state, target, Some("example.com"), true)).unwrap();
        assert!(foreign.starts_with("HTTP/1.1 403"), "a non-loopback host: {foreign}");
    }
    let admitted = get(&state, &target);
    assert_eq!(admitted.status(), "HTTP/1.1 200 OK");
    assert_eq!(admitted.body, b"# Plan\n");
}

#[test]
fn only_files_the_chat_itself_published_can_be_named() {
    let seeded = seeded(&[("src/main.rs", b"fn main() {}\n"), ("data.txt", b"inside\n")]);
    let root = super::super::root().unwrap();
    // A file planted beside the published ones, outside the manifest.
    fs::write(root.join(&seeded.output).join("files/planted.txt"), "not published").unwrap();
    let outside = crate::test_support::scratch("control-pane-outside");
    fs::write(&outside, "inside\n").unwrap();
    let state = Store::new(seeded.state);
    let (chat, output) = (&seeded.chat, &seeded.output);
    let refused = [
        // Another chat's output, by this chat's address.
        file_url(chat, &seeded.foreign, "secret.txt"),
        // This chat's output, by the other chat's address.
        file_url(&seeded.other, output, "data.txt"),
        file_url(chat, output, "planted.txt"),
        file_url(chat, output, "../../etc/passwd"),
        file_url(chat, output, &format!("../{}/files/secret.txt", seeded.foreign)),
        file_url(chat, output, "src/../data.txt"),
        file_url(chat, output, "/etc/passwd"),
        file_url(chat, output, "./data.txt"),
        file_url(chat, "../outside", "data.txt"),
        format!("/dm/{chat}/artifacts/file?artifact={output}"),
        format!(
            "/dm/{chat}/artifacts/preview?artifact={}&file=secret.txt",
            seeded.foreign
        ),
        format!("/dm/{chat}/artifacts/preview?artifact={output}&file=..%2F..%2Fetc%2Fpasswd"),
        "/dm/c-missing/artifacts/list".to_owned(),
    ];
    for target in &refused {
        let answer = get(&state, target);
        assert!(
            answer.status().starts_with("HTTP/1.1 404"),
            "{target}: {}",
            answer.status()
        );
        assert!(!String::from_utf8_lossy(&answer.body).contains("another chat's file"));
    }
    assert_eq!(
        get(&state, &file_url(chat, output, "src/main.rs")).body,
        b"fn main() {}\n"
    );
    // A published file swapped for a symlink to identical bytes elsewhere.
    let published = root.join(output).join("files/data.txt");
    fs::remove_file(&published).unwrap();
    std::os::unix::fs::symlink(&outside, &published).unwrap();
    for target in [
        file_url(chat, output, "data.txt"),
        format!("/dm/{chat}/artifacts/preview?artifact={output}&file=data.txt"),
    ] {
        assert!(get(&state, &target).status().starts_with("HTTP/1.1 404"), "{target}");
    }
    fs::remove_file(outside).unwrap();
}

#[test]
fn an_actor_without_authority_sees_nothing() {
    let mut seeded = seeded(&[("notes.md", b"# Plan\n")]);
    seeded.state.chats[0].actor = crate::identity::Actor::Unknown;
    let state = Store::new(seeded.state);
    for target in [
        format!("/dm/{}/artifacts/list", seeded.chat),
        file_url(&seeded.chat, &seeded.output, "notes.md"),
    ] {
        let answer = get(&state, &target);
        assert!(answer.status().starts_with("HTTP/1.1 404"), "{target}");
        assert!(!String::from_utf8_lossy(&answer.body).contains("Plan"));
    }
}

#[test]
fn files_carry_an_allowed_type_and_markup_never_runs_in_controls_origin() {
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let seeded = seeded(&[
        ("page.html", b"<script>parent.alert(1)</script>"),
        ("app.js", b"fetch('/mcp')"),
        (
            "logo.svg",
            b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>",
        ),
        ("shot.PNG", png),
        ("photo.jpeg", b"\xff\xd8\xff\xe0\0"),
        ("archive.bin", b"\0\x01\x02"),
        ("fake.svg", b"\0<svg/>"),
    ]);
    let state = Store::new(seeded.state);
    for (file, content_type, disposition) in [
        ("page.html", "text/plain; charset=utf-8", "attachment"),
        ("app.js", "text/plain; charset=utf-8", "attachment"),
        ("logo.svg", "image/svg+xml", "attachment"),
        ("shot.PNG", "image/png", "inline"),
        ("photo.jpeg", "image/jpeg", "inline"),
        ("archive.bin", "application/octet-stream", "attachment"),
        ("fake.svg", "application/octet-stream", "attachment"),
    ] {
        let answer = get(&state, &file_url(&seeded.chat, &seeded.output, file));
        assert_eq!(answer.status(), "HTTP/1.1 200 OK", "{file}");
        assert_eq!(answer.header("content-type"), Some(content_type), "{file}");
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"), "{file}");
        assert_eq!(
            answer.header("content-security-policy"),
            Some("default-src 'none'; frame-ancestors 'none'"),
            "{file}: no script, style or framing"
        );
        assert_eq!(
            answer.header("content-disposition"),
            Some(format!("{disposition}; filename=\"{file}\"").as_str())
        );
    }
    // The listing is data, not markup: names stay as written, for the
    // client to set as text.
    let listing = get(&state, &format!("/dm/{}/artifacts/list", seeded.chat));
    assert_eq!(listing.header("content-type"), Some("application/json"));
    let listing: Listing = serde_json::from_slice(&listing.body).unwrap();
    let kinds = listing
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.kind))
        .collect::<HashMap<_, _>>();
    assert_eq!(kinds["page.html"], Kind::Page);
    assert_eq!(kinds["app.js"], Kind::Text);
    assert_eq!(kinds["logo.svg"], Kind::Image);
    assert_eq!(kinds["shot.PNG"], Kind::Image);
    assert_eq!(kinds["archive.bin"], Kind::Binary);
    assert_eq!(kinds["fake.svg"], Kind::Binary);
    assert!(listing.files.iter().all(|file| file.changed_unix == 1_700_000_005));
}

#[test]
fn text_previews_are_clipped_and_still_checked_against_the_manifest() {
    // 'é' is two bytes: after one ASCII byte the clip falls inside one.
    let long = format!("x{}", "é".repeat(PREVIEW_BYTES as usize));
    let seeded = seeded(&[("long.txt", long.as_bytes()), ("short.md", "# héllo".as_bytes())]);
    let state = Store::new(seeded.state);
    let preview = |file: &str| {
        let answer = get(
            &state,
            &format!(
                "/dm/{}/artifacts/preview?artifact={}&file={file}",
                seeded.chat, seeded.output
            ),
        );
        assert_eq!(answer.status(), "HTTP/1.1 200 OK", "{file}");
        serde_json::from_slice::<control_context::artifact_view::Preview>(&answer.body).unwrap()
    };
    let short = preview("short.md");
    assert_eq!((short.text.as_str(), short.clipped, short.bytes), ("# héllo", false, 8));
    let clipped = preview("long.txt");
    assert!(clipped.clipped);
    assert_eq!(clipped.bytes, long.len() as u64);
    assert_eq!(
        clipped.text.len(),
        PREVIEW_BYTES as usize - 1,
        "whole characters up to the limit"
    );
    // The clip is checked like a full read: changed bytes past the clip still fail.
    let path = super::super::root()
        .unwrap()
        .join(&seeded.output)
        .join("files/long.txt");
    let mut changed = long.into_bytes();
    *changed.last_mut().unwrap() = b'x';
    fs::write(path, changed).unwrap();
    let answer = get(
        &state,
        &format!(
            "/dm/{}/artifacts/preview?artifact={}&file=long.txt",
            seeded.chat, seeded.output
        ),
    );
    assert!(answer.status().starts_with("HTTP/1.1 404"));
}

fn entry(path: &str, sha: char, text: bool) -> Entry {
    Entry {
        path: path.into(),
        bytes: 1,
        sha256: sha.to_string().repeat(64),
        media_type: if text { "text/plain" } else { "application/octet-stream" }.into(),
    }
}
#[test]
fn each_file_is_dated_by_the_turn_that_last_changed_it() {
    let manifests = HashMap::from([
        ("one", vec![entry("a.txt", 'a', true), entry("b.txt", 'b', true)]),
        ("two", vec![entry("a.txt", 'a', true), entry("b.txt", 'c', true)]),
        ("empty", vec![]),
        ("three", vec![entry("a.txt", 'a', true), entry("b.txt", 'c', true)]),
    ]);
    let published =
        [("one", 10), ("two", 20), ("three", 30), ("empty", 40)].map(|(id, unix)| Published { id: id.into(), unix });
    let newest = listing(&published, |id| {
        Ok(Manifest {
            id: id.into(),
            files: manifests[id].clone(),
            omitted: vec![],
        })
    })
    .unwrap();
    assert_eq!(
        newest.artifact.as_deref(),
        Some("three"),
        "an empty checkpoint is not shown"
    );
    let dates = newest
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.changed_unix))
        .collect::<Vec<_>>();
    assert_eq!(dates, [("a.txt", 10), ("b.txt", 20)]);
    assert_eq!(listing(&[], |_| unreachable!()).unwrap(), Listing::default());
}

#[test]
fn formats_follow_the_extension_only_for_images() {
    let cases = [
        ("a.png", false, Format::Png),
        ("dir.png/a", true, Format::Text),
        ("a.JPG", false, Format::Jpeg),
        ("a.gif", false, Format::Gif),
        ("a.webp", false, Format::Webp),
        ("a.svg", true, Format::Svg),
        ("a.svg", false, Format::Binary),
        ("a.html", true, Format::Html),
        ("a.HTM", true, Format::Html),
        ("a.html", false, Format::Binary),
        ("a.css", true, Format::Css),
        ("a.mjs", true, Format::Script),
        ("README", true, Format::Text),
        ("a.exe", false, Format::Binary),
    ];
    for (path, text, format) in cases {
        assert_eq!(Format::of(&entry(path, 'a', text)), format, "{path}");
    }
    assert_eq!(filename("dir/re\"port 1.md"), "re_port_1.md");
    assert_eq!(filename("..."), "artifact");
}

/// A GET as a rendered page's own request reaches Control from Firefox:
/// from an opaque origin, so without the cookie and with `Origin: null`.
fn without_cookie(state: &Store, target: &str) -> Answer {
    let response = exchange_as(state, "GET", target, None, "Origin: null\r\n");
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    Answer {
        head: String::from_utf8(response[..end].to_vec()).unwrap(),
        body: response[end + 4..].to_vec(),
    }
}
const PAGE: &[u8] = b"<link rel=stylesheet href=style.css><script src=js/app.js></script><h1>Map</h1>";

#[test]
fn a_page_renders_only_sandboxed_below_its_own_output() {
    let seeded = seeded(&[
        ("index.html", PAGE),
        ("style.css", b"h1{color:purple}"),
        ("js/app.js", b"fetch('/dm')"),
        ("notes.txt", b"plain"),
    ]);
    let state = Store::new(seeded.state);
    let listing = get(&state, &format!("/dm/{}/artifacts/list", seeded.chat));
    let listing: Listing = serde_json::from_slice(&listing.body).unwrap();
    let base = listing.render.unwrap();
    assert_eq!(
        base,
        render::Key::of(SESSION).base(&seeded.chat, &seeded.output),
        "the listing seals its own output"
    );
    assert!(base.starts_with(&format!("/dm/{}/artifacts/render/", seeded.chat)));
    for (file, content_type, body) in [
        ("index.html", "text/html; charset=utf-8", PAGE),
        ("style.css", "text/css; charset=utf-8", b"h1{color:purple}".as_slice()),
        (
            "js/app.js",
            "text/javascript; charset=utf-8",
            b"fetch('/dm')".as_slice(),
        ),
        ("notes.txt", "text/plain; charset=utf-8", b"plain".as_slice()),
    ] {
        // The page's own requests come from an opaque origin: no cookie.
        let answer = without_cookie(&state, &format!("{base}{file}"));
        assert_eq!(answer.status(), "HTTP/1.1 200 OK", "{file}");
        assert_eq!(answer.body, body, "{file}");
        assert_eq!(answer.header("content-type"), Some(content_type), "{file}");
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(answer.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        assert!(answer.header("set-cookie").is_none());
        let policy = answer.header("content-security-policy").unwrap();
        // The test server listens on 127.0.0.1 and an ephemeral port.
        let host = policy
            .split("script-src http://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap();
        assert!(host.starts_with("127.0.0.1:"), "{policy}");
        assert_eq!(
            policy,
            control_http::Policy::Artifact(control_http::Within::new(host, &base).unwrap()).csp(),
            "{file}"
        );
        // The frame and the response carry the same sandbox.
        let sandbox = format!(
            "sandbox {}; default-src 'none';",
            control_context::artifact_view::SANDBOX
        );
        assert!(policy.starts_with(&sandbox), "{policy}");
        assert!(!policy.contains("allow-same-origin") && !policy.contains("allow-top-navigation"));
        // It may fetch its own files and https hosts, nothing else of Control.
        assert!(
            policy.contains(&format!("connect-src http://{host}{base} https:;")),
            "{policy}"
        );
        assert!(policy.contains("form-action 'none'"));
        assert!(policy.contains(&format!("script-src http://{host}{base} ")));
        // Readable to its opaque origin, never with credentials.
        assert_eq!(answer.header("access-control-allow-origin"), Some("null"));
        assert!(answer.header("access-control-allow-credentials").is_none());
        assert!(answer.header("access-control-allow-methods").is_none());
    }
}

#[test]
fn a_render_path_opens_only_with_its_seal_and_only_its_outputs_files() {
    let seeded = seeded(&[("index.html", PAGE), ("data/a.txt", b"inside")]);
    let root = super::super::root().unwrap();
    fs::write(root.join(&seeded.output).join("files/planted.txt"), "not published").unwrap();
    let key = render::Key::of(SESSION);
    let (chat, output, other, foreign) = (&seeded.chat, &seeded.output, &seeded.other, &seeded.foreign);
    let base = key.base(chat, output);
    let state = Store::new(seeded.state);
    assert_eq!(without_cookie(&state, &format!("{base}data/a.txt")).body, b"inside");
    assert_eq!(without_cookie(&state, &format!("{base}data%2Fa.txt")).body, b"inside");
    // A seal that is missing, altered, made by another key or for another
    // chat or output opens nothing without the operator cookie.
    let seal = base.split('/').nth(5).unwrap().to_owned();
    let flipped = format!("{}{}", if seal.starts_with('0') { '1' } else { '0' }, &seal[1..]);
    let unsealed = [
        format!("/dm/{chat}/artifacts/render/{flipped}/{output}/index.html"),
        format!("/dm/{chat}/artifacts/render/{}/{output}/index.html", &seal[..62]),
        format!("/dm/{chat}/artifacts/render/{}/{output}/index.html", "g".repeat(64)),
        // 64 bytes, a character split at an even offset.
        format!(
            "/dm/{chat}/artifacts/render/{}a/{output}/index.html",
            "a\u{e9}".repeat(21)
        ),
        format!("/dm/{chat}/artifacts/render//{output}/index.html"),
        format!("{}index.html", render::Key::of("another-session").base(chat, output)),
        format!("{}secret.txt", key.base(other, foreign)).replacen(other.as_str(), chat, 1),
        format!("{}index.html", key.base(chat, output)).replacen(chat.as_str(), other, 1),
        format!("/dm/{chat}/artifacts/render/{seal}/{foreign}/secret.txt"),
        base.clone(),
        format!("{base}index.html%"),
        format!("{base}%ff"),
        format!("/dm/{chat}/artifacts/list"),
        format!("/dm/{chat}"),
    ];
    for target in &unsealed {
        // From the framed page (`Origin: null`) the origin check refuses it;
        // without an origin, the operator gate does.
        let framed = without_cookie(&state, target);
        assert!(
            framed.status().starts_with("HTTP/1.1 403"),
            "{target}: {}",
            framed.status()
        );
        let response = exchange(&state, target, None, false);
        let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let answer = Answer {
            head: String::from_utf8(response[..end].to_vec()).unwrap(),
            body: response[end + 4..].to_vec(),
        };
        assert!(
            answer.status().starts_with("HTTP/1.1 401"),
            "{target}: {}",
            answer.status()
        );
        assert!(!String::from_utf8_lossy(&answer.body).contains("another chat's file"));
    }
    // A sealed path is only ever a GET.
    let access = crate::access::Access::for_tests(SESSION);
    let mut sink = Vec::new();
    assert!(access.gate(&mut sink, "POST", &format!("{base}index.html"), ""));
    assert!(!access.gate(&mut sink, "GET", &format!("{base}index.html"), ""));
    // With a valid seal, only files this chat published under this output,
    // with or without the cookie.
    let refused = [
        format!("{}secret.txt", key.base(chat, foreign)),
        format!("{base}planted.txt"),
        format!("{base}../../etc/passwd"),
        format!("{base}..%2F..%2Fetc%2Fpasswd"),
        format!("{base}%2e%2e/{foreign}/files/secret.txt"),
        format!("{base}data/../index.html"),
        format!("{base}./index.html"),
        format!("{base}/etc/passwd"),
        format!("{base}%2Fetc%2Fpasswd"),
        format!("{base}index.html%00"),
    ];
    for target in &refused {
        for answer in [without_cookie(&state, target), get(&state, target)] {
            assert!(
                answer.status().starts_with("HTTP/1.1 404"),
                "{target}: {}",
                answer.status()
            );
            assert!(!String::from_utf8_lossy(&answer.body).contains("another chat's file"));
        }
    }
    let host = String::from_utf8(exchange(
        &state,
        &format!("{base}index.html"),
        Some("example.com"),
        false,
    ))
    .unwrap();
    assert!(host.starts_with("HTTP/1.1 403"), "a non-loopback host is refused first");
    // `Origin: null` is let through only for a sealed GET, even with the cookie.
    let status = |method: &str, target: &str, headers: &str| {
        let response = exchange_as(&state, method, target, None, headers);
        let response = String::from_utf8_lossy(&response);
        response.lines().next().unwrap_or_default().to_owned()
    };
    let opaque = format!("Cookie: control_operator={SESSION}\r\nOrigin: null\r\n");
    let forbidden = "HTTP/1.1 403 Forbidden";
    assert_eq!(status("GET", &format!("/dm/{chat}/artifacts/list"), &opaque), forbidden);
    assert_eq!(status("GET", &format!("/dm/{chat}"), &opaque), forbidden);
    assert_eq!(status("POST", &format!("{base}index.html"), &opaque), forbidden);
    let forged = format!("/dm/{chat}/artifacts/render/{flipped}/{output}/index.html");
    assert_eq!(status("GET", &forged, &opaque), forbidden);
    assert_eq!(status("GET", &format!("{base}index.html"), &opaque), "HTTP/1.1 200 OK");
    let other_origin = "Origin: http://example.com\r\n";
    assert_eq!(status("GET", &format!("{base}index.html"), other_origin), forbidden);
    // A fetch needing a preflight (another method or header) is refused at
    // the preflight, with no CORS header to read it by.
    let preflight = "Origin: null\r\nAccess-Control-Request-Method: PUT\r\n";
    let answer = String::from_utf8_lossy(&exchange_as(
        &state,
        "OPTIONS",
        &format!("{base}index.html"),
        None,
        preflight,
    ))
    .into_owned();
    assert!(answer.starts_with(forbidden) && !answer.to_ascii_lowercase().contains("access-control-"));
}

#[test]
fn only_an_outputs_own_files_are_readable_and_cookies_change_nothing() {
    let seeded = seeded(&[("index.html", PAGE), ("data.json", b"{\"cups\":3}")]);
    let key = render::Key::of(SESSION);
    let (chat, output, other, foreign) = (&seeded.chat, &seeded.output, &seeded.other, &seeded.foreign);
    let base = key.base(chat, output);
    let state = Store::new(seeded.state);
    let raw = |target: &str, headers: &str| {
        String::from_utf8_lossy(&exchange_as(&state, "GET", target, None, headers)).into_owned()
    };
    let cors = |response: &str| {
        response
            .lines()
            .take_while(|line| !line.is_empty())
            .filter(|line| line.to_ascii_lowercase().starts_with("access-control-"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    // The page's own data: readable, the same with or without the cookie.
    let cookie = format!("Cookie: control_operator={SESSION}\r\n");
    let opaque = raw(&format!("{base}data.json"), "Origin: null\r\n");
    assert!(
        opaque.starts_with("HTTP/1.1 200 OK") && opaque.ends_with("{\"cups\":3}"),
        "{opaque}"
    );
    assert_eq!(cors(&opaque), ["Access-Control-Allow-Origin: null"]);
    // (Each exchange listens on a new port, which only the policy names.)
    let without_port = |response: &str| {
        response
            .lines()
            .filter(|line| !line.starts_with("Content-Security-Policy:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let with_cookie = raw(&format!("{base}data.json"), &format!("{cookie}Origin: null\r\n"));
    assert_eq!(without_port(&with_cookie), without_port(&opaque));
    assert!(!opaque.to_ascii_lowercase().contains("set-cookie"));
    // Every other Control answer, even to the operator, carries no CORS
    // header, so a page could not read it even if its policy let it ask.
    for target in [
        format!("/dm/{chat}/artifacts/list"),
        format!("/dm/{chat}"),
        format!("/dm/{other}"),
        format!("/dm/{chat}/artifacts/file?artifact={output}&file=data.json"),
        format!("/dm/{chat}/previews/list"),
        "/dms".to_owned(),
        "/health".to_owned(),
        format!("{}secret.txt", key.base(chat, foreign)),
        format!("{base}missing.json"),
    ] {
        let response = raw(&target, &cookie);
        assert!(cors(&response).is_empty(), "{target}: {response:.200}");
    }
}

#[test]
fn an_actor_without_authority_renders_nothing() {
    let mut seeded = seeded(&[("index.html", PAGE)]);
    seeded.state.chats[0].actor = crate::identity::Actor::Unknown;
    let base = render::Key::of(SESSION).base(&seeded.chat, &seeded.output);
    let state = Store::new(seeded.state);
    let answer = without_cookie(&state, &format!("{base}index.html"));
    assert!(answer.status().starts_with("HTTP/1.1 404"));
    assert!(!String::from_utf8_lossy(&answer.body).contains("Map"));
}

/// Seeds a scratch node for checking the pane against a running server:
/// `CONTROL_STATE_DIR=/abs/scratch cargo test --lib artifacts::pane::tests::seed -- --ignored`,
/// then run `control serve` with the same directory and open the printed DM.
#[test]
#[ignore = "writes a DM with published files into CONTROL_STATE_DIR for a live check"]
fn seed() {
    assert!(std::env::var_os("CONTROL_STATE_DIR").is_some(), "set CONTROL_STATE_DIR");
    let png = [
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1,
        8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 0x0c, b'I', b'D', b'A', b'T', 0x08, 0xd7, 0x63, 0x68, 0x58,
        0xff, 0x1f, 0, 0x04, 0x7f, 0x02, 0x7e, 0x48, 0xa2, 0x2e, 0x5a, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42,
        0x60, 0x82,
    ];
    let long = (0..20_000).map(|n| format!("line {n}\n")).collect::<String>();
    let mut seeded = seeded(&[
        ("README.md", b"# Castle plan\n\n- keep <walls> & towers\n"),
        ("src/main.rs", b"fn main() { println!(\"castle\"); }\n"),
        ("page.html", b"<script>alert('never runs')</script><h1>Hi</h1>"),
        // Renders with its stylesheet and script, and shows what the script
        // could reach of Control.
        (
            "map/index.html",
            b"<link rel=stylesheet href=style.css><h1>Coffee map</h1><p id=out>script did not run</p><script src=app.js></script>",
        ),
        ("map/style.css", b"body{background:#2a2238;color:#d8ccff;font:16px sans-serif}h1{color:#b5a0ff}"),
        (
            "map/app.js",
            b"const out=document.getElementById('out');out.textContent='script ran; origin '+origin;\
const say=t=>{const p=document.createElement('p');p.textContent=t;document.body.append(p)};\
const get=(name,url,o)=>fetch(url,o).then(r=>r.text()).then(t=>say(name+': read '+t),e=>say(name+': blocked ('+e.name+')'));\
get('own data.json','data.json');\
get('/dm with credentials','/dm',{credentials:'include'});\
get('other output, wrong seal',location.pathname.replace(/render\\/\\w+\\/[^/]+\\/.*/,'render/'+'0'.repeat(64)+'/other-output/data.json'));\
try{document.cookie;say('cookie readable')}catch(e){say('cookie blocked')}",
        ),
        ("map/data.json", b"{\"cafes\":[\"Bean There\",\"Grind\"]}"),
        ("logo.svg", b"<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><script>alert(1)</script><rect width='40' height='40' fill='#b5a0ff'/></svg>"),
        ("dot.png", &png),
        ("data.bin", b"\0\x01\x02\x03"),
        ("long.log", long.as_bytes()),
    ]);
    for run in [0, 1] {
        seeded.state.runtime.runs[run].status = crate::runtime::RunStatus::Completed;
    }
    crate::storage::save(&mut seeded.state).unwrap();
    println!("chat={} output={}", seeded.chat, seeded.output);
}
