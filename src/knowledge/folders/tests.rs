use super::*;
use crate::knowledge::{Request, View};

#[test]
fn listed_public_ids_and_long_unicode_paths_work_for_moves_reads_and_lookups() {
    let long = ["a".repeat(73), "b".repeat(73), "c".repeat(72)].join("/");
    let unicode = ["界".repeat(70), "語".repeat(70), "猫".repeat(70)].join("/");
    for (folder, title) in [
        (long.clone(), "One".to_owned()),
        (unicode, "One".to_owned()),
        (long, "İ".repeat(70)),
    ] {
        let mut state = crate::State::default();
        let mut fields = crate::fields("body=text");
        fields.insert("title".into(), title);
        fields.insert("folder".into(), folder.clone());
        super::super::save_with(&mut state, &fields, |_| Ok(())).unwrap();
        let listed =
            crate::knowledge_tools::local(&mut state, "control.knowledge.list", &serde_json::json!({}), |_| Ok(()))
                .unwrap();
        let note = &listed["entries"][0];
        let id = note["id"].as_str().unwrap().to_owned();
        let path = note["path"].as_str().unwrap().to_owned();
        assert!(id.starts_with("document:"));
        crate::knowledge_tools::local(
            &mut state,
            "control.knowledge.move",
            &serde_json::json!({"id":id,"revision":1,"folder":folder}),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(state.documents[0].revision, 2);
        let read = crate::knowledge_tools::local(
            &mut state,
            "control.knowledge.read",
            &serde_json::json!({"name":path}),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(read["body"], "text");
        let lookup = crate::knowledge_tools::local(
            &mut state,
            "control.knowledge.lookup",
            &serde_json::json!({"name":path}),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(lookup["found"]["id"], id);
    }
}

#[test]
fn proposals_and_editor_saves_keep_empty_groups_when_the_last_note_moves() {
    let mut state = crate::State::default();
    crate::knowledge_tools::local(
        &mut state,
        "control.knowledge.propose",
        &serde_json::json!({"note":{"name":"Grouped","body":"text","folder":"A"},"reason":"test grouping"}),
        |_| Ok(()),
    )
    .unwrap();
    let before = serde_json::to_value(&state).unwrap();
    let review = crate::fields("id=0&decision=accepted");
    assert!(
        crate::knowledge_tools::review_action(&mut state, "/review", &review, 1, |_| Err(std::io::Error::other(
            "disk full"
        )))
        .is_err()
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    crate::knowledge_tools::review_action(&mut state, "/review", &review, 1, |_| Ok(())).unwrap();
    assert!(state.note_folders.contains(&"A".to_owned()));
    let id = state.documents[0].id.clone();
    super::super::save_with(
        &mut state,
        &crate::fields(&format!("id={id}&title=Grouped&body=text&revision=1&folder=B")),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(paths(&state.documents, &state.note_folders), ["A", "B"]);
}

#[test]
fn empty_folders_and_ancestors_survive_reload_and_share_web_and_mcp() {
    let mut state = crate::State::default();
    let response = crate::knowledge::handle(
        &mut state,
        |_: &mut crate::State| Ok(()),
        "POST",
        "/knowledge/folders/new",
        &crate::fields(""),
        b"folder=Research+%26+Games%2F%3Cdraft%3E",
        crate::Sidebar::Open,
    )
    .unwrap()
    .into_bytes();
    assert!(String::from_utf8(response).unwrap().starts_with("HTTP/1.1 303"));
    let mut loaded: crate::State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(loaded.documents.is_empty());
    let listed =
        crate::knowledge_tools::local(&mut loaded, "control.knowledge.folders", &serde_json::json!({}), |_| {
            Ok(())
        })
        .unwrap();
    assert_eq!(
        listed["folders"],
        serde_json::json!(["Research & Games", "Research & Games/<draft>"])
    );
    let html = crate::knowledge::Page::of(&loaded.documents, &loaded.collective, Request::default())
        .with_folders(&loaded.note_folders)
        .render();
    assert!(html.contains("Research &amp; Games") && html.contains("&lt;draft&gt;"));
    assert!(!html.contains("<draft>"));
    assert!(html.contains("mode=new&amp;folder=Research+%26+Games%2F%3Cdraft%3E"));
    let form = crate::knowledge::Page::of(
        &loaded.documents,
        &loaded.collective,
        Request {
            view: View::Folder,
            ..Default::default()
        },
    )
    .render();
    assert!(form.contains("action='/knowledge/folders/new'"));
}

#[test]
fn moves_are_revision_checked_keep_content_and_roll_back_on_storage_failure() {
    let mut state = crate::State::default();
    let id = super::super::save_with(&mut state, &crate::fields("title=One&body=%5B%5BTwo%5D%5D"), |_| Ok(())).unwrap();
    let before = serde_json::to_value(&state).unwrap();
    let edit = || Edit::Move {
        id: id.clone(),
        revision: 1,
        folder: Some("Projects/Control".into()),
    };
    assert!(commit(&mut state, edit(), |_| Err(std::io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    commit(&mut state, edit(), |_| Ok(())).unwrap();
    assert_eq!(state.documents[0].id, id);
    assert_eq!(state.documents[0].title, "One.md");
    assert_eq!(state.documents[0].body, "[[Two]]");
    assert_eq!(state.documents[0].folder.as_deref(), Some("Projects/Control"));
    assert_eq!(state.documents[0].revision, 2);
    assert!(commit(&mut state, edit(), |_| Ok(())).is_err());
    let planned = crate::knowledge::plan_note(&state.documents, "One", "updated".into(), Some(2)).unwrap();
    assert_eq!(planned.folder.as_deref(), Some("Projects/Control"));
    let read = crate::knowledge_tools::read(
        &state.documents,
        &state.collective.proposals,
        None,
        "control.knowledge.lookup",
        &serde_json::json!({"name":"Projects/Control/one"}),
    )
    .unwrap();
    assert_eq!(read["found"]["path"], "Projects/Control/one");
}

#[test]
fn failed_folder_creation_preserves_state_and_invalid_paths_never_save() {
    let mut state = crate::State::default();
    let before = serde_json::to_value(&state).unwrap();
    assert!(
        commit(&mut state, Edit::Create { path: "A/B".into() }, |_| Err(
            std::io::Error::other("disk full")
        ))
        .is_err()
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    for input in ["../escape", "/absolute", "A//B", "\n"] {
        assert!(
            crate::knowledge_tools::local(
                &mut state,
                "control.knowledge.folder.create",
                &serde_json::json!({"path":input}),
                |_| panic!("invalid folder was persisted")
            )
            .is_err()
        );
    }
    assert!(selected("\n").is_err());
}

#[test]
fn tree_order_keeps_children_inside_their_parent_before_similarly_named_siblings() {
    assert_eq!(
        paths(&[], &["A-b".into(), "A/Z".into(), "A/A".into()]),
        ["A", "A/A", "A/Z", "A-b"]
    );
}

#[test]
fn selecting_a_note_expands_only_its_ancestor_folders() {
    let mut state = crate::State::default();
    let project_id = super::super::save_with(
        &mut state,
        &crate::fields("title=Roadmap&folder=projects%2Fsub&body=Project+notes"),
        |_| Ok(()),
    )
    .unwrap();
    super::super::save_with(
        &mut state,
        &crate::fields("title=Other&folder=archive&body=Archived+notes"),
        |_| Ok(()),
    )
    .unwrap();

    let selected = crate::knowledge::Page::of(
        &state.documents,
        &state.collective,
        Request::from(&crate::fields(&format!("doc={project_id}"))),
    )
    .with_folders(&state.note_folders)
    .render();
    assert!(selected.contains("<details class='vault-folder' open><summary>projects <small>1</small>"));
    assert!(selected.contains("<details class='vault-folder' open><summary>sub <small>1</small>"));
    assert!(selected.contains("<details class='vault-folder'><summary>archive <small>1</small>"));

    let graph = crate::knowledge::Page::of(&state.documents, &state.collective, Request::default())
        .with_folders(&state.note_folders)
        .render();
    assert!(!graph.contains("<details class='vault-folder' open>"));

    let search = crate::knowledge::Page::of(
        &state.documents,
        &state.collective,
        Request::from(&crate::fields("q=Archived")),
    )
    .with_folders(&state.note_folders)
    .render();
    assert!(search.contains("<details class='vault-folder' open><summary>archive <small>1</small>"));
}
