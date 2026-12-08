use super::*;

#[test]
fn searching_services_ranks_persistent_service_first_ahead_of_dms() {
    let entries = matched_entries(&["services".into()], None);
    assert!(!entries.is_empty());
    assert_eq!(entries[0].name, "service.persistent");
    assert_eq!(entries[0].href, Some("/tools/services"));

    let singular = matched_entries(&["service".into()], None);
    assert_eq!(singular[0].name, "service.persistent");

    let html = render("services", &["services".into()], &LensFilter::Any);
    let services_pos = html
        .find("href='/tools/services'")
        .expect("Persistent service card should be rendered");
    if let Some(dms_pos) = html.find("href='/dms'") {
        assert!(
            services_pos < dms_pos,
            "Persistent service must rank ahead of DMs: {html}"
        );
    }
}

#[test]
fn fuzzy_typo_search_still_finds_services() {
    for typo in ["servces", "servcie", "servcies"] {
        let entries = matched_entries(&[typo.into()], None);
        assert!(
            !entries.is_empty(),
            "expected fuzzy search for {typo:?} to return results"
        );
        assert_eq!(
            entries[0].name,
            "service.persistent",
            "expected {typo:?} to rank service.persistent first, got {:?}",
            entries.iter().map(|e| e.name).collect::<Vec<_>>()
        );
    }
}

#[test]
fn clear_button_renders_only_when_query_is_non_empty() {
    let empty = render("", &[], &LensFilter::Any);
    assert!(empty.contains("<input type='search' name='q'"));
    assert!(!empty.contains("tool-search-clear"));

    let spaces = render("   ", &[], &LensFilter::Any);
    assert!(!spaces.contains("tool-search-clear"));

    let queried = render("services", &["services".into()], &LensFilter::Any);
    assert!(queried.contains("<a class='tool-search-clear' href='/?view=tools'"));

    let lens_only = render(
        "lens:engineering",
        &[],
        &LensFilter::Tools(BTreeSet::from(["service.persistent".into()])),
    );
    assert!(lens_only.contains("<a class='tool-search-clear' href='/?view=tools'"));

    let unknown_lens = render("lens:nope", &[], &LensFilter::Unknown);
    assert!(unknown_lens.contains("<a class='tool-search-clear' href='/?view=tools'"));
}

#[test]
fn default_browse_puts_dedicated_tool_pages_first() {
    let entries = matched_entries(&[], None);
    let first_without_href = entries
        .iter()
        .position(|entry| entry.href.is_none())
        .expect("catalogue includes headless tools");
    assert!(first_without_href > 0);
    assert!(entries[..first_without_href].iter().all(|entry| entry.href.is_some()));
    assert!(entries[first_without_href..].iter().all(|entry| entry.href.is_none()));
}

#[test]
fn lens_filter_combines_with_ranked_search() {
    let allowed = BTreeSet::from([
        "chats.manage".to_owned(),
        "service.persistent".to_owned(),
        "service.ports".to_owned(),
        "rust.run".to_owned(),
    ]);
    let entries = matched_entries(&["services".into()], Some(&allowed));
    assert_eq!(entries[0].name, "service.persistent");
    assert!(!entries.iter().any(|e| e.name == "rust.run"));

    let html = render(
        "lens:custom services",
        &["services".into()],
        &LensFilter::Tools(allowed),
    );
    let services_pos = html.find("href='/tools/services'").unwrap();
    let ports_pos = html.find("href='/tools/ports'").unwrap();
    assert!(services_pos < ports_pos);
    assert!(!html.contains("href='/tools/rust'"));
}
