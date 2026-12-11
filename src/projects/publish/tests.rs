use super::*;
use crate::projects::{Mount, Project, import_in, prepare_in, publish_with, seed};
use crate::store::Store;
use crate::store::scripted::durable;
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = crate::test_support::scratch("control-project-publish-test");
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_in(directory: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "maintenance.auto=false",
        ])
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn pure_plan_publish_covers_noop_edited_outputs_unsafe_and_read_only_cases() {
    // Read-only skips unconditionally.
    for workspace_changed in [false, true] {
        for outputs in [
            OutputsKind::Absent,
            OutputsKind::Directory,
            OutputsKind::NonDirectory,
            OutputsKind::Unsafe,
        ] {
            assert_eq!(
                plan_publish(PublishInput {
                    read_only: true,
                    workspace_changed,
                    outputs,
                }),
                PublishPlan::Skip
            );
        }
    }

    // Zero-edit turns skip checkpoint and preview (even if outputs dir existed from earlier turn).
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: false,
            outputs: OutputsKind::Absent,
        }),
        PublishPlan::Skip
    );
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: false,
            outputs: OutputsKind::Directory,
        }),
        PublishPlan::Skip
    );

    // Edited turn without /workspace/outputs checkpoints cleanly and skips preview.
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: true,
            outputs: OutputsKind::Absent,
        }),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Skip,
        }
    );

    // Edited turn with /workspace/outputs checkpoints and publishes only outputs.
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: true,
            outputs: OutputsKind::Directory,
        }),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Outputs,
        }
    );

    // Invalid /workspace/outputs rejects without scanning the repo.
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: false,
            outputs: OutputsKind::Unsafe,
        }),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Reject("/workspace/outputs was not captured as a directory"),
        }
    );
    assert_eq!(
        plan_publish(PublishInput {
            read_only: false,
            workspace_changed: false,
            outputs: OutputsKind::NonDirectory,
        }),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Reject("/workspace/outputs must be a directory"),
        }
    );
}

#[test]
fn zero_edit_turn_with_oversized_bundle_tarball_skips_checkpoint_and_preview_without_noise() {
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let source = fixture.dir("src-bundle");
    fs::create_dir_all(source.join("bundle")).unwrap();
    fs::write(
        source.join("bundle/client-node_modules.tgz"),
        vec![7u8; 3 * 1024 * 1024],
    )
    .unwrap();
    fs::write(source.join("README.md"), "mc-testbed").unwrap();

    let seed_dir = root.join("grants/grant-1/seed/mc-testbed");
    fs::create_dir_all(seed_dir.parent().unwrap()).unwrap();
    seed(&source, &seed_dir).unwrap();

    // Turn 1: zero edits (only control-internal scratch files written).
    let mut attempt1 = crate::usage::Attempt {
        project: Some("grant-1".into()),
        ..Default::default()
    };
    let ws1 = fixture.0.join("runs/turn-1/workspace");
    prepare_in(&root, &attempt1, &ws1).unwrap();
    fs::write(ws1.join(".control-result"), "Done inspecting.").unwrap();
    fs::create_dir_all(ws1.join(".control-tools/helper")).unwrap();
    fs::write(ws1.join(".control-tools/helper/run.sh"), "echo ok").unwrap();

    let advisory = publish_with(&root, &mut attempt1, &ws1, "turn-1", |_, _| {
        panic!("preview must not run on a zero-edit turn")
    })
    .unwrap();
    assert!(advisory.is_none(), "expected no advisory noise, got {advisory:?}");
    assert!(attempt1.project_checkpoint.is_none());
    assert!(attempt1.artifact.is_none());
    assert_eq!(attempt1.checkpoint_ref(), Some("grant-1"));
    assert!(
        !root.join("checkpoints/turn-1").exists(),
        "no checkpoint directory should be created on a zero-edit turn"
    );

    // Turn 2: edit a source file -> checkpoints cleanly, STILL no preview failure from the 3 MiB tarball!
    let mut attempt2 = crate::usage::Attempt {
        project: Some("grant-1".into()),
        ..Default::default()
    };
    let ws2 = fixture.0.join("runs/turn-2/workspace");
    prepare_in(&root, &attempt2, &ws2).unwrap();
    fs::write(ws2.join("mc-testbed/README.md"), "mc-testbed updated").unwrap();

    let advisory = publish_with(&root, &mut attempt2, &ws2, "turn-2", |_, _| {
        panic!("preview must not scan the whole project when /workspace/outputs is absent")
    })
    .unwrap();
    assert!(
        advisory.is_none(),
        "expected no preview failure noise, got {advisory:?}"
    );
    assert_eq!(attempt2.project_checkpoint.as_deref(), Some("turn-2"));
    assert!(attempt2.artifact.is_none());
    assert!(root.join("checkpoints/turn-2/mc-testbed/README.md").is_file());

    // Turn 3: starts from turn-2 checkpoint and makes zero edits -> reuses turn-2 without creating turn-3.
    let mut attempt3 = crate::usage::Attempt {
        project: Some("grant-1".into()),
        project_parent: attempt2.project_checkpoint.clone(),
        project_base: attempt2.project_checkpoint.clone(),
        ..Default::default()
    };
    let ws3 = fixture.0.join("runs/turn-3/workspace");
    prepare_in(&root, &attempt3, &ws3).unwrap();
    let advisory = publish_with(&root, &mut attempt3, &ws3, "turn-3", |_, _| {
        panic!("preview must not run on a zero-edit follow-up turn")
    })
    .unwrap();
    assert!(advisory.is_none());
    assert_eq!(attempt3.project_checkpoint.as_deref(), Some("turn-2"));
    assert!(attempt3.artifact.is_none());
    assert!(!root.join("checkpoints/turn-3").exists());
}

