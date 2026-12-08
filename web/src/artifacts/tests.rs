use super::*;

#[test]
fn sizes_and_times_read_at_a_glance() {
    assert_eq!(size(0), "0 B");
    assert_eq!(size(1023), "1023 B");
    assert_eq!(size(1536), "1.5 KiB");
    assert_eq!(size(2 * 1_048_576), "2.0 MiB");
    assert_eq!(minute("2026-11-30T14:02:09.000Z"), "2026-11-30 14:02 UTC");
    assert_eq!(minute("bad"), "");
}

#[test]
fn pages_render_sandboxed_without_same_origin_or_a_referrer() {
    let attributes = frame_attributes("/dm/c/artifacts/render/s/o/index.html");
    assert_eq!(attributes[0], ("sandbox", "allow-scripts"));
    assert_eq!(attributes[1], ("referrerpolicy", "no-referrer"));
    assert!(attributes.iter().all(|(_, value)| !value.contains("allow-same-origin")));
}

#[test]
fn only_added_files_open_the_drawer_and_never_over_another() {
    assert!(!opens(None, 3, false), "a DM opened with files only shows the count");
    assert!(opens(Some(0), 2, false), "a turn's first files open it");
    assert!(opens(Some(2), 3, false));
    assert!(!opens(Some(3), 3, false), "an edit to existing files does not");
    assert!(!opens(Some(3), 1, false));
    assert!(!opens(Some(0), 2, true), "an open Requests drawer stays open");
}

#[test]
fn artifact_badge_combines_published_files_and_previews() {
    assert_eq!(drawer::badge_text(0, 0), None);
    assert_eq!(drawer::badge_text(2, 0).as_deref(), Some("2"));
    assert_eq!(drawer::badge_text(0, 1).as_deref(), Some("1"));
    assert_eq!(drawer::badge_text(2, 3).as_deref(), Some("5"));
}
