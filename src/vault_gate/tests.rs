use super::*;
use crate::State;
use crate::node_secrets::{NodeSecrets, Standing};
use crate::tool_registry::{AttemptCall, AttemptRef, AttemptTools, LocalHost};
use control_effect::spawn::Spawner;
use control_secrets::{HardwareFactor, Paths, Store as SecretStore};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

const NOW: u64 = 1_800_000_000;

struct Touch {
    prompts: AtomicUsize,
    enrolled: AtomicUsize,
    fail_derive: bool,
}

impl Touch {
    fn new(fail_derive: bool) -> Self {
        Self {
            prompts: AtomicUsize::new(0),
            enrolled: AtomicUsize::new(0),
            fail_derive,
        }
    }
}

impl HardwareFactor for Touch {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }

    fn enroll(&self) -> Result<(Vec<u8>, zeroize::Zeroizing<[u8; 32]>), control_secrets::Error> {
        let n = (self.enrolled.fetch_add(1, Ordering::SeqCst) + 1) as u8;
        let record = vec![n];
        Ok((record.clone(), zeroize::Zeroizing::new([record[0]; 32])))
    }

    fn derive(&self, record: &[u8]) -> Result<zeroize::Zeroizing<[u8; 32]>, control_secrets::Error> {
        self.prompts.fetch_add(1, Ordering::SeqCst);
        if self.fail_derive {
            return Err(control_secrets::Error::Locked);
        }
        Ok(zeroize::Zeroizing::new([record[0]; 32]))
    }
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_vault(factor: Option<&dyn HardwareFactor>) -> (Scratch, Paths) {
    let root = crate::test_support::scratch("vault-gate");
    std::fs::create_dir_all(&root).unwrap();
    let paths = Paths {
        vault: root.join("vault"),
        key: root.join("vault.key"),
        anchor: root.join("vault.anchor"),
    };
    SecretStore::init(
        paths.clone(),
        &root.join("recovery.key"),
        factor,
        &mut control_secrets::system_rng(),
    )
    .unwrap();
    (Scratch(root), paths)
}

struct ScriptedUnlocker {
    calls: Arc<Mutex<usize>>,
    factor: Option<Arc<Touch>>,
    now: u64,
}

impl Unlocker for ScriptedUnlocker {
    fn unlock(&self, secrets: &NodeSecrets) -> Result<(), control_secrets::Error> {
        *self.calls.lock().unwrap() += 1;
        let factor = self.factor.as_deref().map(|f| f as &dyn HardwareFactor);
        secrets.unlock(factor, || control_secrets::UnixSeconds(self.now))
    }
}

fn store_with_run(secrets: NodeSecrets) -> (Store, String, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Unlock vault for PR", "test").unwrap();
    let run_id = state.runtime.runs[0].id().to_string();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Running;
    (Store::with_secrets(state, secrets), chat, run_id)
}

fn call_worker(store: &Store, run_id: &str, args: &Value) -> io::Result<Value> {
    let spawner = Spawner::new(Arc::new(control_effect::spawn::Inline::default()));
    let host = LocalHost(store);
    let cx = AttemptCall {
        attempt: AttemptRef {
            run: run_id,
            generation: "gen-1",
            nonce: "n-1",
        },
        host: &host,
        spawner: &spawner,
        now: crate::design::UnixSeconds(NOW),
    };
    Tools.call(&cx, WORKER_TOOL, args).result
}

