//! Port tool schemas and input decoding. Domain rules, authorization and
//! checkpoints stay behind `PortOps`.
use super::{Direction, Input};
use crate::tool_registry::{Answer, AttemptCall, AttemptRef, AttemptTools};
use control_core::resources::ResourceId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

pub enum PortCall {
    Request(Input),
    Status(Option<ResourceId>),
    Stop(Selection),
}
/// Which accessible ports a stop applies to: one by id, or every active port matching the filters.
#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Port(ResourceId),
    Matching {
        service: Option<ResourceId>,
        direction: Option<Direction>,
    },
}
pub trait PortOps {
    fn port(&self, attempt: &AttemptRef<'_>, call: PortCall) -> io::Result<Value>;
}
pub struct Tools;
impl AttemptTools for Tools {
    fn definitions(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "control_port_request",
                "description": concat!(
                    "Request operator approval for a named TCP port on an owned or explicitly granted running ",
                    "service. ingress exposes non-HTTP/non-TLS raw service loopback on host 127.0.0.1; HTTP artifacts ",
                    "use control_preview_start. egress exposes a service loopback relay to one approved pinned ",
                    "target, including TLS. Containers remain network=none. To connect two accessible services, ",
                    "request ingress on the listening service, then egress on the connecting service with ",
                    "peer_port_id set to that ingress port_id; the client dials its own 127.0.0.1:service_port. ",
                    "Different owner chats require captured service grants, not just a shared actor. Egress requires ",
                    "exactly one of target or peer_port_id. No traffic until approved; a peer route also needs its ",
                    "ingress approved and ready. While pending, do not poll: hand off waiting on port:<port_id> (the ",
                    "result's next); the decision starts your next turn. The container has no DNS. Once any target ",
                    "egress is approved, exec and new watch commands get HTTPS_PROXY/HTTP_PROXY for an HTTP CONNECT ",
                    "proxy at 127.0.0.1:3129 that reaches exactly the approved host:port grants (TLS stays end to ",
                    "end), so npm ci, pip, cargo, git and curl use real host names unchanged; restart watches started ",
                    "before approval. Non-HTTP clients dial 127.0.0.1:service_port, which relays to the target. ",
                    "Request one egress per host:port a tool needs (registry, tarball/CDN hosts); a 403 from the ",
                    "proxy names the host to request. service_port 3129 is reserved. Updated worker images keep one ",
                    "listener alive for up to 32 concurrent sessions per port; further connections wait for a free ",
                    "session instead of being reset. Start new services from rebuilt images to upgrade older ",
                    "single-session relays. Port lifetime cannot exceed the service lifetime. Each chat's services ",
                    "hold at most 16 active ports: stop finished download egress with control_port_stop ",
                    "(direction=egress stops them all at once)."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "service_id": {"type": "string"},
                        "name": {"type": "string", "maxLength": 48},
                        "direction": {"type": "string", "enum": ["ingress", "egress"]},
                        "service_port": {"type": "integer", "minimum": 1, "maximum": 65535},
                        "target": {
                            "type": "object",
                            "properties": {
                                "host": {"type": "string"},
                                "port": {"type": "integer", "minimum": 1, "maximum": 65535}
                            },
                            "required": ["host", "port"],
                            "additionalProperties": false
                        },
                        "peer_port_id": {
                            "type": "string",
                            "description": concat!(
                                "Ingress port_id of another owned or ",
                                "explicitly granted service; egress only."
                            )
                        }
                    },
                    "required": ["service_id", "name", "direction", "service_port"],
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": false, "openWorldHint": false}
            }),
            json!({
                "name": "control_port_status",
                "description": concat!(
                    "Read owned port approvals, readiness, pinned endpoints, assigned loopback addresses and bounded ",
                    "diagnostics. An ingress local_address is reachable only from the host; connect another owned ",
                    "service with an egress peer_port_id route. Omit port_id for active and ten recent terminal ",
                    "records."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"port_id": {"type": "string"}},
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": true, "openWorldHint": false}
            }),
            json!({
                "name": "control_port_stop",
                "description": concat!(
                    "Persist revocation of owned ports and close their listeners/connections. Pass port_id for one ",
                    "port, or select every active port with service_id and/or direction, or all=true. Returns the ",
                    "stopped ports. Stopping is intent; inspect until stopped. Never stops the owning service."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "port_id": {"type": "string"},
                        "service_id": {"type": "string"},
                        "direction": {"type": "string", "enum": ["ingress", "egress"]},
                        "all": {"type": "boolean"}
                    },
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": false, "openWorldHint": false}
            }),
        ]
    }
    fn names(&self) -> &'static [&'static str] {
        &["control_port_request", "control_port_status", "control_port_stop"]
    }
    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer {
        run(cx, &cx.attempt, name, args).into()
    }
}
/// The local host, with the spawner that bounds a target's DNS lookup.
impl PortOps for AttemptCall<'_> {
    fn port(&self, attempt: &AttemptRef<'_>, call: PortCall) -> io::Result<Value> {
        super::execute(self.host.0, self.spawner, attempt, call)
    }
}
/// Decodes a call and runs it on whatever provides `PortOps`.
fn run(ops: &dyn PortOps, attempt: &AttemptRef<'_>, name: &str, args: &Value) -> io::Result<Value> {
    ops.port(attempt, decode(name, args)?)
}
fn decode(name: &str, args: &Value) -> io::Result<PortCall> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Id {
        port_id: Option<ResourceId>,
    }
    let id = || {
        serde_json::from_value::<Id>(args.clone())
            .map(|id| id.port_id)
            .map_err(io::Error::other)
    };
    match name {
        "control_port_request" => serde_json::from_value(args.clone())
            .map(PortCall::Request)
            .map_err(io::Error::other),
        "control_port_status" => id().map(PortCall::Status),
        "control_port_stop" => selection(args).map(PortCall::Stop),
        _ => Err(io::Error::other("Unknown port tool")),
    }
}
fn selection(args: &Value) -> io::Result<Selection> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stop {
        port_id: Option<ResourceId>,
        service_id: Option<ResourceId>,
        direction: Option<Direction>,
        #[serde(default)]
        all: bool,
    }
    let stop: Stop = serde_json::from_value(args.clone()).map_err(io::Error::other)?;
    match (stop.port_id, stop.service_id, stop.direction, stop.all) {
        (Some(port), None, None, false) => Ok(Selection::Port(port)),
        (None, service, direction, all) if all != (service.is_some() || direction.is_some()) => {
            Ok(Selection::Matching { service, direction })
        }
        _ => Err(io::Error::other(
            "Pass port_id alone, service_id and/or direction, or all=true",
        )),
    }
}

#[cfg(test)]
mod tests;
