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
    assert!(html.contains("<h3 class='form-title'>Connections</h3>"), "{html}");
    assert!(html.contains(&format!("<a href='/dm/{scout}'>")), "{html}");
    assert!(html.contains("No messages, rooms, ports or web grants yet."), "{html}");
    assert!(!html.contains(&format!("/dm/{lead}")), "{html}");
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
