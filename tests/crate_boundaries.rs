//! Dependency direction among workspace crates: shared formats live in leaf
//! crates that clients and the server both use; only the binary composes the
//! clients. See docs/CRATE-BOUNDARIES.md.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Each client-side crate, agent backend crate (and the root) with the only
/// crates that may depend on it. Only the root links a backend, so no backend
/// depends on another, on a client or on the root.
const UPPER: [(&str, &[&str]); 11] = [
    ("control", &[]),
    (
        "control-client",
        &["control", "control-web", "control-tui", "control-discord"],
    ),
    ("control-web", &["control"]),
    ("control-tui", &["control"]),
    ("control-discord", &["control"]),
    ("control-codex", &["control"]),
    ("control-claude", &["control"]),
    ("control-grok", &["control"]),
    ("control-antigravity", &["control"]),
    ("control-local", &["control"]),
    (
        "control-agent",
        &[
            "control",
            "control-codex",
            "control-claude",
            "control-grok",
            "control-antigravity",
            "control-local",
        ],
    ),
];

/// `package -> dependency` edges that break the direction, in any dependency kind.
fn violations(graph: &[(String, Vec<String>)]) -> Vec<(&str, &str)> {
    graph
        .iter()
        .flat_map(|(package, dependencies)| {
            dependencies
                .iter()
                .map(move |dependency| (package.as_str(), dependency.as_str()))
        })
        .filter(|(package, dependency)| package != dependency)
        .filter(|(package, dependency)| {
            UPPER
                .iter()
                .any(|(upper, allowed)| upper == dependency && !allowed.contains(package))
        })
        .collect()
}

/// `cargo metadata` for the root workspace, without resolving dependencies.
fn metadata() -> Value {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--manifest-path",
        ])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .output()
        .expect("cargo metadata runs");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON")
}

/// Workspace packages and the workspace crates each one names.
fn workspace() -> Vec<(String, Vec<String>)> {
    let metadata = metadata();
    let names = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["name"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let members = names(&metadata["packages"]);
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|package| {
            let dependencies = names(&package["dependencies"])
                .into_iter()
                .filter(|name| members.contains(name))
                .collect();
            (package["name"].as_str().unwrap_or_default().to_owned(), dependencies)
        })
        .collect()
}

#[test]
fn leaf_crates_and_clients_do_not_depend_upwards() {
    let graph = workspace();
    [
        "control",
        "control-protocol",
        "control-client",
        "control-web",
        "control-delivery",
        "control-diff",
        "control-url-names",
        "control-ingress",
        "control-isolation",
        "control-agent",
        "control-codex",
        "control-claude",
        "control-grok",
        "control-antigravity",
        "control-local",
        "control-policy",
        "control-program",
    ]
    .iter()
    .for_each(|name| {
        assert!(
            graph.iter().any(|(package, _)| package == name),
            "{name} is not a workspace member"
        )
    });
    assert_eq!(violations(&graph), Vec::<(&str, &str)>::new());
}

#[test]
fn the_rule_rejects_a_leaf_depending_on_a_client() {
    let graph = [
        ("control-delivery".to_owned(), vec!["control-client".to_owned()]),
        (
            "control-client".to_owned(),
            vec!["control".to_owned(), "control-delivery".to_owned()],
        ),
        (
            "control".to_owned(),
            vec!["control".to_owned(), "control-client".to_owned()],
        ),
    ];
    assert_eq!(
        violations(&graph),
        [("control-delivery", "control-client"), ("control-client", "control")]
    );
}

#[test]
fn every_workspace_package_is_on_edition_2024() {
    let metadata = metadata();
    let other_editions = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["edition"] != "2024")
        .map(|package| format!("{} ({})", package["name"], package["edition"]))
        .collect::<Vec<_>>();
    assert_eq!(other_editions, Vec::<String>::new());
}

/// Standalone manifests are their own workspaces and cannot inherit the edition.
#[test]
fn standalone_manifests_are_on_edition_2024() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tools = std::fs::read_dir(root.join("tools")).expect("tools directory is readable");
    let other_editions = tools
        .filter_map(|entry| entry.ok().map(|entry| entry.path().join("Cargo.toml")))
        .chain([root.join("web/Cargo.toml")])
        .filter(|manifest| manifest.is_file())
        .filter(|manifest| {
            let text = std::fs::read_to_string(manifest).expect("manifest is readable");
            !text.lines().any(|line| line.trim() == r#"edition = "2024""#)
        })
        .collect::<Vec<_>>();
    assert_eq!(other_editions, Vec::<PathBuf>::new());
}

