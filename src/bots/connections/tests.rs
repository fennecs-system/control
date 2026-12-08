use super::*;

#[test]
fn the_page_section_is_absent_without_bots_and_lists_each_bot() {
    let mut state = crate::State::default();
    assert_eq!(Flows::of(&state, "").render(), "");
    let lead = crate::chat::create(&mut state);
    let scout = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &scout, "Patrol the ridge", "test").unwrap();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Completed;
    crate::bots::command(&mut state, &scout, "on every 10").unwrap();
    let html = Flows::of(&state, "").render();
    assert!(html.contains("<details class='bot-flows-details'>"), "{html}");
    assert!(html.contains("<h3 class='form-title'>Connections</h3>"), "{html}");
    assert!(html.contains(&format!("<a href='/dm/{scout}'>")), "{html}");
    assert!(html.contains("No messages, rooms, ports or web grants yet."), "{html}");
    assert!(!html.contains(&format!("/dm/{lead}")), "{html}");
}

#[test]
fn bots_page_shows_connections_in_the_graph_above_suspended_bots() {
    let state = crate::page_bytes::bots_fixture();
    let html = crate::bots::page(&state, &crate::graveyard::Query::default());
    let graph_pos = html.find("id='process-tree'").expect("graph");
    let room_pos = html.find("pt-room").expect("room connection node in graph");
    let arrow_pos = html
        .find("marker-end='url(#pt-arrow)'")
        .expect("routed connection arrow");
    let details_pos = html.find("class='bot-flows-details'").expect("connections disclosure");
    let suspended_pos = html.find("id='graveyard'").expect("suspended section");
    assert!(
        graph_pos < room_pos && room_pos < suspended_pos,
        "connection nodes must live inside the Bots graph above Suspended bots"
    );
    assert!(
        graph_pos < arrow_pos && arrow_pos < suspended_pos,
        "connection arrows must live inside the Bots graph above Suspended bots"
    );
    assert!(
        details_pos < suspended_pos,
        "connections disclosure must appear above Suspended bots, never hidden beneath them"
    );
    assert!(
        !html.contains("dead bot") && !html.contains("Dead bot"),
        "Bots page must use suspended wording rather than dead"
    );
}

#[test]
fn the_page_search_narrows_the_bots_listed() {
    let mut state = crate::State::default();
    let scout = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &scout, "Patrol the ridge", "test").unwrap();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Completed;
    state.chats[0].title = "Patrol the ridge".into();
    crate::bots::command(&mut state, &scout, "on every 10").unwrap();
    assert!(Flows::of(&state, "RIDGE").render().contains(&format!("/dm/{scout}'")));
    assert_eq!(Flows::of(&state, "zebra").render(), "");
}
