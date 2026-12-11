use super::*;
use crate::runtime::RunStatus;
use crate::test_support::threads;
use std::cell::RefCell;
const BASE: &str = "1111111111111111111111111111111111111111";
const TREE: &str = "2222222222222222222222222222222222222222";
const NEW_TREE: &str = "3333333333333333333333333333333333333333";
const COMMIT: &str = "4444444444444444444444444444444444444444";
struct Mock {
    requests: RefCell<Vec<(String, Option<Value>)>>,
    reference: RefCell<Option<String>>,
    pull: RefCell<Option<Value>>,
    fail: RefCell<Option<&'static str>>,
    old: Vec<u8>,
    base: String,
    tree_entries: Vec<Value>,
}
impl Mock {
    fn new() -> Self {
        Self {
            requests: RefCell::new(Vec::new()),
            reference: RefCell::new(None),
            pull: RefCell::new(None),
            fail: RefCell::new(None),
            old: b"old\n".to_vec(),
            base: BASE.into(),
            tree_entries: vec![json!({"path":"script.sh","sha":git_blob(b"old\n"),"mode":"100755"})],
        }
    }
}
impl Api for Mock {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value> {
        assert!(path.starts_with("/repos/example/project/"));
        assert!(
            !["PATCH", "DELETE", "PUT"].contains(&method),
            "No overwrite, merge or deletion endpoints"
        );
        self.requests
            .borrow_mut()
            .push((format!("{method} {path}"), body.clone()));
        let result = if method == "GET" && path.contains("git/commits/") {
            json!({"tree":{"sha":TREE}})
        } else if method == "GET" && path.contains("contents/") {
            json!({"type":"file","sha":git_blob(&self.old)})
        } else if method == "GET" && path.contains("git/trees/") {
            json!({"tree":self.tree_entries,"truncated":false})
        } else if method == "POST" && path.ends_with("git/trees") {
            json!({"sha":NEW_TREE})
        } else if method == "POST" && path.ends_with("git/commits") {
            json!({"sha":COMMIT})
        } else if method == "GET" && path.ends_with("git/ref/heads/main") {
            json!({"object":{"sha":self.base}})
        } else if method == "GET" && path.contains("git/ref/") {
            self.reference
                .borrow()
                .as_ref()
                .map_or(Value::Null, |sha| json!({"object":{"sha":sha}}))
        } else if method == "POST" && path.ends_with("git/refs") {
            *self.reference.borrow_mut() = body.as_ref().unwrap()["sha"].as_str().map(str::to_owned);
            json!({"object":{"sha":COMMIT}})
        } else if method == "GET" && path.contains("pulls?") {
            self.pull.borrow().as_ref().map_or(json!([]), |p| json!([p]))
        } else if method == "POST" && path.ends_with("pulls") {
            let value = json!({"html_url":"https://github.com/example/project/pull/7"});
            *self.pull.borrow_mut() = Some(value.clone());
            value
        } else {
            panic!("Unexpected mock route: {method} {path}")
        };
        if self
            .fail
            .borrow()
            .is_some_and(|suffix| method == "POST" && path.ends_with(suffix))
        {
            self.fail.borrow_mut().take();
            return Err(io::Error::other("Synthetic lost acknowledgement"));
        }
        Ok(result)
    }
}
fn publication() -> Publication {
    Publication {
        run: "r-fixture".into(),
        artifact: "a-fixture".into(),
        repository: "example/project".into(),
        branch: "control/r-fixture".into(),
        base: "main".into(),
        base_commit: BASE.into(),
        tree: None,
        commit: None,
        url: None,
        status: PublicationStatus::Preparing,
        title: "Reviewable change".into(),
        body: "Synthetic verification".into(),
    }
}
fn edit() -> Vec<Change> {
    vec![Change {
        path: "script.sh".into(),
        old: Some(b"old\n".to_vec()),
        new: Some(b"new\n".to_vec()),
    }]
}
#[test]
fn tree_cache_reuses_listings_and_preserves_each_files_mode() {
    let mut api = Mock::new();
    api.tree_entries
        .push(json!({"path":"module.rs","sha":git_blob(&api.old),"mode":"100644"}));
    let mut changes = edit();
    changes.push(Change {
        path: "module.rs".into(),
        old: Some(api.old.clone()),
        new: Some(b"updated".to_vec()),
    });
    create_tree(&api, &publication(), &changes).unwrap();
    let requests = api.requests.borrow();
    assert_eq!(
        requests
            .iter()
            .filter(|(path, _)| path.contains("GET /repos/example/project/git/trees/"))
            .count(),
        1
    );
    let body = requests
        .iter()
        .find(|(path, _)| path == "POST /repos/example/project/git/trees")
        .unwrap()
        .1
        .as_ref()
        .unwrap();
    assert_eq!(body["tree"][0]["mode"], "100755");
    assert_eq!(body["tree"][1]["mode"], "100644");
}
#[test]
fn github_objects_and_refs_are_scoped_and_unambiguous() {
    for value in ["x/y/z", "../repo", "x/..", "https://github.com/x/y", "x/y?token=bad"] {
        assert!(!repository(value));
    }
    for value in ["main..other", "/main", "a/.hidden", "main.lock", "refs@{1}", "main?x=y"] {
        assert!(!branch(value));
    }
    assert!(repository("some-owner/a_repo"));
    assert!(branch("control/r-fixture"));
    assert_eq!(git_blob(b"test content\n"), "d670460b4b4aece5915caf5c68d12f560a9fe3e4");
    assert_eq!(encoded("control/r?x"), "control%2Fr%3Fx");
    assert!(serde_json::from_value::<Input>(json!({"run_id":"r-x","title":"x","repository":"other/repo"})).is_err());
}
#[test]
fn publication_preserves_mode_and_creates_only_a_draft_without_overwriting() {
    let api = Mock::new();
    let mut publication = publication();
    let mut saved = Vec::new();
    let url = finish(&api, &mut publication, &edit(), |p| {
        saved.push(p.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(url, "https://github.com/example/project/pull/7");
    let requests = api.requests.borrow();
    let tree = requests
        .iter()
        .find(|(p, _)| p.ends_with("git/trees") && p.starts_with("POST"))
        .unwrap()
        .1
        .as_ref()
        .unwrap();
    assert_eq!(tree["base_tree"], TREE);
    assert_eq!(tree["tree"][0]["mode"], "100755");
    assert_eq!(tree["tree"][0]["content"], "new\n");
    let pull = requests
        .iter()
        .find(|(p, _)| p.ends_with("pulls") && p.starts_with("POST"))
        .unwrap()
        .1
        .as_ref()
        .unwrap();
    assert_eq!(pull["draft"], true);
    assert_eq!(pull["base"], "main");
    assert!(
        saved
            .iter()
            .any(|p| p.commit.as_deref() == Some(COMMIT) && p.status == PublicationStatus::Preparing)
    );
}
#[test]
fn lost_branch_or_pr_acknowledgement_is_reconciled_without_duplicate_pr() {
    for suffix in ["git/refs", "pulls"] {
        let api = Mock::new();
        *api.fail.borrow_mut() = Some(suffix);
        let mut publication = publication();
        let mut durable = publication.clone();
        assert!(
            finish(&api, &mut publication, &edit(), |p| {
                durable = p.clone();
                Ok(())
            })
            .is_err()
        );
        finish(&api, &mut durable, &edit(), |_| Ok(())).unwrap();
        assert_eq!(
            api.requests
                .borrow()
                .iter()
                .filter(|(p, _)| p == "POST /repos/example/project/pulls")
                .count(),
            1
        );
    }
}
#[test]
fn changed_source_or_replaced_branch_is_never_overwritten() {
    let mut api = Mock::new();
    api.old = b"different\n".to_vec();
    let mut publication = publication();
    assert!(
        finish(&api, &mut publication, &edit(), |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("baseline differs")
    );
    assert!(api.requests.borrow().iter().all(|(p, _)| p.starts_with("GET")));
    let api = Mock::new();
    *api.reference.borrow_mut() = Some("5555555555555555555555555555555555555555".into());
    let mut publication = super::tests::publication();
    publication.tree = Some(NEW_TREE.into());
    publication.commit = Some(COMMIT.into());
    assert!(
        finish(&api, &mut publication, &edit(), |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("not overwritten")
    );
    assert!(api.pull.borrow().is_none());
}
#[test]
fn diverged_remote_base_prevents_every_external_write() {
    let mut api = Mock::new();
    api.base = "5555555555555555555555555555555555555555".into();
    let mut publication = publication();
    assert!(
        finish(&api, &mut publication, &edit(), |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("base differs")
    );
    assert!(
        api.requests
            .borrow()
            .iter()
            .all(|(method, _)| method.starts_with("GET"))
    );
    assert!(publication.tree.is_none());
    assert!(api.reference.borrow().is_none());
    assert!(api.pull.borrow().is_none());
}
#[test]
fn cumulative_turn_keeps_original_source_without_recapturing_host() {
    let source = Source {
        repository: "example/project".into(),
        source_root: "/operator-source".into(),
        commit: BASE.into(),
        baseline: "original-verified-baseline".into(),
    };
    let mut attempt = Attempt {
        github_source: Some(Box::new(source.clone())),
        ..Default::default()
    };
    prepare(
        &threads(),
        &mut attempt,
        Path::new("/deliberately-unavailable-later-baseline"),
    )
    .unwrap();
    assert_eq!(attempt.github_source.as_deref(), Some(&source));
}
#[test]
fn source_capture_rejects_dirty_untracked_ignored_and_stale_snapshot_inputs() {
    let root = crate::test_support::scratch("control-github-source");
    fs::create_dir(&root).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    source_git(&threads(), &root, &["init", "--quiet"]).unwrap();
    fs::write(root.join("file.txt"), b"committed\n").unwrap();
    fs::write(root.join(".gitignore"), b"ignored.txt\n").unwrap();
    source_git(&threads(), &root, &["add", "--", "file.txt", ".gitignore"]).unwrap();
    source_git(
        &threads(),
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Fixture",
        ],
    )
    .unwrap();
    let read = |path: &str| fs::read(root.join(path));
    assert!(verify_source(&threads(), &root, &["file.txt"], read).is_ok());
    fs::write(root.join("file.txt"), b"dirty\n").unwrap();
    assert!(
        verify_source(&threads(), &root, &["file.txt"], read)
            .unwrap_err()
            .to_string()
            .contains("clean committed")
    );
    fs::write(root.join("file.txt"), b"committed\n").unwrap();
    fs::write(root.join("untracked.txt"), b"untracked\n").unwrap();
    assert!(
        verify_source(&threads(), &root, &["file.txt"], read)
            .unwrap_err()
            .to_string()
            .contains("clean committed")
    );
    fs::remove_file(root.join("untracked.txt")).unwrap();
    fs::write(root.join("ignored.txt"), b"ignored dependency\n").unwrap();
    assert!(
        source_git(
            &threads(),
            &root,
            &["status", "--porcelain=v1", "--untracked-files=normal"]
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        verify_source(&threads(), &root, &["file.txt", "ignored.txt"], read)
            .unwrap_err()
            .to_string()
            .contains("ignored input")
    );
    assert!(
        verify_source(&threads(), &root, &["file.txt"], |_| Ok(b"stale snapshot\n".to_vec()))
            .unwrap_err()
            .to_string()
            .contains("committed Git objects")
    );
}
#[test]
fn disk_failure_prevents_a_reachable_branch_or_pull_request() {
    let api = Mock::new();
    let mut publication = publication();
    assert!(
        finish(&api, &mut publication, &edit(), |_| Err(io::Error::other(
            "Synthetic disk full"
        )))
        .is_err()
    );
    assert!(api.reference.borrow().is_none());
    assert!(api.pull.borrow().is_none());
}
#[test]
fn only_completed_same_chat_improvements_can_be_published() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "/improve Implement a fixture", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Completed;
    run.attempts.push(Attempt {
        status: crate::usage::AttemptStatus::Completed,
        artifact: Some("a-fixture".into()),
        github_source: Some(Box::new(Source {
            repository: "example/project".into(),
            source_root: "/fixture".into(),
            commit: BASE.into(),
            baseline: "original".into(),
        })),
        ..Default::default()
    });
    let input = Input {
        run_id: run.id().as_str().to_owned(),
        title: "Fixture".into(),
        body: String::new(),
    };
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_ok());
    state.runtime.runs[0].attempts[0].review_only = true;
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_err());
    state.runtime.runs[0].attempts[0].review_only = false;
    state.runtime.runs[0].persona = Some(crate::delegation::Persona {
        role: crate::delegation::Role::Judge,
        root: "fixture".into(),
        depth: 1,
        parent: Some("parent".into()),
        bundle: None,
    });
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_err());
    state.runtime.runs[0].persona = None;
    let other = crate::chat::create(&mut state);
    assert!(selected(&state.chats, &state.runtime.runs, &other, &input).is_err());
    state.runtime.runs[0].action = Action::Task;
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_err());
    state.runtime.runs[0].action = Action::Improve;
    state.runtime.runs[0].status = RunStatus::Running;
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_err());
    state.chats[0].actor = Actor::Unknown;
    assert!(selected(&state.chats, &state.runtime.runs, &chat, &input).is_err());
}

