use super::*;
#[test]
fn windows_are_bounded_and_stale_cursors_return_to_latest() {
    assert_eq!(window(0, None, None), 0..0);
    assert_eq!(window(25, None, None), 0..10);
    assert_eq!(window(25, Some(9), None), 10..20);
    assert_eq!(window(25, Some(19), None), 20..25);
    assert_eq!(window(25, None, Some(20)), 10..20);
    assert_eq!(window(25, Some(usize::MAX), None), 0..10);
    assert_eq!(window(25, Some(24), None), 0..10);
    assert_eq!(window(25, None, Some(0)), 0..10);
    assert_eq!(following(0, None, 10), 0..0);
    assert_eq!(following(25, None, 10), 0..10);
    assert_eq!(following(25, Some(9), 10), 10..20);
    assert_eq!(following(25, Some(19), 10), 20..25);
    assert_eq!(following(25, Some(24), 10), 25..25, "past the end is empty");
    assert_eq!(following(25, Some(usize::MAX), 10), 25..25);
    let html = controls("/bots/history?expand=1", Some("r &x"), None);
    assert!(html.contains("expand=1&amp;newer=r+%26x"));
}
