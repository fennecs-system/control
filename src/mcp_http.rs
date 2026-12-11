//! The operator's `/mcp` endpoint: HTTP framing around `control_mcp`. The body
//! is parsed once and routed by tool name. GitHub, package and toolbox calls
//! and the tool list run without the state lock, so network, Git and
//! compilation work never blocks other requests; read-only tools copy what
//! they answer under it and finish after (`session_http::reads`); everything
//! else runs under it.
use crate::State;
use crate::session_http::reads::{ReadTool, Viewed};
use crate::store::Store;
use control_http::Policy;
use serde_json::Value;

/// The `Mcp-Protocol-Version` header, when the client sent one.
fn protocol_version(header: &str) -> Option<&str> {
    header
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("mcp-protocol-version"))
        .map(|(_, value)| value.trim())
}
/// The response to a request for `/mcp`; `None` for any other path.
#[cfg(test)]
pub(crate) fn handle(
    shared: &Store,
    spawner: &control_effect::spawn::Spawner,
    method: &str,
    path: &str,
    header: &str,
    body: &[u8],
) -> Option<Vec<u8>> {
    let mut effects = Vec::new();
    let reply = handle_with_effects(shared, spawner, method, path, header, body, &mut effects);
    spawner.run_all(effects);
    reply
}

/// The response to a request for `/mcp`, returning any background work in `effects`.
pub(crate) fn handle_with_effects(
    shared: &Store,
    spawner: &control_effect::spawn::Spawner,
    method: &str,
    path: &str,
    header: &str,
    body: &[u8],
    effects: &mut Vec<control_effect::spawn::Start>,
) -> Option<Vec<u8>> {
    if path != "/mcp" {
        return None;
    }
    let mut stream = Vec::new();
    let request = control_mcp::parse(body);
    let version = protocol_version(header);
    if method == "POST"
        && let Some(request) = &request
        && let Some((reply, policy)) = unlocked(shared, spawner, version, request, effects)
    {
        let _ = match reply {
            Ok(reply) => control_http::respond(
                &mut stream,
                "200 OK",
                "application/json",
                reply.to_string().as_bytes(),
                "",
                policy,
            ),
            Err(message) => control_http::respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                message.as_bytes(),
                "",
                policy,
            ),
        };
        return Some(stream);
    }
    // A poisoned state still answers 503, as under the lock.
    if !shared.is_unavailable()
        && let Some(list) = request.as_ref().and_then(|request| tool_list(method, version, request))
    {
        // It shows no state, so it waits for no change to be durable.
        let _ = control_http::respond(
            &mut stream,
            "200 OK",
            "application/json",
            list.as_bytes(),
            "",
            Policy::Embedded,
        );
        return Some(stream);
    }
    if let Some(call) = request
        .as_ref()
        .and_then(|request| ReadCall::of(method, version, request))
    {
        return Some(crate::server::routes::read_reply(shared, &READ_TOOLS, call));
    }
    if method == "POST"
        && request.as_ref().is_some_and(|request| {
            request["method"] == "tools/call"
                && (request["params"]["name"] == "control_chat_model"
                    || (request["params"]["name"] == "control_chat_send"
                        && request["params"]["arguments"]["message"]
                            .as_str()
                            .is_some_and(|message| {
                                control_context::commands::tail(message.trim(), control_context::commands::Kind::Model)
                                    .is_some()
                            })))
        })
    {
        crate::providers::accounts::refresh(shared);
    }
    Some(crate::server::routes::state_reply(shared, |stream, state, stage| {
        locked(stream, state, stage, method, version, request.as_ref())
    }))
}

