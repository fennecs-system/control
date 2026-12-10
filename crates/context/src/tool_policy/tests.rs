use super::*;
#[test]
fn metadata_is_unique_and_does_not_infer_authority_from_readonly_hints() {
    let mut names = std::collections::HashSet::new();
    for policy in POLICIES {
        assert!(names.insert(policy.name), "Duplicate policy: {}", policy.name);
        assert!(
            policy
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "Non-underscore MCP policy name: {}",
            policy.name
        );
        assert!(!(policy.checkpoint && policy.bridge == Bridge::Read));
    }
    assert!(checkpoint("control_github_open_pr"));
    assert!(!checkpoint("control_rust_run")); // Executes locally, not a state transaction.
    assert_eq!(lookup("control_rust_run").unwrap().bridge, Bridge::Local);
    assert!(lookup("control.rust.run").is_none());
    assert!(lookup("unknown").is_none());
}
