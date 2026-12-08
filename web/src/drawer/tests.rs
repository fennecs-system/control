use super::*;

#[test]
fn count_increase_opens_only_when_panel_is_closed_and_previous_count_known() {
    assert!(
        !should_open_on_increase(None, 3, false),
        "initial load or reload with existing items stays closed"
    );
    assert!(!should_open_on_increase(None, 0, false));
    assert!(
        should_open_on_increase(Some(0), 1, false),
        "a newly arriving item opens the closed right sidebar"
    );
    assert!(should_open_on_increase(Some(2), 3, false));
    assert!(!should_open_on_increase(Some(2), 2, false));
    assert!(!should_open_on_increase(Some(2), 1, false));
    assert!(
        !should_open_on_increase(Some(0), 2, true),
        "never steals focus when the right sidebar is already open"
    );
}

#[test]
fn pending_requests_auto_open_on_initial_load_and_respect_manual_close() {
    assert!(
        should_open_for_requests(None, 2, false, false),
        "initial load with pending requests opens the right sidebar automatically"
    );
    assert!(
        !should_open_for_requests(None, 0, false, false),
        "initial load without pending requests stays closed"
    );
    assert!(
        !should_open_for_requests(None, 2, false, true),
        "if the operator already closed the panel, initial iframe load does not reopen it"
    );
    assert!(
        !should_open_for_requests(None, 2, true, false),
        "already-open panel needs no reopen"
    );
    assert!(
        !should_open_for_requests(Some(2), 2, false, true),
        "once closed, unchanged pending requests keep the panel closed"
    );
    assert!(
        should_open_for_requests(Some(2), 3, false, true),
        "a newly arriving request re-opens the closed panel"
    );
    assert!(
        !should_open_for_requests(Some(0), 1, true, false),
        "never steals focus when the right sidebar is already open"
    );
}

#[test]
fn initial_pending_requests_preselect_requests_tab_when_closed() {
    assert!(should_preselect_requests(None, 2, false, false));
    assert!(!should_preselect_requests(None, 0, false, false));
    assert!(!should_preselect_requests(None, 2, true, false));
    assert!(!should_preselect_requests(None, 2, false, true));
    assert!(!should_preselect_requests(Some(0), 2, false, false));
    assert_eq!(request_badge_text(0), None);
    assert_eq!(request_badge_text(1).as_deref(), Some("1"));
    assert_eq!(request_badge_text(12).as_deref(), Some("12"));
    assert_eq!(badge_text(0, 0), None);
    assert_eq!(badge_text(2, 0).as_deref(), Some("2"));
    assert_eq!(badge_text(0, 1).as_deref(), Some("1"));
    assert_eq!(badge_text(2, 3).as_deref(), Some("5"));
}

#[test]
fn resizing_into_overlay_moves_focus_into_sidebar_when_outside() {
    // Open docked on desktop -> resize into overlay width or zoomed short height
    // while focus was on the chat composer or header outside the sidebar.
    let before = should_mark_shell_inert(true, is_overlay_dimensions(1280.0, 720.0), false);
    assert!(!before);
    assert!(!should_focus_overlay_panel(before, false));

    let after = should_mark_shell_inert(true, is_overlay_dimensions(1024.0, 720.0), false);
    assert!(after);
    assert!(
        should_focus_overlay_panel(after, false),
        "focus stranded on a newly inert shell control moves into the overlay sidebar"
    );
    assert!(
        !should_focus_overlay_panel(after, true),
        "focus already inside the sidebar is preserved across resize"
    );

    let zoomed_short = should_mark_shell_inert(true, is_overlay_dimensions(1280.0, 550.0), false);
    assert!(zoomed_short);
    assert!(should_focus_overlay_panel(zoomed_short, false));

    // Resizing while in expanded focus mode leaves the pinned composer interactive.
    let expanded = should_mark_shell_inert(true, is_overlay_dimensions(1024.0, 720.0), true);
    assert!(!expanded);
    assert!(!should_focus_overlay_panel(expanded, false));
}

#[test]
fn overlay_inert_and_escape_close_follow_viewport_and_focus_context() {
    assert!(is_overlay_dimensions(320.0, 640.0));
    assert!(is_overlay_dimensions(1100.0, 720.0));
    assert!(is_overlay_dimensions(1280.0, 550.0));
    assert!(!is_overlay_dimensions(1280.0, 720.0));
    assert!(!is_overlay_dimensions(1101.0, 581.0));

    assert!(should_mark_shell_inert(true, true, false));
    assert!(
        !should_mark_shell_inert(true, true, true),
        "expanded focus mode keeps the pinned live composer interactive"
    );
    assert!(!should_mark_shell_inert(false, true, false));
    assert!(!should_mark_shell_inert(true, false, false));
    assert!(!should_mark_shell_inert(false, false, false));

    // Overlay mode: Escape always closes the overlay unless .dm-menu is open.
    assert!(should_close_on_escape(true, true, false, false));
    assert!(should_close_on_escape(true, true, true, false));
    assert!(
        !should_close_on_escape(true, true, true, true),
        "open .dm-menu consumes Escape first"
    );

    // Docked desktop mode: Escape closes only when focus is inside the panel.
    assert!(should_close_on_escape(true, false, true, false));
    assert!(
        !should_close_on_escape(true, false, false, false),
        "Escape in chat composer must not close docked desktop sidebar"
    );
    assert!(!should_close_on_escape(false, true, true, false));
}

#[test]
fn switching_from_expanded_artifacts_to_requests_restores_overlay_inert() {
    assert_eq!(
        tab_switch_state(PanelTab::Requests, true, true, true),
        (false, true),
        "leaving expanded Artifacts for Requests at overlay width clears focus mode and re-applies inert"
    );
    assert_eq!(
        tab_switch_state(PanelTab::Requests, true, true, false),
        (false, false),
        "leaving expanded Artifacts for Requests on docked desktop clears focus mode without marking shell inert"
    );
    assert_eq!(
        tab_switch_state(PanelTab::Artifacts, true, true, true),
        (true, false),
        "staying on expanded Artifacts keeps focus mode and leaves the pinned composer interactive"
    );
    assert_eq!(
        tab_switch_state(PanelTab::Artifacts, false, true, true),
        (false, true),
        "non-expanded Artifacts at overlay width keeps shell inert"
    );
}
