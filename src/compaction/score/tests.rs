use super::*;
use crate::State;
use crate::compaction::tests::{fixture, scratch};
use crate::compaction::{Conversation, Settings, execute, selector, status};
use crate::conversation::Compactor;

fn standings(costs: &[usize], budget: usize) -> Vec<Standing> {
    admit(costs.iter().map(|c| ((), Bytes(*c))), Bytes(budget))
        .map(|(_, s)| s)
        .collect()
}
fn score(rank: usize, cost: usize, newer: usize) -> Score {
    Score {
        rank: Rank(rank),
        cost: Bytes(cost),
        newer: Bytes(newer),
    }
}

#[test]
fn admission_is_newest_first_and_stops_at_the_first_item_over_budget() {
    // Exactly at the budget is within; one byte over closes the window.
    assert_eq!(
        standings(&[10, 20, 30, 1], 30),
        [
            Standing::Within(score(0, 10, 0)),
            Standing::Within(score(1, 20, 10)),
            Standing::OverBudget(score(2, 30, 30)),
        ]
    );
    assert_eq!(standings(&[31], 30), [Standing::OverBudget(score(0, 31, 0))]);
    // A smaller older item after the break is never admitted: the rule is a
    // prefix, not a knapsack.
    assert_eq!(standings(&[5, 40, 1], 30).len(), 2);
    // Zero-cost items always fit, even a zero budget.
    assert_eq!(
        standings(&[0, 0], 0),
        [Standing::Within(score(0, 0, 0)), Standing::Within(score(1, 0, 0))]
    );
    assert!(standings(&[], 30).is_empty());
    // Totals saturate, as the selector always did: no overflow panic.
    assert_eq!(
        standings(&[usize::MAX, 1], usize::MAX),
        [
            Standing::Within(score(0, usize::MAX, 0)),
            Standing::Within(score(1, 1, usize::MAX))
        ]
    );
}

#[test]
fn admission_never_costs_an_item_past_the_break() {
    let costed = std::cell::Cell::new(0);
    let candidates = (0..100).map(|i| {
        costed.set(costed.get() + 1);
        (i, Bytes(10))
    });
    assert_eq!(admit(candidates, Bytes(25)).count(), 3);
    assert_eq!(costed.get(), 3);
}

#[test]
fn recent_view_skips_entries_that_render_nothing() {
    let costs = [7usize, 0, 5, 9];
    let next = select(
        Gate::Fallback(Fallback::NoView),
        costs.len(),
        costs.len(),
        2,
        Bytes(14),
        |at| costs.get(at).map(|c| Bytes(*c)),
    );
    let scored: Vec<_> = next.scored.iter().map(|(b, s)| (b.start, *s)).collect();
    assert_eq!(
        scored,
        [
            (3, Standing::Within(score(0, 9, 0))),
            (2, Standing::Within(score(1, 5, 9))),
            (0, Standing::OverBudget(score(2, 7, 14))),
        ]
    );
    let window = next.window(4).unwrap();
    assert!(matches!(window.items[..], [Item::Entry(2), Item::Entry(3)]));
    assert_eq!(window.omitted, 2);
    assert_eq!(next.summary().used_bytes, Bytes(14));
}

/// The published fixture tree (32 entries, 2 verbatim) with `budget`.
fn published(budget: usize) -> (State, String, std::path::PathBuf) {
    let (mut state, mut job) = fixture();
    let dir = scratch();
    // The budget is part of the tree's identity: publish under it.
    state.runtime.compaction.settings = Settings {
        history_bytes: budget,
        ..state.runtime.compaction.settings.clone()
    };
    job.identity = crate::compaction::identity(&state.runtime, &state.chats[0]).unwrap().0;
    job.settings = state.runtime.compaction.settings.clone();
    let view = execute(&job, &dir, |_, _, _| {
        Ok(control_ai::model::Response {
            text: "AUTOMATIC SUMMARY of svc-a".into(),
            tokens: None,
        })
    })
    .unwrap();
    state.runtime.compaction.views.insert(job.chat.clone(), view);
    (state, job.chat, dir)
}

