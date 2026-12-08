use super::*;

fn entry(claim: &str, status: &str, pending: bool) -> ReviewEntry {
    ReviewEntry {
        claim: claim.to_owned(),
        evidence: "evidence".to_owned(),
        scope: "scope".to_owned(),
        validity: "when changed".to_owned(),
        status: status.to_owned(),
        pending,
        source: None,
        note_preview_html: None,
    }
}

#[test]
fn review_page_omits_eyebrows_and_collapses_already_reviewed_entries() {
    let html = Page {
        kind: Kind::Review(vec![
            entry("Accepted claim", "accepted", false),
            entry("Rejected claim", "rejected", false),
        ]),
        notice: String::new(),
    }
    .render();
    assert!(!html.contains("class='eyebrow'"), "{html}");
    assert!(!html.contains("KNOWLEDGE"), "{html}");
    assert!(!html.contains("Review knowledge"), "{html}");
    assert!(html.contains("<h2>Pending review</h2>"), "{html}");
    assert!(
        html.contains("<div class='empty'>No pending entries to review.</div>"),
        "{html}"
    );
    let (before_history, history) = html
        .split_once("<details class='record reviewed-history'><summary>Reviewed (2)</summary>")
        .expect("reviewed history disclosure");
    assert!(!before_history.contains("Accepted claim"), "{before_history}");
    assert!(!before_history.contains("Rejected claim"), "{before_history}");
    assert!(
        history.contains("Accepted claim") && history.contains("Rejected claim"),
        "{history}"
    );
    assert!(!history.contains("action='/review'"), "{history}");
}

#[test]
fn review_page_omits_reviewed_disclosure_when_none_reviewed_and_keeps_proposal_indices() {
    let only_pending = Page {
        kind: Kind::Review(vec![entry("Fresh claim", "pending", true)]),
        notice: String::new(),
    }
    .render();
    assert!(!only_pending.contains("reviewed-history"), "{only_pending}");
    assert!(only_pending.contains("id='proposal-0'"), "{only_pending}");

    let mixed = Page {
        kind: Kind::Review(vec![
            entry("Already accepted", "accepted", false),
            entry("Still waiting", "pending", true),
        ]),
        notice: String::new(),
    }
    .render();
    let (active, history) = mixed
        .split_once("<details class='record reviewed-history'><summary>Reviewed (1)</summary>")
        .expect("reviewed history disclosure");
    assert!(
        active.contains("id='proposal-1'") && active.contains("name='id' value='1'"),
        "{active}"
    );
    assert!(!active.contains("Already accepted"), "{active}");
    assert!(
        history.contains("id='proposal-0'") && history.contains("Already accepted"),
        "{history}"
    );
}

#[test]
fn access_page_omits_eyebrow() {
    let html = Page {
        kind: Kind::Access(Vec::new()),
        notice: String::new(),
    }
    .render();
    assert!(!html.contains("class='eyebrow'"), "{html}");
    assert!(!html.contains(">ACCESS<"), "{html}");
    assert!(html.contains("<h2>Access requests</h2>"), "{html}");
}