#[test]
fn git_status_stat_cache_refresh_is_not_treated_as_a_workspace_edit() {
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let source = fixture.dir("repo");
    git_in(&source, &["init"]);
    fs::write(source.join("lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    git_in(&source, &["add", "--all"]);
    git_in(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "-m",
            "initial",
        ],
    );

    let seed_dir = root.join("grants/grant-git/seed/repo");
    fs::create_dir_all(seed_dir.parent().unwrap()).unwrap();
    seed(&source, &seed_dir).unwrap();

    let attempt = crate::usage::Attempt {
        project: Some("grant-git".into()),
        ..Default::default()
    };
    let ws = fixture.0.join("runs/status-only/workspace");
    prepare_in(&root, &attempt, &ws).unwrap();

    // Read-only `git status` refreshes stat cache fields in `.control-git/worktrees/checkout/index`.
    git_in(&ws.join("repo"), &["status", "--porcelain"]);
    assert_eq!(inspect_in(&root, &attempt, &ws).unwrap(), PublishPlan::Skip);

    // Staging a real file or committing IS detected as a workspace edit.
    fs::write(ws.join("repo/extra.txt"), "staged").unwrap();
    git_in(&ws.join("repo"), &["add", "extra.txt"]);
    assert_eq!(
        inspect_in(&root, &attempt, &ws).unwrap(),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Skip,
        }
    );
}

