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
