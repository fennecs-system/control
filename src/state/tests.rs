use super::*;

#[test]
fn current_state_round_trips_documents_and_authority_requests() {
    let current = serde_json::json!({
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
    let state: State = serde_json::from_value(current).unwrap();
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

    let encoded = serde_json::to_value(&state).unwrap();
    let restored: State = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(serde_json::to_value(restored).unwrap(), encoded);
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
