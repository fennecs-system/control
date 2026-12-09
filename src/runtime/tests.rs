use super::*;
use crate::runtime::RunStatus;
#[test]
fn run_history_shows_attempts_and_measured_tokens() {
    let mut runtime = Runtime::default();
    runtime.enqueue("Count tokens".into(), RunKind::Task, "test");
    assert!(!run_record(&runtime.runs[0]).contains("attempt"));
    let tokens = crate::usage::Tokens {
        input_tokens: 120,
        cached_input_tokens: 0,
        output_tokens: 30,
    };
    runtime.runs[0].attempts = vec![
        crate::usage::Attempt {
            tokens: Some(tokens),
            ..Default::default()
        },
        crate::usage::Attempt::default(),
    ];
    assert!(
        run_record(&runtime.runs[0]).contains("2 attempt(s) · 120 input (0 cached) · 30 output tokens (1/2 measured)")
    );
    // A running attempt shows its live totals as a lower bound so far.
    runtime.runs[0].attempts.push(crate::usage::Attempt {
        status: crate::usage::AttemptStatus::Running,
        tokens: Some(crate::usage::Tokens {
            input_tokens: 1000,
            cached_input_tokens: 900,
            output_tokens: 20,
        }),
        accounting: crate::usage::Accounting::Partial,
        ..Default::default()
    });
    assert!(
        run_record(&runtime.runs[0])
            .contains("3 attempt(s) · 1120 input (900 cached) · 50 output tokens so far (2/3 measured)")
    );
}
#[test]
fn cancel_checkpoint_restores_target_run_and_notice() {
    for status in ["queued", "running"] {
        let mut state = crate::State::default();
        state.runtime.enqueue("Keep my work".into(), RunKind::Task, "test");
        state.runtime.runs[0].status = RunStatus::named(status);
        state.runtime.runs[0].result = "Existing progress".into();
        state.runtime.notice = "Before cancellation".into();
        let id = state.runtime.runs[0].id().as_str().to_owned();
        let checkpoint = RunStatusCheckpoint::capture(&state.runtime, |run| run.id() == id);
        let before = serde_json::to_vec(&state).unwrap();
        crate::lifecycle::request_cancel(&mut state.runtime, &id, &Actor::LocalOperator).unwrap();
        state.runtime.notice = "Stopping the current run…".into();
        checkpoint.restore(&mut state.runtime);
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    }
}
#[test]
fn workers_require_content_addressed_images() {
    assert!(!pinned_image("control-worker:latest"));
    assert!(!pinned_image("control-worker@sha256:short"));
    assert!(pinned_image(&format!("sha256:{}", "a".repeat(64))));
    assert!(pinned_image(&format!("control-worker@sha256:{}", "a".repeat(64))));
}
#[test]
fn retry_does_not_repeat_completed_work() {
    let mut rt = Runtime::default();
    rt.enqueue("Improve review".into(), RunKind::SelfImprovement, "website");
    let id = rt.runs[0].id().as_str().to_owned();
    rt.runs[0].status = RunStatus::Completed;
    rt.retry(&id);
    assert_eq!(rt.runs[0].status, RunStatus::Completed);
}
#[test]
fn snapshots_exclude_secrets_and_symlinks() {
    let root = crate::test_support::scratch("control-snapshot");
    let source = root.join("source");
    let dest = root.join("dest");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::create_dir_all(source.join("assets")).unwrap();
    fs::write(
        source.join("assets/discord-access.example.json"),
        include_bytes!("../../assets/discord-access.example.json"),
    )
    .unwrap();
    fs::write(source.join("discord-access.json"), "private-node-config").unwrap();
    fs::write(source.join(".env"), "fake-secret").unwrap();
    fs::write(source.join("src/main.rs"), "fn main() {}").unwrap();
    fs::create_dir_all(source.join("tests")).unwrap();
    fs::create_dir_all(source.join(".github/workflows")).unwrap();
    fs::write(source.join("tests/integration.rs"), "#[test] fn fixture() {}").unwrap();
    fs::write(source.join(".github/workflows/rust.yml"), "name: fixture").unwrap();
    fs::create_dir_all(source.join("tools/playground")).unwrap();
    fs::write(source.join("tools/playground/main.rs"), "fn main() {}").unwrap();
    fs::write(source.join("tools/.env"), "nested-secret").unwrap();
    fs::write(source.join("src/.env"), "nested-secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(source.join(".env"), source.join("src/linked.rs")).unwrap();
    snapshot(&source, &dest).unwrap();
    assert!(dest.join("src/main.rs").exists());
    assert_eq!(
        fs::read(dest.join("assets/discord-access.example.json")).unwrap(),
        include_bytes!("../../assets/discord-access.example.json")
    );
    assert!(!dest.join("discord-access.json").exists());
    assert!(dest.join("tests/integration.rs").exists());
    assert!(dest.join(".github/workflows/rust.yml").exists());
    assert!(dest.join("tools/playground/main.rs").exists());
    assert!(!dest.join("tools/.env").exists());
    assert!(!dest.join(".env").exists());
    assert!(!dest.join("src/.env").exists());
    assert!(!dest.join("src/linked.rs").exists());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn status_checkpoints_follow_persona_parents_from_active_runs() {
    let mut runtime = Runtime::default();
    for objective in ["Root", "Child", "Grandchild", "Loop a", "Loop b", "Orphan"] {
        runtime.enqueue(objective.into(), RunKind::Task, "test");
    }
    let id = |index: usize| runtime.runs[index].id().as_str().to_owned();
    let ids: Vec<String> = (0..6).map(id).collect();
    let persona = |parent: &str| crate::delegation::Persona {
        role: crate::delegation::Role::Worker,
        root: ids[0].clone(),
        depth: 1,
        parent: Some(parent.to_owned()),
        bundle: None,
    };
    // A finished root whose active descendants count; a parentless cycle
    // and a parent that is not a run do not.
    runtime.runs[0].status = RunStatus::Completed;
    runtime.runs[1].persona = Some(persona(&ids[0]));
    runtime.runs[1].status = RunStatus::Completed;
    runtime.runs[2].persona = Some(persona(&ids[1]));
    runtime.runs[3].persona = Some(persona(&ids[4]));
    runtime.runs[4].persona = Some(persona(&ids[3]));
    runtime.runs[5].persona = Some(persona("no-such-run"));
    let kept = |checkpoint: RunStatusCheckpoint| {
        checkpoint
            .runs
            .into_iter()
            .map(|snapshot| snapshot.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kept(RunStatusCheckpoint::capture(&runtime, |run| run.id() == ids[0])),
        [ids[2].clone()]
    );
    assert_eq!(
        kept(RunStatusCheckpoint::capture(&runtime, |run| run.id() == ids[3])),
        [ids[3].clone(), ids[4].clone()]
    );
    assert!(kept(RunStatusCheckpoint::capture(&runtime, |run| run.id() == "no-such-run")).is_empty());
}

#[test]
fn discord_page_separates_setup_dms_and_channels_tabs() {
    let status = DiscordStatus {
        online: true,
        bot_id: Some("123456789012345678".parse().unwrap()),
    };
    let policy = || -> Result<identity::Policy, &'static str> {
        Ok(serde_json::from_str(
            r#"{"channel_id":null,"principals":[{"label":"owner","user_id":"42","role":"architect"}]}"#,
        )
        .unwrap())
    };
    let forwarding = "<form action='/tools/channels'>forwarding</form>";
    let bindings = "<form action='/tools/channels/bind'>bindings</form>";

    let setup = DiscordPageView {
        tab: DiscordTab::Setup,
        notice: Some("Bot token saved."),
        status: &status,
        vault_available: true,
        token_state: &DiscordTokenState::Vault(control_secrets::Tier::Everyday),
        legacy_env: true,
        policy: policy(),
        forwarding_html: forwarding,
        bindings_html: bindings,
    }
    .render_with(crate::Sidebar::Open);
    assert!(setup.contains("href='/?view=integrations'"));
    assert!(setup.contains("<div class='vault-topbar'><h2>Discord</h2>"));
    assert!(!setup.contains("vault-crumb"));
    assert!(setup.contains(
        "<a href='/?view=manage'>Manage</a><span class='slash' aria-hidden='true'>/</span><a href='/?view=integrations'>Integrations</a><span class='slash' aria-hidden='true'>/</span><span>Discord</span>"
    ));
    assert!(setup.contains("href='/discord' aria-current='page'>Setup</a>"));
    assert!(setup.contains("Bot token saved."));
    assert!(setup.contains("listening for DMs"));
    assert!(setup.contains("vault · everyday"));
    assert!(setup.contains("overrides discord.env"));
    assert!(setup.contains("name='name' value='discord-bot-token'"));
    assert!(setup.contains("name='tier' value='everyday'"));
    assert!(setup.contains("name='return' value='discord'"));
    assert!(setup.contains("action='/tools/channels'"));
    assert!(!setup.contains("action='/tools/channels/bind'"));

    let dms = DiscordPageView {
        tab: DiscordTab::Dms,
        notice: None,
        status: &status,
        vault_available: true,
        token_state: &DiscordTokenState::Missing,
        legacy_env: false,
        policy: policy(),
        forwarding_html: forwarding,
        bindings_html: bindings,
    }
    .render_with(crate::Sidebar::Open);
    assert!(dms.contains("href='/discord?tab=dms' aria-current='page'>Direct messages</a>"));
    assert!(dms.contains("@owner"));
    assert!(dms.contains("control --bind-discord"));
    assert!(!dms.contains("Display names cannot grant permissions"));
    assert!(!dms.contains("Server messages are ignored"));
    assert!(!dms.contains("DMs only"));

    let channels = DiscordPageView {
        tab: DiscordTab::Channels,
        notice: None,
        status: &status,
        vault_available: true,
        token_state: &DiscordTokenState::Missing,
        legacy_env: false,
        policy: policy(),
        forwarding_html: forwarding,
        bindings_html: bindings,
    }
    .render_with(crate::Sidebar::Open);
    assert!(channels.contains("href='/discord?tab=channels' aria-current='page'>Channels</a>"));
    assert!(channels.contains("action='/tools/channels/bind'"));
    assert!(!channels.contains("action='/secrets'"));
}

#[test]
fn integrations_page_links_to_dedicated_pages_without_inline_channel_forms() {
    let html = integrations();
    assert!(html.contains("href='/github'"));
    assert!(html.contains("href='/google'"));
    assert!(html.contains("href='/discord'"));
    assert!(!html.contains("href='/secrets'"));
    assert!(!html.contains("action='/tools/channels'"));
    assert!(!html.contains("action='/tools/channels/bind'"));
}
