use super::*;
use crate::{Limits, User};

fn spec() -> RunSpec {
    RunSpec {
        name: "n".into(),
        image: "i".into(),
        root: Access::ReadWrite,
        ..RunSpec::default()
    }
}

#[test]
fn cancellation_stops_an_in_flight_engine_process_before_its_timeout() {
    use std::cell::Cell;
    let checks = Cell::new(0);
    let started = Instant::now();
    let error = bounded_output_cancellable(Command::new("sleep").arg("30"), Duration::from_secs(20), false, &|| {
        checks.set(checks.get() + 1);
        checks.get() > 2
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn an_already_cancelled_probe_does_not_launch_a_process() {
    let error =
        bounded_output_cancellable(&mut Command::new("missing-engine-canary"), READY, false, &|| true).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn each_lifetime_has_its_own_verb() {
    assert_eq!(
        Docker::detached_arguments(&RunSpec {
            pid1: Pid1::Init,
            ..spec()
        })
        .unwrap()[..4],
        ["run", "--detach", "--pull=never", "--init"]
    );
    let created = Docker::create_arguments(&RunSpec {
        disk: Some(Size::Mib(512)),
        limits: Limits {
            memory: Some(Size::Bytes(1024)),
            ..Limits::default()
        },
        ..spec()
    })
    .unwrap();
    assert_eq!(created[..3], ["create", "--pull=never", "--restart=no"]);
    assert!(created.windows(2).any(|pair| pair == ["--storage-opt", "size=512M"]));
    assert!(created.contains(&"--memory=1024".to_owned()) && !created.contains(&"--rm".to_owned()));
}

#[test]
fn exec_renders_user_environment_and_input() {
    let exec = ExecSpec {
        container: "c1".into(),
        user: Some(User { uid: 7, gid: 8 }),
        workdir: Some("/workspace".into()),
        env: vec![("A".into(), "b".into())],
        input: Input::Attached,
        argv: vec!["tar".into(), "-x".into()],
    };
    assert_eq!(
        Docker::exec_arguments(&exec),
        [
            "exec",
            "--interactive",
            "--user",
            "7:8",
            "--env",
            "A=b",
            "--workdir",
            "/workspace",
            "c1",
            "tar",
            "-x"
        ]
    );
    assert_eq!(
        Docker::exec_arguments(&ExecSpec {
            container: "c1".into(),
            argv: vec!["true".into()],
            ..ExecSpec::default()
        }),
        ["exec", "c1", "true"]
    );
}

#[test]
fn listings_filter_by_state_and_selection() {
    let format = ["--format", LISTING];
    assert_eq!(
        list_arguments(States::Running, &Select::Id("abc".into())),
        [&["ps", "--no-trunc", "--filter", "id=abc"][..], &format].concat()
    );
    assert_eq!(
        list_arguments(States::All, &Select::Name("control-x".into())),
        [
            &["ps", "--all", "--no-trunc", "--filter", "name=^/control-x$"][..],
            &format
        ]
        .concat()
    );
    assert_eq!(
        list_arguments(
            States::All,
            &Select::Labels(vec![("a".into(), "1".into()), ("b".into(), "2".into())])
        ),
        [
            &[
                "ps",
                "--all",
                "--no-trunc",
                "--filter",
                "label=a=1",
                "--filter",
                "label=b=2"
            ][..],
            &format
        ]
        .concat()
    );
    assert_eq!(
        list_arguments(States::All, &Select::Any),
        [&["ps", "--all", "--no-trunc"][..], &format].concat()
    );
}

#[test]
fn engine_requests_drain_pipes_and_reject_partial_results() {
    let output = bounded_output(Command::new("head").args(["-c", "131072", "/dev/zero"]), REQUEST, false).unwrap();
    assert_eq!(output.len(), 131072);
    assert!(
        bounded_output(
            Command::new("head").args(["-c", "1048577", "/dev/zero"]),
            REQUEST,
            false
        )
        .is_err()
    );
}
#[test]
fn engine_request_deadline_does_not_wait_for_process_exit() {
    let started = Instant::now();
    assert!(bounded_output(Command::new("sleep").arg("5"), Duration::from_millis(30), false).is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
}
#[test]
fn engine_diagnostics_are_opt_in_and_bounded() {
    let missing = "/control-qa-missing-storage-probe";
    let error = bounded_output(Command::new("ls").arg(missing), Duration::from_secs(2), true).unwrap_err();
    assert!(error.to_string().contains(missing));
    let redacted = bounded_output(Command::new("ls").arg(missing), Duration::from_secs(2), false).unwrap_err();
    assert_eq!(redacted.to_string(), "Container engine request failed");
    let error = bounded_output(
        Command::new("sh").args(["-c", "head -c 65536 /dev/zero >&2; exit 1"]),
        Duration::from_secs(2),
        true,
    )
    .unwrap_err();
    assert!(error.to_string().len() <= 4096 + "Container engine request failed: ".len());
}

struct TempHome(std::path::PathBuf);
impl TempHome {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "control-orbstack-fallback-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}
impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn orbstack_fallback_resolves_when_desktop_context_is_stale_and_orbstack_socket_exists() {
    let home = TempHome::new("stale-desktop");
    home.write(
        ".docker/config.json",
        br#"{
            "auths": { "https://index.docker.io/v1/": {} },
            "credsStore": "desktop",
            "currentContext": "desktop-linux"
        }"#,
    );
    home.write(".orbstack/run/docker.sock", b"");

    let resolved = engine_cli::resolve_fallback_docker_host(None, None, None, Some(&home.0));
    let expected = format!("unix://{}/.orbstack/run/docker.sock", home.0.display());
    assert_eq!(resolved.as_deref(), Some(expected.as_str()));

    // Empty DOCKER_HOST / DOCKER_CONTEXT env values are treated as unset.
    let empty = std::ffi::OsStr::new("");
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(Some(empty), Some(empty), None, Some(&home.0)).as_deref(),
        Some(expected.as_str())
    );
}

#[test]
fn orbstack_fallback_never_overrides_explicit_docker_host_or_context() {
    let home = TempHome::new("explicit-env");
    home.write(".docker/config.json", br#"{"currentContext":"desktop-linux"}"#);
    home.write(".orbstack/run/docker.sock", b"");

    assert_eq!(
        engine_cli::resolve_fallback_docker_host(
            Some(std::ffi::OsStr::new("unix:///custom/docker.sock")),
            None,
            None,
            Some(&home.0),
        ),
        None
    );
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, Some(std::ffi::OsStr::new("orbstack")), None, Some(&home.0),),
        None
    );
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(
            None,
            Some(std::ffi::OsStr::new("desktop-linux")),
            None,
            Some(&home.0),
        ),
        None
    );
}

#[test]
fn orbstack_fallback_skips_when_desktop_socket_exists_or_orbstack_socket_is_missing() {
    let home = TempHome::new("desktop-running");
    home.write(".docker/config.json", br#"{"currentContext":"desktop-linux"}"#);
    home.write(".docker/run/docker.sock", b"");
    home.write(".orbstack/run/docker.sock", b"");
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, None, Some(&home.0)),
        None,
        "must not override when Docker Desktop socket exists"
    );

    let no_orb = TempHome::new("no-orbstack");
    no_orb.write(".docker/config.json", br#"{"currentContext":"desktop-linux"}"#);
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, None, Some(&no_orb.0)),
        None,
        "must not set DOCKER_HOST when OrbStack socket is absent"
    );
}

