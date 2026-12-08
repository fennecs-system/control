use super::*;
use crate::runtime::RunStatus;
use control_context::github::MergeMethod;
use std::cell::RefCell;

const HEAD: &str = "1234567890123456789012345678901234567890";
struct Mock {
    pull: Value,
    response: Value,
    calls: RefCell<Vec<(String, String, Option<Value>)>>,
    reject_write: bool,
}
impl Mock {
    fn new(response: Value) -> Self {
        Self {
            pull: json!({"number":17,"head":{"sha":HEAD},"base":{"repo":{"full_name":"example/project"},"ref":"main"},"state":"open","draft":false,"merged":false}),
            response,
            calls: RefCell::new(Vec::new()),
            reject_write: false,
        }
    }
}
impl Api for Mock {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value> {
        self.calls.borrow_mut().push((method.into(), path.into(), body));
        if method == "GET" {
            return Ok(self.pull.clone());
        }
        if self.reject_write {
            return Err(io::Error::other("Simulated lost response or revoked authority"));
        }
        Ok(self.response.clone())
    }

    fn post_no_content(&self, path: &str, body: Value) -> io::Result<()> {
        self.calls.borrow_mut().push(("POST".into(), path.into(), Some(body)));
        if self.reject_write {
            return Err(io::Error::other("GitHub rejected the workflow dispatch (HTTP 422)"));
        }
        Ok(())
    }
}
fn merge() -> Operation {
    Operation::Merge {
        pull_request: 17,
        expected_head_sha: HEAD.into(),
        method: MergeMethod::Squash,
    }
}
#[test]
fn merge_is_opt_in_binds_head_and_base_and_has_no_bypass_parameters() {
    let api = Mock::new(json!({"merged":true,"sha":HEAD,"unexpected":"not forwarded"}));
    assert!(mutate(&api, "example/project", "main", false, &merge()).is_err());
    assert!(api.calls.borrow().is_empty());
    let result = mutate(&api, "example/project", "main", true, &merge()).unwrap();
    assert_eq!(
        api.calls.borrow()[1],
        (
            "PUT".into(),
            "/repos/example/project/pulls/17/merge".into(),
            Some(json!({"sha":HEAD,"merge_method":"squash"}))
        )
    );
    assert_eq!(result["result"]["merged"], true);
    assert!(!result.to_string().contains("not forwarded"));
    for (field, value) in [
        ("head", json!({"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"})),
        ("base", json!({"repo":{"full_name":"example/project"},"ref":"other"})),
        ("base", json!({"repo":{"full_name":"other/project"},"ref":"main"})),
        ("state", json!("closed")),
        ("draft", json!(true)),
        ("draft", Value::Null),
    ] {
        let mut api = Mock::new(Value::Null);
        api.pull[field] = value;
        assert!(
            mutate(&api, "example/project", "main", true, &merge()).is_err(),
            "{field}"
        );
        assert_eq!(api.calls.borrow().len(), 1, "must stop before a write");
    }
}
#[test]
fn explicit_merge_retry_observes_already_merged_without_repeating_the_effect() {
    let mut api = Mock::new(Value::Null);
    api.pull["merged"] = json!(true);
    api.pull["state"] = json!("closed");
    let result = mutate(&api, "example/project", "main", true, &merge()).unwrap();
    assert_eq!(result["already_merged"], true);
    assert_eq!(api.calls.borrow().len(), 1);
    api.pull["head"]["sha"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(mutate(&api, "example/project", "main", true, &merge()).is_err());
}
#[test]
fn comment_and_update_send_only_the_requested_fields_and_do_not_retry() {
    let api = Mock::new(
        json!({"id":99,"html_url":"https://github.com/example/project/pull/17#issuecomment-99","body":"do not echo","unexpected":"do not forward"}),
    );
    let comment = Operation::Comment {
        pull_request: 17,
        body: "Review findings\n\nReady for another look.".into(),
    };
    let result = mutate(&api, "example/project", "main", false, &comment).unwrap();
    assert_eq!(
        api.calls.borrow()[1],
        (
            "POST".into(),
            "/repos/example/project/issues/17/comments".into(),
            Some(json!({"body":"Review findings\n\nReady for another look."}))
        )
    );
    assert_eq!(result["result"]["comment"]["id"], 99);
    assert!(!result.to_string().contains("do not"));
    let api = Mock::new(json!({"number":17}));
    let operation = Operation::Update {
        pull_request: 17,
        title: None,
        body: Some(String::new()),
    };
    mutate(&api, "example/project", "main", false, &operation).unwrap();
    assert_eq!(api.calls.borrow()[1].2, Some(json!({"body":""})));
    let mut api = Mock::new(Value::Null);
    api.reject_write = true;
    assert!(mutate(&api, "example/project", "main", false, &comment).is_err());
    assert_eq!(api.calls.borrow().len(), 2, "one lookup and one write, no retry");
}
#[test]
fn malformed_or_rejected_write_results_are_not_success() {
    for response in [Value::Null, json!({"merged":false}), json!({"merged":true,"sha":"bad"})] {
        let api = Mock::new(response);
        assert!(mutate(&api, "example/project", "main", true, &merge()).is_err());
        assert_eq!(api.calls.borrow().len(), 2);
    }
    let operation = Operation::Comment {
        pull_request: 17,
        body: "A comment".into(),
    };
    let api = Mock::new(Value::Null);
    assert!(
        mutate(&api, "example/project", "main", false, &operation)
            .unwrap_err()
            .to_string()
            .contains("outcome is unknown")
    );
    assert_eq!(api.calls.borrow().len(), 2);
}
#[test]
fn unauthorized_mutations_fail_before_config_or_credential_access() {
    let state = crate::store::Store::new(State::default());
    assert!(execute(&state, Caller::Chat("not-authorized"), merge()).is_err());
    assert!(
        execute(
            &state,
            Caller::Attempt {
                run: "not-active",
                generation: "old"
            },
            merge()
        )
        .is_err()
    );
}

#[test]
fn write_authority_is_lost_when_a_handoff_or_decision_is_staged() {
    use control_context::{
        turn_mailbox::{Disposition, Handoff, Mailbox},
        working_state::Payload,
    };
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "/improve Inspect a change", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    state.runtime.runs[0].attempts.push(Attempt {
        workspace_id: Some("generation".into()),
        ..Default::default()
    });
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let caller = Caller::Attempt {
        run: &id,
        generation: "generation",
    };
    assert!(authorize_write(&state, caller).is_ok());
    let mut mailbox = Mailbox::default();
    mailbox
        .stage(
            "draft".into(),
            Handoff {
                base_revision: 0,
                payload: Payload {
                    subgoal: "Retain progress".into(),
                    ..Default::default()
                },
                processed: vec![],
                resynchronised: vec![],
                disposition: Disposition::Continue,
                progress: None,
            },
            0,
        )
        .unwrap();
    state.runtime.runs[0].attempts[0].turn_mailbox = Some(Box::new(mailbox)).into();
    assert!(authorize(&state, caller).is_ok(), "observations remain permitted");
    assert!(
        authorize_write(&state, caller).is_err(),
        "later writes must recheck the handoff fence"
    );
    state.runtime.runs[0].attempts[0].turn_mailbox = None.into();
    state.runtime.runs[0].question = Some(Box::new(crate::design::Question {
        id: "question".into(),
        generation: "generation".into(),
        nonce: "fixture".into(),
        input: crate::design::Input {
            question: "Choose a direction".into(),
            options: vec!["First".into(), "Second".into()],
            recommended: None,
        },
        status: crate::design::Status::Pending { asked_at: None },
        continuation: None,
    }));
    assert!(authorize_write(&state, caller).is_err());
    state.runtime.runs[0].question.as_mut().unwrap().status = crate::design::Status::Answered {
        answer: "First".into(),
        asked_at: None,
    };
    assert!(authorize_write(&state, caller).is_ok());
    let binding: Configuration = serde_json::from_value(
        json!({"repository":"example/project","source_root":"/source","token_file":"/private/token","base":"main"}),
    )
    .unwrap();
    assert!(!binding.allow_merge, "old bindings must not acquire merge permission");
    assert!(
        !binding.allow_dispatch,
        "old bindings must not acquire workflow dispatch permission"
    );
}

#[test]
fn workflow_dispatch_validates_inputs_enforces_opt_in_and_posts_to_expected_endpoint() {
    let api = Mock::new(Value::Null);
    let mut inputs = BTreeMap::new();
    inputs.insert("environment".into(), "staging".into());
    inputs.insert("dry_run".into(), "true".into());
    let req = WorkflowDispatchInput {
        workflow: "deploy-staging.yml".into(),
        git_ref: None,
        repository: None,
        inputs: inputs.clone(),
    };

    // Opt-in guard stops before any network request.
    assert!(dispatch_workflow(&api, "example/secondary", "release", false, &req).is_err());
    assert!(api.calls.borrow().is_empty());

    // Valid dispatch defaults ref to the repository's base branch and posts exact payload.
    let result = dispatch_workflow(&api, "example/secondary", "release", true, &req).unwrap();
    assert_eq!(result["repository"], "example/secondary");
    assert_eq!(result["workflow"], "deploy-staging.yml");
    assert_eq!(result["ref"], "release");
    assert_eq!(result["dispatched"], true);
    assert_eq!(api.calls.borrow().len(), 1);
    assert_eq!(
        api.calls.borrow()[0],
        (
            "POST".into(),
            "/repos/example/secondary/actions/workflows/deploy-staging.yml/dispatches".into(),
            Some(json!({
                "ref": "release",
                "inputs": {"dry_run": "true", "environment": "staging"}
            }))
        )
    );

    // Explicit ref overrides base branch.
    let explicit = WorkflowDispatchInput {
        workflow: "ci.yaml".into(),
        git_ref: Some("feat/multi-repo".into()),
        repository: Some("example/secondary".into()),
        inputs: BTreeMap::new(),
    };
    let result = dispatch_workflow(&api, "example/secondary", "main", true, &explicit).unwrap();
    assert_eq!(result["ref"], "feat/multi-repo");

    // Non-204 failure is surfaced without retrying.
    let mut failing = Mock::new(Value::Null);
    failing.reject_write = true;
    assert!(dispatch_workflow(&failing, "example/secondary", "main", true, &explicit).is_err());
    assert_eq!(failing.calls.borrow().len(), 1);
}

#[test]
fn workflow_dispatch_rejects_path_traversal_bad_refs_and_oversized_inputs() {
    let api = Mock::new(Value::Null);
    for bad_workflow in [
        "",
        ".",
        "..",
        "../evil.yml",
        "a/b.yml",
        "a..b.yml",
        "ci.yml?ref=x",
        "bad space.yml",
        &"a".repeat(129),
    ] {
        let req = WorkflowDispatchInput {
            workflow: bad_workflow.into(),
            git_ref: Some("main".into()),
            repository: None,
            inputs: BTreeMap::new(),
        };
        assert!(
            dispatch_workflow(&api, "example/project", "main", true, &req).is_err(),
            "workflow must be rejected: {bad_workflow:?}"
        );
    }

    for bad_ref in [
        "",
        "main branch",
        "main\nnext",
        "main\x00",
        "a..b",
        "/leading",
        "trailing/",
        &"r".repeat(257),
    ] {
        let req = WorkflowDispatchInput {
            workflow: "ci.yml".into(),
            git_ref: Some(bad_ref.into()),
            repository: None,
            inputs: BTreeMap::new(),
        };
        assert!(
            dispatch_workflow(&api, "example/project", "main", true, &req).is_err(),
            "ref must be rejected: {bad_ref:?}"
        );
    }

    // > 10 entries rejected.
    let too_many: BTreeMap<String, String> = (0..11).map(|i| (format!("k{i}"), "v".into())).collect();
    let req = WorkflowDispatchInput {
        workflow: "ci.yml".into(),
        git_ref: Some("main".into()),
        repository: None,
        inputs: too_many,
    };
    assert!(dispatch_workflow(&api, "example/project", "main", true, &req).is_err());

    // Oversized key, bad key, oversized value, and control char value rejected.
    for (k, v) in [
        ("".to_owned(), "v".to_owned()),
        ("bad key".to_owned(), "v".to_owned()),
        ("k".repeat(65), "v".to_owned()),
        ("ok".to_owned(), "v".repeat(1025)),
        ("ok".to_owned(), "bad\x07val".to_owned()),
    ] {
        let mut inputs = BTreeMap::new();
        inputs.insert(k.clone(), v.clone());
        let req = WorkflowDispatchInput {
            workflow: "ci.yml".into(),
            git_ref: Some("main".into()),
            repository: None,
            inputs,
        };
        assert!(
            dispatch_workflow(&api, "example/project", "main", true, &req).is_err(),
            "input ({k:?}, len={}) must be rejected",
            v.len()
        );
    }

    assert!(
        api.calls.borrow().is_empty(),
        "validation must fail before any API call"
    );
}

#[test]
fn open_pr_creates_with_exact_payload_and_returns_idempotently_when_already_open() {
    // 1) No existing open PR -> GET then POST with exact payload, trimmed title, default base.
    let mut api = Mock::new(json!({
        "number": 42,
        "state": "open",
        "html_url": "https://github.com/Example/Project/pull/42",
        "head": {"ref": "feat/open-pr", "repo": {"full_name": "Example/Project"}},
        "base": {"ref": "main", "repo": {"full_name": "Example/Project"}},
        "draft": true,
        "unexpected": "must not leak"
    }));
    api.pull = json!([]);
    let input = OpenPrInput {
        head: "feat/open-pr".into(),
        title: "  feat(github): open PR operator tool  ".into(),
        body: "Summary line 1\n\t- detail".into(),
        base: None,
        draft: true,
        repository: None,
    };
    let result = open_pr(&api, "example/project", "main", &input).unwrap();
    assert_eq!(result["repository"], "example/project");
    assert_eq!(result["action"], "open_pr");
    assert_eq!(result["already_open"], false);
    assert_eq!(result["number"], 42);
    assert_eq!(result["url"], "https://github.com/Example/Project/pull/42");
    assert_eq!(result["head"], "feat/open-pr");
    assert_eq!(result["base"], "main");
    assert_eq!(result["draft"], true);
    assert!(!result.to_string().contains("must not leak"));
    let calls = api.calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        (
            "GET".into(),
            "/repos/example/project/pulls?state=open&head=example%3Afeat%2Fopen-pr&base=main".into(),
            None,
        )
    );
    assert_eq!(
        calls[1],
        (
            "POST".into(),
            "/repos/example/project/pulls".into(),
            Some(json!({
                "title": "feat(github): open PR operator tool",
                "head": "feat/open-pr",
                "base": "main",
                "body": "Summary line 1\n\t- detail",
                "draft": true,
            })),
        )
    );
    drop(calls);

    // 2) Existing open PR -> scans past non-matching entries and returns already_open=true without POST.
    let mut existing_api = Mock::new(Value::Null);
    existing_api.pull = json!([
        {
            "number": 11,
            "state": "closed",
            "html_url": "https://github.com/example/project/pull/11",
            "head": {"ref": "feat/open-pr", "repo": {"full_name": "example/project"}},
            "base": {"ref": "release/v2", "repo": {"full_name": "example/project"}},
            "draft": false
        },
        {
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/open-pr", "repo": {"full_name": "fork-owner/project"}},
            "base": {"ref": "release/v2", "repo": {"full_name": "example/project"}},
            "draft": false
        },
        {
            "number": 13,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/13",
            "head": {"ref": "feat/other", "repo": {"full_name": "example/project"}},
            "base": {"ref": "release/v2", "repo": {"full_name": "example/project"}},
            "draft": false
        },
        {
            "number": 19,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/19",
            "head": {"ref": "feat/open-pr", "repo": {"full_name": "example/project"}},
            "base": {"ref": "release/v2", "repo": {"full_name": "example/project"}},
            "draft": false
        }
    ]);
    let explicit_base = OpenPrInput {
        head: "feat/open-pr".into(),
        title: "feat: open".into(),
        body: String::new(),
        base: Some("release/v2".into()),
        draft: true,
        repository: Some("example/project".into()),
    };
    let result = open_pr(&existing_api, "example/project", "main", &explicit_base).unwrap();
    assert_eq!(result["action"], "open_pr");
    assert_eq!(result["already_open"], true);
    assert_eq!(result["number"], 19);
    assert_eq!(result["url"], "https://github.com/example/project/pull/19");
    assert_eq!(result["head"], "feat/open-pr");
    assert_eq!(result["base"], "release/v2");
    assert_eq!(result["draft"], false);
    assert_eq!(
        existing_api.calls.borrow().len(),
        1,
        "must not POST when open PR exists"
    );
    assert_eq!(
        existing_api.calls.borrow()[0].1,
        "/repos/example/project/pulls?state=open&head=example%3Afeat%2Fopen-pr&base=release%2Fv2"
    );
}

