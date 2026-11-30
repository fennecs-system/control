//! Advisory coupling report (see CONTRIBUTING.md). Never fails: exit status is 0.
//!
//! `coupling [TREE]` prints `metric count  what` for TREE (default: this checkout).
//! `coupling BASE HEAD` prints only the metrics that changed between BASE and
//! HEAD, then a one-line summary. BASE is a source tree or a file holding an
//! earlier report; HEAD is a source tree.
mod scan;

use std::path::Path;

/// Counts from a tree, or from a saved report (`metric count ...` lines).
fn load(path: &Path) -> Vec<(String, usize)> {
    if path.is_dir() {
        return scan::counts(path)
            .into_iter()
            .map(|(name, count)| (name.to_string(), count))
            .collect();
    }
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.to_string(), fields.next()?.parse().ok()?))
        })
        .collect()
}

fn delta(base: &[(String, usize)], head: &[(String, usize)]) -> Vec<String> {
    let changed = head
        .iter()
        .filter_map(|(name, after)| {
            let before = base
                .iter()
                .find(|(base_name, _)| base_name == name)
                .map(|(_, count)| *count)?;
            (before != *after).then_some((name, before, *after))
        })
        .collect::<Vec<_>>();
    let rose = changed.iter().filter(|(_, before, after)| after > before).count();
    let lines = changed.iter().map(|(name, before, after)| {
        let sign = if after > before { "+" } else { "-" };
        format!(
            "coupling: {name} {before} -> {after} ({sign}{})",
            after.abs_diff(*before)
        )
    });
    let summary = if changed.is_empty() {
        format!("coupling: no change in {} metrics", head.len())
    } else {
        format!(
            "coupling: {rose} rose, {} fell, {} unchanged (advisory)",
            changed.len() - rose,
            head.len() - changed.len()
        )
    };
    lines.chain(std::iter::once(summary)).collect()
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let here = env!("CARGO_MANIFEST_DIR").to_string();
    match args.as_slice() {
        [base, head] => delta(&load(Path::new(base)), &load(Path::new(head)))
            .iter()
            .for_each(|line| println!("{line}")),
        [] | [_] => {
            let tree = args.first().unwrap_or(&here);
            scan::counts(Path::new(tree))
                .iter()
                .zip(scan::METRICS.iter())
                .for_each(|((name, count), metric)| println!("{name:<24}{count:>6}  {}", metric.what));
        }
        _ => eprintln!("usage: coupling [TREE] | coupling BASE HEAD"),
    }
}
