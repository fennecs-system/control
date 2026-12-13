//! Service tool schemas and input decoding. Ownership, the resource reducer,
//! container checks and checkpoints stay behind `ServiceOps`.
use super::{Input, commands, copy};
use crate::tool_registry::{Answer, AttemptCall, AttemptRef, AttemptTools};
use serde_json::{Value, json};
use std::io;

pub enum ServiceCall {
    Start(Input),
    /// The flag is `detail: "node"`: node capacity and every caller's executions.
    Status(Option<String>, bool),
    Attach(Option<String>, bool),
    Stop(Option<String>),
    Exec(commands::Input),
    ExecStatus(commands::Handle),
    Copy(copy::Input),
}
pub trait ServiceOps {
    fn service(&self, attempt: &AttemptRef<'_>, call: ServiceCall) -> io::Result<Value>;
}
pub struct Tools;
impl AttemptTools for Tools {
    fn definitions(&self) -> Vec<Value> {
        let mut tools = vec![json!({
            "name": "control_service_start",
            "description": concat!(
                "Start a chat-owned offline tool container surviving turns and restarts. Status reports ",
                "platform (e.g. linux/aarch64). lease_seconds=-1 (default) disables expiry; positive caps ",
                "lifetime. Process exit cleans up the container. Store durable files in /workspace (retained ",
                "volume shared by same-chat services); /home/agent is lost on removal, /tmp is 128 MiB RAM. ",
                "Pass shape (tiny 256M/1c spot, small 2G/1c, medium 4G/2c, large 8G/2c) or raw memory_mb/cpus, ",
                "optional reservation (reserved/spot/dynamic), optional storage_limit_mb, and optional ",
                "operator-approved non-privileged gpu grant. Check status for node budget/pids_limit. ",
                "Offline, no host mounts/credentials; run a foreground command."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "shape": {
                        "type": "string",
                        "enum": ["tiny", "small", "medium", "large"],
                        "description": "Optional preset; omit for image default. Use control_service_status {\"detail\":\"node\"} for node capacity."
                    },
                    "memory_mb": {"type": "integer", "minimum": 64},
                    "cpus": {"type": "integer", "minimum": 1},
                    "gpu": {
                        "type": "object",
                        "description": "Optional explicit non-privileged GPU device grant (requires node service-gpu-devices config and explicit operator approval). Never uses --privileged.",
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "vendor": {"const": "nvidia"},
                                    "device_ids": {
                                        "type": "array",
                                        "minItems": 1,
                                        "maxItems": 8,
                                        "items": {"type": "string"}
                                    }
                                },
                                "required": ["vendor", "device_ids"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "vendor": {"const": "drm_render"},
                                    "render_nodes": {
                                        "type": "array",
                                        "minItems": 1,
                                        "maxItems": 8,
                                        "items": {"type": "integer", "minimum": 128, "maximum": 255}
                                    }
                                },
                                "required": ["vendor", "render_nodes"],
                                "additionalProperties": false
                            }
                        ]
                    },
                    "reservation": {
                        "type": "string",
                        "enum": ["dynamic", "spot", "reserved"],
                        "description": "Admission tier: dynamic (0 budget weight; requires shape tiny, capped at 16 per node), spot (default for tiny; hard cap, 25% RAM weight min 64 MiB), or reserved (default for small/medium/large; 100% weight)."
                    },
                    "command": {"type": "string", "minLength": 1, "maxLength": 16000},
                    "lease_seconds": {
                        "type": "integer",
                        "oneOf": [{"const": -1}, {"minimum": 1, "maximum": 3600}],
                        "default": -1
                    },
                    "storage_limit_mb": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": u32::MAX,
                        "description": concat!(
                            "Optional private writable-layer quota in MiB; /workspace and other mounts are ",
                            "excluded. Needs a quota-capable Docker storage driver; otherwise the start is ",
                            "refused before reserving anything. Omit for no Control disk cap."
                        )
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        })];
        for (name, description, readonly) in [
            (
                "control_service_attach",
                concat!(
                    "Read one of this chat's or its team's services: status, its ports, watches and this chat's ",
                    "executions, and bounded logs. Not needed before control_service_exec or control_watch_start, ",
                    "which work on any team service directly. Attachment grants no host filesystem access and does ",
                    "not extend the lease."
                ),
                true,
            ),
            (
                "control_service_status",
                concat!(
                    "Read this chat's service status and bounded logs. Omit service_id to list active services and ",
                    "ten recent completed handles. detail \"node\" adds compute shapes, the node service budget and ",
                    "other chats' executions."
                ),
                true,
            ),
            (
                "control_service_stop",
                concat!(
                    "Request stop of an exact service: one this chat owns or was granted, or a teammate's in the same ",
                    "task tree (its lead, spawned workers and their workers). Stopping releases its capacity; the ",
                    "owner's /workspace volume is retained. Stopping is not confirmation of removal; inspect status ",
                    "until Stopped. Does not cancel the model turn."
                ),
                false,
            ),
        ] {
            let mut properties = json!({"service_id":{"type":"string"}});
            if name != "control_service_stop" {
                properties["detail"] = json!({"type":"string","enum":["node"]});
            }
            tools.push(json!({
                "name": name,
                "description": description,
                "inputSchema": {
                    "type": "object",
                    "properties": properties,
                    "required": if name=="control_service_status"{json!([])}else{json!(["service_id"])},
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": readonly, "openWorldHint": false}
            }));
        }
        tools.extend(commands::definitions());
        tools.push(copy::definition());
        tools
    }
    fn names(&self) -> &'static [&'static str] {
        &[
            "control_service_start",
            "control_service_attach",
            "control_service_status",
            "control_service_stop",
            "control_service_exec",
            "control_service_exec_status",
            "control_service_copy",
        ]
    }
    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer {
        run(cx, &cx.attempt, name, args).into()
    }
}
/// The local host, with the spawner that reads a log command's output.
impl ServiceOps for AttemptCall<'_> {
    fn service(&self, attempt: &AttemptRef<'_>, call: ServiceCall) -> io::Result<Value> {
        super::execute(self.host.0, self.spawner, attempt, call)
    }
}
/// Decodes a call and runs it on whatever provides `ServiceOps`.
fn run(ops: &dyn ServiceOps, attempt: &AttemptRef<'_>, name: &str, args: &Value) -> io::Result<Value> {
    ops.service(attempt, decode(name, args)?)
}
/// Status, attach and stop read `service_id` only when it is a string, and
/// `detail` only when it is "node"; other fields are ignored, as before typed
/// decoding.
fn decode(name: &str, args: &Value) -> io::Result<ServiceCall> {
    let id = || args.get("service_id").and_then(Value::as_str).map(str::to_owned);
    let node = args.get("detail").and_then(Value::as_str) == Some("node");
    match name {
        "control_service_start" => serde_json::from_value(args.clone())
            .map(ServiceCall::Start)
            .map_err(io::Error::other),
        "control_service_status" => Ok(ServiceCall::Status(id(), node)),
        "control_service_attach" => Ok(ServiceCall::Attach(id(), node)),
        "control_service_stop" => Ok(ServiceCall::Stop(id())),
        "control_service_exec" => serde_json::from_value(args.clone())
            .map(ServiceCall::Exec)
            .map_err(|error| {
                io::Error::other(crate::worker_tools::fixes::shape(
                    "control_service_exec",
                    error,
                    r#"{"service_id":"svc-<id>","command":"<shell command>"}"#,
                ))
            }),
        "control_service_exec_status" => serde_json::from_value(args.clone())
            .map(ServiceCall::ExecStatus)
            .map_err(|_| io::Error::other("Expected service_id, execution_id and optional wait_seconds")),
        "control_service_copy" => serde_json::from_value(args.clone())
            .map(ServiceCall::Copy)
            .map_err(|_| {
                io::Error::other("Expected service_id, from, to and optional timeout_seconds and wait_seconds")
            }),
        _ => Err(io::Error::other("Unknown service tool")),
    }
}

#[cfg(test)]
mod tests;
