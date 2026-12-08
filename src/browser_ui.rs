use crate::server::routes::Response;
use std::{
    fs,
    io::{self, Read},
};

fn valid_name(name: &str) -> bool {
    name.strip_prefix("capture-")
        .and_then(|s| s.strip_suffix(".png"))
        .is_some_and(|s| !s.is_empty() && s.len() <= 30 && s.bytes().all(|c| c.is_ascii_digit()))
}
fn artifact(name: &str) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    if !valid_name(name) {
        return Err(io::Error::other("Invalid capture"));
    }
    let dir = crate::config::state("browser").map_err(io::Error::other)?;
    if fs::symlink_metadata(&dir)?.file_type().is_symlink() {
        return Err(io::Error::other("Invalid directory"));
    }
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(dir.join(name))?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("Invalid artifact"));
    }
    let mut bytes = Vec::new();
    file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 8 * 1024 * 1024 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(io::Error::other("Invalid PNG"));
    }
    Ok(bytes)
}
pub(crate) fn http(
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !path.starts_with("/tools/browser") {
        return None;
    }
    if method == "GET" {
        if let Some(name) = path.strip_prefix("/tools/browser/artifacts/") {
            return Some(match artifact(name) {
                Ok(bytes) => Response::built("200 OK", "image/png", &bytes, "", control_http::Policy::Page),
                Err(_) => Response::built(
                    "404 Not Found",
                    "text/plain",
                    b"Capture not found.",
                    "",
                    control_http::Policy::Page,
                ),
            });
        }
        if path == "/tools/browser" {
            let query = crate::fields(query);
            let capture = query.get("capture").map(String::as_str).filter(|s| valid_name(s));
            let content = control_web::browser::capture_page(capture);
            let page = crate::shell_with_dms("browser", &content, sidebar, &dms());
            return Some(Response::built(
                "200 OK",
                "text/html; charset=utf-8",
                page.as_bytes(),
                "",
                control_http::Policy::Page,
            ));
        }
    }
    if path == "/tools/browser/capture" && method == "POST" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let result = (|| -> io::Result<_> {
            let root = fs::canonicalize(".")?;
            let input = crate::mcp_stdio::source(&root, fields.get("input").map(String::as_str).unwrap_or(""))?;
            let dimension = |key: &str| {
                fields
                    .get(key)
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or_else(|| io::Error::other("Expected viewport dimensions"))
            };
            crate::mcp_stdio::render_preview(&input, dimension("width")?, dimension("height")?)
        })();
        return Some(match result {
            Ok(capture) => {
                let name = capture.path.file_name().unwrap().to_string_lossy();
                Response::built(
                    "303 See Other",
                    "text/plain",
                    b"",
                    &format!("Location: /tools/browser?capture={name}\r\n"),
                    control_http::Policy::Page,
                )
            }
            Err(_) => Response::built(
                "400 Bad Request",
                "text/plain",
                b"Capture failed. Select an HTML file inside the Control workspace; check the pinned image, container engine, viewport, and artifact quota.",
                "",
                control_http::Policy::Page,
            ),
        });
    }
    Some(Response::built(
        "404 Not Found",
        "text/plain",
        b"Not found.",
        "",
        control_http::Policy::Page,
    ))
}

#[cfg(test)]
mod tests;