#[test]
fn writing_workspace_outputs_publishes_preview_even_with_oversized_bundle_outside_outputs() {
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let artifact_root = fixture.dir("artifacts");
    let source = fixture.dir("src-bundle");
    fs::create_dir_all(source.join("bundle")).unwrap();
    fs::write(
        source.join("bundle/client-node_modules.tgz"),
        vec![9u8; 3 * 1024 * 1024],
    )
    .unwrap();

    let seed_dir = root.join("grants/grant-out/seed/mc-testbed");
    fs::create_dir_all(seed_dir.parent().unwrap()).unwrap();
    seed(&source, &seed_dir).unwrap();

    // Turn 1 writes /workspace/outputs/summary.md -> checkpoints AND publishes only outputs.
    let mut attempt1 = crate::usage::Attempt {
        project: Some("grant-out".into()),
        ..Default::default()
    };
    let ws1 = fixture.0.join("runs/out-1/workspace");
    prepare_in(&root, &attempt1, &ws1).unwrap();
    fs::create_dir_all(ws1.join("outputs")).unwrap();
    fs::write(ws1.join("outputs/summary.md"), "# Report\nAll clear.\n").unwrap();

    let advisory = publish_with(&root, &mut attempt1, &ws1, "out-1", |checkpoint, selected| {
        assert_eq!(selected, checkpoint.join("outputs"));
        crate::artifacts::publish_from(&artifact_root, checkpoint, selected, "out-1").map(|m| m.id)
    })
    .unwrap();
    assert!(advisory.is_none(), "unexpected advisory: {advisory:?}");
    assert_eq!(attempt1.project_checkpoint.as_deref(), Some("out-1"));
    assert_eq!(attempt1.artifact.as_deref(), Some("out-1"));
    let manifest = crate::artifacts::manifest_in(&artifact_root, "out-1").unwrap();
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["outputs/summary.md"]);

    // Turn 2 leaves everything (including outputs/summary.md) untouched -> skips checkpoint & preview!
    let mut attempt2 = crate::usage::Attempt {
        project: Some("grant-out".into()),
        project_parent: attempt1.project_checkpoint.clone(),
        project_base: attempt1.project_checkpoint.clone(),
        ..Default::default()
    };
    let ws2 = fixture.0.join("runs/out-2/workspace");
    prepare_in(&root, &attempt2, &ws2).unwrap();
    let advisory = publish_with(&root, &mut attempt2, &ws2, "out-2", |_, _| {
        panic!("unchanged /workspace/outputs must not be re-published on a zero-edit turn")
    })
    .unwrap();
    assert!(advisory.is_none());
    assert_eq!(attempt2.project_checkpoint.as_deref(), Some("out-1"));
    assert!(attempt2.artifact.is_none());
    assert!(!root.join("checkpoints/out-2").exists());
}

