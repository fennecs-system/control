use super::*;
use crate::runtime::RunStatus;

#[test]
fn elixir_and_heavy_build_directories_are_excluded_from_project_imports() {
    for dir in [
        "_build",
        "deps",
        ".elixir_ls",
        "target",
        "node_modules",
        ".next",
        "dist-newstyle",
    ] {
        assert!(
            crate::projects::excluded_name(dir),
            "{dir} must be excluded from project copies"
        );
    }
    assert!(!crate::projects::excluded_name("lib"));
    assert!(!crate::projects::excluded_name("mix.exs"));
}

#[test]
fn delete_chat_removes_team_and_runs_while_preserving_knowledge_and_refusing_active() {
    let mut state = State::default();
    state.documents.push(
        crate::knowledge::Document {
            id: "keep-note".into(),
            title: "Architecture.md".into(),
            body: "Keep the knowledge graph intact.".into(),
            revision: 1,
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    let root = crate::chat::create(&mut state);
    let child = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == child).unwrap().parent_chat = Some(root.clone());
    let keep = crate::chat::create(&mut state);

    crate::chat::send(&mut state, &root, "Active turn", "test").unwrap();
    assert!(
        delete_chat(&mut state, &root, true).is_err(),
        "must refuse deleting a chat with a queued/running turn"
    );

    // Finish the turn so deletion is permitted.
    state.runtime.runs[0].status = RunStatus::Completed;
    let summary = delete_chat(&mut state, &root, true).unwrap();
    assert_eq!(summary.deleted_chats, 2);
    assert_eq!(summary.deleted_runs, 1);
    assert_eq!(state.chats.len(), 1);
    assert_eq!(state.chats[0].id, keep);
    assert_eq!(state.runtime.runs.len(), 0);
    // Knowledge graph is completely untouched.
    assert_eq!(state.documents.len(), 1);
    assert_eq!(state.documents[0].id, "keep-note");
}

#[test]
fn delete_finished_chats_keeps_active_teams_and_knowledge_intact() {
    let mut state = State::default();
    state.documents.push(
        crate::knowledge::Document {
            id: "graph-1".into(),
            title: "Graph.md".into(),
            body: "[[Other]]".into(),
            revision: 2,
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    let active = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &active, "Still working", "test").unwrap();
    let done = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &done, "Old finished work", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Completed;

    let summary = prune_chats(&mut state, true);
    assert_eq!(summary.deleted_chats, 1);
    assert_eq!(summary.deleted_runs, 1);
    assert_eq!(state.chats.len(), 1);
    assert_eq!(state.chats[0].id, active);
    assert_eq!(state.documents.len(), 1);
}

#[test]
fn prune_disk_removes_unreferenced_runs_artifacts_and_checkpoints_without_touching_state_or_secrets() {
    let root = crate::test_support::scratch("control-cleanup-disk");
    for sub in [
        "runs/stale-run/workspace",
        "runs/active-run/workspace",
        "artifacts/stale-art",
        "artifacts/kept-art",
        "projects/checkpoints/old-cp",
        "projects/checkpoints/head-cp",
        "projects/grants/old-grant",
        "projects/grants/live-grant",
        "recovery/stale-rec",
        "watches/stale-watch",
        "history/runs",
        "context-traces",
        "summaries",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(root.join("runs/stale-run/workspace/big.bin"), vec![1u8; 4096]).unwrap();
    fs::write(root.join("runs/active-run/workspace/live.txt"), b"keep").unwrap();
    fs::write(root.join("artifacts/stale-art/manifest.json"), b"{}").unwrap();
    fs::write(root.join("artifacts/kept-art/manifest.json"), b"{}").unwrap();
    fs::write(root.join("projects/checkpoints/old-cp/code.ex"), b"old").unwrap();
    fs::write(root.join("projects/checkpoints/head-cp/code.ex"), b"head").unwrap();
    fs::write(root.join("projects/grants/old-grant/seed.txt"), b"old").unwrap();
    fs::write(root.join("projects/grants/live-grant/seed.txt"), b"live").unwrap();
    fs::write(root.join("recovery/stale-rec/candidate.json"), b"{}").unwrap();
    fs::write(root.join("watches/stale-watch/spool.log"), b"log").unwrap();
    fs::write(root.join("history/c-dead.jsonl"), b"dead").unwrap();
    fs::write(root.join("history/_runs.jsonl"), b"unscoped").unwrap();
    fs::write(root.join("history/runs/000000000000-06.jsonl"), b"archive").unwrap();
    fs::write(root.join("context-traces/contexts.jsonl"), b"traces").unwrap();
    fs::write(root.join("summaries/sum-1.json"), b"summary").unwrap();
    fs::create_dir_all(root.join("projects/checkpoints/.pending-1")).unwrap();
    let _in_flight_checkpoint = StagingGuard::track(root.join("projects/checkpoints/.pending-1")).unwrap();
    fs::write(root.join("projects/checkpoints/.pending-1/partial.ex"), b"tmp").unwrap();
    fs::write(root.join("state.json"), b"{\"documents\":[]}").unwrap();
    fs::write(root.join("secrets.key"), b"key").unwrap();
    fs::write(root.join("node-id"), b"node").unwrap();

    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].project = Some(crate::projects::Project {
        path: "/tmp/elixir-app".into(),
        grant: Some("live-grant".into()),
        head: Some("head-cp".into()),
        ..Default::default()
    });
    crate::chat::send(&mut state, &chat, "Active", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("active-run".into()),
        artifact: Some("kept-art".into()),
        project: Some("live-grant".into()),
        project_parent: Some("head-cp".into()),
        ..Default::default()
    });

    // Dry run reports without deleting anything.
    let dry = prune_disk_in(&root, &state, true);
    assert!(dry.dry_run);
    assert_eq!(dry.run_dirs_removed, 1);
    assert_eq!(dry.artifacts_removed, 1);
    assert_eq!(dry.checkpoints_removed, 1);
    assert_eq!(dry.grants_removed, 1);
    assert_eq!(dry.recovery_removed, 1);
    assert_eq!(dry.watches_removed, 1);
    assert_eq!(dry.history_removed, 1);
    assert!(root.join("runs/stale-run").exists());

    // Live run deletes only unreferenced objects and keeps live + protected files.
    let live = prune_disk_in(&root, &state, false);
    assert!(!live.dry_run);
    assert_eq!(live.run_dirs_removed, 1);
    assert_eq!(live.checkpoints_removed, 1);
    assert!(live.bytes_reclaimed >= 4096);
    assert!(!root.join("runs/stale-run").exists());
    assert!(root.join("runs/active-run/workspace/live.txt").exists());
    assert!(!root.join("artifacts/stale-art").exists());
    assert!(root.join("artifacts/kept-art/manifest.json").exists());
    assert!(!root.join("projects/checkpoints/old-cp").exists());
    assert!(root.join("projects/checkpoints/head-cp/code.ex").exists());
    assert!(
        root.join("projects/checkpoints/.pending-1/partial.ex").exists(),
        "in-flight staged checkpoints must never be pruned"
    );
    assert!(!root.join("projects/grants/old-grant").exists());
    assert!(root.join("projects/grants/live-grant/seed.txt").exists());
    assert!(!root.join("history/c-dead.jsonl").exists());
    // Protected files, append-only logs & archive directory remain untouched.
    assert!(root.join("history/_runs.jsonl").exists());
    assert!(root.join("history/runs/000000000000-06.jsonl").exists());
    assert!(root.join("context-traces/contexts.jsonl").exists());
    assert!(root.join("summaries/sum-1.json").exists());
    assert!(root.join("state.json").exists());
    assert!(root.join("secrets.key").exists());
    assert!(root.join("node-id").exists());

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn delete_finished_chats_preserves_pending_imports_and_append_only_room_posts() {
    let mut state = State::default();
    let pending_chat = crate::chat::create(&mut state);
    state.chats[0].project = Some(crate::projects::Project {
        path: "/tmp/pending-repo".into(),
        pending: true,
        ..Default::default()
    });
    let done = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &done, "Old turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.collective.posts.push(
        crate::rooms::Post {
            room: "ops".into(),
            chat: Some(done.clone()),
            run: None,
            key: "post-1".into(),
            text: "append-only post".into(),
            delivery: crate::rooms::Delivery::Record,
        }
        .into(),
    );

    let summary = prune_chats(&mut state, true);
    assert_eq!(summary.deleted_chats, 1);
    assert_eq!(state.chats.len(), 1);
    assert_eq!(
        state.chats[0].id, pending_chat,
        "pending project import chat must be preserved"
    );
    assert_eq!(
        state.collective.posts.len(),
        1,
        "append-only room posts must keep stable indices"
    );
}

#[test]
fn delete_store_releases_lock_during_disk_commit_and_rolls_back_on_refusal() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    use std::sync::mpsc;

    let mut state = State::default();
    let victim = crate::chat::create(&mut state);
    let keep = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &victim, "Finished turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    let before = serde_json::to_vec(&state).unwrap();
    let store = crate::store::Store::new(state);

    // Simulated save failure before release rolls back in-memory state cleanly.
    let err = delete_store_with(&store, &json!({"id": victim, "include_children": true}), refused).unwrap_err();
    assert_eq!(err, "Could not save chat deletion to disk.");
    store
        .read(|state| {
            assert_eq!(serde_json::to_vec(state).unwrap(), before);
            assert_eq!(state.chats.len(), 2);
            assert_eq!(state.runtime.runs.len(), 1);
        })
        .unwrap();

    // While disk durability is blocked at the writer gate, concurrent readers and
    // lock probes succeed without waiting on disk I/O.
    let (entered, entered_rx) = mpsc::channel();
    let (open, open_rx) = mpsc::channel();
    let writer = Writer::new(
        &crate::test_support::threads(),
        Disk {
            gate: Some((entered, open_rx)),
            ..Disk::default()
        },
        quick,
    );
    std::thread::scope(|scope| {
        let deleting =
            scope.spawn(|| delete_store_with(&store, &json!({"id": victim, "include_children": true}), stage(&writer)));
        entered_rx.recv().unwrap();
        assert!(
            store.try_guard().is_some(),
            "state lock must be released before waiting for disk durability"
        );
        let remaining_chats = store.read(|s| s.chats.len()).unwrap();
        assert_eq!(remaining_chats, 1);
        open.send(()).unwrap();
        let value = deleting.join().unwrap().unwrap();
        assert_eq!(value["deleted"], true);
        assert_eq!(value["deleted_chats"], 1);
        assert_eq!(value["deleted_runs"], 1);
    });
    store
        .read(|state| {
            assert_eq!(state.chats.len(), 1);
            assert_eq!(state.chats[0].id, keep);
            assert!(state.runtime.runs.is_empty());
        })
        .unwrap();
}

