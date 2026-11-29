use super::*;

const RESULTS: &str = include_str!("../tests/fixtures/results.html");
const EMPTY: &str = include_str!("../tests/fixtures/empty.html");
const CHALLENGE: &str = include_str!("../tests/fixtures/challenge.html");
const MALFORMED: &str = include_str!("../tests/fixtures/malformed.html");

fn urls(hits: &[Hit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.url.as_str()).collect()
}

#[test]
fn result_page_parses_into_distinct_web_results() {
    let hits = parse(RESULTS, Count::DEFAULT, Clip::DEFAULT).unwrap();
    assert_eq!(
        urls(&hits),
        [
            "https://www.rust-lang.org/",
            "https://doc.rust-lang.org/book/",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        ]
    );
    assert_eq!(hits[0].title, "Rust Programming Language");
    assert_eq!(
        hits[0].snippet,
        "A language empowering everyone to build reliable and efficient software."
    );
    assert_eq!(hits[1].title, "The Rust Programming Language & book");
    assert_eq!(hits[2].snippet, "");
}

#[test]
fn count_and_clip_bound_the_results() {
    let one = Count::try_from(1).unwrap();
    let clip = Clip {
        title: Chars(4),
        snippet: Chars(10),
    };
    let hits = parse(RESULTS, one, clip).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Rust");
    assert_eq!(hits[0].snippet, "A language");
}

#[test]
fn a_page_that_says_no_results_is_an_empty_answer() {
    assert_eq!(parse(EMPTY, Count::DEFAULT, Clip::DEFAULT), Ok(Vec::new()));
}

#[test]
fn challenges_and_malformed_pages_are_unrecognized() {
    assert_eq!(parse(CHALLENGE, Count::DEFAULT, Clip::DEFAULT), Err(Unrecognized));
    assert_eq!(parse(MALFORMED, Count::DEFAULT, Clip::DEFAULT), Err(Unrecognized));
    assert_eq!(parse("", Count::DEFAULT, Clip::DEFAULT), Err(Unrecognized));
}

#[test]
fn result_urls_are_plain_web_addresses() {
    let unwrapped = ResultUrl::from_href("//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fb%3D1");
    assert_eq!(unwrapped.unwrap().as_str(), "https://example.com/a?b=1");
    assert!(ResultUrl::from_href("https://user:password@example.com").is_none());
    assert!(ResultUrl::from_href("javascript:bad()").is_none());
    assert!(ResultUrl::from_href("file:///etc/passwd").is_none());
    assert!(ResultUrl::from_href("//duckduckgo.com/l/?no_target=1").is_none());
    let long = format!("https://example.com/{}", "a".repeat(2000));
    assert!(ResultUrl::from_href(&long).is_none());
}

#[test]
fn queries_and_counts_are_checked_once() {
    assert_eq!(Query::try_from("  rust  ").unwrap().as_str(), "rust");
    assert_eq!(Query::try_from("   "), Err(Invalid));
    assert!(Query::try_from("é".repeat(QUERY_CHARS).as_str()).is_ok());
    assert_eq!(Query::try_from("é".repeat(QUERY_CHARS + 1).as_str()), Err(Invalid));
    assert_eq!(Count::try_from(0), Err(Invalid));
    assert_eq!(Count::try_from(10).map(Count::get), Ok(10));
    assert_eq!(Count::try_from(11), Err(Invalid));
    assert_eq!(Count::try_from(300), Err(Invalid));
}

#[test]
fn default_clip_keeps_results_short_for_small_models() {
    let page = format!(
        "<div class='result'><a class='result__a' href='https://example.com/'>{}</a>\
         <a class='result__snippet'>{}</a></div>",
        "t".repeat(500),
        "s ".repeat(1000)
    );
    let hits = parse(&page, Count::DEFAULT, Clip::DEFAULT).unwrap();
    assert_eq!(hits[0].title.chars().count(), 120);
    assert_eq!(hits[0].snippet.chars().count(), 300);
}
