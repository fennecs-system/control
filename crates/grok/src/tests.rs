use super::*;
use std::path::PathBuf;

fn args(spec: &RunSpec) -> Vec<String> {
    control_isolation::golden::run(spec)
}
fn login(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("control-grok-{tag}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let auth = root.join("auth.json");
    cli::private_file(&auth, "{}").unwrap();
    auth
}
/// The login as the host grants it: the file and its owner.
fn granted(auth: &Path) -> Granted {
    let meta = fs::symlink_metadata(auth).unwrap();
    Granted::located(
        control_agent::Form::Session,
        auth.to_path_buf(),
        User {
            uid: meta.uid(),
            gid: meta.gid(),
        },
    )
}
fn message(ended: Option<&str>, stderr: &[u8]) -> String {
    let ended = ended.map(|text| Ending {
        text: text.to_owned(),
        rejected_tools: false,
    });
    diagnose(ended, stderr).message(&control_agent::SignIn::from(
        "control grok login --account work".to_owned(),
    ))
}

#[test]
fn the_container_mounts_the_login_read_only_and_keeps_grok_state_on_a_tmpfs() {
    let auth = login("container");
    let args = args(
        &container(
            "control-run-1",
            "node",
            &granted(&auth),
            Path::new("/private"),
            "sha256:img",
        )
        .unwrap(),
    );
    let joined = args.join(" ");
    assert!(joined.contains(&format!(
        "type=bind,src={},dst=/home/agent/.grok/auth.json,readonly",
        auth.display()
    )));
    assert!(joined.contains("--tmpfs /home/agent/.grok:rw,nosuid,"));
    assert!(joined.contains("--env GROK_HOME=/home/agent/.grok"));
    // The shared CLI isolation: immutable root, no capabilities, no new privileges.
    for flag in [
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pull=never",
    ] {
        assert!(args.iter().any(|a| a == flag), "{flag}");
    }
    assert!(!joined.contains("XAI_API_KEY"));
    fs::remove_dir_all(auth.parent().unwrap()).unwrap();
}

#[test]
fn every_run_removes_groks_own_tools_and_a_text_call_the_mcp_tools_too() {
    // An `mcp__` allowlist entry names no built-in tool and is never unknown.
    assert!(NO_TOOLS.starts_with("mcp__"));
    for flag in [
        "--always-approve",
        "--no-subagents",
        "--disable-web-search",
        "--no-memory",
        "--no-auto-update",
    ] {
        assert!(FLAGS.contains(&flag), "{flag}");
    }
    assert_eq!(&FLAGS[..2], ["--output-format", "streaming-json"]);
    // The catalog prefix the decoder expects is this server's name.
    assert_eq!(CONFIG, "[mcp_servers.control]\ncommand = \"/bin/control-room-mcp\"\n");
}

#[test]
fn a_known_failure_gets_the_fixed_message_and_an_unknown_one_groks_own_ending() {
    assert_eq!(
        message(Some("Grok ended with an error: Rate limit exceeded."), b""),
        "The signed-in Grok account reached a usage or rate limit."
    );
    assert_eq!(
        message(Some("Grok ended with max_tokens."), b""),
        "Grok ended with max_tokens."
    );
    assert_eq!(
        message(None, b"error: 401 Unauthorized"),
        "Grok account authentication was rejected. Sign in again with control grok login --account work and submit a new run."
    );
    assert!(message(None, b"").starts_with("Grok stopped without success."));
}

#[test]
fn the_backend_is_selected_by_its_prefix_and_treated_like_the_shared_default() {
    // Control's shared framing and captured turn context, not its own prompt.
    assert!(Grok.own_prompt("", false, false).is_none() && Grok.host_shell() && !Grok.review_mount());
    assert_eq!(
        (Grok.mailbox(), Grok.probe_workspace()),
        (Some("grok-mailbox"), "grok-isolation-probe")
    );
}

#[test]
fn grok_launch_vectors_are_pinned() {
    use control_isolation::golden::{fill, pin_equivalent, run};
    let auth = login("golden");
    let root = auth.parent().unwrap().to_path_buf();
    let meta = fs::symlink_metadata(&auth).unwrap();
    let (uid, gid) = (meta.uid().to_string(), meta.gid().to_string());
    let values = [
        ("root", root.to_str().unwrap()),
        ("uid", uid.as_str()),
        ("gid", gid.as_str()),
    ];
    let workspace = root.join("workspace");
    let granted = granted(&auth);
    let call = TextCall {
        image: "sha256:img",
        name: "control-summary-1",
        workspace: &workspace,
        node: "node-1",
        model: "grok-4.7",
        login: Some(&granted),
    };
    pin_equivalent(&run(&text_container(&call, &granted).unwrap()), &fill(TEXT, &values));
    let turn = turn_container(
        "control-run-1",
        "node-1",
        &granted,
        &root,
        &root.join("grok-config.toml"),
        &root.join("grok-prompt"),
        &root.join(MAILBOX),
        "sha256:img",
        "grok-4.7",
    )
    .unwrap();
    pin_equivalent(&run(&turn), &fill(TURN, &values));
    let login = login_container(
        "control-grok-login-7",
        "node-1",
        User {
            uid: meta.uid(),
            gid: meta.gid(),
        },
        &root,
        "sha256:img",
    )
    .unwrap();
    pin_equivalent(&run(&login), &fill(LOGIN, &values));
    fs::remove_dir_all(root).unwrap();
}
const TEXT: &[&str] = &[
    "run",
    "--rm",
    "--pull=never",
    "--name",
    "control-summary-1",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-summary-1",
    "--label",
    "dev.control.purpose=check",
    "--user",
    "{uid}:{gid}",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
    "--memory=2g",
    "--cpus=2",
    "--tmpfs",
    "/tmp:rw,nosuid,size=128m",
    "--tmpfs",
    "/home/agent:rw,nosuid,mode=700,uid={uid},gid={gid},size=64m",
    "--env",
    "HOME=/home/agent",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--env",
    "CLAUDE_CONFIG_DIR=/home/agent/.claude",
    "--workdir",
    "/workspace",
    "--interactive",
    "--env",
    "GROK_HOME=/home/agent/.grok",
    "--tmpfs",
    "/home/agent/.grok:rw,nosuid,uid={uid},gid={gid},size=64m",
    "--mount",
    "type=bind,src={root}/auth.json,dst=/home/agent/.grok/auth.json,readonly",
    "--mount",
    "type=bind,src={root}/workspace,dst=/workspace,readonly",
    "sha256:img",
    "bash",
    "-c",
    "cat > /tmp/prompt && exec grok \"$@\" --prompt-file /tmp/prompt",
    "grok",
    "--output-format",
    "streaming-json",
    "--no-auto-update",
    "--always-approve",
    "--no-subagents",
    "--disable-web-search",
    "--no-memory",
    "--no-plan",
    "--verbatim",
    "--tools",
    "mcp__control",
    "--disallowed-tools",
    "search_tool,use_tool",
    "--model",
    "grok-4.7",
];
const TURN: &[&str] = &[
    "run",
    "--rm",
    "--pull=never",
    "--name",
    "control-run-1",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-run-1",
    "--label",
    "dev.control.purpose=run",
    "--user",
    "{uid}:{gid}",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
    "--memory=2g",
    "--cpus=2",
    "--tmpfs",
    "/tmp:rw,nosuid,size=128m",
    "--tmpfs",
    "/home/agent:rw,nosuid,mode=700,uid={uid},gid={gid},size=64m",
    "--env",
    "HOME=/home/agent",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--env",
    "CLAUDE_CONFIG_DIR=/home/agent/.claude",
    "--workdir",
    "/workspace",
    "--interactive",
    "--env",
    "GROK_HOME=/home/agent/.grok",
    "--tmpfs",
    "/home/agent/.grok:rw,nosuid,uid={uid},gid={gid},size=64m",
    "--mount",
    "type=bind,src={root}/auth.json,dst=/home/agent/.grok/auth.json,readonly",
    "--mount",
    "type=bind,src={root}/grok-config.toml,dst=/home/agent/.grok/config.toml,readonly",
    "--mount",
    "type=bind,src={root}/grok-prompt,dst=/home/agent/prompt,readonly",
    "--mount",
    "type=bind,src={root}/grok-mailbox,dst=/workspace",
    "sha256:img",
    "grok",
    "--prompt-file",
    "/home/agent/prompt",
    "--output-format",
    "streaming-json",
    "--no-auto-update",
    "--always-approve",
    "--no-subagents",
    "--disable-web-search",
    "--no-memory",
    "--no-plan",
    "--verbatim",
    "--tools",
    "mcp__control",
    "--model",
    "grok-4.7",
];
const LOGIN: &[&str] = &[
    "run",
    "--rm",
    "--pull=never",
    "--name",
    "control-grok-login-7",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-grok-login-7",
    "--label",
    "dev.control.purpose=check",
    "--user",
    "{uid}:{gid}",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
    "--memory=2g",
    "--cpus=2",
    "--tmpfs",
    "/tmp:rw,nosuid,size=128m",
    "--tmpfs",
    "/home/agent:rw,nosuid,mode=700,uid={uid},gid={gid},size=64m",
    "--env",
    "HOME=/home/agent",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--env",
    "CLAUDE_CONFIG_DIR=/home/agent/.claude",
    "--workdir",
    "/workspace",
    "--interactive",
    "--tty",
    "--env",
    "GROK_HOME=/home/agent/.grok",
    "--env",
    "GROK_AUTH_PATH=/home/agent/.grok-login/auth.json",
    "--tmpfs",
    "/workspace:rw,nosuid,size=1m",
    "--mount",
    "type=bind,src={root},dst=/home/agent/.grok-login",
    "sha256:img",
    "grok",
    "login",
    "--device-auth",
];

/// An API-key account's containers: the key is one read-only secret mount,
/// `control-grok` exports it for Grok alone, and Control's MCP server starts
/// without it.
#[test]
fn an_api_key_is_mounted_and_exported_only_inside_grok() {
    let root = std::env::temp_dir().join(format!("control-grok-key-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let key = root.join(KEY_FILE);
    cli::private_file(&key, "xai-CANARY").unwrap();
    let meta = fs::symlink_metadata(&key).unwrap();
    let granted = Granted::located(
        Form::ApiKey,
        key.clone(),
        User {
            uid: meta.uid(),
            gid: meta.gid(),
        },
    );
    let call = TextCall {
        image: "sha256:img",
        name: "control-summary-1",
        workspace: &root,
        node: "node-1",
        model: "grok-4.7",
        login: Some(&granted),
    };
    let text = text_container(&call, &granted).unwrap();
    let turn = turn_container(
        "control-run-1",
        "node-1",
        &granted,
        &root,
        &root.join("grok-config.toml"),
        &root.join("grok-prompt"),
        &root,
        "sha256:img",
        "grok-4.7",
    )
    .unwrap();
    assert_eq!(turn.argv[0], "control-grok");
    assert!(text.argv[2].contains("exec control-grok "), "{:?}", text.argv);
    for spec in [&text, &turn] {
        let [secret] = spec.secrets.as_slice() else {
            panic!("one secret: {:?}", spec.secrets)
        };
        assert_eq!(
            (
                secret.name.as_str(),
                secret.target.as_str(),
                secret.access,
                &secret.source
            ),
            ("grok/api-key", KEY, Access::ReadOnly, &key)
        );
        let shown = format!("{:?}{:?}", spec.argv, spec.env);
        assert!(!shown.contains("CANARY") && !shown.contains("XAI_API_KEY"), "{shown}");
    }
    assert_eq!(config_for(&granted), KEY_CONFIG);
    assert!(KEY_CONFIG.contains(r#"args = ["-u", "XAI_API_KEY", "/bin/control-room-mcp"]"#));
    assert!(Grok.private_names().contains(&KEY_FILE));
    fs::remove_dir_all(root).unwrap();
}

/// A rejected tool is the typed failure even when the ending's wording
/// resembles a provider cause (a tool named after a login error).
#[test]
fn a_rejected_tool_is_always_an_unexpected_tool_failure() {
    let text = "stopped: unexpected tool (authentication required / resource_exhausted)";
    let ended = Some(Ending {
        text: text.to_owned(),
        rejected_tools: true,
    });
    assert_eq!(
        diagnose(ended, b"rate limit"),
        Failure::UnexpectedTools(text.to_owned())
    );
}

/// A turn and a text call run as the login's owner and carry the login,
/// whatever its form, read-only beneath the CLI's private home, and nothing
/// else secret.
#[test]
fn the_login_is_read_only_beneath_the_private_home_of_the_cli_uid() {
    let auth = login("private");
    let root = auth.parent().unwrap().to_path_buf();
    let owner = granted(&auth).owner();
    for (form, target) in [(Form::Session, AUTH), (Form::ApiKey, KEY)] {
        let granted = Granted::located(form, auth.clone(), owner);
        let turn = turn_container(
            "control-run-1",
            "node-1",
            &granted,
            &root,
            &root.join("grok-config.toml"),
            &root.join("grok-prompt"),
            &root.join(MAILBOX),
            "sha256:img",
            "grok-4.7",
        )
        .unwrap();
        let call = TextCall {
            image: "sha256:img",
            name: "control-summary-1",
            workspace: &root.join("workspace"),
            node: "node-1",
            model: "grok-4.7",
            login: Some(&granted),
        };
        let text = text_container(&call, &granted).unwrap();
        for spec in [turn, text] {
            assert_eq!(spec.user, Some(owner));
            assert_eq!(cli::secrets_private(&spec), Ok(()));
            let targets: Vec<_> = spec.secrets.iter().map(|s| (s.target.as_str(), s.access)).collect();
            assert_eq!(targets, [(target, Access::ReadOnly)], "{form:?}");
        }
    }
}

/// A refreshable sign-in changes exactly two things in the pinned turn and
/// text vectors: its folder is mounted writable instead of the file
/// read-only, and Grok is pointed at the file in it.
#[test]
fn a_refreshable_sign_in_mounts_its_own_folder_writable() {
    use control_isolation::golden::{fill, pin_equivalent, run};
    let auth = login("refreshable");
    let root = auth.parent().unwrap().to_path_buf();
    let meta = fs::symlink_metadata(&auth).unwrap();
    let (uid, gid) = (meta.uid().to_string(), meta.gid().to_string());
    let values = [
        ("root", root.to_str().unwrap()),
        ("uid", uid.as_str()),
        ("gid", gid.as_str()),
    ];
    let refreshed = |golden: &[&str]| {
        let file = fill(
            &["type=bind,src={root}/auth.json,dst=/home/agent/.grok/auth.json,readonly"],
            &values,
        );
        fill(golden, &values)
            .into_iter()
            .flat_map(|word| {
                if word == "GROK_HOME=/home/agent/.grok" {
                    vec![
                        word,
                        "--env".to_owned(),
                        "GROK_AUTH_PATH=/home/agent/.grok-login/auth.json".to_owned(),
                    ]
                } else if word == file[0] {
                    fill(&["type=bind,src={root},dst=/home/agent/.grok-login"], &values)
                } else {
                    vec![word]
                }
            })
            .collect::<Vec<_>>()
    };
    let granted = Granted::refreshable(
        auth.clone(),
        User {
            uid: meta.uid(),
            gid: meta.gid(),
        },
    );
    let workspace = root.join("workspace");
    let call = TextCall {
        image: "sha256:img",
        name: "control-summary-1",
        workspace: &workspace,
        node: "node-1",
        model: "grok-4.7",
        login: Some(&granted),
    };
    let text = text_container(&call, &granted).unwrap();
    pin_equivalent(&run(&text), &refreshed(TEXT));
    let turn = turn_container(
        "control-run-1",
        "node-1",
        &granted,
        &root,
        &root.join("grok-config.toml"),
        &root.join("grok-prompt"),
        &root.join(MAILBOX),
        "sha256:img",
        "grok-4.7",
    )
    .unwrap();
    pin_equivalent(&run(&turn), &refreshed(TURN));
    for spec in [turn, text] {
        assert_eq!(cli::secrets_private(&spec), Ok(()));
        assert_eq!(spec.secrets[0].access, Access::ReadWrite);
    }
    // The turn sweeps that folder; the sign-in, the lock Grok never deletes,
    // its temporary copies and a corrupt backup stay.
    assert_eq!(
        control_agent::sweep_plan(
            [
                "auth.json",
                "auth.json.lock",
                ".41.7.tmp",
                "auth.json.corrupt.1700000000000",
                KEY_FILE,
                "config.toml",
                "sessions",
                "logs",
            ],
            SIGN_IN.keep
        ),
        ["config.toml", "sessions", "logs"]
    );
    assert!(Grok.private_names().contains(&".grok-login"));
    fs::remove_dir_all(root).unwrap();
}
