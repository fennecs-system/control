use super::*;
use crate::runtime::RunStatus;

#[test]
#[ignore = "release startup checkpoint timing fixture; use fresh scratch config/state directories, no models"]
fn profile_checkpoint_load() {
    use std::{hint::black_box, time::Instant};
    assert!(std::env::var_os("CONTROL_STATE_DIR").is_some());
    assert!(std::env::var_os("CONTROL_CONFIG_DIR").is_some());
    let directory = crate::config::state_directory().unwrap();
    fs::create_dir_all(&directory).unwrap();
    assert!(!directory.join("state.json").exists(), "use a fresh scratch directory");
    save(&mut State::initial()).unwrap();
    // Each load is a process start: the saving process (this one) has let go of
    // its exclusively locked state.log. Since saves append to that log, a load
    // while this process still holds it waits and fails as "open elsewhere".
    let restart = || drop(published().lock().unwrap().remove(&directory));
    restart();
    black_box(load().unwrap());
    let bytes = fs::metadata(directory.join("state.json")).unwrap().len();
    let mut samples = Vec::new();
    for round in 0..51 {
        restart();
        let start = Instant::now();
        black_box(load().unwrap());
        if round != 0 {
            samples.push(start.elapsed().as_nanos());
        }
    }
    samples.sort_unstable();
    println!(
        "{}",
        serde_json::json!({"case":"checkpoint_load", "state_bytes":bytes,
        "median_ns":(samples[24]+samples[25])/2, "min_ns":samples[0], "p95_ns":samples[46]})
    );
}

/// One tool call's state change in a busy swarm: room posts and agent
/// messages, watch deliveries, tool receipts on running turns, new turns and
/// finished turns, in a fixed 7:5:4:2:2 mix over six active chats.
fn swarm_step(state: &mut State, step: usize, chats: &[usize], active: &mut Vec<usize>) {
    let filler = |n: usize| format!("step {step} ").repeat(n / 8 + 1);
    match step % 20 {
        0..=6 => {
            let chat = &mut state.chats[chats[step % chats.len()]];
            chat.messages.push(crate::chat::Message {
                speaker: Default::default(),
                text: filler(400),
                run_id: None,
                reply: String::new(),
            });
            chat.revision += 1;
        }
        7..=11 if !state.watches.is_empty() => {
            let count = state.watches.len();
            let watch = &mut state.watches[step % count];
            (watch.seen, watch.lines, watch.line_seq) = (watch.seen + 1, watch.lines + 1, watch.line_seq + 1);
        }
        16..=17 => {
            state.runtime.enqueue(filler(300), RunKind::Task, "benchmark");
            let index = state.runtime.runs.len() - 1;
            state.runtime.runs[index].status = RunStatus::Running;
            state.runtime.runs[index]
                .attempts
                .push(crate::usage::Attempt::default());
            active.push(index);
        }
        18..=19 if active.len() > 6 => {
            let run = &mut state.runtime.runs[active.remove(0)];
            run.status = RunStatus::Completed;
            *run.result = filler(800);
        }
        _ => {
            let run = &mut state.runtime.runs[active[step % active.len()]];
            run.attempts
                .last_mut()
                .expect("benchmark runs have an attempt")
                .activity
                .push(crate::usage::Activity {
                    id: format!("tool-{step}"),
                    kind: "tool".into(),
                    text: filler(120),
                    output: filler(600),
                    status: "completed".into(),
                });
        }
    }
}
fn quantiles(values: &mut [u128]) -> serde_json::Value {
    values.sort_unstable();
    let at = |q: usize| values[(values.len() - 1) * q / 100];
    serde_json::json!({"p50_us": at(50) / 1000, "p99_us": at(99) / 1000, "max_us": values[values.len() - 1] / 1000})
}