/// The source Git bound fails only a process that outlives it; a slow one under
/// load (the Nix build's parallel test run) finishes inside the 60 s guard.
#[test]
fn source_git_output_is_bounded_by_time_and_size() {
    let shell = |script: &str| {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        command
    };
    assert_eq!(
        bounded_output(&threads(), shell("sleep 0.2; printf ok"), 16, Duration::from_secs(30)).unwrap(),
        b"ok"
    );
    let started = std::time::Instant::now();
    assert_eq!(
        bounded_output(&threads(), shell("exec sleep 30"), 16, Duration::from_millis(50))
            .unwrap_err()
            .to_string(),
        "Source revision lookup timed out"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a hung process is killed at the bound"
    );
    assert!(
        bounded_output(
            &threads(),
            shell("printf 0123456789abcdefXYZ"),
            16,
            Duration::from_secs(30)
        )
        .is_err(),
        "output over the size bound fails"
    );
}
/// Pins the `/mcp` envelopes of the three GitHub tools served before the
/// state lock: unacknowledged mutations and reads fail as tool results, an
/// unacknowledged publication is a protocol error.
#[test]
fn github_mcp_envelopes_are_pinned() {
    let shared = crate::store::Store::new(State::default());
    let send = |body: Value| {
        let reply = crate::mcp_http::handle(&shared, &threads(), "POST", "/mcp", "", body.to_string().as_bytes());
        let served = reply.is_some();
        let text = String::from_utf8(reply.unwrap_or_default()).unwrap();
        (
            served,
            text.split_once("\r\n\r\n")
                .map(|(_, body)| serde_json::from_str::<Value>(body).unwrap()),
        )
    };
    let failure = |id: Value, text: &str| {
        Some(json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}],"isError":true}}))
    };
    for (body, expected) in [
        (
            json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"control_github_write"}}),
            failure(Value::Null, "GitHub mutations require an acknowledged JSON-RPC request"),
        ),
        (
            json!({"jsonrpc":"1.0","id":1,"method":"tools/call","params":{"name":"control_github_write"}}),
            failure(json!(1), "GitHub mutations require an acknowledged JSON-RPC request"),
        ),
        (
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"control_github_write","arguments":{}}}),
            failure(json!(2), "Expected chat_id and a typed GitHub operation"),
        ),
        (
            json!({"jsonrpc":"2.0","id":null,"method":"tools/call","params":{"name":"control_github_read"}}),
            failure(
                Value::Null,
                "GitHub inspection requires an acknowledged JSON-RPC request",
            ),
        ),
        (
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"control_github_read","arguments":{}}}),
            failure(json!(3), "Expected a bounded query (and optional chat_id)"),
        ),
        (
            json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"control_github_open_pr"}}),
            Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Publication requires an acknowledged JSON-RPC request"}}),
            ),
        ),
        (
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"control_github_open_pr","arguments":{}}}),
            failure(json!(4), "Expected run_id, title and optional body"),
        ),
    ] {
        assert_eq!(send(body.clone()), (true, expected), "{body}");
    }
    // Anything else reaches the operator MCP.
    let (_, listed) =
        send(json!({"jsonrpc":"2.0","id":5,"method":"tools/list","params":{"name":"control_github_write"}}));
    assert!(listed.unwrap()["result"]["tools"].is_array());
    let (_, chats) = send(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"control_chats_list"}}));
    assert_eq!(chats.unwrap()["result"]["structuredContent"]["data"], json!([]));
}