type Reply = Result<Value, &'static str>;
/// Tools served before the state lock, in the order their separate `/mcp`
/// intercepts used to run. `None` leaves the request to the operator MCP.
/// Each keeps its own checks: GitHub answers unacknowledged requests itself,
/// packages leave them to the operator MCP, and the toolbox refuses them.
fn unlocked(
    shared: &Store,
    spawner: &control_effect::spawn::Spawner,
    version: Option<&str>,
    request: &Value,
    effects: &mut Vec<control_effect::spawn::Start>,
) -> Option<(Reply, Policy)> {
    let call = control_mcp::call(request)?;
    let id = control_mcp::id(request);
    let acknowledged = control_mcp::is_v2(request) && !control_mcp::is_notification(request);
    Some(match call.name {
        "control_gate_decide" if acknowledged => {
            if version.is_some_and(|version| !control_mcp::supported(version)) {
                (Err("Invalid MCP request."), Policy::Embedded)
            } else {
                let body = match crate::operator_tools::gate_decide_unlocked(shared, spawner, call.arguments, effects) {
                    Ok(value) => control_mcp::data(&value),
                    Err(message) => control_mcp::failure(&message),
                };
                (Ok(control_mcp::reply(id, body)), Policy::Embedded)
            }
        }
        "control_github_write" => (Ok(crate::github::operations::mcp(shared, request)), Policy::Restricted),
        "control_github_read" => (Ok(crate::github::inspection::mcp(shared, request)), Policy::Restricted),
        "control_github_open_pr" => (Ok(crate::github::mcp_open_pr(shared, request)), Policy::Restricted),
        "control_models_default" if acknowledged && version.is_none_or(control_mcp::supported) => {
            let result = crate::inference::set_default_unlocked(shared, call.arguments)
                .map_or_else(control_mcp::failure, |value| control_mcp::data(&value));
            (Ok(control_mcp::reply(id, result)), Policy::Embedded)
        }
        "control_channel_bind" if acknowledged && version.is_none_or(control_mcp::supported) => {
            let result = crate::operator_tools::channel_bind_unlocked(shared, call.arguments)
                .map_or_else(control_mcp::failure, |value| control_mcp::data(&value));
            (Ok(control_mcp::reply(id, result)), Policy::Embedded)
        }
        "control_channel_unbind" if acknowledged && version.is_none_or(control_mcp::supported) => {
            let result = crate::operator_tools::channel_unbind(call.arguments)
                .map_or_else(control_mcp::failure, |value| control_mcp::data(&value));
            (Ok(control_mcp::reply(id, result)), Policy::Embedded)
        }
        name if crate::operator_integrations::known(name) => {
            if !acknowledged || version.is_some_and(|version| !control_mcp::supported(version)) {
                (Err("Invalid MCP request."), Policy::Restricted)
            } else {
                (
                    Ok(control_mcp::reply(
                        id,
                        crate::operator_integrations::call(shared, name, call.arguments),
                    )),
                    Policy::Restricted,
                )
            }
        }
        "control_chat_delete" | "control_state_prune" if acknowledged => {
            if version.is_some_and(|version| !control_mcp::supported(version)) {
                (Err("Invalid MCP request."), Policy::Embedded)
            } else {
                let result = if call.name == "control_chat_delete" {
                    crate::cleanup::delete_store(shared, call.arguments)
                } else {
                    crate::cleanup::prune_store(shared, call.arguments)
                };
                let body = match result {
                    Ok(value) => control_mcp::data(&value),
                    Err(message) => control_mcp::failure(message),
                };
                (Ok(control_mcp::reply(id, body)), Policy::Embedded)
            }
        }
        name if acknowledged && crate::packages::known(name) => {
            let result = crate::packages::operator(shared, name, call.arguments);
            (
                Ok(control_mcp::reply(id, crate::toolbox::result(result))),
                Policy::Embedded,
            )
        }
        name if crate::toolbox::known(name) => {
            if !acknowledged || version.is_some_and(|version| !control_mcp::supported(version)) {
                (Err("Invalid MCP request."), Policy::Embedded)
            } else {
                let result = if name == crate::lambdas::TOOL_NAME {
                    crate::lambdas::call_operator(shared, spawner, call.arguments)
                } else {
                    crate::toolbox::call(shared.integrations(), spawner, name, call.arguments)
                };
                (
                    Ok(control_mcp::reply(id, crate::toolbox::result(result))),
                    Policy::Embedded,
                )
            }
        }
        _ => return None,
    })
}