/// A simulated swarm hour on a real-size state, whole-state rewrite ("before")
/// against the patch log ("after"), then cold loads and crash recovery.
#[test]
#[ignore = "release benchmark: CONTROL_PROFILE_STATE=<copy of a state.json>, CONTROL_PROFILE_DIR=<scratch dir on the measured filesystem>; optional CONTROL_PROFILE_SAVES (2000/hour) and CONTROL_PROFILE_MODE=before|after; no models"]
fn profile_swarm_hour() {
    use std::{hint::black_box, time::Instant};
    let source = std::env::var("CONTROL_PROFILE_STATE").expect("a copy of a state.json");
    let root = PathBuf::from(std::env::var("CONTROL_PROFILE_DIR").expect("a scratch directory"));
    let saves: usize = std::env::var("CONTROL_PROFILE_SAVES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let modes =
        std::env::var("CONTROL_PROFILE_MODE").map_or(vec!["before".to_owned(), "after".to_owned()], |mode| vec![mode]);
    let data = fs::read(source).unwrap();
    let start = Instant::now();
    let initial: State = serde_json::from_slice(&data).unwrap();
    println!(
        "{}",
        serde_json::json!({"case": "monolithic_parse", "state_bytes": data.len(), "ms": start.elapsed().as_secs_f64() * 1e3})
    );
    // Whole-document encodings (`to_vec`, `encode_with_ranges`), then what a
    // save does: the tree of parts on a state just read (`encode_cold`, as at
    // the first save after a start) and on one saved before and unchanged
    // since (`encode_cached`, every later save), and its diff.
    let (mut plain, mut ranged, mut cold, mut cached, mut compared, mut indexed) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let archive = Part::default();
    let base = encode(&initial, &archive).unwrap();
    let joined = base.bytes().into_owned();
    let fresh = |f: &dyn Fn()| crate::history::persisting(f);
    for _ in 0..21 {
        let start = Instant::now();
        fresh(&|| drop(black_box(serde_json::to_vec(&initial).unwrap())));
        plain.push(start.elapsed().as_nanos());
        let start = Instant::now();
        fresh(&|| drop(black_box(snapshot::encode(&initial).unwrap())));
        ranged.push(start.elapsed().as_nanos());
        let read: State = serde_json::from_slice(&data).unwrap();
        let start = Instant::now();
        black_box(encode(black_box(&read), &archive).unwrap());
        cold.push(start.elapsed().as_nanos());
        drop(read);
        let start = Instant::now();
        let encoded = black_box(encode(black_box(&initial), &archive).unwrap());
        cached.push(start.elapsed().as_nanos());
        let start = Instant::now();
        black_box(snapshot::index(joined.clone()).unwrap());
        indexed.push(start.elapsed().as_nanos());
        let start = Instant::now();
        black_box(edits(&base, &encoded));
        compared.push(start.elapsed().as_nanos());
    }
    println!(
        "{}",
        serde_json::json!({"case": "encode_stages", "to_vec": quantiles(&mut plain), "encode_with_ranges": quantiles(&mut ranged), "encode_cold": quantiles(&mut cold), "encode_cached": quantiles(&mut cached), "index_bytes": quantiles(&mut indexed), "diff_unchanged": quantiles(&mut compared)})
    );
    let mut by_size: Vec<usize> = (0..initial.chats.len()).collect();
    by_size.sort_by_key(|&i| std::cmp::Reverse(initial.chats[i].messages.len()));
    let chats = &by_size[..6.min(by_size.len())];
    for mode in modes {
        let directory = root.join(&mode);
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let mut state: State = serde_json::from_slice(&data).unwrap();
        let mut active = Vec::new();
        for i in 0..6 {
            swarm_step(&mut state, 16 + i * 20, chats, &mut active);
        }
        let encode = |state: &State| encode(state, &archived(&directory)).unwrap();
        persist(&directory, encode(&state), true).unwrap();
        let blocks = || -> std::collections::HashMap<PathBuf, u64> {
            fs::read_dir(directory.join("history/runs"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| (e.path(), e.metadata().map_or(0, |m| m.len())))
                .collect()
        };
        if mode != "before" {
            // The first save fills the run cache, the second moves finished runs to blocks.
            let start = Instant::now();
            checkpoint_in(&directory, &mut state).unwrap();
            checkpoint_in(&directory, &mut state).unwrap();
            let archived_runs = state.runtime.runs.iter().filter(|run| run.archived()).count();
            println!(
                "{}",
                serde_json::json!({"case": "archive_migration", "ms": start.elapsed().as_secs_f64() * 1e3, "archived_runs": archived_runs, "hot_runs": state.runtime.runs.len() - archived_runs,
                "block_bytes": blocks().values().sum::<u64>(), "blocks": blocks().len(), "snapshot_bytes": fs::metadata(directory.join("state.json")).unwrap().len()})
            );
            persist(&directory, encode(&state), true).unwrap();
        }
        let (mut written, mut latencies, mut compactions) = (0u64, Vec::new(), 0);
        let log_length = || fs::metadata(directory.join(LOG)).map_or(0, |m| m.len());
        for step in 0..saves {
            swarm_step(&mut state, step, chats, &mut active);
            let before = log_length();
            let known = blocks();
            let start = Instant::now();
            if mode == "before" {
                // The old path: a fresh serialization (no cached runs) and a full rewrite.
                let bytes = crate::history::persisting(|| serde_json::to_vec(black_box(&state))).unwrap();
                write_checkpoint(&directory, &bytes).unwrap();
                written += bytes.len() as u64;
            } else {
                checkpoint_in(&directory, black_box(&mut state)).unwrap();
            }
            latencies.push(start.elapsed().as_nanos());
            if mode != "before" {
                written += blocks()
                    .iter()
                    .filter(|(path, _)| !known.contains_key(*path))
                    .map(|(_, size)| size)
                    .sum::<u64>();
                let after = log_length();
                if after >= before {
                    written += after - before;
                } else {
                    compactions += 1;
                    written += fs::metadata(directory.join("state.json")).unwrap().len() + after;
                }
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "case": "swarm_hour", "mode": mode, "saves": saves, "final_state_bytes": crate::history::persisting(|| serde_json::to_vec(&state)).unwrap().len(),
                "bytes_written": written, "bytes_per_save": written / saves as u64, "compactions": compactions, "save": quantiles(&mut latencies),
            })
        );
        if mode == "before" {
            continue;
        }
        // Cold load of the node as the hour left it: snapshot plus log replay.
        let expected = crate::history::persisting(|| serde_json::to_value(&state)).unwrap();
        let reload = || {
            published().lock().unwrap().remove(&directory);
            let start = Instant::now();
            let (loaded, recovered) = recover(&directory, read_checkpoint(&directory).unwrap().unwrap()).unwrap();
            let adopted = adopt(&directory, recovered.unwrap());
            (loaded, adopted, start.elapsed().as_secs_f64() * 1e3)
        };
        let lines = fs::read(directory.join(LOG))
            .unwrap()
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        let (loaded, adopted, ms) = reload();
        assert!(!adopted && crate::history::persisting(|| serde_json::to_value(&loaded).unwrap()) == expected);
        println!(
            "{}",
            serde_json::json!({"case": "cold_load_replay", "log_lines": lines, "log_bytes": log_length(), "ms": ms})
        );
        // A clean restart (after shutdown compaction) adopts without writing.
        persist(&directory, encode(&state), true).unwrap();
        let (_, adopted, ms) = reload();
        assert!(adopted);
        println!("{}", serde_json::json!({"case": "cold_load_clean", "ms": ms}));
        // A crash mid-append: the torn line is dropped, earlier saves survive.
        swarm_step(&mut state, 0, chats, &mut active);
        persist(&directory, encode(&state), false).unwrap();
        let expected = crate::history::persisting(|| serde_json::to_value(&state)).unwrap();
        let mut log = fs::OpenOptions::new().append(true).open(directory.join(LOG)).unwrap();
        std::io::Write::write_all(&mut log, br#"[["a",["chats",0,"messages"],0,0,[{"text":"torn"#).unwrap();
        let (loaded, _, ms) = reload();
        assert_eq!(
            crate::history::persisting(|| serde_json::to_value(&loaded).unwrap()),
            expected
        );
        println!("{}", serde_json::json!({"case": "crash_recovery_torn_tail", "ms": ms}));
        published().lock().unwrap().remove(&directory);
    }
}

/// What a save costs under the end-to-end write mix (a room post, an agent
/// note and a gene edit per round) on the seeded history fixture: the whole
/// state encoded and diffed (as before parts) against the save path's tree
/// of parts, which must give the same patch; then, per top-level field, bytes,
/// a fresh encode and diff, and how often the field changed.
#[test]
#[ignore = "release benchmark: CONTROL_PROFILE_DIR=<scratch dir>; optional CONTROL_PROFILE_SAVES (default 3000); no models"]
fn profile_encode_by_field() {
    use std::{hint::black_box, time::Instant};
    let root = PathBuf::from(std::env::var("CONTROL_PROFILE_DIR").expect("a scratch directory"));
    let saves: usize = std::env::var("CONTROL_PROFILE_SAVES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let directory = root.join("by-field");
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    let mut state = crate::performance::history_fixture(1000, 20_000);
    for run in state.runtime.runs.iter_mut() {
        run.emitted = Some(run.status.clone());
    }
    // As after a server start: finished runs leave for archive blocks.
    persist(&directory, encode(&state, &archived(&directory)).unwrap(), true).unwrap();
    checkpoint_in(&directory, &mut state).unwrap();
    checkpoint_in(&directory, &mut state).unwrap();
    macro_rules! fields {
        ($($field:ident),*) => {
            fn parts(state: &State) -> Vec<(&'static str, snapshot::Encoded)> {
                crate::history::persisting(|| vec![$((stringify!($field), snapshot::encode(&state.$field).unwrap())),*])
            }
            fn part(state: &State, index: usize) -> snapshot::Encoded {
                let mut i = 0;
                $(
                    if i == index {
                        return crate::history::persisting(|| snapshot::encode(&state.$field).unwrap());
                    }
                    i += 1;
                )*
                let _ = i;
                unreachable!()
            }
        };
    }
    fields!(
        ports,
        web_grants,
        services,
        github_publications,
        previews,
        chats,
        discord_seen,
        runtime,
        collective,
        bots,
        watches,
        scores,
        observations,
        agent_messages,
        documents,
        lens_library,
        personas,
        packages,
        auto_decisions
    );
    let mut previous = parts(&state);
    let n = previous.len();
    let (mut encode_ns, mut diff_ns, mut changed) = (vec![0u128; n], vec![0u128; n], vec![0usize; n]);
    // The whole state encoded and diffed on every save (before parts), and
    // the save path: the tree of parts and its diff.
    let flat = |state: &State| {
        let archive = archived(&directory);
        crate::history::persisting(|| {
            snapshot::encode(&archive::Saved {
                archive: &archive,
                state,
            })
        })
        .unwrap()
    };
    let mut base = flat(&state);
    let mut tree = encode(&state, &archived(&directory)).unwrap();
    let (mut whole_encode, mut whole_diff, mut tree_encode, mut tree_diff) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let start_bytes = base.bytes().len();
    for step in 0..saves {
        let f: HashMap<String, String> = [
            ("channel", "research".to_owned()),
            ("message", format!("perf write {step}")),
            ("objective", format!("perf write {step}")),
            ("provider", "Self-hosted".to_owned()),
            ("id", format!("perf-{}", step / 3)),
            ("name", format!("Perf {}", step / 3)),
            ("instructions", "Written by the write mix".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        match step % 3 {
            0 => drop(state.collective.post_room(&f["channel"], &f["message"])),
            1 => state
                .documents
                .push(crate::knowledge::Document::scratchpad(format!("{} · Self-hosted", f["objective"])).into()),
            _ if state.lens_library.definitions.len() < 128 => {
                state.lens_library.definitions.push(crate::lens_library::draft(&f))
            }
            _ => drop(state.collective.post_room(&f["channel"], &f["message"])),
        }
        let start = Instant::now();
        let next = black_box(encode(&state, &archived(&directory)).unwrap());
        tree_encode.push(start.elapsed().as_nanos());
        let start = Instant::now();
        let edits = black_box(edits(&tree, &next));
        tree_diff.push(start.elapsed().as_nanos());
        tree = next;
        let start = Instant::now();
        let encoded = black_box(flat(&state));
        whole_encode.push(start.elapsed().as_nanos());
        let start = Instant::now();
        assert_eq!(black_box(snapshot::diff(&base, &encoded)), edits);
        whole_diff.push(start.elapsed().as_nanos());
        base = encoded;
        for (i, (_, old)) in previous.iter_mut().enumerate() {
            let start = Instant::now();
            let new = black_box(part(&state, i));
            encode_ns[i] += start.elapsed().as_nanos();
            let start = Instant::now();
            let patch = black_box(snapshot::diff(old, &new));
            diff_ns[i] += start.elapsed().as_nanos();
            changed[i] += usize::from(patch.is_some());
            *old = new;
        }
    }
    println!(
        "{}",
        serde_json::json!({"case": "encode_by_field", "saves": saves, "state_bytes_start": start_bytes, "state_bytes_end": base.bytes().len(),
            "whole_encode": quantiles(&mut whole_encode), "whole_diff": quantiles(&mut whole_diff),
            "parts_encode": quantiles(&mut tree_encode), "parts_diff": quantiles(&mut tree_diff)})
    );
    println!("field\tbytes_end\tencode_us_per_save\tdiff_us_per_save\tchanged_saves");
    for (i, (name, encoded)) in previous.iter().enumerate() {
        println!(
            "{name}\t{}\t{:.1}\t{:.1}\t{}",
            encoded.bytes().len(),
            encode_ns[i] as f64 / saves as f64 / 1e3,
            diff_ns[i] as f64 / saves as f64 / 1e3,
            changed[i]
        );
    }
}
