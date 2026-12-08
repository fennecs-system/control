use super::*;

#[test]
fn frames_are_sandboxed_without_a_referrer() {
    let attributes = frame_attributes("control-w-preview");
    assert_eq!(attributes[0], ("sandbox", "allow-scripts allow-forms".to_owned()));
    assert_eq!(attributes[1], ("referrerpolicy", "no-referrer".to_owned()));
    assert!(attributes.iter().all(|(name, _)| *name != "src"));
}

#[test]
fn only_a_listed_preview_origin_reaches_a_frame() {
    let listed = |address: &str| {
        serde_json::from_value::<Listing>(
            serde_json::json!({"endpoints":[{"id":"p","port":3000,"state":{"status":"running","address":address}}]}),
        )
    };
    assert!(listed("http://p.localhost:41234/").is_ok());
    for other in [
        "http://127.0.0.1:8080/",
        "http://localhost:8080/dm/c-1",
        "https://example.com/",
        "javascript:alert(1)",
    ] {
        assert!(listed(other).is_err(), "{other}");
    }
}