#[test]
fn orbstack_fallback_checks_top_level_context_custom_config_dir_and_malformed_json() {
    let home = TempHome::new("contexts");
    home.write(".orbstack/run/docker.sock", b"");

    // Non-desktop context -> None.
    home.write(".docker/config.json", br#"{"currentContext":"orbstack"}"#);
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, None, Some(&home.0)),
        None
    );

    // Nested key with the same name -> must not match top-level currentContext.
    home.write(
        ".docker/config.json",
        br#"{"nested":{"currentContext":"desktop-linux"},"arr":[{"currentContext":"desktop-linux"}]}"#,
    );
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, None, Some(&home.0)),
        None
    );

    // Malformed JSON -> None.
    home.write(".docker/config.json", br#"{"currentContext": "desktop-linux""#);
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, None, Some(&home.0)),
        None
    );

    // Custom DOCKER_CONFIG directory with escaped strings & arrays before currentContext.
    let custom_cfg = home.0.join("custom-docker-cfg");
    std::fs::create_dir_all(&custom_cfg).unwrap();
    std::fs::write(
        custom_cfg.join("config.json"),
        br#"{
            "note": "escaped \"quote\" and \\ slash",
            "flags": [true, false, null, 42, {"k": "v"}],
            "currentContext": "desktop-linux"
        }"#,
    )
    .unwrap();
    let expected = format!("unix://{}/.orbstack/run/docker.sock", home.0.display());
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, Some(&custom_cfg), Some(&home.0)).as_deref(),
        Some(expected.as_str())
    );

    // Missing HOME -> None.
    assert_eq!(
        engine_cli::resolve_fallback_docker_host(None, None, Some(&custom_cfg), None),
        None
    );
}