#[test]
fn read_only_mount_skips_checkpoint_and_preview_and_deserializes_legacy_state() {
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let source = fixture.dir("mc-testbed");
    fs::create_dir_all(source.join("bundle")).unwrap();
    fs::write(
        source.join("bundle/client-node_modules.tgz"),
        vec![5u8; 3 * 1024 * 1024],
    )
    .unwrap();

    // Request with read_only=true through MCP tool path and approve.
    let mut state = crate::State::default();
    let chat_id = crate::chat::create(&mut state);
    let response = crate::session_http::rpc(
        &mut state,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "control_project_request",
                "arguments": {
                    "id": chat_id,
                    "path": source.to_str().unwrap(),
                    "name": "mc-testbed",
                    "read_only": true
                }
            }
        }),
    );
    assert_ne!(response["result"]["isError"], true, "{response}");
    let pending = state.chats[0].project.clone().unwrap();
    assert!(pending.read_only);
    assert!(crate::projects::panel(&state.chats, &chat_id).contains("(read-only)"));

    let shared = Store::new(state);
    let request_id = pending.request.clone();
    import_in(&root, &shared, &chat_id, &request_id, pending, durable).unwrap();
    let approved = shared.guard().unwrap().chats[0].project.clone().unwrap();
    assert!(approved.is_read_only());
    assert_eq!(approved.mounts.len(), 1);
    assert!(approved.mounts[0].read_only);
    assert_eq!(approved.read_only_mounts(), vec!["mc-testbed".to_owned()]);
    assert!(crate::projects::panel(&shared.guard().unwrap().chats, &chat_id).contains("Read-only mount"));

    // Even if a turn writes files or /workspace/outputs, read_only skips checkpoint and preview.
    let mut attempt = crate::usage::Attempt {
        project: approved.grant.clone(),
        project_read_only: approved.is_read_only(),
        project_read_only_mounts: approved.read_only_mounts(),
        ..Default::default()
    };
    let ws = fixture.0.join("runs/ro-1/workspace");
    prepare_in(&root, &attempt, &ws).unwrap();
    fs::write(ws.join("mc-testbed/scratch.txt"), "discarded").unwrap();
    fs::create_dir_all(ws.join("outputs")).unwrap();
    fs::write(ws.join("outputs/too-big.bin"), vec![1u8; 3 * 1024 * 1024]).unwrap();

    let advisory = publish_with(&root, &mut attempt, &ws, "ro-1", |_, _| {
        panic!("read-only mount must never invoke preview publication")
    })
    .unwrap();
    assert!(advisory.is_none());
    assert!(attempt.project_checkpoint.is_none());
    assert!(attempt.artifact.is_none());
    assert!(!root.join("checkpoints/ro-1").exists());

    // Mixed mounts: read-only mc-testbed + writable app.
    let mut mixed = crate::usage::Attempt {
        project: approved.grant.clone(),
        project_read_only: false,
        project_read_only_mounts: vec!["mc-testbed".into()],
        ..Default::default()
    };
    let ws_mixed = fixture.0.join("runs/mixed-1/workspace");
    prepare_in(&root, &mixed, &ws_mixed).unwrap();
    fs::write(ws_mixed.join("mc-testbed/ignored.txt"), "ro edit").unwrap();
    assert_eq!(inspect_in(&root, &mixed, &ws_mixed).unwrap(), PublishPlan::Skip);

    fs::create_dir_all(ws_mixed.join("app")).unwrap();
    fs::write(ws_mixed.join("app/main.rs"), "fn main() {}\n").unwrap();
    let advisory = publish_with(&root, &mut mixed, &ws_mixed, "mixed-1", |_, _| {
        panic!("preview must not run without /workspace/outputs")
    })
    .unwrap();
    assert!(advisory.is_none());
    assert_eq!(mixed.project_checkpoint.as_deref(), Some("mixed-1"));

    // Legacy JSON without read_only fields deserializes cleanly and default false omits the keys.
    let legacy_project: Project = serde_json::from_value(json!({
        "request": "p-1",
        "path": "/tmp/legacy",
        "grant": "g-1",
        "head": null,
        "mounts": [{"name": "legacy", "path": "/tmp/legacy", "message_index": null}]
    }))
    .unwrap();
    assert!(!legacy_project.read_only);
    assert!(!legacy_project.is_read_only());
    assert!(!legacy_project.mounts[0].read_only);
    let serialized = serde_json::to_value(&legacy_project).unwrap();
    assert!(serialized.get("read_only").is_none());
    assert!(serialized["mounts"][0].get("read_only").is_none());

    let legacy_mount: Mount = serde_json::from_value(json!({
        "name": "old",
        "path": "/tmp/old",
        "message_index": 0
    }))
    .unwrap();
    assert!(!legacy_mount.read_only);

    let legacy_attempt: crate::usage::Attempt = serde_json::from_value(json!({
        "project": "g-1",
        "project_parent": null,
        "project_base": null,
        "project_checkpoint": null
    }))
    .unwrap();
    assert!(!legacy_attempt.project_read_only);
    assert!(legacy_attempt.project_read_only_mounts.is_empty());
    let attempt_json = serde_json::to_value(&legacy_attempt).unwrap();
    assert!(attempt_json.get("project_read_only").is_none());
    assert!(attempt_json.get("project_read_only_mounts").is_none());
}

