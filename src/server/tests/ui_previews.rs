//! Self-contained scratch renders of operator pages for `control browser capture`:
//! `CONTROL_PREVIEW_DIR=/abs/dir cargo test ui_previews -- --ignored`.
//! Synthetic state only; nothing reads or writes the operator's node.
use crate::State;

/// Inline every Control stylesheet so the file renders without the server.
pub(crate) fn self_contained(page: &str) -> String {
    let mut page = page.replace(
        "<link rel=\"stylesheet\" href=\"/style.css\">",
        "<link rel='stylesheet' href='/style.css'>",
    );
    for (name, css) in [
        ("style", include_str!("../../../assets/style.css")),
        ("collective", include_str!("../../../assets/collective.css")),
        ("runtime", include_str!("../../../assets/runtime.css")),
        ("workspace", include_str!("../../../assets/workspace.css")),
        ("navigation", include_str!("../../../assets/navigation.css")),
    ] {
        page = page.replace(
            &format!("<link rel='stylesheet' href='/{name}.css'>"),
            &format!("<style>{css}</style>"),
        );
    }
    page
}

/// `count` synthetic genes beside the defaults, each including its
/// predecessor and naming a few tools, roles and a summary.
pub(crate) fn genes(state: &mut State, count: usize) {
    let tools = control_context::TOOLS
        .iter()
        .map(|tool| tool.name.to_owned())
        .collect::<Vec<_>>();
    for index in 0..count {
        state.lens_library.definitions.push(control_context::Definition {
            id: format!("gene-{index:04}"),
            name: format!("Gene {index}: castle <&> relay"),
            revision: 1 + index as u64 % 4,
            includes: if index == 0 {
                vec!["engineering".into()]
            } else {
                vec![format!("gene-{:04}", index - 1)]
            },
            tools: tools.iter().skip(index % 3).step_by(5).cloned().collect(),
            instructions: format!("Keep relay port {} open; record castle decisions.", 25565 + index % 7),
            summary: if index % 2 == 0 {
                format!("Castle layout guidance, part {index}")
            } else {
                String::new()
            },
            roles: if index % 3 == 0 {
                vec![control_context::Audience::Lead]
            } else {
                Vec::new()
            },
            ..Default::default()
        });
    }
}

fn write(directory: &std::path::Path, file: &str, page: &str) {
    std::fs::write(directory.join(file), self_contained(page)).unwrap();
}

