//! Read-only progress for setup started by the macOS launcher.
use crate::server::routes::Response;
use control_http::Policy;

pub(crate) fn http(method: &str, path: &str) -> Option<Response> {
    if method != "GET" || path != "/desktop-setup" {
        return None;
    }
    let status = crate::config::state("desktop-setup-status")
        .ok()
        .and_then(|path| control_config::read_regular(&path, 64, true).ok());
    let (message, refresh) = match status.as_deref() {
        Some(b"building\n") => (
            "<p role='status'>Control is getting its worker images ready in Docker. The first build can take a while. This page will open Providers when setup is complete.</p>",
            "Refresh: 3\r\n",
        ),
        Some(b"failed\n") => (
            "<p role='alert'>Worker setup failed. Check that Docker is running, then reopen Control to retry. The error is in <code>launcher.log</code> in the preview node’s state directory.</p>",
            "",
        ),
        _ => {
            return Some(Response::built(
                "303 See Other",
                "text/plain",
                b"",
                "Location: /?view=providers\r\n",
                Policy::Restricted,
            ));
        }
    };
    let page = crate::pages::shell("providers", &format!("<h2>Set Up Control</h2>{message}"));
    Some(Response::built(
        "200 OK",
        "text/html; charset=utf-8",
        page.as_bytes(),
        refresh,
        Policy::Restricted,
    ))
}