#[test]
fn large_file_edit_with_preserved_size_and_old_mtime_is_detected() {
    use std::time::{Duration, SystemTime};
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let source = fixture.dir("src-large");
    let payload = vec![b'A'; 300 * 1024];
    fs::write(source.join("blob.bin"), &payload).unwrap();

    let seed_dir = root.join("grants/grant-mtime/seed/app");
    fs::create_dir_all(seed_dir.parent().unwrap()).unwrap();
    seed(&source, &seed_dir).unwrap();

    // Backdate baseline file mtime well past any grace window.
    let old_mtime = SystemTime::now() - Duration::from_secs(600);
    fs::OpenOptions::new()
        .write(true)
        .open(seed_dir.join("blob.bin"))
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    let attempt = crate::usage::Attempt {
        project: Some("grant-mtime".into()),
        ..Default::default()
    };
    let ws = fixture.0.join("runs/mtime-1/workspace");
    prepare_in(&root, &attempt, &ws).unwrap();

    // Mutate one byte while preserving exact length AND exact old mtime.
    let mut mutated = payload;
    mutated[200 * 1024] = b'Z';
    let target = ws.join("app/blob.bin");
    fs::write(&target, &mutated).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    assert_eq!(
        inspect_in(&root, &attempt, &ws).unwrap(),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Skip,
        }
    );
}

fn synthetic_v2_index(extension: Option<(&[u8; 4], &[u8])>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"DIRC");
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    // One entry: 62 fixed bytes + "a\0" = 64 bytes (already 8-byte aligned).
    let mut entry = [0u8; 64];
    entry[24..28].copy_from_slice(&0o100644u32.to_be_bytes());
    entry[40..60].copy_from_slice(&[0x11u8; 20]);
    entry[60..62].copy_from_slice(&1u16.to_be_bytes());
    entry[62] = b'a';
    entry[63] = 0;
    out.extend_from_slice(&entry);
    if let Some((sig, body)) = extension {
        out.extend_from_slice(sig);
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(body);
    }
    // 20-byte trailing checksum placeholder.
    out.extend_from_slice(&[0x22u8; 20]);
    out
}

#[test]
fn git_index_split_index_and_non_cache_extensions_fall_back_conservatively() {
    let plain = synthetic_v2_index(None);
    let with_tree = synthetic_v2_index(Some((b"TREE", b"cached-tree-bytes")));
    let with_link = synthetic_v2_index(Some((b"link", &[0u8; 24])));
    let with_reuc = synthetic_v2_index(Some((b"REUC", b"resolve-undo")));

    assert_eq!(git_index_semantically_equal(&plain, &with_tree), Some(true));
    assert_eq!(git_index_semantically_equal(&plain, &with_link), None);
    assert_eq!(git_index_semantically_equal(&with_link, &with_link), None);
    assert_eq!(git_index_semantically_equal(&plain, &with_reuc), None);

    // End-to-end split-index staged deletion test with real git.
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let source = fixture.dir("split-repo");
    git_in(&source, &["init"]);
    fs::write(source.join("a.txt"), "alpha\n").unwrap();
    fs::write(source.join("b.txt"), "beta\n").unwrap();
    git_in(&source, &["add", "--all"]);
    git_in(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "-m",
            "initial",
        ],
    );
    git_in(&source, &["update-index", "--split-index"]);

    let seed_dir = root.join("grants/grant-split/seed/repo");
    fs::create_dir_all(seed_dir.parent().unwrap()).unwrap();
    seed(&source, &seed_dir).unwrap();

    let attempt = crate::usage::Attempt {
        project: Some("grant-split".into()),
        ..Default::default()
    };
    let ws = fixture.0.join("runs/split-1/workspace");
    prepare_in(&root, &attempt, &ws).unwrap();
    git_in(&ws.join("repo"), &["update-index", "--split-index"]);
    git_in(&ws.join("repo"), &["rm", "--cached", "b.txt"]);

    assert_eq!(
        inspect_in(&root, &attempt, &ws).unwrap(),
        PublishPlan::Checkpoint {
            preview: PreviewPlan::Skip,
        }
    );
}

