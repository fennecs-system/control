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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let (server, _) = listener.accept().unwrap();
    let (state, access) = (state.clone(), Arc::new(crate::access::Access::for_tests(SESSION)));
    let handler = std::thread::spawn(move || crate::server::socket::handle(server, state, access));
    let host = host.map_or_else(|| address.to_string(), str::to_owned);
    let cookie = if cookie {
        format!("Cookie: control_operator={SESSION}\r\n")
    } else {
        String::new()
    };
    write!(
        client,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\n{cookie}Content-Length: 0\r\nConnection: close\r\n\r\n"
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
    assert_eq!(kinds["page.html"], Kind::Text);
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
        ("a.html", true, Format::Text),
        ("README", true, Format::Text),
        ("a.exe", false, Format::Binary),
    ];
    for (path, text, format) in cases {
        assert_eq!(Format::of(&entry(path, 'a', text)), format, "{path}");
    }
    assert_eq!(filename("dir/re\"port 1.md"), "re_port_1.md");
    assert_eq!(filename("..."), "artifact");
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
