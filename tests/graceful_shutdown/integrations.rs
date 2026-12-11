//! A real isolated node: CLI bootstrap, private web entry, then both MCP modes.
use super::*;
use serde_json::{Value, json};

#[test]
fn google_setup_and_vault_entries_are_shared_across_operator_interfaces() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let fixture =
        Fixture(std::env::temp_dir().join(format!("control-integration-parity-{}-{stamp}", std::process::id())));
    fs::create_dir(&fixture.0).unwrap();
    assert!(fixture.command().args(["config", "init"]).status().unwrap().success());
    let recovery = fixture.0.join("offline recovery.key");
    assert!(
        fixture
            .command()
            .args(["secrets", "init", "--recovery-out"])
            .arg(&recovery)
            .status()
            .unwrap()
            .success()
    );
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = reservation.local_addr().unwrap();
    drop(reservation);
    let mut server = Server(
        fixture
            .command()
            .arg("serve")
            .env("CONTROL_ADDR", addr.to_string())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while !healthy(addr) {
        assert!(server.0.try_wait().unwrap().is_none());
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "fixture did not become healthy"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let cli = |args: &[&str]| {
        let output = fixture
            .command()
            .args(args)
            .env("CONTROL_ADDR", addr.to_string())
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "operator command failed");
        String::from_utf8(output.stdout).unwrap()
    };
    let client_id = "123-fixture.apps.googleusercontent.com";
    cli(&["google", "client", client_id]);
    let link = cli(&["open", "--link"]);
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let response = client.get(link.trim()).send().unwrap();
    let cookie = response.headers()[reqwest::header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let origin = format!("http://{addr}");
    let sign_in = client
        .post(format!("{origin}/providers/sign-in"))
        .header("Cookie", cookie)
        .header("Origin", &origin)
        .form(&[
            ("action", "key"),
            ("provider", "claude"),
            ("account", "web-fixture"),
            ("key", "CANARY-provider-key"),
        ])
        .send()
        .unwrap();
    assert_eq!(sign_in.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(!sign_in.text().unwrap().contains("CANARY-provider-key"));
    let accounts = cli(&["accounts", "list"]);
    assert!(accounts.contains("claude+web-fixture") && accounts.contains("api-key: present"));
    assert!(!accounts.contains("CANARY-provider-key"));
    let save = client
        .post(format!("{origin}/secrets"))
        .header("Cookie", cookie)
        .header("Origin", &origin)
        .form(&[
            ("action", "add"),
            ("name", "google-client-secret"),
            ("tier", "standard"),
            ("value", "CANARY-fixture-only"),
            ("return", "google"),
        ])
        .send()
        .unwrap();
    assert_eq!(save.status(), reqwest::StatusCode::SEE_OTHER);
    assert!(!save.text().unwrap().contains("CANARY-fixture-only"));
    let page = client
        .get(format!("{origin}/google"))
        .header("Cookie", cookie)
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(page.contains(client_id) && page.contains("action='/google/connect'"));
    assert!(!page.contains("CANARY-fixture-only"));
    let status: Value = serde_json::from_str(&cli(&["google", "status"])).unwrap();
    assert_eq!(status["client_secret_stored"], true);
    assert_eq!(status["connected"], false);
    assert_eq!(status["vault_access"], "per_use");
    let unlocked: Value = serde_json::from_str(&cli(&["google", "unlock"])).unwrap();
    assert_eq!(unlocked["vault_access"], "per_use");
    assert_eq!(unlocked["connected"], false);
    let listing = cli(&["secrets", "list"]);
    assert!(listing.contains("google-client-secret") && !listing.contains("CANARY-fixture-only"));
    for mode in [vec!["mcp"], vec!["mcp", "--chat"]] {
        let mut process = fixture
            .command()
            .args(mode)
            .env("CONTROL_ADDR", addr.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = process.stdin.take().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"control_google","arguments":{"action":"status"}}})).unwrap();
        drop(input);
        let output = process.wait_with_output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(!text.contains("CANARY-fixture-only"));
        let replies: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        for name in [
            "control_google",
            "control_secrets",
            "control_google_doc",
            "control_google_sheet",
        ] {
            assert!(
                replies[0]["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == name)
            );
        }
        assert_eq!(replies[1]["result"]["isError"], false);
        let result = &replies[1]["result"];
        let status: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status["client_secret_stored"], true);
    }
}
