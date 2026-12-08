use crate::server::routes::Response;
use crate::toolbox;
use control_web::tools::{SearchHit, ToolOutcome, render_tool_page};
use serde_json::json;

pub(crate) fn http(
    integrations: &crate::integrations::Integrations,
    spawner: &control_effect::spawn::Spawner,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (path, _) = target.split_once('?').unwrap_or((target, ""));
    if !["/tools/search", "/tools/rust"].contains(&path) {
        return None;
    }
    if !["GET", "POST"].contains(&method) {
        return Some(Response::built(
            "405 Method Not Allowed",
            "text/plain",
            b"Use GET or POST.",
            "",
            control_http::Policy::Embedded,
        ));
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let is_rust = path == "/tools/rust";
    let input = fields
        .get(if is_rust { "code" } else { "query" })
        .map(String::as_str)
        .unwrap_or(if is_rust {
            "fn main() {\n    println!(\"Hello, Control\");\n}"
        } else {
            ""
        });
    let content = if method == "POST" {
        let args = if is_rust {
            json!({"code":input})
        } else {
            json!({"query":input})
        };
        match toolbox::call(
            integrations,
            spawner,
            if is_rust {
                "control.rust.run"
            } else {
                "control.web.search"
            },
            &args,
        ) {
            Ok(value) if is_rust => render_tool_page(
                true,
                input,
                ToolOutcome::Rust {
                    status: value["status"].as_str().unwrap_or(""),
                    output: value["output"].as_str().unwrap_or(""),
                },
            ),
            Ok(value) => {
                let hits = value["results"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|r| SearchHit {
                                url: r["url"].as_str().unwrap_or(""),
                                title: r["title"].as_str().unwrap_or(""),
                                snippet: r["snippet"].as_str().unwrap_or(""),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                render_tool_page(
                    false,
                    input,
                    ToolOutcome::Search {
                        provider: value["provider"].as_str().unwrap_or(""),
                        hits,
                    },
                )
            }
            Err(error) => {
                let msg = error.to_string();
                render_tool_page(is_rust, input, ToolOutcome::Error(&msg))
            }
        }
    } else {
        render_tool_page(is_rust, input, ToolOutcome::None)
    };
    let page = crate::shell_with_dms("tool-page", &content, sidebar, &dms());
    Some(Response::built(
        "200 OK",
        "text/html; charset=utf-8",
        page.as_bytes(),
        "",
        control_http::Policy::Embedded,
    ))
}

#[cfg(test)]
mod tests;