#[test]
#[ignore = "writes preview files"]
fn ui_previews() {
    let directory = std::path::PathBuf::from(
        std::env::var("CONTROL_PREVIEW_DIR").expect("CONTROL_PREVIEW_DIR=/absolute/directory"),
    );
    std::fs::create_dir_all(&directory).unwrap();
    let mut state = State::default();
    genes(&mut state, 24);
    for _ in 0..3 {
        crate::chat::create(&mut state);
    }
    state
        .runtime
        .enqueue("Preview".into(), crate::runtime::RunKind::Chat, "test");
    let dna = crate::lens_library::render(crate::lens_library::Sources::of(&state), "gene-0003", None, None, false);
    write(
        &directory,
        "dna.html",
        &crate::render(&state, "lens-page", "none", &dna),
    );
    write(
        &directory,
        "usage.html",
        &crate::render(&state, "monitor", "none", "general"),
    );
    let landing = crate::chat::landing(&state, "none", None);
    write(
        &directory,
        "landing.html",
        &crate::render(&state, "session-list", "none", &landing),
    );
    let mut vault = State::default();
    knowledge(&mut vault);
    for (file, query) in [
        ("knowledge_graph.html", ""),
        ("knowledge_note.html", "doc=note-1"),
        ("knowledge_focus.html", "doc=note-15&mode=graph"),
        ("knowledge_search.html", "q=merge checks"),
        ("knowledge_review.html", "mode=review"),
        ("knowledge_edit.html", "doc=note-0&mode=edit"),
    ] {
        let page = crate::knowledge::render(
            &vault.documents,
            &vault.collective,
            crate::knowledge::Request::from(&crate::fields(query)),
        );
        write(
            &directory,
            file,
            &crate::render(&vault, "knowledge-page", "none", &page),
        );
    }
    let mut grouped = vault.clone();
    grouped.documents[0].folder = Some("Projects/Control".into());
    *grouped.note_folders = vec!["Projects/Control".into(), "Research/Reading".into()];
    for (file, query) in [
        ("knowledge_folders.html", "".to_owned()),
        ("knowledge_folder_new.html", "mode=folder".to_owned()),
        (
            "knowledge_folder_edit.html",
            format!("mode=edit&doc={}", grouped.documents[0].id),
        ),
    ] {
        let page = crate::knowledge::Page::of(
            &grouped.documents,
            &grouped.collective,
            crate::knowledge::Request::from(&crate::fields(&query)),
        )
        .with_folders(&grouped.note_folders)
        .render();
        write(
            &directory,
            file,
            &crate::render(&grouped, "knowledge-page", "none", &page),
        );
    }
    write(
        &directory,
        "bots.html",
        &crate::pages::public_render(
            &crate::page_bytes::bots_fixture(),
            &crate::fields("view=agents"),
            "none",
        ),
    );
    for tab in ["requests", "automation", "agents", "activity"] {
        let query = crate::fields(&format!("view=authority&section={tab}"));
        let request = crate::pages::OperatorPage::of("GET", "/", &query, "").unwrap();
        let view = (crate::pages::OPERATOR_PAGES.view)(&state, request);
        let page = (crate::pages::OPERATOR_PAGES.render)(view);
        write(&directory, &format!("permissions_{tab}.html"), &page.body);
    }
    write(
        &directory,
        "integrations.html",
        &crate::pages::public_render(&state, &crate::fields("view=integrations"), "none"),
    );
    let chat = &state.chats[0].id;
    for (file, connected, client_secret) in [
        ("google_setup.html", false, false),
        ("google_connected.html", true, true),
    ] {
        let page = crate::pages::google(&crate::pages::GoogleView {
            client_id: Some("123-example.apps.googleusercontent.com".into()),
            connected: Some(connected),
            client_secret,
            callback: "http://127.0.0.1:8080/google/callback".into(),
            standing: crate::node_secrets::Standing::PerUse,
            note: "",
        });
        write(&directory, file, &page);
    }
    let dm_base = crate::render(&state, "session", "none", chat).replace("<body>", "<body class='session-view'>");
    write(
        &directory,
        "dm_closed_pending.html",
        &dm_base
            .replace(
                "<details class='dm-panel-toggle'",
                "<details class='dm-panel-toggle' data-has-requests",
            )
            .replace(
                "<span class='dm-panel-badge request-count' aria-live='polite'></span>",
                "<span class='dm-panel-badge request-count' aria-live='polite'>2</span>",
            ),
    );
    let dm = dm_base
        .replace("<details class='dm-panel-toggle'", "<details open class='dm-panel-toggle'")
        .replace(
            "<div class='artifact-pane-view' data-artifact-view aria-live='polite'></div>",
            "<div class='artifact-pane-view preview-pane-view' data-artifact-view aria-live='polite'><h3>Project preview</h3><iframe title='Layout fixture' srcdoc='&lt;body style=&quot;background:#17151f;color:#b5a0ff;font:20px monospace;padding:24px&quot;&gt;Project preview&lt;/body&gt;'></iframe></div>",
        );
    write(&directory, "dm_preview.html", &dm);
    write(
        &directory,
        "dm_preview_expanded.html",
        &dm.replace(
            "<details open class='dm-panel-toggle'",
            "<details open data-expanded class='dm-panel-toggle'",
        ),
    );
}

