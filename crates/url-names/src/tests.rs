use super::*;

#[test]
fn dm_routes_only_accept_the_current_prefix() {
    assert_eq!(dm_route(&dm("c1")), Some("c1"));
    assert_eq!(dm_route("/dm/c1/project"), Some("c1/project"));
    assert_eq!(dm_route("/chat/c1"), None);
    assert_eq!(dm_route("/dms"), None);
}
