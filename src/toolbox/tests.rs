use super::*;
use crate::test_support::threads;
#[test]
fn toolbox_tools_reject_unknown_arguments() {
    let integrations = crate::integrations::Integrations::new();
    assert!(
        call(
            &integrations,
            &threads(),
            "control_rust_run",
            &json!({"code":"", "mount":"/"})
        )
        .is_err()
    );
    assert!(
        call(
            &integrations,
            &threads(),
            "control_web_search",
            &json!({"query":"", "url":"http://localhost"})
        )
        .is_err()
    );
}
#[test]
#[ignore = "requires the pinned Nix development image; no model calls"]
fn live_rust_playground_success_errors_and_timeout() {
    let ok = playground(&threads(), "fn main() { println!(\"control-rust-ok\"); }").unwrap();
    assert_eq!(ok["success"], true);
    assert!(ok["output"].as_str().unwrap().contains("control-rust-ok"));
    let err = playground(&threads(), "fn main() { invalid rust }").unwrap();
    assert_eq!(err["success"], false);
    assert!(err["status"].as_str().unwrap().starts_with("compile "));
    let timeout = playground(&threads(), "fn main() { loop { std::hint::spin_loop(); } }").unwrap();
    assert_eq!(timeout["status"], "run timeout");
}

#[test]
fn playground_launch_vectors_are_pinned() {
    use crate::engine::golden::{fill, pin_equivalent, run};
    pin_equivalent(
        &run(&playground_container("control-playground-1", "sha256:img", false)),
        &fill(GOLDEN, &[]),
    );
    pin_equivalent(
        &run(&playground_container("control-playground-1", "sha256:img", true)),
        &fill(GOLDEN_BENCH, &[]),
    );
}
const GOLDEN: &[&str] = &[
    "run",
    "--rm",
    "--pull=never",
    "--name",
    "control-playground-1",
    "--label",
    "dev.control.tool=playground",
    "--network=none",
    "--user=65532:65532",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--memory=768m",
    "--cpus=1",
    "--pids-limit=64",
    "--tmpfs",
    "/tmp:rw,nosuid,exec,mode=1777,size=96m",
    "--env",
    "HOME=/tmp",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--workdir=/tmp",
    "--entrypoint=/bin/control-playground",
    "-i",
    "sha256:img",
];
const GOLDEN_BENCH: &[&str] = &[
    "run",
    "--rm",
    "--pull=never",
    "--name",
    "control-playground-1",
    "--label",
    "dev.control.tool=playground",
    "--network=none",
    "--user=65532:65532",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--memory=768m",
    "--cpus=1",
    "--pids-limit=64",
    "--tmpfs",
    "/tmp:rw,nosuid,exec,mode=1777,size=96m",
    "--env",
    "HOME=/tmp",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--workdir=/tmp",
    "--entrypoint=/bin/control-playground",
    "-i",
    "sha256:img",
    "--bench",
];