#[test]
fn prune_store_releases_lock_during_disk_commit_rolls_back_on_refusal_and_skips_noop_save() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    use std::sync::mpsc;

    let mut state = State::default();
    let active = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &active, "Still running", "test").unwrap();
    let done = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &done, "Already finished", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Completed;
    let before = serde_json::to_vec(&state).unwrap();
    let store = crate::store::Store::new(state);

    // Pre-release save refusal restores state completely.
    let err = prune_store_with(
        &store,
        &json!({"delete_finished_chats": true, "dry_run": false}),
        refused,
    )
    .unwrap_err();
    assert_eq!(err, "Could not save pruned state to disk.");
    store
        .read(|state| {
            assert_eq!(serde_json::to_vec(state).unwrap(), before);
            assert_eq!(state.chats.len(), 2);
            assert_eq!(state.runtime.runs.len(), 2);
        })
        .unwrap();

    // Off-lock persistence: concurrent read & try_guard succeed while gated at disk.
    let (entered, entered_rx) = mpsc::channel();
    let (open, open_rx) = mpsc::channel();
    let writer = Writer::new(
        &crate::test_support::threads(),
        Disk {
            gate: Some((entered, open_rx)),
            ..Disk::default()
        },
        quick,
    );
    std::thread::scope(|scope| {
        let pruning = scope.spawn(|| {
            prune_store_with(
                &store,
                &json!({"delete_finished_chats": true, "dry_run": false}),
                stage(&writer),
            )
        });
        entered_rx.recv().unwrap();
        assert!(
            store.try_guard().is_some(),
            "state lock must be released before waiting for disk durability"
        );
        let chats_seen = store.read(|s| s.chats.len()).unwrap();
        assert_eq!(chats_seen, 1);
        open.send(()).unwrap();
        let value = pruning.join().unwrap().unwrap();
        assert_eq!(value["deleted_chats"], 1);
        assert_eq!(value["deleted_runs"], 1);
    });

    // Second prune with nothing left to delete does not invoke submit at all.
    let noop = prune_store_with(
        &store,
        &json!({"delete_finished_chats": true, "dry_run": false}),
        |_, _| panic!("no-op prune must not submit a disk save"),
    )
    .unwrap();
    assert_eq!(noop["deleted_chats"], 0);
    assert_eq!(noop["deleted_runs"], 0);
    store
        .read(|state| {
            assert_eq!(state.chats.len(), 1);
            assert_eq!(state.chats[0].id, active);
        })
        .unwrap();
}

