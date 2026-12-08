use super::*;

/// The whole response of a refused method, so a change to how the tools
/// pages respond cannot move a byte.
#[test]
fn refused_method_response_bytes_are_pinned() {
    let response = http(
        &crate::integrations::Integrations::new(),
        &crate::test_support::threads(),
        "PUT",
        "/tools/search",
        b"",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    )
    .expect("matched /tools/search");
    let mut bytes = Vec::new();
    crate::server::socket::write(&mut bytes, &response).unwrap();
    let response = String::from_utf8(bytes).unwrap();
    assert_eq!(
        response,
        "HTTP/1.1 405 Method Not Allowed\r\nContent-Type: text/plain\r\nContent-Length: 16\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\nContent-Security-Policy: default-src 'self'; script-src 'none'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'\r\n\r\nUse GET or POST."
    );
}
