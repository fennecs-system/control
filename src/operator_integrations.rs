//! Authenticated operator operations shared by HTTP MCP, stdio, CLI, TUI and
//! forms. Workers retain their attempt-scoped Google broker and never receive
//! vault management. Secret values use a private body or a private source file,
//! never an MCP argument/result.
use serde_json::{Value, json};
use std::io;

pub(crate) fn definitions() -> Vec<Value> {
    let mut definitions = vec![
        json!({"name":"control_google", "description":"Google Docs/Sheets setup on this Control node. Inspect status, save client_id, connect (returns a browser authorization URL), unlock the vault, or disconnect. Secret entry is private: follow secrets_url or use control_secrets with a private source file. Never put secret values in chat.",
            "inputSchema":{"type":"object","properties":{"action":{"enum":["status","client","connect","unlock","disconnect"]},"client_id":{"type":"string"}},"required":["action"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true}}),
        json!({"name":"control_secrets", "description":"Manage the same node vault as control secrets and /secrets. list returns metadata only. add reads a private, owner-only local source file; never send its contents as arguments. init/recover/rekey use local paths. With no args, returns the private entry page. google-refresh-token is written only by Google sign-in.",
            "inputSchema":{"type":"object","properties":{"args":{"type":"array","items":{"type":"string"}},"source":{"type":"string","description":"Owner-only local file containing the value for add; never the value itself."}},"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":false}}),
        json!({"name":"control_github_create_pr", "description":"Open a pull request (or idempotently return an existing open PR for the same head and base branch) in an authorized GitHub repository using its vault-backed token.",
            "inputSchema":{"type":"object","properties":{"head":{"type":"string","minLength":1,"maxLength":256},"title":{"type":"string","minLength":1,"maxLength":256},"body":{"type":"string","maxLength":65536},"base":{"type":"string","minLength":1,"maxLength":256},"draft":{"type":"boolean","default":false},"repository":{"type":"string","maxLength":201}},"required":["head","title"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":true}}),
        json!({"name":"control_github_merge_pr", "description":"Squash-merge (or merge/rebase) an open, non-draft PR in an authorized GitHub repository using its vault-backed token. Requires exact 40-character expected_head_sha and allow_merge enabled at /github or via control github configure/add-repo.",
            "inputSchema":{"type":"object","properties":{"pull_request":{"type":"integer","minimum":1,"maximum":u32::MAX},"expected_head_sha":{"type":"string","pattern":"^[0-9a-fA-F]{40}$"},"method":{"type":"string","enum":["squash","merge","rebase"],"default":"squash"},"repository":{"type":"string","maxLength":201}},"required":["pull_request","expected_head_sha"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true}}),
        json!({"name":"control_github_workflow_dispatch", "description":"Dispatch a GitHub Actions workflow on an authorized GitHub repository using its vault-backed token (POST /actions/workflows/{workflow}/dispatches, expecting HTTP 204). Requires allow_dispatch enabled at /github or via control github configure/add-repo.",
            "inputSchema":{"type":"object","properties":{"workflow":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._-]+$"},"ref":{"type":"string","minLength":1,"maxLength":256},"repository":{"type":"string","maxLength":201},"inputs":{"type":"object","maxProperties":10,"additionalProperties":{"type":"string","maxLength":1024}}},"required":["workflow"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true}}),
        crate::vault_gate::operator_definition(),
    ];
    definitions.extend(crate::google_tools::definitions().into_iter().map(|mut tool| {
        tool["inputSchema"]["properties"]["chat_id"] = json!({"type":"string","description":"Existing Control chat whose document grants apply. Missing access requests operator approval."});
        tool["inputSchema"]["required"].as_array_mut().unwrap().push(json!("chat_id"));
        tool
    }));
    definitions
}

pub(crate) fn known(name: &str) -> bool {
    matches!(
        name,
        "control_google"
            | "control_secrets"
            | "control_vault_request_unlock"
            | "control_github_create_pr"
            | "control_github_merge_pr"
            | "control_github_workflow_dispatch"
            | "control_google_doc"
            | "control_google_sheet"
    )
}

pub(crate) fn call(shared: &crate::store::Store, name: &str, arguments: &Value) -> Value {
    match execute(shared, name, arguments) {
        Ok(value) => control_mcp::data(&value),
        Err(error) => control_mcp::failure(&error.to_string()),
    }
}

fn execute(shared: &crate::store::Store, name: &str, arguments: &Value) -> io::Result<Value> {
    let (google, secrets) = (shared.integrations().google(), shared.integrations().secrets());
    match name {
        "control_google" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                action: String,
                client_id: Option<String>,
            }
            let input: Input = serde_json::from_value(arguments.clone())
                .map_err(|_| io::Error::other("Expected action and optional client_id; never a secret value."))?;
            let now = control_google::UnixSeconds(crate::config::unix_seconds());
            match input.action.as_str() {
                "status" => Ok(google.status(secrets, now)),
                "client" => {
                    let client = control_google::ClientId::try_from(input.client_id.as_deref().unwrap_or(""))
                        .map_err(io::Error::other)?;
                    crate::google_connect::save_client_id(&client)?;
                    Ok(json!({"saved":true}))
                }
                "connect" => Ok(
                    json!({"authorization_url":google.connect(secrets, now)?, "message":"Open this URL in your browser to approve Google access. The callback completes the same connection used by every interface."}),
                ),
                "unlock" => {
                    google.unlock(secrets)?;
                    Ok(google.status(secrets, control_google::UnixSeconds(crate::config::unix_seconds())))
                }
                "disconnect" => {
                    google.disconnect(secrets)?;
                    Ok(json!({"connected":false}))
                }
                _ => Err(io::Error::other("Use status, client, connect, unlock or disconnect.")),
            }
        }
        "control_secrets" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                #[serde(default)]
                args: Vec<String>,
                source: Option<String>,
            }
            let input: Input = serde_json::from_value(arguments.clone()).map_err(|_| {
                io::Error::other("Expected args and optional private source path; never a secret value.")
            })?;
            if input.args.is_empty() {
                return Ok(json!({"entry_url":format!("{}/secrets", crate::config::server_url())}));
            }
            let mut bytes = zeroize::Zeroizing::new(Vec::new());
            if input.args.first().is_some_and(|arg| arg == "add") {
                let path = input.source.ok_or_else(|| {
                    io::Error::other("Use a private source file for MCP, or enter the value privately at /secrets.")
                })?;
                bytes = private_source(std::path::Path::new(&path))?;
            } else if input.source.is_some() {
                return Err(io::Error::other("source is only used by add."));
            }
            let message = crate::secrets_cli::operator(&input.args, &bytes)?;
            Ok(json!({"message":message}))
        }
        "control_github_create_pr" => {
            let input: crate::github::operations::OpenPrInput =
                serde_json::from_value(arguments.clone()).map_err(|_| {
                    io::Error::other("Expected head, title, and optional body, base, draft, and repository.")
                })?;
            crate::github::operations::operator_open_pr(secrets, input)
        }
        "control_github_merge_pr" => {
            let input: crate::github::operations::MergeInput =
                serde_json::from_value(arguments.clone()).map_err(|_| {
                    io::Error::other(
                        "Expected pull_request, expected_head_sha, optional method (squash|merge|rebase) and optional repository.",
                    )
                })?;
            crate::github::operations::operator_merge(secrets, input)
        }
        "control_github_workflow_dispatch" => {
            let input: crate::github::operations::WorkflowDispatchInput = serde_json::from_value(arguments.clone())
                .map_err(|_| {
                    io::Error::other(
                        "Expected workflow, optional ref, optional repository and optional string inputs map.",
                    )
                })?;
            crate::github::operations::operator_dispatch_workflow(secrets, input)
        }
        "control_vault_request_unlock" => crate::vault_gate::request_operator(shared, arguments),
        "control_google_doc" | "control_google_sheet" => document(shared, name, arguments),
        _ => Err(io::Error::other("Unknown integration tool.")),
    }
}

fn private_source(path: &std::path::Path) -> io::Result<zeroize::Zeroizing<Vec<u8>>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let fail = |_| io::Error::other("Cannot read a private owner-only regular source file (maximum 64 KiB).");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(fail)?;
    let metadata = file.metadata().map_err(fail)?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::getuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > control_secrets::VALUE_LIMIT as u64
    {
        return Err(fail(io::Error::other("unsafe source")));
    }
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(control_secrets::VALUE_LIMIT + 1));
    file.take(control_secrets::VALUE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() > control_secrets::VALUE_LIMIT {
        return Err(fail(io::Error::other("source too large")));
    }
    Ok(bytes)
}

fn document(shared: &crate::store::Store, name: &str, arguments: &Value) -> io::Result<Value> {
    let chat = arguments["chat_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("chat_id is required; document grants belong to a Control chat."))?;
    let mut input = arguments.clone();
    input
        .as_object_mut()
        .ok_or_else(|| io::Error::other("Expected an object."))?
        .remove("chat_id");
    let plan = shared
        .read(|state| {
            if !state.chats.iter().any(|c| c.id == chat) {
                return Err("Unknown Control chat.".to_owned());
            }
            crate::google_tools::plan(&state.grants, chat, name, &input)
        })
        .map_err(|_| io::Error::other("Control state is unavailable."))?
        .map_err(io::Error::other)?;
    if !shared.integrations().google().connected() {
        return Err(io::Error::other(
            "Google is not connected. Use control_google status or open Integrations → Google to finish setup.",
        ));
    }
    let answer = crate::google_tools::execute_plan(shared, plan);
    if answer["isError"] == true {
        return Err(io::Error::other(
            answer["content"][0]["text"]
                .as_str()
                .unwrap_or("Google operation failed."),
        ));
    }
    Ok(answer["structuredContent"]["data"].clone())
}

/// The web form uses exactly the same chat grants and operations as MCP.
pub(crate) fn http(
    shared: &crate::store::Store,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
) -> Option<crate::server::routes::Response> {
    if target == "/google/documents" && method == "GET" {
        let (chats, dms) = shared
            .read(|state| {
                (
                    state
                        .chats
                        .iter()
                        .map(|chat| {
                            (
                                chat.id.clone(),
                                crate::callsigns::name_or_id(&state.chats, &chat.id).into_owned(),
                            )
                        })
                        .collect::<Vec<_>>(),
                    crate::navigation::SidebarDms::of(state, ""),
                )
            })
            .ok()?;
        let page = crate::pages::google_documents_with(&chats, sidebar, &dms);
        return Some(crate::server::routes::Response::built(
            "200 OK",
            "text/html; charset=utf-8",
            page.as_bytes(),
            "",
            control_http::Policy::Restricted,
        ));
    }
    if target != "/google/document" {
        return None;
    }
    if method != "POST" {
        return Some(crate::server::routes::Response::built(
            "405 Method Not Allowed",
            "text/plain",
            b"Method not allowed",
            "",
            control_http::Policy::Restricted,
        ));
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let field = |name| fields.get(name).map(String::as_str).unwrap_or("");
    let name = if field("kind") == "sheet" {
        "control_google_sheet"
    } else {
        "control_google_doc"
    };
    let mut args = json!({"chat_id":field("chat_id"), "action":field("action")});
    let result = if name == "control_google_doc" {
        if field("action") == "create" {
            args["title"] = json!(field("title"));
        } else {
            args["document"] = json!(field("document"));
        }
        if field("action") != "read" {
            args["text"] = json!(field("text"));
        }
        if field("action") == "replace" {
            args["find"] = json!(field("find"));
        }
        execute(shared, name, &args)
    } else {
        args["spreadsheet"] = json!(field("document"));
        args["range"] = json!(field("range"));
        if field("action") != "read" {
            args["rows"] = json!(
                field("rows")
                    .lines()
                    .map(|row| row.split('\t').collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            );
        }
        execute(shared, name, &args)
    };
    let dms = shared
        .read(|state| crate::navigation::SidebarDms::of(state, ""))
        .unwrap_or_else(|_| crate::navigation::SidebarDms::empty());
    Some(document_result(result, sidebar, &dms))
}

fn document_result(
    result: io::Result<Value>,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> crate::server::routes::Response {
    let text = match result {
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_default(),
        Err(error) => error.to_string(),
    };
    let page = crate::pages::shell_with_dms(
        "integrations-google-docs",
        &format!(
            "<p><a href='/google/documents'>← Google documents</a></p><h2>Google operation</h2><pre>{}</pre>",
            crate::pages::escape(&text)
        ),
        sidebar,
        dms,
    );
    crate::server::routes::Response::built(
        "200 OK",
        "text/html; charset=utf-8",
        page.as_bytes(),
        "",
        control_http::Policy::Restricted,
    )
}

#[cfg(test)]
mod tests;