#[test]
fn prune_store_removes_orphaned_room_watches_even_without_deleting_chats() {
    use crate::store::scripted::{Disk, quick, stage};
    use control_journal::writer::Writer;

    let mut state = State::default();
    let keep = crate::chat::create(&mut state);
    state.chats[0].room = Some("research".into());
    crate::rooms::ensure_inbox(&mut state, &keep).unwrap();

    let ghost = crate::chat::create(&mut state);
    state.chats[1].room = Some("research".into());
    crate::rooms::ensure_inbox(&mut state, &ghost).unwrap();
    // Simulate a legacy orphaned room watch whose chat is already gone.
    state.chats.retain(|c| c.id != ghost);
    assert_eq!(state.collective.room_watches.len(), 2);

    let store = crate::store::Store::new(state);
    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    prune_store_with(
        &store,
        &json!({"delete_finished_chats": false, "dry_run": false}),
        stage(&writer),
    )
    .unwrap();
    store
        .read(|state| {
            assert_eq!(state.collective.room_watches.len(), 1);
            assert_eq!(state.collective.room_watches[0].chat, keep);
        })
        .unwrap();
}

#[test]
fn prune_reclaims_abandoned_pending_staging_but_keeps_tracked_or_active_pending_and_excludes_scratch() {
    let root = crate::test_support::scratch("prune-pending");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("recovery/.pending-abandoned-gen")).unwrap();
    fs::write(root.join("recovery/.pending-abandoned-gen/blob"), vec![b'x'; 4096]).unwrap();
    fs::create_dir_all(root.join("recovery/.pending-active-gen")).unwrap();
    fs::write(root.join("recovery/.pending-active-gen/blob"), vec![b'y'; 4096]).unwrap();
    fs::create_dir_all(root.join("projects/grants/.pending-live-import")).unwrap();
    let artifacts = root.join("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let staging = artifacts.join(".pending-output");
    let writer = StagingGuard::create(&staging).unwrap();
    fs::write(staging.join("partial"), b"data").unwrap();
    assert!(crate::artifacts::publish_in(&artifacts, &root.join("source"), "output").is_err());
    assert!(staging.join("partial").exists());
    let live_import = StagingGuard::track(root.join("projects/grants/.pending-live-import")).unwrap();
    fs::write(root.join("projects/grants/.pending-live-import/blob"), vec![b'z'; 4096]).unwrap();

    let mut state = State::default();
    let active_chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &active_chat, "Active turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("active-gen".into()),
        ..Default::default()
    });

    // A finished restricted/public workflow turn must not pin an empty run workspace.
    let restricted_chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &restricted_chat, "Restricted turn", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Completed;
    state.runtime.runs[1].turn_access = Some(crate::programs::TurnAccess::InputsOnly);
    state.runtime.runs[1].attempts.push(crate::usage::Attempt {
        workspace_id: Some("restricted-gen".into()),
        ..Default::default()
    });

    let refs = Referenced::of(&state);
    assert!(refs.active_workspaces.contains("active-gen"));
    assert!(!refs.workspaces.contains("restricted-gen"));

    // Abandoned `.pending-abandoned-gen` is reclaimed immediately while both
    // active-run `.pending-active-gen` and explicitly guarded `.pending-live-import`
    // remain untouched regardless of duration.
    assert_eq!(prune_disk_refs_in(&root, &refs, true).artifacts_removed, 0);
    let report = prune_disk_refs_in(&root, &refs, false);
    assert_eq!(report.artifacts_removed, 0);
    assert!(staging.join("partial").exists());
    drop(writer);
    assert!(!staging.exists());
    assert_eq!(report.recovery_removed, 1);
    assert_eq!(report.grants_removed, 0);
    assert!(!root.join("recovery/.pending-abandoned-gen").exists());
    assert!(root.join("recovery/.pending-active-gen").exists());
    assert!(root.join("projects/grants/.pending-live-import/blob").exists());

    // Dropping an undisarmed StagingGuard cleans up its staging directory.
    drop(live_import);
    assert!(!root.join("projects/grants/.pending-live-import").exists());

    // Project copy exclusions keep disposable perf/nix/cache/provider dirs out.
    for name in [".control", ".nix", ".cache", ".claude", ".codex", ".gemini", ".grok"] {
        assert!(crate::projects::excluded_name(name), "{name} must be excluded");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn finished_runs_release_superseded_checkpoints_and_disposable_workspaces_while_pinning_live_previews() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].project = Some(crate::projects::Project {
        path: "/tmp/repo".into(),
        grant: Some("grant-1".into()),
        head: Some("cp-2".into()),
        ..Default::default()
    });

    // Completed turn 2 advanced `project.head` from `cp-1` to `cp-2`.
    // Its historical `project_base` (`cp-1`) must not pin `cp-1` forever.
    crate::chat::send(&mut state, &chat, "Turn 2", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("completed-turn-2".into()),
        project: Some("grant-1".into()),
        project_base: Some("cp-1".into()),
        project_parent: Some("cp-1".into()),
        project_checkpoint: Some("cp-2".into()),
        ..Default::default()
    });

    // Completed no-op turn with `project_checkpoint == None` releases its workspace.
    crate::chat::send(&mut state, &chat, "No-op turn", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Completed;
    state.runtime.runs[1].attempts.push(crate::usage::Attempt {
        workspace_id: Some("completed-noop".into()),
        project: Some("grant-1".into()),
        ..Default::default()
    });

    // Failed read-only turn releases its workspace.
    crate::chat::send(&mut state, &chat, "Read-only turn", "test").unwrap();
    state.runtime.runs[2].status = RunStatus::Failed;
    state.runtime.runs[2].attempts.push(crate::usage::Attempt {
        workspace_id: Some("failed-readonly".into()),
        project: Some("grant-1".into()),
        project_read_only: true,
        ..Default::default()
    });

    // Failed run whose recovery capture failed (`captured: false`, `error: Some`)
    // retains its raw workspace so unique edits are never silently discarded, while
    // not pinning uncaptured recovery bases.
    crate::chat::send(&mut state, &chat, "Failed capture", "test").unwrap();
    state.runtime.runs[3].status = RunStatus::Failed;
    state.runtime.runs[3].attempts.push(crate::usage::Attempt {
        workspace_id: Some("failed-uncaptured".into()),
        project: Some("grant-1".into()),
        recovery: Some(Box::new(crate::recovery::Candidate {
            generation: "failed-uncaptured".into(),
            base: Some("dead-art".into()),
            project: Some("dead-grant".into()),
            project_base: Some("dead-cp".into()),
            cause: crate::attempt_control::Termination::PublicationFailed,
            captured: false,
            error: Some("Project entry unreadable".into()),
            draft: None,
        })),
        ..Default::default()
    });

    // Completed run backing a live preview must keep its workspace pinned.
    crate::chat::send(&mut state, &chat, "Preview turn", "test").unwrap();
    state.runtime.runs[4].status = RunStatus::Completed;
    let preview_attempt = crate::usage::Attempt {
        workspace_id: Some("live-preview-ws".into()),
        project: Some("grant-preview".into()),
        ..Default::default()
    };
    state.runtime.runs[4].attempts.push(preview_attempt.clone());
    let preview: crate::previews::Preview = serde_json::from_value(serde_json::json!({
        "id": "prev-1",
        "chat": chat,
        "attempt": preview_attempt,
        "port": 3000,
        "command_hash": "abc",
        "container_id": null,
        "url": null,
        "status": "running"
    }))
    .unwrap();
    state.previews.push(preview);

    let refs = Referenced::of(&state);
    assert!(!refs.checkpoints.contains("cp-1"));
    assert!(!checkpoint_referenced(&state, "cp-1"));
    assert!(refs.checkpoints.contains("cp-2"));
    assert!(checkpoint_referenced(&state, "cp-2"));
    assert!(!refs.checkpoints.contains("dead-cp"));
    assert!(!checkpoint_referenced(&state, "dead-cp"));
    assert!(!refs.grants.contains("dead-grant"));
    assert!(!refs.artifacts.contains("dead-art"));

    assert!(!refs.workspaces.contains("completed-turn-2"));
    assert!(!refs.workspaces.contains("completed-noop"));
    assert!(!refs.workspaces.contains("failed-readonly"));
    assert!(refs.workspaces.contains("failed-uncaptured"));
    assert!(refs.workspaces.contains("live-preview-ws"));
    assert!(refs.active_workspaces.contains("live-preview-ws"));
    assert!(refs.grants.contains("grant-preview"));

    // A later successful attempt must not discard an earlier failed recovery.
    state.runtime.runs[3].status = RunStatus::Completed;
    assert!(Referenced::of(&state).workspaces.contains("failed-uncaptured"));

    // An earlier interrupted/failed attempt without recovery must stay retained even
    // after a later retry completes the run (per-attempt durability check).
    state.runtime.runs[3].attempts.clear();
    state.runtime.runs[3].attempts.push(crate::usage::Attempt {
        workspace_id: Some("earlier-interrupted-attempt".into()),
        status: crate::usage::AttemptStatus::Interrupted,
        termination: Some(crate::attempt_control::Termination::TimedOut),
        ..Default::default()
    });
    state.runtime.runs[3].attempts.push(crate::usage::Attempt {
        workspace_id: Some("retry-completed-attempt".into()),
        status: crate::usage::AttemptStatus::Completed,
        ..Default::default()
    });
    let refs_after_retry = Referenced::of(&state);
    assert!(refs_after_retry.workspaces.contains("earlier-interrupted-attempt"));
    assert!(!refs_after_retry.workspaces.contains("retry-completed-attempt"));
}

