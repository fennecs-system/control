//! The edge with a scripted fetcher: no test reaches the network.
use super::*;
use control_search::{Rate, Searches, Slots};
use std::cell::Cell;

const PAGE: &str = include_str!("../../../crates/search/tests/fixtures/results.html");

fn searcher(per_attempt: u32, burst: u32) -> Searcher {
    Searcher::new(Settings {
        per_attempt: Searches(per_attempt),
        node: Rate {
            burst: Searches(burst),
            refill: Millis(3_600_000),
        },
        in_flight: Slots(1),
        attempts_kept: 16,
    })
}

#[test]
fn an_admitted_search_answers_with_results_and_quota() {
    let searcher = searcher(3, 10);
    let run = Attempt("run-1".into());
    let value = searcher
        .search(Some(&run), &json!({"query":"rust language","limit":2}), |query| {
            assert_eq!(query.as_str(), "rust language");
            Ok(PAGE.into())
        })
        .unwrap();
    assert_eq!(value["provider"], "DuckDuckGo");
    assert_eq!(value["best_effort"], true);
    assert_eq!(value["results"].as_array().unwrap().len(), 2);
    assert_eq!(value["results"][0]["url"], "https://www.rust-lang.org/");
    assert_eq!(value["quota"], json!({"attempt_left": 2, "node_left": 9}));
}

#[test]
fn an_over_limit_search_makes_no_network_call() {
    let searcher = searcher(1, 10);
    let run = Attempt("run-1".into());
    let calls = Cell::new(0);
    let fetch = |_: &Query| {
        calls.set(calls.get() + 1);
        Ok(PAGE.to_owned())
    };
    let args = json!({"query":"rust"});
    searcher.search(Some(&run), &args, fetch).unwrap();
    let refused = searcher.search(Some(&run), &args, fetch).unwrap_err().to_string();
    assert!(refused.contains("0 remain"), "{refused}");
    assert_eq!(calls.get(), 1);
    // The node's rate refuses the same way, before any request.
    let node = self::searcher(10, 0);
    let refused = node.search(None, &args, fetch).unwrap_err().to_string();
    assert!(refused.contains("Retry in"), "{refused}");
    assert_eq!(calls.get(), 1);
}

#[test]
fn searches_in_flight_are_bounded_without_waiting() {
    let searcher = searcher(10, 10);
    let args = json!({"query":"rust"});
    // While one search is in flight, the next is refused at once.
    let nested = searcher
        .search(None, &args, |_| {
            let inner = searcher.search(None, &args, |_| unreachable!("no slot is free"));
            Err(inner.unwrap_err())
        })
        .unwrap_err()
        .to_string();
    assert!(nested.contains("already in flight"), "{nested}");
    // The slot came back although the search failed.
    assert!(searcher.search(None, &args, |_| Ok(PAGE.into())).is_ok());
}

#[test]
fn a_failed_search_says_it_was_best_effort() {
    let searcher = searcher(10, 10);
    let args = json!({"query":"rust"});
    let challenged = searcher
        .search(None, &args, |_| Ok("<form id='challenge-form'></form>".into()))
        .unwrap_err()
        .to_string();
    assert!(challenged.contains("best-effort DuckDuckGo"), "{challenged}");
    assert!(challenged.contains("control_web_fetch"), "{challenged}");
    let offline = searcher
        .search(None, &args, |_| Err(io::Error::other("Search provider unavailable")))
        .unwrap_err()
        .to_string();
    assert!(offline.contains("Search provider unavailable"), "{offline}");
}

#[test]
fn invalid_arguments_are_refused_before_any_charge() {
    let searcher = searcher(1, 1);
    let run = Attempt("run-1".into());
    let never = |_: &Query| -> io::Result<String> { unreachable!("invalid input is not sent") };
    for args in [
        json!({}),
        json!({"query":""}),
        json!({"query":"rust","limit":0}),
        json!({"query":"rust","limit":11}),
        json!({"query":"rust","url":"http://localhost"}),
    ] {
        assert!(searcher.search(Some(&run), &args, never).is_err(), "{args}");
    }
    assert!(
        searcher
            .search(Some(&run), &json!({"query":"rust"}), |_| Ok(PAGE.into()))
            .is_ok()
    );
}
