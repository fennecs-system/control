use super::*;

fn record<'a>(title: &'a str, body: &'a str, unix: u64) -> Record<'a> {
    Record {
        kind: SourceKind::Chat,
        id: "id",
        scope: "scope",
        title,
        body,
        unix,
    }
}

#[test]
fn and_matching_spans_fields_and_ignores_case() {
    let records = [record("ALPHA", "beta", 1), record("alpha", "unrelated", 2)];
    let hits = search(&records, &Query::parse("Alpha BETA").unwrap(), 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].index, 0);
}

#[test]
fn title_weight_and_verbatim_phrase_bonus() {
    let records = [
        record("", "alpha beta", 1),
        record("alpha beta", "", 1),
        record("beta alpha", "", 1),
    ];
    let hits = search(&records, &Query::parse("alpha beta").unwrap(), 10);
    assert_eq!(hits.iter().map(|hit| hit.index).collect::<Vec<_>>(), [1, 0, 2]);
    assert_eq!(hits[0].score, 40);
    assert_eq!(hits[1].score, 22);
    assert_eq!(hits[2].score, 20);
    let query = Query::parse("alpha  beta").unwrap();
    assert_eq!(search(&records, &query, 10)[0].score, 20);
}

#[test]
fn filters_and_inclusive_time_bounds() {
    let mut records = [record("term", "", 10); 6];
    records[1].kind = SourceKind::Room;
    records[2].scope = "other";
    records[3].unix = 9;
    records[4].unix = 21;
    records[5].unix = 20;
    let query = Query::parse("term")
        .unwrap()
        .kind(SourceKind::Chat)
        .scope("scope")
        .since(10)
        .until(20);
    let hits = search(&records, &query, 10);
    assert_eq!(hits.iter().map(|hit| hit.index).collect::<Vec<_>>(), [5, 0]);
    assert!(search(&records, &query.since(21), 10).is_empty());
}

#[test]
fn snippets_preserve_unicode_and_map_lowercase_expansions() {
    let body = format!("{}İ{}NEEDLE{}", "界".repeat(260), "é".repeat(100), "🦀".repeat(300));
    let records = [record("", &body, 1)];
    let hits = search(&records, &Query::parse("needle").unwrap(), 1);
    assert!(hits[0].snippet.contains("NEEDLE"));
    assert_eq!(hits[0].snippet.chars().count(), 240);
    assert!(hits[0].snippet.starts_with('é'));
    let title = format!("{}İSTANBUL", "界".repeat(300));
    let hits = search(&[record(&title, "", 1)], &Query::parse("İstanbul").unwrap(), 1);
    assert!(hits[0].snippet.ends_with("İSTANBUL"));
    assert!(hits[0].snippet.chars().count() <= 240);
}

#[test]
fn recency_then_index_and_limit_caps() {
    let records = [record("term", "", 1), record("term", "", 3), record("term", "", 3)];
    let query = Query::parse("term").unwrap();
    assert_eq!(
        search(&records, &query, 10)
            .iter()
            .map(|hit| hit.index)
            .collect::<Vec<_>>(),
        [1, 2, 0]
    );
    assert_eq!(search(&records, &query, 0).len(), 1);
    assert_eq!(search(&[record("term", "", 1); 60], &query, usize::MAX).len(), 50);
}

#[test]
fn query_validation_and_normalization() {
    for text in ["", " \n\t", &"a ".repeat(13), &"a".repeat(201)] {
        assert!(Query::parse(text).is_err());
    }
    assert!(Query::parse(&"界".repeat(200)).is_ok());
    assert!(Query::parse(&"a ".repeat(12)).is_ok());
    let query = Query::parse("  HELLO World  ").unwrap();
    assert_eq!(query.terms, ["hello", "world"]);
    assert_eq!(query.phrase.as_deref(), Some("hello world"));
    assert!(Query::parse("one").unwrap().phrase.is_none());
    assert!(search(&[record("term", "", 1)], &Query::default(), 1).is_empty());
}

#[test]
fn source_kind_round_trips_and_hit_serializes() {
    for kind in [
        SourceKind::Chat,
        SourceKind::Room,
        SourceKind::Claim,
        SourceKind::Activity,
    ] {
        assert_eq!(SourceKind::parse(kind.as_str()), Some(kind));
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{}\"", kind.as_str()));
        assert_eq!(serde_json::from_str::<SourceKind>(&json).unwrap(), kind);
    }
    assert_eq!(SourceKind::parse("ROOM"), Some(SourceKind::Room));
    assert_eq!(SourceKind::parse("unknown"), None);
    let hits = search(&[record("term", "body", 1)], &Query::parse("term").unwrap(), 1);
    assert_eq!(hits[0].snippet, "body");
    assert_eq!(serde_json::to_value(&hits[0]).unwrap()["kind"], "chat");
}