/// About thirty linked notes of every type, a few unresolved links and a
/// pending note proposal, as the Knowledge page shows them.
pub(crate) fn knowledge(state: &mut State) {
    let topics = [
        (
            "design-philosophy",
            "user",
            "Small core, thin plugins, no duplicated features",
            &["pr-merge-workflow", "four-interfaces", "runtime-agnostic-core"][..],
        ),
        (
            "pr-merge-workflow",
            "feedback",
            "Local checks before push; merge only when named",
            &["merge-on-local-green", "design-philosophy"],
        ),
        (
            "merge-on-local-green",
            "feedback",
            "Merge if tests pass and the page was checked",
            &["pr-merge-workflow", "stack-then-measure"],
        ),
        (
            "four-interfaces",
            "project",
            "One core; TUI, chat apps, web and MCP are adapters",
            &["design-philosophy", "bots-page-flows"],
        ),
        (
            "runtime-agnostic-core",
            "project",
            "Logic liftable into threads, tokio or a passed-in Io",
            &["design-philosophy", "backend-efficiency-bar"],
        ),
        (
            "backend-efficiency-bar",
            "project",
            "A backend costs only its own I/O",
            &["runtime-agnostic-core"],
        ),
        (
            "stack-then-measure",
            "feedback",
            "Decoupling PRs land on checks; measure once",
            &["merge-on-local-green", "benchmark-with-control"],
        ),
        (
            "benchmark-with-control",
            "reference",
            "Bench through control.rust.bench",
            &["stack-then-measure", "dev-scripts"],
        ),
        (
            "dev-scripts",
            "reference",
            "land.sh, deploy and perf scripts live in control-tools",
            &["benchmark-with-control"],
        ),
        (
            "castle-30min-loop",
            "project",
            "Iterate with 30-minute castle runs",
            &["minecraft-swarm-runs", "civilisation-north-star"],
        ),
        (
            "minecraft-swarm-runs",
            "project",
            "Runs A to T and their scores",
            &["castle-30min-loop", "memory-tree-entropy"],
        ),
        (
            "civilisation-north-star",
            "project",
            "One swarm per provider as factions",
            &["castle-30min-loop", "swarm-not-hierarchy"],
        ),
        (
            "swarm-not-hierarchy",
            "feedback",
            "Peers collaborate; the lead is not a relay",
            &["civilisation-north-star", "observers-one-gene-each"],
        ),
        (
            "observers-one-gene-each",
            "feedback",
            "Advisor, monitor, acceptance and antibodies are separate genes",
            &["swarm-not-hierarchy"],
        ),
        (
            "memory-tree-entropy",
            "project",
            "Compress to facts; restart from objectives",
            &["minecraft-swarm-runs", "knowledge-review-human"],
        ),
        (
            "knowledge-review-human",
            "feedback",
            "Agents propose; the operator decides",
            &["decisions-via-control", "memory-tree-entropy"],
        ),
        (
            "decisions-via-control",
            "feedback",
            "Raise decisions through Control's question mechanism",
            &["knowledge-review-human", "approval-policy"],
        ),
        (
            "approval-policy",
            "project",
            "Auto-approve in-scope ports, bots and spawns",
            &["decisions-via-control", "secrets-encrypted"],
        ),
        (
            "secrets-encrypted",
            "project",
            "age first, behind a backend trait",
            &["approval-policy", "pluggable-isolation"],
        ),
        (
            "pluggable-isolation",
            "project",
            "Docker is one backend among several",
            &["secrets-encrypted", "machine-memory-limits"],
        ),
        (
            "machine-memory-limits",
            "reference",
            "No local-model turns alongside builds",
            &["pluggable-isolation", "local-models"],
        ),
        (
            "local-models",
            "reference",
            "Small teams on the 64 GB Mac",
            &["machine-memory-limits"],
        ),
        (
            "ui-vocabulary",
            "user",
            "DNA, genes, DMs, Antibodies; greys and purples",
            &["bots-page-flows", "four-interfaces"],
        ),
        (
            "bots-page-flows",
            "project",
            "Show bot-to-bot messages, rooms and ports",
            &["ui-vocabulary", "services-decoupled"],
        ),
        (
            "services-decoupled",
            "project",
            "Services outlive the chat that started them",
            &["bots-page-flows", "remote-server"],
        ),
        (
            "remote-server",
            "reference",
            "Run headless on the desktop over Tailscale",
            &["services-decoupled", "federation-later"],
        ),
        (
            "feature-freeze",
            "project",
            "Cleanup, UX and the crate split first",
            &["work-queue"],
        ),
        (
            "work-queue",
            "project",
            "State narrowing, isolation, backend crates",
            &["feature-freeze", "named-accounts"],
        ),
        (
            "provider-logins",
            "user",
            "Vendor CLIs on subscription logins are fine",
            &[],
        ),
        (
            "self-authored-tools",
            "feedback",
            "Swarms save reusable tools locally",
            &["dev-scripts"],
        ),
    ];
    for (index, (name, kind, description, links)) in topics.iter().enumerate() {
        let body = format!(
            "---\ndescription: \"{description}\"\ntype: {kind}\n---\n\n## Why\n\nStanding direction recorded **{index}** turns ago; see `docs/`.\n\n{}\n\n- applies to every chat\n- revisit when the core changes\n",
            links.iter().map(|l| format!("[[{l}]]")).collect::<Vec<_>>().join(" · ")
        );
        state.documents.push(
            crate::knowledge::Document {
                id: format!("note-{index}"),
                title: format!("{name}.md"),
                body,
                revision: 1 + index as u64 % 3,
                saved_at: Some(1_795_000_000 + index as u64 * 3600),
                folder: None,
            }
            .into(),
        );
    }
    let chat = crate::chat::create(state);
    crate::knowledge_tools::local(
        state,
        "control.knowledge.propose",
        &serde_json::json!({"chat":chat,"reason":"New standing direction from today",
            "note":{"name":"artifact-pane","type":"feedback","description":"Show artifacts beside Preview","body":"Keep the count slot. See [[ui-vocabulary]]."}}),
        |_| Ok(()),
    )
    .unwrap();
    crate::knowledge_tools::local(
        state,
        "control.knowledge.propose",
        &serde_json::json!({"chat":chat,"reason":"Clarified wording","base_revision":2,
            "note":{"name":"pr-merge-workflow","body":"---\ntype: feedback\n---\nUpdated."}}),
        |_| Ok(()),
    )
    .unwrap();
}