#[test]
fn open_pr_validates_refs_title_body_same_branch_unbound_repos_and_responses() {
    let mut api = Mock::new(Value::Null);
    api.pull = json!([]);

    // Reject invalid head refs before any API call.
    for bad_ref in [
        "",
        " ",
        "feat branch",
        "feat\tbranch",
        "feat\nbranch",
        "feat\x00branch",
        "a..b",
        "-leading-dash",
        ".leading-dot",
        "trailing-dot.",
        "/leading-slash",
        "trailing-slash/",
        "a//b",
        "a/.hidden",
        "feat.lock",
        "feat/sub.lock/x",
        "a~1",
        "a^2",
        "owner:branch",
        "a?b",
        "a*b",
        "a[0]",
        "a\\b",
        "a@{0}",
        "@",
        &"r".repeat(257),
    ] {
        let bad_head = OpenPrInput {
            head: bad_ref.into(),
            title: "Valid title".into(),
            body: String::new(),
            base: None,
            draft: false,
            repository: None,
        };
        assert!(
            open_pr(&api, "example/project", "main", &bad_head).is_err(),
            "head ref must be rejected: {bad_ref:?}"
        );
        let bad_base = OpenPrInput {
            head: "feat/good".into(),
            title: "Valid title".into(),
            body: String::new(),
            base: Some(bad_ref.into()),
            draft: false,
            repository: None,
        };
        assert!(
            open_pr(&api, "example/project", "main", &bad_base).is_err(),
            "base ref must be rejected: {bad_ref:?}"
        );
    }

    // Reject head == base (both default base and explicit base).
    let same_default = OpenPrInput {
        head: "main".into(),
        title: "Same as default base".into(),
        body: String::new(),
        base: None,
        draft: false,
        repository: None,
    };
    assert!(open_pr(&api, "example/project", "main", &same_default).is_err());

    let same_explicit = OpenPrInput {
        head: "release".into(),
        title: "Same as explicit base".into(),
        body: String::new(),
        base: Some("release".into()),
        draft: false,
        repository: None,
    };
    assert!(open_pr(&api, "example/project", "main", &same_explicit).is_err());

    // Reject invalid titles (empty, whitespace-only, multiline, control chars, >256 chars).
    for bad_title in [
        "",
        "   ",
        "line 1\nline 2",
        "line 1\rline 2",
        "trailing\n",
        "bell\x07title",
        &"t".repeat(257),
    ] {
        let req = OpenPrInput {
            head: "feat/good".into(),
            title: bad_title.into(),
            body: String::new(),
            base: None,
            draft: false,
            repository: None,
        };
        assert!(
            open_pr(&api, "example/project", "main", &req).is_err(),
            "title must be rejected: {bad_title:?}"
        );
    }

    // Reject oversized body (>64 KiB) and unsafe control chars.
    for bad_body in ["b".repeat(64 * 1024 + 1), "bad\x00body".into(), "bad\x07body".into()] {
        let req = OpenPrInput {
            head: "feat/good".into(),
            title: "Valid title".into(),
            body: bad_body,
            base: None,
            draft: false,
            repository: None,
        };
        assert!(open_pr(&api, "example/project", "main", &req).is_err());
    }

    // Reject invalid repository format.
    let valid_req = OpenPrInput {
        head: "feat/good".into(),
        title: "Valid title".into(),
        body: String::new(),
        base: None,
        draft: false,
        repository: None,
    };
    assert!(open_pr(&api, "not-a-repo", "main", &valid_req).is_err());
    assert!(
        api.calls.borrow().is_empty(),
        "validation must fail before any API call"
    );

    // Unbound repositories fail closed via Configuration::resolve_repository.
    let cfg = Configuration {
        repository: "example/primary".into(),
        source_root: PathBuf::from("/source"),
        token_file: None,
        token_secret: Some("github-api-token".into()),
        ssh_secret: None,
        base: "main".into(),
        allow_merge: false,
        allow_dispatch: false,
        repositories: vec![RepositoryBinding {
            repository: "example/secondary".into(),
            base: "develop".into(),
            token_secret: None,
            ssh_secret: None,
            allow_merge: false,
            allow_dispatch: false,
        }],
    };
    assert!(cfg.resolve_repository(Some("evil/unbound")).is_err());
    assert_eq!(cfg.resolve_repository(None).unwrap().base, "main");
    assert_eq!(
        cfg.resolve_repository(Some("example/secondary")).unwrap().base,
        "develop"
    );

    // Non-array GET (404 / null) fails closed without POST.
    let mut not_found_api = Mock::new(Value::Null);
    not_found_api.pull = Value::Null;
    assert!(open_pr(&not_found_api, "example/project", "main", &valid_req).is_err());
    assert_eq!(not_found_api.calls.borrow().len(), 1);

    // Malformed, incomplete, mismatched-identity, or non-open POST responses fail closed without retry.
    for bad_response in [
        Value::Null,
        json!({
            "number": 0,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/0",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "closed",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good"},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main"},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "fork/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "other/repo"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/different", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "develop", "repo": {"full_name": "example/project"}},
            "draft": false
        }),
        json!({
            "number": 12,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/12",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}}
        }),
    ] {
        let mut bad_api = Mock::new(bad_response.clone());
        bad_api.pull = json!([]);
        assert!(
            open_pr(&bad_api, "example/project", "main", &valid_req).is_err(),
            "create response must be rejected: {bad_response}"
        );
        assert_eq!(bad_api.calls.borrow().len(), 2, "one GET and one POST, no retry");
    }

    // Tampered, query, fragment, credential, port, trailing-path, or wrong-number PR URLs must be rejected
    // on both lookup (stopping before POST) and create responses.
    for bad_url in [
        "http://github.com/example/project/pull/12",
        "https://evil.example/example/project/pull/12",
        "https://github.com/other/repo/pull/12",
        "https://github.com/example/project/pull/120",
        "https://github.com/example/project/pull/12/",
        "https://github.com/example/project/pull/12/files",
        "https://github.com/example/project/pull/12?tab=files",
        "https://github.com/example/project/pull/12?",
        "https://github.com/example/project/pull/12#issuecomment-1",
        "https://github.com/example/project/pull/12#",
        "https://user:pass@github.com/example/project/pull/12",
        "https://user@github.com/example/project/pull/12",
        "https://@github.com/example/project/pull/12",
        "https://github.com:443/example/project/pull/12",
        "https://github.com:8443/example/project/pull/12",
        "https://github.com/example/project/PULL/12",
    ] {
        let pr = json!({
            "number": 12,
            "state": "open",
            "html_url": bad_url,
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        });
        // Reject on lookup without issuing POST.
        let mut lookup_api = Mock::new(Value::Null);
        lookup_api.pull = json!([pr.clone()]);
        assert!(
            open_pr(&lookup_api, "example/project", "main", &valid_req).is_err(),
            "lookup URL must be rejected: {bad_url}"
        );
        assert_eq!(
            lookup_api.calls.borrow().len(),
            1,
            "tampered lookup PR must stop before POST: {bad_url}"
        );

        // Reject on create without retry.
        let mut create_api = Mock::new(pr);
        create_api.pull = json!([]);
        assert!(
            open_pr(&create_api, "example/project", "main", &valid_req).is_err(),
            "create URL must be rejected: {bad_url}"
        );
        assert_eq!(create_api.calls.borrow().len(), 2, "one GET and one POST, no retry");
    }

    // Lookup list containing only well-formed non-matching PRs (closed, fork head, other branch)
    // must NOT blindly return list[0] as already_open.
    let mut non_matching_lookup = Mock::new(json!({
        "number": 55,
        "state": "open",
        "html_url": "https://github.com/example/project/pull/55",
        "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
        "base": {"ref": "main", "repo": {"full_name": "example/project"}},
        "draft": false
    }));
    non_matching_lookup.pull = json!([
        {
            "number": 50,
            "state": "closed",
            "html_url": "https://github.com/example/project/pull/50",
            "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        },
        {
            "number": 51,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/51",
            "head": {"ref": "feat/good", "repo": {"full_name": "fork/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        },
        {
            "number": 52,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/52",
            "head": {"ref": "feat/other", "repo": {"full_name": "example/project"}},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }
    ]);
    let created = open_pr(&non_matching_lookup, "example/project", "main", &valid_req).unwrap();
    assert_eq!(created["already_open"], false);
    assert_eq!(created["number"], 55);
    assert_eq!(non_matching_lookup.calls.borrow().len(), 2);

    // Malformed or incomplete lookup entry must fail closed without falling through to POST.
    let mut malformed_lookup = Mock::new(json!({
        "number": 56,
        "state": "open",
        "html_url": "https://github.com/example/project/pull/56",
        "head": {"ref": "feat/good", "repo": {"full_name": "example/project"}},
        "base": {"ref": "main", "repo": {"full_name": "example/project"}},
        "draft": false
    }));
    malformed_lookup.pull = json!([
        {
            "number": 52,
            "state": "open",
            "html_url": "https://github.com/example/project/pull/52",
            "head": {"ref": "feat/good"},
            "base": {"ref": "main", "repo": {"full_name": "example/project"}},
            "draft": false
        }
    ]);
    assert!(open_pr(&malformed_lookup, "example/project", "main", &valid_req).is_err());
    assert_eq!(
        malformed_lookup.calls.borrow().len(),
        1,
        "malformed lookup must stop before POST"
    );
}