#[test]
fn unavailable_vault_returns_clear_error_without_staging_grant() {
    let secrets = NodeSecrets::at(None, Duration::from_secs(900));
    let (store, _chat, run_id) = store_with_run(secrets);

    let err = call_worker(
        &store,
        &run_id,
        &json!({"tier": "standard", "reason": "Push PR to GitHub"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("no secrets vault initialized"), "{err}");
    store
        .read(|state| assert_eq!(state.grants.waiting().count(), 0))
        .unwrap();
}

#[test]
fn already_unlocked_standard_tier_returns_immediately_without_nagging_operator() {
    let touch = Touch::new(false);
    let (_scratch, paths) = make_vault(Some(&touch));
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    secrets
        .unlock(Some(&touch), || control_secrets::UnixSeconds(NOW))
        .unwrap();
    assert_eq!(
        secrets.standing(control_secrets::UnixSeconds(NOW)),
        Standing::Unlocked { seconds_left: 900 }
    );

    let (store, chat, run_id) = store_with_run(secrets);

    let res = call_worker(&store, &run_id, &json!({"reason": "Read Google Doc via broker"})).unwrap();
    assert_eq!(res["status"], "already_unlocked");
    assert_eq!(res["tier"], "standard");
    assert_eq!(res["seconds_left"], 900);
    store
        .read(|state| assert_eq!(state.grants.waiting().count(), 0))
        .unwrap();

    // PerUse (software-only vault without hardware factor) also returns already_unlocked for Standard.
    let (_scratch2, paths2) = make_vault(None);
    let per_use = NodeSecrets::at(Some(paths2), Duration::from_secs(900));
    assert_eq!(per_use.standing(control_secrets::UnixSeconds(NOW)), Standing::PerUse);
    let (store2, _, run2) = store_with_run(per_use);
    let res2 = call_worker(&store2, &run2, &json!({"tier": "standard", "reason": "Push PR"})).unwrap();
    assert_eq!(res2["status"], "already_unlocked");
    store2
        .read(|state| assert_eq!(state.grants.waiting().count(), 0))
        .unwrap();

    // Guarded STILL stages a request even when Standard is already unlocked!
    let grd = call_worker(
        &store,
        &run_id,
        &json!({"tier": "guarded", "secret": "visa-2031", "reason": "One-shot checkout"}),
    )
    .unwrap();
    assert_eq!(grd["status"], "requested");
    assert_eq!(grd["tier"], "guarded");
    assert_eq!(grd["chat_id"], chat);
    store
        .read(|state| assert_eq!(state.grants.waiting().count(), 1))
        .unwrap();
}

#[test]
fn locked_standard_stages_deduplicated_grant_surfaces_to_clients_and_unlocks_off_lock() {
    let touch = Arc::new(Touch::new(false));
    let (_scratch, paths) = make_vault(Some(touch.as_ref()));
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    assert_eq!(secrets.standing(control_secrets::UnixSeconds(NOW)), Standing::Locked);

    let (store, chat, run_id) = store_with_run(secrets);

    // 1. First call stages a pending Standard unlock grant.
    let first = call_worker(
        &store,
        &run_id,
        &json!({
            "tier": "standard",
            "secret": "github-token",
            "reason": "Open PR on control repo"
        }),
    )
    .unwrap();
    assert_eq!(first["status"], "requested");
    assert_eq!(first["already_pending"], false);
    assert_eq!(first["tier"], "standard");
    assert_eq!(first["secret"], "github-token");
    let request_id = first["request_id"].as_str().unwrap().to_owned();
    assert!(
        first["message"]
            .as_str()
            .unwrap()
            .contains(&format!("Requested Standard vault unlock (request {request_id})."))
    );

    // 2. Repeat call in the same chat with same (tier, secret) deduplicates even if reason wording changes.
    let second = call_worker(
        &store,
        &run_id,
        &json!({
            "tier": "standard",
            "secret": "github-token",
            "reason": "Still waiting to open PR"
        }),
    )
    .unwrap();
    assert_eq!(second["request_id"], request_id);
    assert_eq!(second["already_pending"], true);

    // 3. Surfacing check: pending_grants, requests.list, gates.list, Web panel, and Discord forwarding.
    store
        .read(|state| {
            assert_eq!(state.grants.waiting().count(), 1);
            let detail = crate::chat::detail(state, &chat).unwrap();
            assert_eq!(detail["pending_grants"].as_array().unwrap().len(), 1);
            assert_eq!(detail["pending_grants"][0]["kind"], "Vault unlock (standard)");
            assert_eq!(detail["pending_grants"][0]["subject"], "github-token");
            assert_eq!(detail["pending_grants"][0]["detail"], "Open PR on control repo");

            let listed = crate::chat::pending_requests(state);
            assert_eq!(listed.as_array().unwrap().len(), 1);
            let pending = control_client::operator::pending(&listed[0]);
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].kind, control_client::operator::Kind::Grant);
            assert!(pending[0].heading.contains("Vault unlock (standard) request"));

            let panel = crate::pages::grant_requests(detail["pending_grants"].as_array().unwrap(), &chat);
            assert!(panel.contains(&format!("value='/grant allow {request_id}'")), "{panel}");

            let gates = crate::inference::gates_summary(state, crate::design::UnixSeconds(NOW));
            assert_eq!(gates["count"], 1);
            assert_eq!(gates["gates"][0]["kind"], "grant");
            assert_eq!(gates["gates"][0]["subject_kind"], "Vault unlock (standard)");
        })
        .unwrap();

    // 4. Operator approves via /grant allow -> emits lifted vault_unlocks effect off-lock.
    let effects = store
        .write(|state| {
            crate::chat::send_applied(
                state,
                &json!({"id": chat, "message": format!("/grant allow {request_id}")}),
                crate::application::runs::Tx::at(crate::ids::stamp()),
            )
            .unwrap()
        })
        .unwrap();
    let released = effects.after_held_save(&Ok::<(), ()>(()));
    assert_eq!(released.vault_unlocks.len(), 1);
    let (target_chat, secret) = released.vault_unlocks[0].clone();
    assert_eq!(target_chat, chat);
    assert_eq!(secret.as_deref(), Some("github-token"));

    // 5. Off-lock unlock runs with scripted Touch factor and unlocks the node vault.
    let calls = Arc::new(Mutex::new(0));
    let unlocker = ScriptedUnlocker {
        calls: calls.clone(),
        factor: Some(touch.clone()),
        now: NOW,
    };
    unlock_and_report(&store, &unlocker, &target_chat, secret.as_deref());
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(matches!(
        store
            .integrations()
            .secrets()
            .standing(control_secrets::UnixSeconds(NOW)),
        Standing::Unlocked { .. }
    ));

    store
        .read(|state| {
            let last = state.chats[0].messages.last().unwrap();
            assert_eq!(last.text, "Standard vault tier unlocked.");
        })
        .unwrap();
}