/// An operator MCP request that passes every check `locked` and
/// `control_mcp::serve` make before dispatch.
fn checked(method: &str, version: Option<&str>, request: &Value) -> bool {
    method == "POST"
        && version.is_none_or(control_mcp::supported)
        && !control_mcp::is_notification(request)
        && control_mcp::is_v2(request)
}
/// `tools/list`, which reads no state: the reply `locked` would write.
fn tool_list(method: &str, version: Option<&str>, request: &Value) -> Option<String> {
    (checked(method, version, request) && control_mcp::method(request) == control_mcp::Method::ToolsList).then(|| {
        control_mcp::reply(
            control_mcp::id(request),
            control_mcp::tools(crate::tool_registry::http_definitions()),
        )
        .to_string()
    })
}

/// A checked operator MCP call to a tool that only reads state
/// (`session_http::reads`), so its reply is a tool result.
pub(crate) struct ReadCall {
    id: Value,
    tool: ReadTool,
}
impl ReadCall {
    fn of(method: &str, version: Option<&str>, request: &Value) -> Option<Self> {
        let call = control_mcp::call(request).filter(|_| checked(method, version, request))?;
        Some(Self {
            id: control_mcp::id(request).clone(),
            tool: ReadTool::of(call.name, call.arguments)?,
        })
    }
}
/// What a read call answers with, copied out of state.
pub(crate) struct ReadResult {
    id: Value,
    data: Result<Viewed, &'static str>,
}
/// The read tools: what they answer is copied under the lock; actors are
/// authorized, files read and the reply encoded after it.
const READ_TOOLS: crate::Read<ReadCall, ReadResult> = crate::Read {
    view: |state, ReadCall { id, tool }| ReadResult {
        id,
        data: tool.view(state),
    },
    render: |ReadResult { id, data }| {
        let body = match data.and_then(Viewed::raw) {
            Ok(data) => control_mcp::data_reply(&id, &data),
            Err(message) => control_mcp::tool_error(&id, message).to_string(),
        };
        crate::Reply {
            status: "200 OK",
            mime: "application/json",
            body,
            extra: String::new(),
            policy: Policy::Embedded,
        }
    },
};

/// The operator MCP under the state lock, with its own HTTP checks.
fn locked(
    stream: &mut Vec<u8>,
    state: &mut State,
    stage: &mut crate::store::Stage<'_>,
    method: &str,
    version: Option<&str>,
    request: Option<&Value>,
) {
    let mut respond = |status: &str, mime: &str, body: &str, extra: &str| {
        let _ = control_http::respond(stream, status, mime, body.as_bytes(), extra, Policy::Embedded);
    };
    if method != "POST" {
        return respond(
            "405 Method Not Allowed",
            "text/plain",
            "Use MCP POST requests.",
            "Allow: POST\r\n",
        );
    }
    if version.is_some_and(|version| !control_mcp::supported(version)) {
        return respond("400 Bad Request", "text/plain", "Unsupported MCP protocol version.", "");
    }
    let Some(request) = request else {
        let error = control_mcp::error(&Value::Null, control_mcp::PARSE_ERROR, "Invalid JSON.");
        return respond("400 Bad Request", "application/json", &error.to_string(), "");
    };
    if control_mcp::is_notification(request) {
        // A notification must never execute a mutating tool and silently lose its acknowledgement.
        return if request["method"]
            .as_str()
            .is_some_and(|method| method.starts_with("notifications/"))
        {
            respond("202 Accepted", "application/json", "", "")
        } else {
            respond("400 Bad Request", "text/plain", "A request ID is required.", "")
        };
    }
    respond(
        "200 OK",
        "application/json",
        &crate::session_http::rpc_with(state, stage, request).to_string(),
        "",
    );
}

#[cfg(test)]
mod tests;