/// What the turn's selector chose and what the listings say, item for item.
fn agree(state: &State, chat: &str) {
    let session = state.chats.iter().find(|c| c.id == chat).unwrap();
    let conversation = Conversation::of(state, session).task_view();
    let len = session.messages.len();
    let window = selector(state).window(&conversation, len);
    let next = next_turn(&state.runtime, session);
    let shown = next.window(len).unwrap();
    let key = |items: &[Item]| {
        items
            .iter()
            .map(|item| match item {
                Item::Entry(at) => (*at as u64, 0, String::new()),
                Item::Summary(block, text) => (block.start, block.level, text.clone()),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&window.items), key(&shown.items));
    assert_eq!(window.omitted, shown.omitted);
    // Every block the turn includes is shown in context; every block shown
    // in context is included.
    let edits = Edits::default();
    let included: Vec<Block> = window
        .items
        .iter()
        .map(|item| match item {
            Item::Entry(at) => Block {
                start: *at as u64,
                level: 0,
            },
            Item::Summary(block, _) => *block,
        })
        .collect();
    let shown_in: Vec<Block> = next
        .scored
        .iter()
        .map(|(b, _)| *b)
        .filter(|b| next.reason(*b, &edits).in_context())
        .rev()
        .collect();
    assert_eq!(included, shown_in);
}

#[test]
fn the_selector_and_the_displayed_scores_are_the_same_selection() {
    for budget in [300, 600, 1024, 20_000] {
        let (state, chat, dir) = published(budget);
        agree(&state, &chat);
        std::fs::remove_dir_all(dir).unwrap();
    }
    // A tight budget leaves the oldest summaries out, with a reason.
    let (state, chat, dir) = published(600);
    let session = state.chats.iter().find(|c| c.id == chat).unwrap();
    let next = next_turn(&state.runtime, session);
    assert!(matches!(next.basis, Basis::Tree(_)));
    let reasons: Vec<_> = next
        .scored
        .iter()
        .map(|(b, _)| next.reason(*b, &Edits::default()))
        .collect();
    assert!(matches!(reasons.last(), Some(Reason::OverBudget(_))));
    let root = Block { start: 0, level: 4 };
    assert_eq!(next.reason(root, &Edits::default()), Reason::PastBudget);
    // No view: both fall back to the recent view by bytes.
    let mut state = state;
    state.runtime.compaction.views.clear();
    agree(&state, &chat);
    let session = state.chats.iter().find(|c| c.id == chat).unwrap();
    assert!(matches!(
        next_turn(&state.runtime, session).reason(root, &Edits::default()),
        Reason::NotUsed {
            fallback: Fallback::NoView
        }
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn operator_pins_and_drops_override_the_budget_reason() {
    let (state, chat, dir) = published(600);
    let session = state.chats.iter().find(|c| c.id == chat).unwrap();
    let next = next_turn(&state.runtime, session);
    let newest = Block { start: 31, level: 0 };
    let old = Block { start: 3, level: 0 };
    let edits = Edits {
        pins: vec![3],
        drops: vec![crate::compaction::surgery::Redaction {
            id: 1,
            start: 31,
            end: 32,
            created_unix: 0,
            restored_unix: None,
        }],
        ..Default::default()
    };
    assert!(matches!(next.reason(newest, &Edits::default()), Reason::Within(_)));
    assert_eq!(next.reason(newest, &edits), Reason::Dropped);
    assert_eq!(next.reason(old, &edits), Reason::Pinned);
    assert!(Reason::Pinned.in_context() && !Reason::Dropped.in_context());
    // Entry 30 is within; 31 is dropped; pin 3 is outside the range.
    assert_eq!(next.verbatim_in(30, 32, &edits), 1);
    assert_eq!(next.verbatim_in(0, 32, &edits), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn status_lists_each_node_with_its_reason_and_compression() {
    let (state, chat, dir) = published(600);
    let value = status(&state.runtime, &state.chats, &chat);
    assert_eq!(value["next_turn"]["basis"], "tree");
    assert_eq!(value["next_turn"]["budget_bytes"], 600);
    assert!(value["next_turn"]["used_bytes"].as_u64().unwrap() <= 600);
    let nodes = value["nodes"].as_array().unwrap();
    assert!(!nodes.is_empty());
    for node in nodes {
        let reason = node["next_turn"]["reason"].as_str().unwrap();
        assert!(["within", "over_budget", "past_budget"].contains(&reason), "{node}");
        if reason != "past_budget" {
            assert!(node["next_turn"]["rank"].is_u64());
            assert!(node["next_turn"]["cost_bytes"].is_u64());
            assert!(node["next_turn"]["newer_bytes"].is_u64());
        }
        assert!(node["compression"]["ratio"].as_f64().unwrap() > 1.0);
        assert!(node["compression"]["bits_per_char"].as_f64().unwrap() > 0.0);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compression_measures_ratio_and_character_entropy() {
    let padded = Compression::of(400, &"a".repeat(100));
    assert_eq!(padded.ratio, 4.0);
    assert_eq!(padded.bits_per_char, 0.0);
    let dense = Compression::of(400, "ab");
    assert_eq!(dense.bits_per_char, 1.0);
    assert_eq!(Compression::of(10, "").ratio, 10.0);
    assert_eq!(
        serde_json::to_value(Compression::of(1000, "abc")).unwrap(),
        serde_json::json!({"ratio": 333.33, "bits_per_char": 1.58})
    );
}
