use super::*;
use crate::{Clip, parse};

const RESULTS: &str = include_str!("../../tests/fixtures/results.html");

fn query(text: &str) -> Query {
    Query::try_from(text).unwrap()
}
fn count(n: usize) -> Count {
    Count::try_from(n).unwrap()
}
fn hits(n: usize) -> Vec<Hit> {
    parse(RESULTS, count(n), Clip::DEFAULT).unwrap()
}
fn cache(entries: usize) -> Cache {
    Cache::new(CacheSettings {
        ttl: Millis(1_000),
        entries,
    })
}

#[test]
fn defaults_keep_answers_for_minutes() {
    assert_eq!(
        CacheSettings::default(),
        CacheSettings {
            ttl: Millis(300_000),
            entries: 256
        }
    );
}

#[test]
fn a_repeated_query_is_answered_from_the_cache_regardless_of_case_and_spacing() {
    let mut cache = cache(4);
    cache.put(&query("Rust  language"), count(2), hits(2), Millis(0));
    assert_eq!(cache.get(&query("rust language"), count(2), Millis(10)), Some(hits(2)));
    assert_eq!(
        cache.get(&query("RUST\tlanguage "), count(1), Millis(10)),
        Some(hits(1))
    );
    assert_eq!(cache.get(&query("rust"), count(1), Millis(10)), None);
}

#[test]
fn an_answer_covers_larger_requests_only_when_it_was_exhaustive() {
    let mut cache = cache(4);
    cache.put(&query("short"), count(2), hits(2), Millis(0));
    assert_eq!(cache.get(&query("short"), count(5), Millis(0)), None);
    // Three results for a request of ten: there are no more to fetch.
    cache.put(&query("all"), count(10), hits(10), Millis(0));
    assert_eq!(cache.get(&query("all"), count(10), Millis(0)).map(|h| h.len()), Some(3));
    cache.put(&query("none"), count(1), Vec::new(), Millis(0));
    assert_eq!(cache.get(&query("none"), count(10), Millis(0)), Some(Vec::new()));
}

#[test]
fn answers_expire() {
    let mut cache = cache(4);
    cache.put(&query("rust"), count(1), hits(1), Millis(0));
    assert!(cache.get(&query("rust"), count(1), Millis(999)).is_some());
    assert!(cache.get(&query("rust"), count(1), Millis(1_000)).is_none());
    // Expired entries are dropped when the next answer is kept.
    cache.put(&query("other"), count(1), hits(1), Millis(1_000));
    assert_eq!(cache.entries.len(), 1);
}

#[test]
fn the_cache_is_bounded_and_drops_the_oldest() {
    let mut cache = cache(2);
    ["a", "b", "c"]
        .iter()
        .for_each(|text| cache.put(&query(text), count(1), hits(1), Millis(0)));
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.get(&query("a"), count(1), Millis(0)).is_none());
    assert!(cache.get(&query("c"), count(1), Millis(0)).is_some());
    // A newer answer to the same query replaces the older one.
    cache.put(&query("c"), count(3), hits(3), Millis(1));
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.get(&query("c"), count(3), Millis(1)).map(|h| h.len()), Some(3));
    let mut none = self::cache(0);
    none.put(&query("a"), count(1), hits(1), Millis(0));
    assert!(none.entries.is_empty());
}
