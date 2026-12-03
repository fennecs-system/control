//! Read-only progress for setup started by the macOS launcher.
use crate::server::routes::Response;
use control_http::Policy;

const PAGE: &str = "/desktop-setup";
const STATUS: &str = "/desktop-setup/status";
const PROVIDERS: &str = "/?view=providers";

pub(crate) fn http(method: &str, path: &str) -> Option<Response> {
    if method != "GET" {
        return None;
    }
    let (mime, asset): (&str, &[u8]) = match path {
        "/desktop-setup/style.css" => ("text/css", include_bytes!("../assets/desktop-setup.css")),
        "/desktop-setup/icon.png" => ("image/png", include_bytes!("../hosting/macos-icon.png")),
        PAGE | STATUS => return Some(setup(path)),
        _ => return None,
    };
    Some(Response::of("200 OK", mime, asset, "", Policy::Asset))
}

fn setup(path: &str) -> Response {
    let status = crate::config::state("desktop-setup-status")
        .ok()
        .and_then(|path| control_config::read_regular(&path, 64, true).ok());
    let phase = match status.as_deref() {
        Some(b"starting-docker\n") => "starting-docker",
        Some(b"building\n") => "building",
        Some(b"failed\n") => "failed",
        _ => "ready",
    };
    if path == STATUS {
        return Response::of("200 OK", "text/plain", phase.as_bytes(), "", Policy::Restricted);
    }
    if phase == "ready" {
        return Response::of(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: {PROVIDERS}\r\n"),
            Policy::Restricted,
        );
    }
    let page = include_str!("../assets/desktop-setup.html")
        .replace("{{phase}}", phase)
        .replace("{{status}}", STATUS)
        .replace("{{providers}}", PROVIDERS);
    let (page, policy) = if phase == "failed" {
        (page, Policy::Page)
    } else {
        (crate::web_assets::with_client(&page), Policy::Client)
    };
    Response::built("200 OK", "text/html; charset=utf-8", page.as_bytes(), "", policy)
}