#[test]
fn the_rule_rejects_a_backend_depending_on_another_backend_or_the_root() {
    let graph = [
        (
            "control-grok".to_owned(),
            vec!["control-agent".to_owned(), "control-claude".to_owned()],
        ),
        ("control-codex".to_owned(), vec!["control".to_owned()]),
        ("control-agent".to_owned(), vec!["control-client".to_owned()]),
        (
            "control".to_owned(),
            vec!["control-agent".to_owned(), "control-grok".to_owned()],
        ),
    ];
    assert_eq!(
        violations(&graph),
        [
            ("control-grok", "control-claude"),
            ("control-codex", "control"),
            ("control-agent", "control-client")
        ]
    );
}

/// Every backend's turn reaches the host only through `control_agent::Host`:
/// outside tests, the root never drives the local loop or implements its
/// effects, so no backend has a door into the host the others lack.
#[test]
fn the_root_drives_no_backend_loop_directly() {
    fn sources(directory: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(directory)
            .expect("source directory is readable")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .flat_map(|path| match path.is_dir() {
                true if path.file_name().is_some_and(|name| name == "tests") => Vec::new(),
                true => sources(&path),
                false => vec![path],
            })
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .filter(|path| path.file_name().is_some_and(|name| name != "tests.rs"))
            .collect()
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let doors = sources(&root)
        .into_iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .expect("source is readable")
                .contains("tool_loop")
        })
        .collect::<Vec<_>>();
    assert_eq!(doors, Vec::<PathBuf>::new());
}

/// Server runtime and HTTP routing modules must never import `control_client`
/// transport code; shared protocol vocabulary lives in `control_protocol`.
/// Only CLI/stdio entrypoints in the single binary may reach `control_client`.
#[test]
fn server_modules_do_not_import_control_client() {
    fn sources(directory: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(directory)
            .expect("source directory is readable")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .flat_map(|path| match path.is_dir() {
                true if path.file_name().is_some_and(|name| name == "tests") => Vec::new(),
                true => sources(&path),
                false => vec![path],
            })
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .filter(|path| path.file_name().is_some_and(|name| name != "tests.rs"))
            .collect()
    }
    const ALLOWED_CLI_ENTRYPOINTS: [&str; 6] = [
        "src/cli.rs",
        "src/mcp_stdio.rs",
        "src/mcp_chat.rs",
        "src/cleanup.rs",
        "src/github.rs",
        "src/providers/accounts.rs",
    ];
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let violations = sources(&manifest_dir.join("src"))
        .into_iter()
        .filter_map(|path| {
            let rel = path
                .strip_prefix(manifest_dir)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            if ALLOWED_CLI_ENTRYPOINTS.contains(&rel.as_str()) {
                return None;
            }
            let text = std::fs::read_to_string(&path).expect("source is readable");
            text.contains("control_client").then_some(rel)
        })
        .collect::<Vec<_>>();
    assert_eq!(violations, Vec::<String>::new());
}

/// `control-policy` ("Control eBPF") must stay a pure, zero-runtime leaf crate:
/// no workspace crate dependencies and only `serde` / `serde_json` external deps.
#[test]
fn control_policy_is_a_pure_leaf_crate() {
    let metadata = metadata();
    let package = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|pkg| pkg["name"] == "control-policy")
        .expect("control-policy is a workspace member");

    let mut deps: Vec<String> = package["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|dep| dep["name"].as_str().map(str::to_owned))
        .collect();
    deps.sort();
    deps.dedup();

    assert_eq!(deps, vec!["serde".to_owned(), "serde_json".to_owned()]);

    // Verify `crates/policy/src` stays 100% pure: zero OS process execution or I/O.
    let policy_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/policy/src");
    let forbidden = ["std::process", "Command::", "std::fs", "std::net"];
    let mut impure = Vec::new();
    for entry in std::fs::read_dir(&policy_src).expect("crates/policy/src is readable") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            let text = std::fs::read_to_string(&path).expect("source is readable");
            for token in forbidden {
                if text.contains(token) {
                    impure.push(format!("{}: contains `{token}`", path.display()));
                }
            }
        }
    }
    assert_eq!(impure, Vec::<String>::new());
}

/// `control-program` is a pure leaf workflow IR & `control-effect::Machine`
/// crate: zero server, client, agent, or runtime dependencies.
#[test]
fn control_program_is_a_pure_leaf_effect_crate() {
    const ALLOWED_DEPS: [&str; 3] = ["control-effect", "serde", "serde_json"];
    let metadata = metadata();
    let package = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|pkg| pkg["name"] == "control-program")
        .expect("control-program is a workspace member");
    let disallowed: Vec<String> = package["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|dep| dep["name"].as_str())
        .filter(|name| !ALLOWED_DEPS.contains(name))
        .map(str::to_owned)
        .collect();
    assert_eq!(disallowed, Vec::<String>::new());
}
