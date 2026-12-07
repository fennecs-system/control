use super::*;
fn fields(id: &str, title: &str, body: &str, rev: u64) -> HashMap<String, String> {
    [
        ("id", id.into()),
        ("title", title.into()),
        ("body", body.into()),
        ("revision", rev.to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v))
    .collect()
}
#[test]
fn legacy_draft_is_preserved_and_migration_is_idempotent() {
    let mut s = State {
        note: String::from("  Original draft\n[[other]]\n").into(),
        saved: true.into(),
        ..Default::default()
    };
    migrate(&mut s);
    migrate(&mut s);
    assert_eq!(s.documents.len(), 1);
    assert_eq!(s.documents[0].body, *s.note);
    assert_eq!(s.documents[0].revision, 1);
    assert!(s.documents[0].saved_at.is_none());
    let bytes = serde_json::to_vec(&s).unwrap();
    let loaded: State = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(loaded.documents[0].body, *s.note);
}
#[test]
fn saves_are_durable_or_rolled_back_and_detect_stale_edits() {
    let mut s = State::default();
    let f = fields("", "One", "first", 0);
    assert!(save_with(&mut s, &f, |_| Err(io::Error::other("disk full"))).is_err());
    assert!(s.documents.is_empty());
    let id = save_with(&mut s, &f, |_| Ok(())).unwrap();
    assert!(
        save_with(&mut s, &fields(&id, "One", "changed", 1), |_| Err(io::Error::other(
            "disk full"
        )))
        .is_err()
    );
    assert_eq!(s.documents[0].body, "first");
    save_with(&mut s, &fields(&id, "One", "saved", 1), |_| Ok(())).unwrap();
    assert!(save_with(&mut s, &fields(&id, "One", "stale", 1), |_| Ok(())).is_err());
    assert_eq!(s.documents[0].body, "saved");
    assert_eq!(s.documents[0].revision, 2);
    assert!(save_with(&mut s, &fields("", "one.md", "duplicate", 0), |_| Ok(())).is_err());
}
#[test]
fn graph_uses_real_links_and_escapes_notes() {
    let mut s = State::default();
    let a = save_with(
        &mut s,
        &fields("", "One", "[[Two|a label]] [[missing]] <script>", 0),
        |_| Ok(()),
    )
    .unwrap();
    save_with(&mut s, &fields("", "Two", "", 0), |_| Ok(())).unwrap();
    assert_eq!(Index::of(&entries(&s.documents)).edges().collect::<Vec<_>>(), [(0, 1)]);
    let html = render(
        &s.documents,
        &s.collective,
        Request::from(&crate::fields(&format!("doc={a}&saved=1"))),
    );
    assert!(html.contains("◌ missing"));
    let read = render(
        &s.documents,
        &s.collective,
        Request::from(&crate::fields(&format!("doc={a}"))),
    );
    assert!(read.contains("<span class='wikilink unresolved' title='No note has this name yet'>missing</span>"));
    assert!(read.contains(">a label</a>") && !read.contains("<script>"));
    assert!(html.contains("&lt;script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("✓ Saved One.md"));
    assert!(render(&s.documents, &s.collective, Request::default()).contains("<line"));
    if let Ok(directory) = std::env::var("CONTROL_KNOWLEDGE_PREVIEW") {
        std::fs::create_dir_all(&directory).unwrap();
        for (file, content) in [
            (
                "documents.html",
                render(
                    &s.documents,
                    &s.collective,
                    Request::from(&crate::fields(&format!("doc={a}&saved=1"))),
                ),
            ),
            ("graph.html", render(&s.documents, &s.collective, Request::default())),
        ] {
            let page = crate::render(&s, "knowledge-page", "research", &content)
                .replace(
                    "<link rel=\"stylesheet\" href=\"/style.css\">",
                    &format!("<style>{}</style>", include_str!("../../assets/style.css")),
                )
                .replace(
                    "<link rel='stylesheet' href='/collective.css'>",
                    &format!("<style>{}</style>", include_str!("../../assets/collective.css")),
                )
                .replace(
                    "<link rel='stylesheet' href='/runtime.css'>",
                    &format!("<style>{}</style>", include_str!("../../assets/runtime.css")),
                );
            std::fs::write(std::path::Path::new(&directory).join(file), page).unwrap();
        }
    }
}

/// The whole response of a refused save, so a change to how the page
/// responds cannot move a byte.
#[test]
fn refused_save_response_bytes_are_pinned() {
    let mut state = State::default();
    state.documents.retain(|d| d.id != "scratchpad");
    let mut out = Vec::new();
    assert!(handle(
        &mut out,
        &mut state,
        crate::storage::save,
        "POST",
        "/save",
        &HashMap::new(),
        b""
    ));
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 17\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\nContent-Security-Policy: default-src 'self'; script-src 'none'; style-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'\r\n\r\nNo draft to save."
    );
}
#[test]
fn the_explorer_groups_notes_by_type_and_marks_proposals_beside_the_graph() {
    let mut s = State::default();
    crate::ui_previews::knowledge(&mut s);
    let page = |s: &State, query: &str| render(&s.documents, &s.collective, Request::from(&crate::fields(query)));
    let graph = page(&s, "");
    for folder in [
        "User <small>3</small>",
        "Feedback <small>8</small>",
        "Project <small>14</small>",
        "Reference <small>5</small>",
    ] {
        assert!(graph.contains(folder), "{folder}");
    }
    // A pending update marks its note; a pending new note sits in its folder.
    assert!(graph.contains("pr-merge-workflow</span><span class='pending-mark'"));
    assert!(graph.contains("href='/knowledge?mode=review#proposal-0'><span class='file'>artifact-pane"));
    assert!(graph.contains("Review <span class='count'>2</span>"));
    // Unresolved links are ghost nodes; every note is drawn.
    assert!(graph.contains("<g class='ghost'><title>named-accounts · no note yet"));
    assert_eq!(graph.matches("<a href='/knowledge?doc=note-").count(), 30 * 2);
    assert!(graph.contains("30 notes · 53 links · 2 unresolved."));
    // The same request draws the same graph.
    assert_eq!(graph, page(&s, ""));
    let note = page(&s, "doc=note-1");
    assert!(note.contains("<h1 class='note-title'>pr-merge-workflow</h1>"));
    assert!(note.contains("<a class='wikilink' href='/knowledge?doc=note-2'>merge-on-local-green</a>"));
    assert!(note.contains("● Update proposed · review"));
    let found = page(&s, "q=merge%20checks");
    assert!(found.contains("2 notes for “merge checks”") && !found.contains("<span class='file'>approval-policy<"));
    // Review stays the existing form.
    assert!(page(&s, "mode=review").contains("action='/review'"));
    // Beyond the cap, the most linked notes are drawn and the rest counted.
    s.documents.extend((0..GRAPH_NODES).map(|i| {
        Part::from(Document {
            id: format!("extra-{i}"),
            title: format!("extra-{i}.md"),
            body: String::new(),
            revision: 1,
            saved_at: None,
            folder: None,
        })
    }));
    assert!(page(&s, "").contains(&format!("{} more are in the explorer", 30)));
}

#[test]
fn editing_one_document_or_claim_preserves_sibling_part_encodings() {
    let mut s = State::default();
    s.documents.push(
        Document {
            id: "one".into(),
            title: "One.md".into(),
            body: "stable note".into(),
            revision: 1,
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    s.documents.push(
        Document {
            id: "two".into(),
            title: "Two.md".into(),
            body: "changing note".into(),
            revision: 1,
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    s.collective.claims.push(
        crate::rooms::claims::Claim {
            room: "general".into(),
            key: "stable".into(),
            owner: "c-1".into(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: String::new(),
            revision: 1,
            incarnation: 1,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );
    s.collective.claims.push(
        crate::rooms::claims::Claim {
            room: "general".into(),
            key: "moving".into(),
            owner: "c-2".into(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: String::new(),
            revision: 2,
            incarnation: 2,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );
    let before = control_journal::snapshot::split(&s).unwrap();
    let doc_before = s.documents[0].saved().expect("document part saved after split").clone();
    let claim_before = s.collective.claims[0]
        .saved()
        .expect("claim part saved after split")
        .clone();
    s.documents[1].body = "edited note".into();
    s.collective.claims[1].status = crate::rooms::claims::Status::Done;
    let after = control_journal::snapshot::split(&s).unwrap();
    assert!(!before.same(&after));
    assert!(doc_before.same(s.documents[0].saved().unwrap()));
    assert!(claim_before.same(s.collective.claims[0].saved().unwrap()));
}
