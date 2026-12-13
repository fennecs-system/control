use super::*;
use crate::State;
use crate::runtime::RunStatus;
use std::sync::{Arc, Mutex};

struct ScriptedRunner {
    calls: Arc<Mutex<Vec<DeploySpec>>>,
    outcome: Result<String, &'static str>,
}

impl Runner for ScriptedRunner {
    fn deploy(&self, spec: &DeploySpec) -> io::Result<String> {
        self.calls.lock().unwrap().push(spec.clone());
        match &self.outcome {
            Ok(out) => Ok(out.clone()),
            Err(message) => Err(io::Error::other(*message)),
        }
    }
}

#[test]
fn presets_parse_from_tsv_and_resolve_unambiguously() {
    assert_eq!(presets().len(), 3);
    assert_eq!(find("inkling-2-mini").unwrap().port, 8083);
    assert_eq!(find("inkling").unwrap().id, "inkling-2-mini");
    assert_eq!(find("Inkling 2 Mini").unwrap().id, "inkling-2-mini");
    assert_eq!(find("4b").unwrap().id, "qwen3-5-4b");
    assert_eq!(find("27b").unwrap().id, "qwen3-8-27b");
    assert!(find("qwen").is_none(), "ambiguous match must refuse");
    assert!(find("nonexistent").is_none());
}

#[test]
fn deploy_spec_validates_alias_and_port() {
    let (spec, preset) = DeploySpec::resolve("inkling", None, None, true).unwrap();
    assert_eq!(spec.preset, "inkling-2-mini");
    assert_eq!(spec.alias, "inkling-2-mini");
    assert_eq!(spec.port, preset.port);
    assert!(spec.set_default);
    assert!(DeploySpec::resolve("inkling", Some("../bad"), None, false).is_err());
    assert!(DeploySpec::resolve("inkling", None, Some(80), false).is_err());
}

#[test]
fn conversational_model_deploy_gates_on_operator_approval_then_registers_endpoint() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(
        &mut state,
        &chat,
        "Hey Control, deploy me a local model with Inkling",
        "test",
    )
    .unwrap();
    let run_id = state.runtime.runs[0].id().to_string();
    state.runtime.runs[0].status = RunStatus::Running;
    let store = Store::new(state);
    let spawner = control_effect::spawn::Spawner::new(Arc::new(control_effect::spawn::Inline::default()));
    let host = crate::tool_registry::LocalHost(&store);
    let cx = AttemptCall {
        attempt: crate::tool_registry::AttemptRef {
            run: &run_id,
            generation: "gen-1",
            nonce: "n-1",
        },
        host: &host,
        spawner: &spawner,
        now: crate::design::UnixSeconds(1_800_000_000),
    };

    // 1. Agent inspects available models and presets.
    let listed = Tools.call(&cx, "control_models_list", &json!({})).result.unwrap();
    assert_eq!(listed["presets"].as_array().unwrap().len(), 3);
    assert!(
        listed["presets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "inkling-2-mini" && p["registered"] == false)
    );

    // 2. Agent requests Inkling deployment: opens a grant gate without mutating models.
    let asked = Tools
        .call(
            &cx,
            "control_model_deploy",
            &json!({"preset": "inkling", "set_default": true}),
        )
        .result
        .unwrap();
    assert_eq!(asked["requested"], true);
    assert_eq!(asked["preset"], "inkling-2-mini");
    let request_id = asked["request_id"].as_str().unwrap().to_owned();

    // Unified gates projection exposes the pending local model gate.
    let gates = store
        .read(|s| gates_summary(s, crate::design::UnixSeconds(1_800_000_001)))
        .unwrap();
    assert_eq!(gates["count"], 1);
    assert_eq!(gates["gates"][0]["kind"], "grant");
    assert_eq!(gates["gates"][0]["subject_kind"], "Local model");
    assert!(
        gates["gates"][0]["subject"]
            .as_str()
            .unwrap()
            .contains("Inkling 2 Mini")
    );

    // 3. Operator approves via /grant allow ID -> produces a lifted deployment effect.
    let effects = store
        .write(|s| {
            crate::chat::send_applied(
                s,
                &json!({"id": chat, "message": format!("/grant allow {request_id}")}),
                crate::application::runs::Tx::at(crate::ids::stamp()),
            )
            .unwrap()
        })
        .unwrap();
    let released = effects.after_held_save(&Ok::<(), ()>(()));
    assert_eq!(released.deployments.len(), 1);
    let (target_chat, spec) = released.deployments[0].clone();
    assert_eq!(target_chat, chat);
    assert_eq!(spec.preset, "inkling-2-mini");
    assert!(spec.set_default);

    // 4. Lifted host effect runs outside the lock using the pluggable Runner.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = ScriptedRunner {
        calls: calls.clone(),
        outcome: Ok("inkling-2-mini: serving on http://127.0.0.1:8083/v1".into()),
    };
    deploy_and_register(&store, &runner, &target_chat, &spec);
    assert_eq!(calls.lock().unwrap().as_slice(), std::slice::from_ref(&spec));

    store
        .read(|s| {
            assert_eq!(s.runtime.backend, crate::backend::Backend::Local);
            assert_eq!(s.runtime.configured_model(), "inkling-2-mini");
            let endpoint = s
                .runtime
                .compaction
                .models
                .iter()
                .find(|m| m.id == "inkling-2-mini")
                .expect("endpoint registered");
            assert_eq!(endpoint.url, "http://127.0.0.1:8083/v1");
            assert!(endpoint.tools);
            assert!(
                s.chats[0]
                    .messages
                    .last()
                    .unwrap()
                    .reply
                    .contains("Deployed local model inkling-2-mini")
            );
        })
        .unwrap();
}

#[test]
fn failed_local_model_launch_does_not_register_endpoint() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let store = Store::new(state);
    let spec = DeploySpec {
        preset: "qwen3-5-4b".into(),
        alias: "qwen3-5-4b".into(),
        port: 8081,
        set_default: false,
    };
    let runner = ScriptedRunner {
        calls: Arc::new(Mutex::new(Vec::new())),
        outcome: Err("nix launcher unavailable"),
    };
    deploy_and_register(&store, &runner, &chat, &spec);
    store
        .read(|s| {
            assert!(s.runtime.compaction.models.is_empty());
            assert!(
                s.chats[0]
                    .messages
                    .last()
                    .unwrap()
                    .reply
                    .contains("nix launcher unavailable")
            );
        })
        .unwrap();
}

#[test]
fn operator_set_default_validates_and_persists() {
    let mut runtime = crate::runtime::Runtime::default();
    let spec = DeploySpec {
        preset: "qwen3-5-4b".into(),
        alias: "qwen3-5-4b".into(),
        port: 8081,
        set_default: false,
    };
    register_preset(&mut runtime, &spec, |_| Ok(())).unwrap();
    let value = set_default(
        &mut runtime,
        &json!({"backend": "local", "model": "qwen3-5-4b"}),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(value["default"]["selector"], "local:qwen3-5-4b");
    assert_eq!(runtime.backend, crate::backend::Backend::Local);
    assert_eq!(runtime.configured_model(), "qwen3-5-4b");
}
