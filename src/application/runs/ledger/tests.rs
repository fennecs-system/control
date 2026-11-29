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
    let settled = runs.shelf.settled();
    let edges = [
        0,
        1,
        CHUNK - 1,
        CHUNK,
        CHUNK + 1,
        2 * CHUNK + 3,
        SEGMENT - 1,
        SEGMENT,
        SEGMENT + 1,
        settled.saturating_sub(1),
        settled,
        settled + 1,
        settled + CHUNK,
        model.len().saturating_sub(1),
        model.len(),
    ];
    for start in edges {
        let wanted = named(model).get(start).cloned();
        let is = |run: &Run| Some(run.id().as_str()) == wanted.as_deref();
        assert_eq!(runs.iter().position(is), wanted.as_ref().map(|_| start));
        assert_eq!(runs.iter().rposition(is), wanted.as_ref().map(|_| start));
        assert_eq!(
            runs.iter().find(|run| is(run)).map(|run| run.id().as_str().to_owned()),
            wanted
        );
        assert_eq!(runs.iter().any(is), wanted.is_some());
        assert_eq!(runs.iter().all(|run| !is(run)), wanted.is_none());
        let mut rest = runs.iter();
        if rest.any(is) {
            assert_eq!(
                rest.len(),
                model.len() - start - 1,
                "a search leaves the iterator after its find"
            );
        }
        assert_eq!(
            runs.iter().nth(start).map(|run| run.id().as_str().to_owned()),
            named(model).get(start).cloned()
        );
        assert_eq!(runs.iter().skip(start).len(), model.len().saturating_sub(start));
        for end in [start, start + 1, start + CHUNK, settled + 1, model.len()] {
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
    // A hash two ids share is indexed once; lookups still find both.
    assert!(runs.index.len() <= runs.indexed);
    let shelf = &runs.shelf;
    assert!(
        shelf.segments.iter().all(|segment| segment.len() == SEGMENT),
        "segments are full"
    );
    assert_eq!(
        shelf.chunks.len(),
        (runs.len() - settled).div_ceil(CHUNK),
        "no empty chunk"
    );
    assert!(
        shelf.chunks.iter().rev().skip(1).all(|chunk| chunk.len() == CHUNK),
        "chunks are full but the last"
    );
    assert!(
        runs.len() - settled < KEEP + SEGMENT,
        "no more than a segment beyond KEEP stays recent"
    );
}

#[test]
fn generational_runs_read_and_reshape_as_the_list_they_replaced() {
    let mut runs = Runs::default();
    let mut model = Vec::new();
    let total = KEEP + 2 * SEGMENT + 5;
    for index in 0..total {
        runs.push(numbered(index));
        model.push(index);
        if index % 499 == 0 || index < 2 * CHUNK + 2 || (KEEP + SEGMENT - 2..KEEP + SEGMENT + 2).contains(&index) {
            reads_as(&runs, &model);
        }
    }
    assert_eq!(
        runs.shelf.segments.len(),
        2,
        "runs past the newest KEEP settled into segments"
    );
    reads_as(&runs, &model);
    // Into the chunks, to the segment boundary, into a segment, and almost all.
    for len in [
        total - 3,
        2 * SEGMENT + CHUNK + 1,
        2 * SEGMENT,
        SEGMENT + 7,
        CHUNK - 1,
        3,
    ] {
        runs.truncate(len);
        model.truncate(len);
        reads_as(&runs, &model);
        runs.extend((10_000..10_000 + CHUNK + 2).map(numbered));
        model.extend(10_000..10_000 + CHUNK + 2);
        reads_as(&runs, &model);
        runs.truncate(len);
        model.truncate(len);
    }
    let loaded: Runs = (0..total).map(numbered).collect();
    reads_as(&loaded, &(0..total).collect::<Vec<_>>());
    let mut popping = loaded;
    let mut model: Vec<usize> = (0..total).collect();
    for _ in 0..KEEP + 3 {
        popping.pop();
        model.pop();
    }
    reads_as(&popping, &model);
    while runs.pop().is_some() {}
    reads_as(&runs, &[]);
}

#[test]
fn a_rollback_at_a_chunk_boundary_reuses_the_chunk_it_emptied() {
    let mut runs: Runs = (0..16 * CHUNK).map(numbered).collect();
    let mut model: Vec<usize> = (0..16 * CHUNK).collect();
    runs.push(numbered(10_000));
    let opened = Arc::as_ptr(runs.shelf.chunks.last().unwrap());
    runs.truncate(16 * CHUNK);
    reads_as(&runs, &model);
    runs.push(numbered(10_001));
    assert_eq!(
        Arc::as_ptr(runs.shelf.chunks.last().unwrap()),
        opened,
        "truncate kept it"
    );
    runs.pop();
    reads_as(&runs, &model);
    runs.push(numbered(10_002));
    assert_eq!(Arc::as_ptr(runs.shelf.chunks.last().unwrap()), opened, "pop kept it");
    model.push(10_002);
    reads_as(&runs, &model);
    // A copy never holds the spare, and a chunk a copy shares is never one.
    let copy = runs.clone();
    runs.pop();
    model.pop();
    assert!(runs.shelf.spare.is_none() && copy.shelf.spare.is_none());
    reads_as(&runs, &model);
    reads_as(&copy, &(0..16 * CHUNK).chain([10_002]).collect::<Vec<_>>());
    runs.push(numbered(10_003));
    runs.truncate(16 * CHUNK);
    assert!(runs.clone().shelf.spare.is_none());
    runs.push(numbered(10_004));
    model.push(10_004);
    reads_as(&runs, &model);
    reads_as(&copy, &(0..16 * CHUNK).chain([10_002]).collect::<Vec<_>>());
}

#[test]
fn a_copy_shares_every_block_and_an_edit_copies_only_the_block_it_touches() {
    let total = KEEP + 2 * SEGMENT + 5;
    let mut runs: Runs = (0..total).map(numbered).collect();
    let copy = runs.clone();
    let shared = |runs: &Runs, copy: &Runs| {
        fn same<T: ?Sized>(a: &[Arc<T>], b: &[Arc<T>]) -> Vec<bool> {
            a.iter().zip(b).map(|(a, b)| Arc::ptr_eq(a, b)).collect()
        }
        (
            same(&runs.shelf.segments, &copy.shelf.segments),
            same(&runs.shelf.chunks, &copy.shelf.chunks),
        )
    };
    let (segments, chunks) = shared(&runs, &copy);
    assert!(segments.iter().chain(&chunks).all(|&same| same));
    assert!(
        Arc::ptr_eq(&runs.index.settled, &copy.index.settled),
        "the settled index is shared too"
    );
    let recent = 2 * SEGMENT + 3 * CHUNK + 1;
    runs[10].room_wake_used = true;
    let picked = format!("run-{recent}");
    runs.edit_where(|run| run.id().as_str() == picked)
        .for_each(|run| run.room_wake_used = true);
    let (segments, chunks) = shared(&runs, &copy);
    assert_eq!(
        segments,
        [false, true],
        "only the segment holding an edited run was copied"
    );
    let copied: Vec<usize> = chunks
        .iter()
        .enumerate()
        .filter(|(_, same)| !**same)
        .map(|(chunk, _)| chunk)
        .collect();
    assert_eq!(copied, [3], "only the chunk holding an edited run was copied");
    assert!(
        !copy[10].room_wake_used && !copy[recent].room_wake_used,
        "the copy is unaffected"
    );
    assert!(runs[10].room_wake_used && runs[recent].room_wake_used);
    // Settling moves chunks a copy still holds by copying them.
    runs.extend((10_000..10_000 + SEGMENT).map(numbered));
    assert_eq!(runs.shelf.segments.len(), 3);
    reads_as(&copy, &(0..total).collect::<Vec<_>>());
    let mut model: Vec<usize> = (0..total).collect();
    model.extend(10_000..10_000 + SEGMENT);
    reads_as(&runs, &model);
}