/// GitHub is called only with an intent that is durable: `intend` returns
/// none when storage refuses it under the lock (nothing is left) or fails
/// after the release (the intent stays, saved on recovery).
#[test]
fn a_publication_reaches_github_only_once_its_intent_is_durable() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "/improve Implement a fixture", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Completed;
    run.attempts.push(Attempt {
        status: crate::usage::AttemptStatus::Completed,
        artifact: Some("a-fixture".into()),
        github_source: Some(Box::new(Source {
            repository: "example/project".into(),
            source_root: "/fixture".into(),
            commit: BASE.into(),
            baseline: "original".into(),
        })),
        ..Default::default()
    });
    let input = || Input {
        run_id: state.runtime.runs[0].id().as_str().to_owned(),
        title: "Fixture".into(),
        body: String::new(),
    };
    let (first, second) = (input(), input());
    let store = crate::Store::new(state);
    let config = Configuration {
        repository: "example/project".into(),
        source_root: "/fixture".into(),
        token_file: Some("/fixture/token".into()),
        token_secret: None,
        ssh_secret: None,
        base: "main".into(),
        allow_merge: false,
        allow_dispatch: false,
        repositories: Vec::new(),
    };
    let refusal = intend(&store, &chat, first, "a-fixture", &config, BASE, refused);
    let Err(error) = refusal else {
        panic!("no publication to continue on GitHub")
    };
    assert!(
        error.to_string().contains("Could not save publication intent"),
        "{error}"
    );
    assert!(store.read(|state| state.github_publications.is_empty()).unwrap());
    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let kept = intend(&store, &chat, second, "a-fixture", &config, BASE, stage(&writer));
    let Err(error) = kept else {
        panic!("no publication to continue before its intent is durable")
    };
    assert!(error.to_string().contains("not saved yet"), "{error}");
    assert_eq!(
        store.read(|state| state.github_publications.len()).unwrap(),
        1,
        "others may have seen the intent, so it stays"
    );
}

