use super::*;
#[test]
fn live_diff_reads_stay_inside_pinned_directories_and_skip_private_outputs() {
    let root = crate::test_support::scratch("control-diff-safe");
    let workspace = root.join("workspace");
    let outside = root.join("outside");
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(workspace.join("src/main.rs"), "inside\n").unwrap();
    fs::write(outside.join("main.rs"), "outside-fixture\n").unwrap();
    fs::write(workspace.join(".env"), "private-fixture").unwrap();
    fs::write(workspace.join("private.key"), "private-key-fixture").unwrap();
    fs::write(workspace.join("binary.dat"), [0, 1, 2]).unwrap();
    fs::write(workspace.join("large.txt"), vec![b'x'; 128 * 1024 + 1]).unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("linked")).unwrap();
    let snapshot = diff_snapshot(&workspace).unwrap();
    assert_eq!(snapshot.files.len(), 1);
    assert_eq!(snapshot.files["src/main.rs"], "inside\n");
    assert!(
        snapshot.skipped.contains("linked")
            && snapshot.skipped.contains("binary.dat")
            && snapshot.skipped.contains("large.txt")
    );
    let pinned = fs::File::open(workspace.join("src")).unwrap();
    fs::rename(workspace.join("src"), workspace.join("original-src")).unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("src")).unwrap();
    let mut text = String::new();
    diff_open_child(&pinned, std::ffi::OsStr::new("main.rs"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "inside\n");
    let snapshot = diff_snapshot(&workspace).unwrap();
    assert!(snapshot.files.values().all(|text| !text.contains("outside-fixture")));
    assert!(diff_snapshot(&workspace.join("src")).is_err());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn output_browser_omits_empty_checkpoints_and_duplicate_versions() {
    let outputs = visible_outputs(["empty", "file", "empty", "file"], |id| {
        Ok(Manifest {
            id: id.into(),
            files: if id == "file" {
                vec![Entry {
                    path: "empty-but-real.txt".into(),
                    bytes: 0,
                    sha256: "0".repeat(64),
                    media_type: "text/plain".into(),
                }]
            } else {
                vec![]
            },
        })
    })
    .unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].files[0].bytes, 0);
    assert!(visible_outputs(["broken"], |_| Err(io::Error::other("bad manifest"))).is_err());
}
#[test]
fn artifact_tools_keep_chat_authority_and_reject_actor_overrides() {
    let mut state = crate::State::default();
    let first = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &first, "create an output", "test").unwrap();
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        artifact: Some("output-first-chat".into()),
        ..Default::default()
    });
    let second = crate::chat::create(&mut state);
    let error = tool(
        &state,
        TOOLS[1],
        &serde_json::json!({"id":second,"artifact":"output-first-chat","path":"file.txt"}),
    )
    .unwrap_err();
    assert_eq!(error, "Artifact does not belong to this chat");
    state.chats[1].actor = crate::identity::Actor::Unknown;
    assert!(tool(&state, TOOLS[0], &serde_json::json!({"id":second})).is_err());
    assert!(
        tool(
            &state,
            TOOLS[0],
            &serde_json::json!({"id":second,"actor":{"type":"local_operator"}})
        )
        .is_err()
    );
    for definition in definitions() {
        assert_eq!(definition["annotations"]["readOnlyHint"], true);
        assert_eq!(definition["annotations"]["openWorldHint"], false);
    }
}
#[test]
fn followup_restores_published_files_and_detects_corruption() {
    let directory = crate::test_support::scratch("control-artifact-lineage");
    fs::create_dir_all(directory.join("first/src")).unwrap();
    fs::write(directory.join("first/src/main.rs"), "first turn").unwrap();
    let outputs = directory.join("outputs");
    publish_in(&outputs, &directory.join("first"), "attempt-1").unwrap();
    restore_in(&outputs, "attempt-1", &[&directory.join("second")]).unwrap();
    assert_eq!(
        fs::read_to_string(directory.join("second/src/main.rs")).unwrap(),
        "first turn"
    );
    fs::write(directory.join("second/src/main.rs"), "second turn").unwrap();
    publish_in(&outputs, &directory.join("second"), "attempt-2").unwrap();
    restore_in(&outputs, "attempt-2", &[&directory.join("after-restart")]).unwrap();
    assert_eq!(
        fs::read_to_string(directory.join("after-restart/src/main.rs")).unwrap(),
        "second turn"
    );
    let first = manifest_in(&outputs, "attempt-1").unwrap();
    assert_eq!(read_in(&outputs, &first, "src/main.rs").unwrap(), b"first turn");
    fs::write(outputs.join("attempt-1/files/src/main.rs"), "changed").unwrap();
    assert!(read_in(&outputs, &first, "src/main.rs").is_err());
    fs::remove_dir_all(directory).unwrap();
}
#[test]
fn one_restore_writes_every_destination_and_refuses_corruption_for_all() {
    let directory = crate::test_support::scratch("control-artifact-pair");
    fs::create_dir_all(directory.join("source/src")).unwrap();
    fs::write(directory.join("source/src/main.rs"), "published").unwrap();
    fs::write(directory.join("source/README.md"), "readme").unwrap();
    let outputs = directory.join("outputs");
    publish_in(&outputs, &directory.join("source"), "attempt-1").unwrap();
    let (baseline, workspace) = (directory.join("baseline"), directory.join("workspace"));
    restore_in(&outputs, "attempt-1", &[&baseline, &workspace]).unwrap();
    for destination in [&baseline, &workspace] {
        assert_eq!(
            fs::read_to_string(destination.join("src/main.rs")).unwrap(),
            "published"
        );
        assert_eq!(fs::read_to_string(destination.join("README.md")).unwrap(), "readme");
    }
    fs::write(outputs.join("attempt-1/files/src/main.rs"), "changed").unwrap();
    assert!(restore_in(&outputs, "attempt-1", &[&directory.join("b2"), &directory.join("w2")]).is_err());
    fs::remove_dir_all(directory).unwrap();
}
#[test]
fn publication_is_bounded_sorted_and_never_promotes_symlinks_or_private_files() {
    let root = crate::test_support::scratch("control-artifacts");
    fs::create_dir_all(root.join("source/src")).unwrap();
    fs::write(root.join("source/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("source/.env"), "not-a-real-secret").unwrap();
    fs::write(root.join("source/.control-result"), "harness-only").unwrap();
    let manifest = publish_in(&root.join("output"), &root.join("source"), "test-1").unwrap();
    assert_eq!(manifest.files.len(), 1);
    assert_eq!(manifest.files[0].path, "src/main.rs");
    assert_eq!(manifest.files[0].sha256, hash(b"fn main() {}\n"));
    assert!(!root.join("output/test-1/files/.env").exists());
    assert!(publish_in(&root.join("output"), &root.join("source"), "test-1").is_err());
    std::os::unix::fs::symlink("/etc/passwd", root.join("source/link")).unwrap();
    // Generated output is excluded by policy; unsafe project entries reject publication.
    fs::create_dir_all(root.join("source/dist")).unwrap();
    fs::write(root.join("source/dist/bundle.js"), "built").unwrap();
    let error = publish_in(&root.join("output"), &root.join("source"), "test-2")
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("link: Symlink or special file"));
    assert!(!root.join("output/test-2").exists());
    assert!(safe_read(&root.join("source"), "../source/src/main.rs", FILE_BYTES).is_err());
    assert!(safe_read(&root.join("source"), "link", FILE_BYTES).is_err());
    fs::remove_file(root.join("source/link")).unwrap();
    fs::File::create(root.join("source/large"))
        .unwrap()
        .set_len(FILE_BYTES + 1)
        .unwrap();
    let error = publish_in(&root.join("output"), &root.join("source"), "test-3")
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("large: Larger than the 2 MiB file limit"));
    assert!(!root.join("output/test-3").exists());
    fs::remove_file(root.join("source/large")).unwrap();
    for n in 0..17 {
        fs::File::create(root.join(format!("source/big-{n}")))
            .unwrap()
            .set_len(FILE_BYTES)
            .unwrap();
    }
    let error = publish_in(&root.join("output"), &root.join("source"), "test-4")
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("32 MiB total limit"));
    assert!(!root.join("output/test-4").exists());
    restore_in(&root.join("output"), "test-1", &[&root.join("restored")]).unwrap();
    assert_eq!(fs::read(root.join("restored/src/main.rs")).unwrap(), b"fn main() {}\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn incomplete_turn_never_replaces_the_restorable_project_checkpoint() {
    let root = crate::test_support::scratch("control-checkpoint-limits");
    let source = root.join("source");
    let outputs = root.join("outputs");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("project.txt"), "original project data").unwrap();
    publish_in(&outputs, &source, "before").unwrap();
    let workspace = root.join("turn-two");
    restore_in(&outputs, "before", &[&workspace]).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(workspace.join("project.txt"))
        .unwrap()
        .set_len(FILE_BYTES + 1)
        .unwrap();
    let error = publish_in(&outputs, &workspace, "oversized").err().unwrap().to_string();
    assert!(error.contains("project.txt") && error.contains("incomplete workspace checkpoint"));
    assert!(error.contains(&format!("Outputs are retained in {}.", workspace.display())));
    assert!(!outputs.join("oversized").exists());
    assert!(!outputs.join(".pending-oversized").exists());
    assert_eq!(
        fs::metadata(workspace.join("project.txt")).unwrap().len(),
        FILE_BYTES + 1
    );
    fs::write(workspace.join("project.txt"), "updated project data").unwrap();
    for n in 0..FILE_COUNT {
        fs::write(workspace.join(format!("file-{n:04}")), "x").unwrap();
    }
    let error = publish_in(&outputs, &workspace, "too-many").err().unwrap().to_string();
    assert!(error.contains(&format!("{FILE_COUNT}-file limit")));
    assert!(!outputs.join("too-many").exists());
    assert!(!outputs.join(".pending-too-many").exists());
    let next = root.join("next-turn");
    restore_in(&outputs, "before", &[&next]).unwrap();
    assert_eq!(fs::read(next.join("project.txt")).unwrap(), b"original project data");
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn workspaces_larger_than_512_files_and_rustfmt_snapshot_publish_cleanly() {
    let root = crate::test_support::scratch("control-large-checkpoint");
    let source = root.join("source");
    let outputs = root.join("outputs");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::write(source.join("rustfmt.toml"), "max_width = 120\n").unwrap();
    for dir in 0..6 {
        let sub = source.join(format!("src/mod_{dir}"));
        fs::create_dir_all(&sub).unwrap();
        for file in 0..100 {
            fs::write(sub.join(format!("f_{file:03}.rs")), "pub fn ok() {}\n").unwrap();
        }
    }
    let snapshot_dir = root.join("snapshot");
    crate::runtime::snapshot(&source, &snapshot_dir).unwrap();
    assert!(snapshot_dir.join("rustfmt.toml").is_file());
    let manifest = publish_in(&outputs, &snapshot_dir, "large-1").unwrap();
    assert_eq!(manifest.files.len(), 601);
    let restored = root.join("restored");
    restore_in(&outputs, "large-1", &[&restored]).unwrap();
    assert_eq!(
        fs::read_to_string(restored.join("rustfmt.toml")).unwrap(),
        "max_width = 120\n"
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn every_backend_credential_name_is_kept_out_of_artifacts_and_published_workspaces() {
    // One name per place a backend stores a sign-in or key: none may be read as an
    // artifact or copied into a published workspace, whichever backend ran.
    [
        ".codex",
        ".claude",
        ".claude.json",
        ".mcp.json",
        ".grok",
        ".gemini",
        "gemini-api-key",
        "adc.json",
        "antigravity-oauth-token",
        "auth.json",
    ]
    .into_iter()
    .for_each(|name| {
        assert!(
            excluded(name) && crate::projects::excluded_name(name),
            "{name} would be published"
        )
    });
}

#[test]
fn incomplete_manifests_are_never_restored_as_complete() {
    let root = crate::test_support::scratch("incomplete-manifest");
    let directory = root.join("test-1");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("manifest.json");
    let complete = br#"{"id":"test-1","files":[]}"#;
    fs::write(&path, complete).unwrap();
    assert!(manifest_in(&root, "test-1").is_ok());
    let partial = br#"{"id":"test-1","files":[],"omitted":[{"path":"src/lib.rs","reason":"too large"}]}"#;
    fs::write(path, partial).unwrap();
    assert!(manifest_in(&root, "test-1").is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn finite_streams_hash_through_eof_and_never_return_partial_failures() {
    let stream = b"ab".as_slice().chain(b"c\0def".as_slice());
    let result = capture(stream, 0, 3).unwrap();
    assert_eq!(result.kept, b"abc");
    assert_eq!(result.total, 7);
    assert_eq!(result.sha256, hash(b"abc\0def"));

    let exact = io::repeat(0).take(FILE_BYTES);
    assert_eq!(capture(exact, 0, 0).unwrap().total, FILE_BYTES);
    let mut over = io::repeat(0).take(FILE_BYTES + 2);
    assert!(capture(&mut over, 0, 0).is_err());
    assert_eq!(over.limit(), 1);

    struct Cancelled;
    impl Read for Cancelled {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::ConnectionAborted.into())
        }
    }
    assert!(capture(b"abc".as_slice().chain(Cancelled), 3, 3).is_err());
}

#[test]
fn file_references_are_selectors_without_authority() {
    let value = serde_json::json!({"artifact":"output-1","path":"images/frame.png"});
    let file: FileRef = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&file).unwrap(), value);
    assert!(Chosen::of(&["output-2"], file).is_err());
    let mut forged = value;
    forged["grant"] = serde_json::json!("read");
    assert!(serde_json::from_value::<FileRef>(forged).is_err());
}