#[test]
fn mixed_mount_checkpoint_discards_read_only_mount_edits_and_preserves_writable_edits() {
    let fixture = Fixture::new();
    let root = fixture.dir("projects");
    let ro_source = fixture.dir("src-ro");
    fs::create_dir_all(ro_source.join("bundle")).unwrap();
    fs::write(ro_source.join("bundle/original.txt"), "pristine").unwrap();

    let rw_source = fixture.dir("src-rw");
    fs::write(rw_source.join("main.rs"), "fn main() { /* v1 */ }\n").unwrap();

    let seed_root = root.join("grants/grant-mixed/seed");
    fs::create_dir_all(&seed_root).unwrap();
    seed(&ro_source, &seed_root.join("mc-testbed")).unwrap();
    seed(&rw_source, &seed_root.join("app")).unwrap();

    let mut attempt = crate::usage::Attempt {
        project: Some("grant-mixed".into()),
        project_read_only: false,
        project_read_only_mounts: vec!["mc-testbed".into()],
        ..Default::default()
    };
    let ws = fixture.0.join("runs/mixed-cp/workspace");
    prepare_in(&root, &attempt, &ws).unwrap();

    // Mutate BOTH the read-only mount and the writable mount.
    fs::write(ws.join("mc-testbed/bundle/original.txt"), "poisoned").unwrap();
    fs::write(ws.join("mc-testbed/injected.txt"), "should not persist").unwrap();
    fs::write(ws.join("app/main.rs"), "fn main() { /* v2 */ }\n").unwrap();

    let advisory = publish_with(&root, &mut attempt, &ws, "mixed-cp", |_, _| {
        panic!("preview must not run without /workspace/outputs")
    })
    .unwrap();
    assert!(advisory.is_none());
    assert_eq!(attempt.project_checkpoint.as_deref(), Some("mixed-cp"));

    // Restoring the checkpoint preserves writable edits and discards all edits inside mc-testbed.
    let next_attempt = crate::usage::Attempt {
        project: Some("grant-mixed".into()),
        project_parent: attempt.project_checkpoint.clone(),
        ..Default::default()
    };
    let restored = fixture.0.join("runs/mixed-restored/workspace");
    prepare_in(&root, &next_attempt, &restored).unwrap();
    assert_eq!(
        fs::read_to_string(restored.join("app/main.rs")).unwrap(),
        "fn main() { /* v2 */ }\n"
    );
    assert_eq!(
        fs::read_to_string(restored.join("mc-testbed/bundle/original.txt")).unwrap(),
        "pristine"
    );
    assert!(!restored.join("mc-testbed/injected.txt").exists());
}

#[test]
fn read_only_mounts_bind_readonly_in_shell_container() {
    use control_isolation::{Access, User};
    let fixture = Fixture::new();
    let ws = fixture.dir("workspace");
    fs::create_dir_all(ws.join("mc-testbed")).unwrap();
    fs::create_dir_all(ws.join("app")).unwrap();
    let owner = User { uid: 501, gid: 20 };

    // Full read-only project mounts /workspace itself read-only.
    let full_ro = crate::host_shell::shell_container_with_mounts(
        "img",
        "control-ro",
        "node",
        &ws,
        "ls",
        true,
        &["mc-testbed".into()],
        true,
        owner,
    )
    .unwrap();
    assert!(
        full_ro
            .mounts
            .iter()
            .any(|m| m.target == "/workspace" && m.access == Access::ReadOnly)
    );

    // Mixed mount binds /workspace writable and overlays /workspace/mc-testbed read-only.
    let mixed = crate::host_shell::shell_container_with_mounts(
        "img",
        "control-mixed",
        "node",
        &ws,
        "ls",
        false,
        &["mc-testbed".into()],
        true,
        owner,
    )
    .unwrap();
    assert!(
        mixed
            .mounts
            .iter()
            .any(|m| m.target == "/workspace" && m.access == Access::ReadWrite)
    );
    assert!(
        mixed
            .mounts
            .iter()
            .any(|m| m.target == "/workspace/mc-testbed" && m.access == Access::ReadOnly)
    );
}