#[test]
fn configuration_credential_enforces_single_valid_source_and_rest_reads_vault() {
    use control_secrets::{Expect, Paths, Secret, SecretName, Store as VaultStore, Tier, UnixSeconds};
    let dir = std::env::temp_dir().join(format!("control-gh-vault-{}", crate::ids::stamp()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = Paths {
        vault: dir.join("vault"),
        key: dir.join("vault.key"),
        anchor: dir.join("vault.anchor"),
    };
    let recovery = dir.join("recovery.key");
    let vault = VaultStore::init(paths.clone(), &recovery, None, &mut control_secrets::system_rng()).unwrap();
    let name = SecretName::try_from("github-api-token").unwrap();
    let secret = Secret::read_from(b"ghp_fixture_token_value\n".as_slice()).unwrap();
    vault
        .put(
            name,
            Tier::Everyday,
            &secret,
            Expect::Absent,
            UnixSeconds(1_000),
            &mut control_secrets::system_rng(),
        )
        .unwrap();

    let node_secrets = crate::node_secrets::NodeSecrets::at(Some(paths), Duration::from_secs(60));
    let both = Configuration {
        repository: "example/project".into(),
        source_root: "/fixture".into(),
        token_file: Some("/fixture/token".into()),
        token_secret: Some("github-api-token".into()),
        ssh_secret: None,
        base: "main".into(),
        allow_merge: true,
        allow_dispatch: false,
        repositories: Vec::new(),
    };
    assert!(both.credential().is_err(), "ambiguous dual credential must fail");
    let neither = Configuration {
        token_file: None,
        token_secret: None,
        ..both.clone()
    };
    assert!(neither.credential().is_err(), "missing credential must fail");

    let valid = Configuration {
        token_file: None,
        token_secret: Some("github-api-token".into()),
        ..both
    };
    let rest = Rest::new(&node_secrets, &valid).expect("vault token builds Rest client");
    assert!(rest.authorization.is_sensitive());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_repo_configuration_preserves_legacy_json_inherits_credentials_and_resolves_targets() {
    let legacy: Configuration = serde_json::from_value(json!({
        "repository": "example/primary",
        "source_root": "/fixture",
        "token_secret": "github-api-token",
        "ssh_secret": "git-ssh-key",
        "base": "main",
        "allow_merge": true
    }))
    .expect("legacy single-repo github.json must deserialize cleanly");
    assert!(!legacy.allow_dispatch);
    assert!(legacy.repositories.is_empty());
    let serialized = serde_json::to_value(&legacy).unwrap();
    assert!(serialized.get("repositories").is_none());
    assert!(serialized.get("allow_dispatch").is_none());

    let mut cfg = legacy;
    add_repository(
        &mut cfg,
        RepositoryBinding {
            repository: "example/secondary".into(),
            base: "develop".into(),
            token_secret: None,
            ssh_secret: None,
            allow_merge: false,
            allow_dispatch: true,
        },
    )
    .expect("add secondary repo");
    add_repository(
        &mut cfg,
        RepositoryBinding {
            repository: "example/custom-creds".into(),
            base: "release".into(),
            token_secret: Some("other-token".into()),
            ssh_secret: Some("other-ssh".into()),
            allow_merge: true,
            allow_dispatch: true,
        },
    )
    .expect("add repo with custom vault overrides");

    // Duplicate of primary is rejected; duplicate secondary updates in place.
    assert!(
        add_repository(
            &mut cfg,
            RepositoryBinding {
                repository: "EXAMPLE/PRIMARY".into(),
                base: "main".into(),
                token_secret: None,
                ssh_secret: None,
                allow_merge: false,
                allow_dispatch: false,
            }
        )
        .is_err()
    );
    let all = cfg.authorized_repositories();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].repository, "example/primary");
    assert_eq!(all[1].repository, "example/secondary");
    assert_eq!(all[1].token_secret.as_deref(), Some("github-api-token"));
    assert_eq!(all[1].ssh_secret.as_deref(), Some("git-ssh-key"));
    assert_eq!(all[2].token_secret.as_deref(), Some("other-token"));
    assert_eq!(all[2].ssh_secret.as_deref(), Some("other-ssh"));

    // Omitting repository falls back to primary.
    let primary = cfg.resolve_repository(None).unwrap();
    assert_eq!(primary.repository, "example/primary");
    assert!(primary.primary);
    assert!(primary.allow_merge);
    assert!(!primary.allow_dispatch);

    // Secondary inherits primary vault token and ssh_secret.
    let secondary = cfg.resolve_repository(Some("EXAMPLE/SECONDARY")).unwrap();
    assert_eq!(secondary.repository, "example/secondary");
    assert_eq!(secondary.base, "develop");
    assert!(!secondary.primary);
    assert!(!secondary.allow_merge);
    assert!(secondary.allow_dispatch);
    assert_eq!(
        secondary.credential,
        CredentialSource::Vault(control_secrets::SecretName::try_from("github-api-token").unwrap())
    );
    assert_eq!(secondary.ssh_secret.as_deref(), Some("git-ssh-key"));

    // Per-repo override selects its own vault secret.
    let custom = cfg.resolve_repository(Some("example/custom-creds")).unwrap();
    assert_eq!(
        custom.credential,
        CredentialSource::Vault(control_secrets::SecretName::try_from("other-token").unwrap())
    );
    assert_eq!(custom.ssh_secret.as_deref(), Some("other-ssh"));

    // Unauthorized or malformed repositories are rejected.
    assert!(cfg.resolve_repository(Some("evil/unlisted")).is_err());
    assert!(cfg.resolve_repository(Some("../escape")).is_err());

    // Cannot remove primary; can remove secondary.
    assert!(remove_repository(&mut cfg, "example/primary").is_err());
    remove_repository(&mut cfg, "example/secondary").unwrap();
    assert!(cfg.resolve_repository(Some("example/secondary")).is_err());
    assert_eq!(cfg.authorized_repositories().len(), 2);
}

#[test]
fn workflow_dispatch_accepts_http_200_and_204_only() {
    assert!(is_dispatch_accepted(200));
    assert!(is_dispatch_accepted(204));
    for rejected in [201, 202, 400, 401, 403, 404, 422, 500] {
        assert!(!is_dispatch_accepted(rejected), "HTTP {rejected} must not be accepted");
    }
}