#[test]
fn prune_reaps_finished_ephemeral_subagents_while_preserving_active_and_persistent_chats() {
    use crate::store::scripted::{Disk, quick, stage};
    use control_journal::writer::Writer;

    let mut state = State::default();
    let root = crate::chat::create(&mut state);
    let done_ephemeral = crate::chat::create(&mut state);
    {
        let chat = state.chats.last_mut().unwrap();
        chat.parent_chat = Some(root.clone());
        chat.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    }
    state
        .runtime
        .enqueue("One-shot fetch".into(), crate::runtime::RunKind::Spawned, "test");
    {
        let run = state.runtime.runs.last_mut().unwrap();
        run.chat_id = Some(done_ephemeral.clone());
        run.status = RunStatus::Cancelled;
    }

    let live_ephemeral = crate::chat::create(&mut state);
    {
        let chat = state.chats.last_mut().unwrap();
        chat.parent_chat = Some(root.clone());
        chat.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    }
    state
        .runtime
        .enqueue("Active fetch".into(), crate::runtime::RunKind::Spawned, "test");
    {
        let run = state.runtime.runs.last_mut().unwrap();
        run.chat_id = Some(live_ephemeral.clone());
        run.status = RunStatus::Running;
    }

    // Operator sending a follow-up to an ephemeral subagent promotes it to Persistent.
    let promoted = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    crate::chat::send(&mut state, &promoted, "Continue investigating", "web").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    assert!(
        !state.chats.iter().find(|c| c.id == promoted).unwrap().is_ephemeral(),
        "Operator follow-up must promote ephemeral subagent to persistent"
    );

    let store = crate::store::Store::new(state);
    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    let result = prune_store_with(
        &store,
        &json!({"delete_finished_chats": false, "dry_run": false}),
        stage(&writer),
    )
    .unwrap();
    assert_eq!(result["deleted_chats"], 1);
    assert_eq!(result["deleted_runs"], 1);
    store
        .read(|state| {
            let ids: Vec<&str> = state.chats.iter().map(|c| c.id.as_str()).collect();
            assert!(ids.contains(&root.as_str()));
            assert!(ids.contains(&live_ephemeral.as_str()));
            assert!(ids.contains(&promoted.as_str()));
            assert!(!ids.contains(&done_ephemeral.as_str()));
        })
        .unwrap();
}
