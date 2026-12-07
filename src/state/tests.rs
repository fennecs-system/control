use super::*;

#[test]
fn legacy_state_json_with_retired_fields_deserializes_cleanly() {
    let legacy = serde_json::json!({
        "agents": ["Simulated task · Self-hosted"],
        "messages": ["old message 1", "old message 2"],
        "note": "Legacy scratchpad body",
        "saved": true,
        "discord_seen": ["msg-1"],
        "note_folders": ["notes"],
        "documents": [
            {
                "id": "scratchpad",
                "title": "Scratchpad.md",
                "body": "Live scratchpad",
                "revision": 2,
                "saved_at": null
            }
        ],
        "collective": {
            "posts": [],
            "room_watches": [],
            "proposals": [],
            "requests": [
                {
                    "capability": "network.read",
                    "resource": "example.org",
                    "purpose": "Read docs",
                    "authority": "human",
                    "status": "pending"
                }
            ],
            "notice": ""
        }
    });
    let state: State = serde_json::from_value(legacy).expect("legacy state.json must deserialize cleanly");
    assert_eq!(state.discord_seen.as_slice(), ["msg-1"]);
    assert_eq!(state.note_folders.as_slice(), ["notes"]);
    assert_eq!(state.documents.len(), 1);
    assert_eq!(state.documents[0].body, "Live scratchpad");
    assert!(
        state
            .collective
            .render("authority", "")
            .unwrap()
            .contains("example.org")
    );

    let reserialized = serde_json::to_value(&state).expect("state must serialize cleanly");
    let object = reserialized.as_object().expect("state serializes as JSON object");
    for retired in ["agents", "messages", "note", "saved"] {
        assert!(
            !object.contains_key(retired),
            "retired field `{retired}` must not be emitted in newly serialized state"
        );
    }
}

#[test]
fn legacy_note_without_scratchpad_migrates_on_load_and_omits_legacy_keys() {
    let legacy_bool = serde_json::json!({
        "agents": ["Old agent"],
        "messages": ["Old message"],
        "note": "  Preserved legacy draft\n[[Plan]]\n",
        "saved": true
    });
    let state: State = serde_json::from_value(legacy_bool).expect("legacy-only state.json must deserialize");
    assert_eq!(state.documents.len(), 1);
    assert_eq!(state.documents[0].id, "scratchpad");
    assert_eq!(state.documents[0].title, "Scratchpad.md");
    assert_eq!(state.documents[0].body, "  Preserved legacy draft\n[[Plan]]\n");
    assert_eq!(state.documents[0].revision, 1);
    assert!(state.documents[0].saved_at.is_none());

    let reserialized = serde_json::to_value(&state).expect("migrated state must serialize");
    let object = reserialized.as_object().expect("state serializes as JSON object");
    for retired in ["agents", "messages", "note", "saved"] {
        assert!(
            !object.contains_key(retired),
            "retired field `{retired}` must not be emitted after migration"
        );
    }
    let reloaded: State = serde_json::from_value(reserialized).expect("re-serialized state must reload");
    assert_eq!(reloaded.documents.len(), 1);
    assert_eq!(reloaded.documents[0].id, "scratchpad");
    assert_eq!(reloaded.documents[0].body, "  Preserved legacy draft\n[[Plan]]\n");

    let legacy_ts = serde_json::json!({
        "note": "Timestamped draft",
        "saved": 1_700_000_000u64,
        "documents": []
    });
    let ts_state: State = serde_json::from_value(legacy_ts).expect("legacy timestamp state.json must deserialize");
    assert_eq!(ts_state.documents.len(), 1);
    assert_eq!(ts_state.documents[0].id, "scratchpad");
    assert_eq!(ts_state.documents[0].body, "Timestamped draft");
    assert_eq!(ts_state.documents[0].revision, 1);
    assert_eq!(ts_state.documents[0].saved_at, Some(1_700_000_000));
}

#[test]
fn initial_state_seeds_scratchpad_document_directly() {
    let state = State::initial();
    assert_eq!(state.documents.len(), 1);
    assert_eq!(state.documents[0].id, "scratchpad");
    assert_eq!(state.documents[0].title, "Scratchpad.md");
    assert_eq!(state.documents[0].body, include_str!("../../DESIGN.md"));
    assert_eq!(state.documents[0].revision, 0);
}
