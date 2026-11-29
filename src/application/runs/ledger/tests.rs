use super::*;
use crate::identity::{Action, Actor};

#[test]
fn a_shared_hash_costs_a_scan_never_an_answer() {
    let run = |id: &str| {
        crate::application::runs::Submission {
            objective: id.into(),
            kind: control_context::agent_policy::RunKind::Task,
            source: "test".into(),
            actor: Actor::LocalOperator,
            action: Action::Task,
        }
        .into_run(id, 1, Default::default())
    };
    let mut runs: Runs = ["a", "b"].into_iter().map(run).collect();
    // Pretend "b" and "c" share "a"'s hash: their lookups land on "a".
    runs.index.insert(key("b"), 0);
    runs.push(run("c"));
    runs.index.insert(key("c"), 0);
    assert_eq!(["a", "b", "c"].map(|id| runs.position(id)), [Some(0), Some(1), Some(2)]);
    assert_eq!(key("run-1"), key("run-1"));
    assert_ne!(key("run-1"), key("run-2"));
}

#[test]
fn the_indexed_prefix_and_the_scanned_tail_agree_through_rollbacks() {
    let run = |index: usize| {
        crate::application::runs::Submission {
            objective: "work".into(),
            kind: control_context::agent_policy::RunKind::Task,
            source: "test".into(),
            actor: Actor::LocalOperator,
            action: Action::Task,
        }
        .into_run(format!("run-{index}"), 1, Default::default())
    };
    let mut runs = Runs::default();
    let expect = |runs: &Runs, len: usize| {
        for index in 0..40 {
            let found = runs.position(&format!("run-{index}"));
            assert_eq!(found, (index < len).then_some(index), "run-{index} with {len} runs");
        }
        assert!(runs.indexed <= runs.len() && runs.len() - runs.indexed <= TAIL);
        assert_eq!(runs.index.len(), runs.indexed);
    };
    for index in 0..30 {
        runs.push(run(index));
        expect(&runs, index + 1);
    }
    runs.truncate(26);
    expect(&runs, 26);
    runs.truncate(5);
    expect(&runs, 5);
    runs.pop();
    expect(&runs, 4);
    runs.extend((4..20).map(run));
    expect(&runs, 20);
    while runs.pop().is_some() {}
    expect(&runs, 0);
}

fn numbered(index: usize) -> Run {
    crate::application::runs::Submission {
        objective: "work".into(),
        kind: control_context::agent_policy::RunKind::Task,
        source: "test".into(),
        actor: Actor::LocalOperator,
        action: Action::Task,
    }
    .into_run(format!("run-{index}"), 1, Default::default())
}
/// Reads every way a caller can and compares with the list `model`.
fn reads_as(runs: &Runs, model: &[usize]) {
    let ids = |runs: Iter<'_>| runs.map(|run| run.id().as_str().to_owned()).collect::<Vec<_>>();
    let named = |model: &[usize]| model.iter().map(|index| format!("run-{index}")).collect::<Vec<_>>();
    assert_eq!(runs.len(), model.len());
    assert_eq!(ids(runs.iter()), named(model));
    assert_eq!(
        runs.iter().rev().map(|run| run.id().as_str()).collect::<Vec<_>>(),
        named(model).iter().rev().map(String::as_str).collect::<Vec<_>>()
    );
    let edges = [
        0,
        1,
        CHUNK - 1,
        CHUNK,
        CHUNK + 1,
        2 * CHUNK + 3,
        model.len().saturating_sub(1),
        model.len(),
    ];
    for start in edges {
        assert_eq!(
            runs.iter().nth(start).map(|run| run.id().as_str().to_owned()),
            named(model).get(start).cloned()
        );
        assert_eq!(runs.iter().skip(start).len(), model.len().saturating_sub(start));
        for end in [start, start + 1, start + CHUNK, model.len()] {
            assert_eq!(
                runs.range(start..end).map(ids),
                named(model).get(start..end).map(<[String]>::to_vec),
                "{start}..{end} of {}",
                model.len()
            );
        }
    }
    for (position, index) in model.iter().enumerate() {
        assert_eq!(runs[position].id().as_str(), format!("run-{index}"));
        assert_eq!(runs.position(&format!("run-{index}")), Some(position));
    }
    assert_eq!(runs.position("run-missing"), None);
    assert!(runs.indexed <= runs.len() && runs.len() - runs.indexed <= TAIL);
    assert_eq!(runs.index.len(), runs.indexed);
    assert_eq!(runs.chunks.len(), runs.len().div_ceil(CHUNK), "no empty chunk");
}

#[test]
fn chunked_runs_read_and_reshape_as_the_list_they_replaced() {
    let mut runs = Runs::default();
    let mut model = Vec::new();
    for index in 0..RECENT + 3 * CHUNK + 5 {
        runs.push(numbered(index));
        model.push(index);
        if index % 37 == 0 || index < 2 * CHUNK + 2 {
            reads_as(&runs, &model);
        }
    }
    reads_as(&runs, &model);
    for len in [RECENT + 2 * CHUNK, RECENT + CHUNK + 3, CHUNK, CHUNK - 1, 3] {
        runs.truncate(len);
        model.truncate(len);
        reads_as(&runs, &model);
        runs.extend((1000..1000 + CHUNK + 2).map(numbered));
        model.extend(1000..1000 + CHUNK + 2);
        reads_as(&runs, &model);
        runs.truncate(len);
        model.truncate(len);
    }
    while runs.pop().is_some() {
        model.pop();
    }
    reads_as(&runs, &model);
}

#[test]
fn a_copy_shares_every_chunk_and_an_edit_copies_only_the_chunk_it_touches() {
    let mut runs: Runs = (0..RECENT + 3 * CHUNK).map(numbered).collect();
    let copy = runs.clone();
    let shared = |runs: &Runs, copy: &Runs| {
        runs.chunks
            .iter()
            .zip(&copy.chunks)
            .map(|(a, b)| Arc::ptr_eq(a, b))
            .collect::<Vec<_>>()
    };
    assert!(shared(&runs, &copy).iter().all(|&same| same));
    assert!(
        Arc::ptr_eq(&runs.index.settled, &copy.index.settled),
        "the settled index is shared too"
    );
    runs[CHUNK + 1].room_wake_used = true;
    let picked = format!("run-{}", 3 * CHUNK);
    runs.edit_where(|run| run.id().as_str() == picked)
        .for_each(|run| run.room_wake_used = true);
    let copied: Vec<usize> = shared(&runs, &copy)
        .iter()
        .enumerate()
        .filter(|(_, same)| !**same)
        .map(|(chunk, _)| chunk)
        .collect();
    assert_eq!(copied, [1, 3], "only the chunks holding an edited run were copied");
    assert!(
        !copy[CHUNK + 1].room_wake_used && !copy[3 * CHUNK].room_wake_used,
        "the copy is unaffected"
    );
    assert!(runs[CHUNK + 1].room_wake_used && runs[3 * CHUNK].room_wake_used);
    runs.truncate(CHUNK + 2);
    runs.push(numbered(9999));
    reads_as(&copy, &(0..RECENT + 3 * CHUNK).collect::<Vec<_>>());
    let mut model: Vec<usize> = (0..CHUNK + 2).collect();
    model.push(9999);
    reads_as(&runs, &model);
}