#[test]
fn cancelled_or_failed_unlock_stays_locked_and_points_to_secrets_page() {
    let touch = Arc::new(Touch::new(true));
    let (_scratch, paths) = make_vault(Some(touch.as_ref()));
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    let (store, chat, _run_id) = store_with_run(secrets);

    let calls = Arc::new(Mutex::new(0));
    let failing = ScriptedUnlocker {
        calls: calls.clone(),
        factor: Some(touch),
        now: NOW,
    };
    unlock_and_report(&store, &failing, &chat, None);
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(
        store
            .integrations()
            .secrets()
            .standing(control_secrets::UnixSeconds(NOW)),
        Standing::Locked,
        "failed unlock must never pretend unlocked"
    );

    store
        .read(|state| {
            let last = state.chats[0].messages.last().unwrap();
            assert!(last.text.contains("Standard vault unlock failed:"), "{}", last.text);
            assert!(last.text.contains("/secrets"), "{}", last.text);
            assert!(!last.text.contains("Standard vault tier unlocked."));
        })
        .unwrap();
}

#[test]
fn guarded_approval_and_denial_never_trigger_unlock_or_cache_session() {
    let touch = Arc::new(Touch::new(false));
    let (_scratch, paths) = make_vault(Some(touch.as_ref()));
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    let (store, chat, run_id) = store_with_run(secrets);

    // Guarded approval records acknowledgement without creating any unlock effect or session.
    let guarded = call_worker(
        &store,
        &run_id,
        &json!({"tier": "guarded", "reason": "Confirm card purchase"}),
    )
    .unwrap();
    let guarded_id = guarded["request_id"].as_str().unwrap().to_owned();
    let effects = store
        .write(|state| {
            crate::chat::send_applied(
                state,
                &json!({"id": chat, "message": format!("/grant allow {guarded_id}")}),
                crate::application::runs::Tx::at(crate::ids::stamp()),
            )
            .unwrap()
        })
        .unwrap();
    let released = effects.after_held_save(&Ok::<(), ()>(()));
    assert!(released.vault_unlocks.is_empty());
    assert_eq!(
        store
            .integrations()
            .secrets()
            .standing(control_secrets::UnixSeconds(NOW)),
        Standing::Locked
    );
    store
        .read(|state| {
            let last = state.chats[0].messages.last().unwrap();
            assert_eq!(
                last.reply,
                "Guarded approval acknowledged for one-shot brokered action; hardware Touch ID is still required at execution time."
            );
        })
        .unwrap();

    // Denied Standard request produces no unlock effect and leaves vault locked.
    let standard = call_worker(&store, &run_id, &json!({"tier": "standard", "reason": "Push branch"})).unwrap();
    let standard_id = standard["request_id"].as_str().unwrap().to_owned();
    let effects = store
        .write(|state| {
            crate::chat::send_applied(
                state,
                &json!({"id": chat, "message": format!("/grant deny {standard_id}")}),
                crate::application::runs::Tx::at(crate::ids::stamp()),
            )
            .unwrap()
        })
        .unwrap();
    let released = effects.after_held_save(&Ok::<(), ()>(()));
    assert!(released.vault_unlocks.is_empty());
    assert_eq!(
        store
            .integrations()
            .secrets()
            .standing(control_secrets::UnixSeconds(NOW)),
        Standing::Locked
    );
}

#[test]
fn invalid_inputs_and_secret_value_canaries_are_rejected_without_echo() {
    let touch = Touch::new(false);
    let (_scratch, paths) = make_vault(Some(&touch));
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    let (store, chat, run_id) = store_with_run(secrets);

    for bad in [
        json!({"tier": "everyday", "reason": "Should fail"}),
        json!({"tier": "standard", "reason": "   \n\t  "}),
        json!({"tier": "standard", "reason": "x".repeat(161)}),
        json!({"tier": "standard", "secret": "../escape", "reason": "Bad secret"}),
        json!({"tier": "guarded", "secret": "visa-cvv", "reason": "Security code refused"}),
        json!({"tier": "standard", "reason": "Leak", "value": "CANARY-secret-bytes"}),
        json!({"tier": "standard", "reason": "Cross chat", "chat_id": chat}),
    ] {
        let err = call_worker(&store, &run_id, &bad).unwrap_err().to_string();
        assert!(!err.contains("CANARY-secret-bytes"), "{err}");
    }

    // Operator MCP tool defaults to Decisions DM when chat_id is omitted and rejects unknown chats.
    let err = request_operator(&store, &json!({"chat_id": "missing-chat", "reason": "Need unlock"})).unwrap_err();
    assert!(err.to_string().contains("Unknown Control chat"), "{err}");

    let desk_res = request_operator(&store, &json!({"reason": "Need GitHub token"})).unwrap();
    assert_eq!(desk_res["status"], "requested");
    assert_eq!(desk_res["tier"], "standard");
    assert_ne!(desk_res["chat_id"], chat);
}
