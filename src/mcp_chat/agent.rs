//! `control_chat`: the chat MCP tools for Control's own agents, off unless the
//! operator enables "agents may use the chat tools" in Manage → Permissions.
//! An agent sees and changes only its own task: its chat and the chats spawned
//! below it. It writes only to those descendants (never its own chat or its
//! parents), creates DMs only as its own children, and never decides requests
//! or opens folders (it has `control_project_request` for that). Calls run the
//! operator endpoint's functions in process, one state lock per call.
use super::{Remote, call};
use crate::runtime::RunStatus;
use crate::store::Store;
use crate::{
    State,
    tool_registry::{Answer, AttemptCall, AttemptTools},
};
use serde_json::{Value, json};
use std::{collections::HashSet, io};

/// The chat tools an agent may call through `control_chat`.
pub const TOOLS: [&str; 10] = [
    "control_chats_list",
    "control_chat_read",
    "control_chat_team",
    "control_chat_requests",
    "control_chat_create",
    "control_chat_send",
    "control_chat_model",
    "control_chat_genes",
    "control_chat_cancel",
    "control_chat_stop_services",
];
/// Chats one task may hold before `control_chat_create` refuses.
const MAX_TEAM: usize = 32;
const READS: [&str; 4] = [
    "control_chats_list",
    "control_chat_read",
    "control_requests_list",
    "control_services_list",
];
const WRITES: [&str; 8] = [
    "control_chat_create",
    "control_chat_send",
    "control_chat_lenses",
    "control_chat_rename",
    "control_chat_persona",
    "control_chat_model",
    "control_run_cancel",
    "control_services_stop",
];

/// The operator endpoint limited to `own`'s subtree.
pub(crate) struct Scoped<'a> {
    pub shared: &'a Store,
    pub own: String,
}
impl Scoped<'_> {
    fn team(&self, state: &State) -> HashSet<String> {
        crate::chat::Lineage::of(&state.chats)
            .subtree([self.own.as_str()])
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
    /// Whether this agent may call tool `name` with `arguments`; its team.
    fn admit(&self, state: &State, name: &str, arguments: &Value) -> io::Result<HashSet<String>> {
        let team = self.team(state);
        let write = WRITES.contains(&name);
        if !write && !READS.contains(&name) {
            return Err(io::Error::other("Not available to agents."));
        }
        if let Some(id) = arguments["id"].as_str() {
            if !team.contains(id) {
                return Err(io::Error::other(
                    "Only chats in your own task (your chat and the chats spawned below it).",
                ));
            }
            if write && id == self.own {
                return Err(io::Error::other(
                    "Agents change the DMs they spawned, not their own chat.",
                ));
            }
        }
        // Only the bare read-only `/model` query (no arguments) is permitted;
        // mutations use control_chat_model and control_run_cancel directly.
        let command = arguments["message"]
            .as_str()
            .map(str::trim)
            .filter(|m| m.starts_with('/'));
        if command.is_some_and(|m| m != "/model") {
            return Err(io::Error::other(
                "Agents send plain text only (or bare /model to list choices).",
            ));
        }
        if name == "control_chat_create" && team.len() >= MAX_TEAM {
            return Err(io::Error::other(format!("This task already has {MAX_TEAM} chats.")));
        }
        Ok(team)
    }
}
impl Remote for Scoped<'_> {
    /// As the operator endpoint's `control.chat.send`, but under the lock
    /// it copies only the chat's tail, not the detail a server answers with.
    fn send(&mut self, id: &str, message: &str) -> io::Result<crate::chat::Tail> {
        let arguments = json!({"id":id,"message":message});
        self.shared
            .staged(|state, stage| {
                self.admit(state, "control_chat_send", &arguments)?;
                crate::session_http::send_with_tail(state, &arguments, stage)
                    .map_err(|error| io::Error::other(error.into_owned()))
            })?
            .wait()
            .map_err(io::Error::from)?
    }
    fn tool(&mut self, name: &str, arguments: Value) -> io::Result<Value> {
        // The reply leaves once its change is durable.
        self.shared
            .staged(|state, stage| {
                let team = self.admit(state, name, &arguments)?;
                let response = crate::session_http::rpc_with(
                    state,
                    &mut *stage,
                    &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
                );
                let result = &response["result"];
                if result["isError"] == true {
                    return Err(io::Error::other(
                        result["content"][0]["text"].as_str().unwrap_or("Tool request failed."),
                    ));
                }
                let mut data = result["structuredContent"]["data"].clone();
                match name {
                    // A DM an agent creates is its own child, so it stays in its task.
                    "control_chat_create" => {
                        let id = data["id"]
                            .as_str()
                            .ok_or_else(|| io::Error::other("Invalid chat response."))?
                            .to_owned();
                        let session = state
                            .chats
                            .iter_mut()
                            .find(|s| s.id == id)
                            .ok_or_else(|| io::Error::other("Chat not found."))?;
                        session.parent_chat = Some(self.own.clone());
                        session.revision = session.revision.saturating_add(1);
                        stage.save(state)?;
                        data["parent_chat"] = json!(self.own);
                    }
                    "control_chats_list" => {
                        if let Some(rows) = data.as_array_mut() {
                            rows.retain(|row| row["id"].as_str().is_some_and(|id| team.contains(id)));
                        }
                    }
                    // One group for this task, holding only its own chats' requests.
                    "control_requests_list" => {
                        let services = state
                            .services
                            .iter()
                            .filter(|s| team.contains(s.resource.owner.chat.as_str()))
                            .map(|s| s.resource.id.as_str().to_owned())
                            .collect::<HashSet<_>>();
                        let mine = |item: &Value| {
                            item["chat_id"].as_str().is_some_and(|c| team.contains(c))
                                || item["service_id"].as_str().is_some_and(|s| services.contains(s))
                        };
                        let mut group = json!({"chat_id":self.own});
                        for key in [
                            "pending_questions",
                            "pending_bots",
                            "pending_ports",
                            "pending_notices",
                            "pending_folders",
                            "pending_knowledge",
                            "pending_grants",
                        ] {
                            group[key] = json!(
                                data.as_array()
                                    .into_iter()
                                    .flatten()
                                    .flat_map(|g| g[key].as_array().into_iter().flatten())
                                    .filter(|item| mine(item))
                                    .collect::<Vec<_>>()
                            );
                        }
                        data = json!([group]);
                    }
                    _ => {}
                }
                Ok(data)
            })?
            .wait()
            .map_err(io::Error::from)?
    }
}

pub struct Tools;
impl AttemptTools for Tools {
    fn definitions(&self) -> Vec<Value> {
        if !crate::permissions::read().agent_chat_tools {
            return Vec::new();
        }
        vec![
            json!({"name":"control_chat","description":"Drive DMs inside your own task the way the operator would, for example a test DM in an improvement loop. tool is one of the chat tools; arguments are its arguments (control_chat_create makes a DM spawned below you; others take id). You see your chat and the chats below it, and change only those below it. Turns you start count against the operator's model quota. You cannot decide requests or open folders.","inputSchema":{"type":"object","properties":{
            "tool":{"type":"string","enum":TOOLS},
            "arguments":{"type":"object"}},"required":["tool"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false}}),
        ]
    }
    fn names(&self) -> &'static [&'static str] {
        &["control_chat"]
    }
    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer {
        self.reply(cx, name, args).into()
    }
}
impl Tools {
    fn reply(&self, cx: &AttemptCall<'_>, _name: &str, args: &Value) -> io::Result<Value> {
        if !crate::permissions::read().agent_chat_tools {
            return Err(io::Error::other(
                "The operator has not enabled chat tools for agents (Manage → Permissions).",
            ));
        }
        let tool = args["tool"]
            .as_str()
            .filter(|tool| TOOLS.contains(tool))
            .ok_or_else(|| io::Error::other("tool must be one of the chat tools."))?;
        let own = cx.host.0.read(|state| {
            let run = state
                .runtime
                .runs
                .get(cx.attempt.run)
                .filter(|run| {
                    run.status == RunStatus::Running
                        && run.attempts.last().and_then(|a| a.workspace_id.as_deref()) == Some(cx.attempt.generation)
                })
                .ok_or_else(|| io::Error::other("Attempt is not active"))?;
            crate::identity::authorize(&run.actor, run.action).map_err(io::Error::other)?;
            if crate::delegation::is_judge(run) {
                return Err(io::Error::other("Judges cannot drive chats."));
            }
            run.chat_id
                .clone()
                .ok_or_else(|| io::Error::other("A chat is required"))
        })??;
        let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let text = call(
            &mut Scoped { shared: cx.host.0, own },
            tool,
            &arguments,
            crate::permissions::Approvals::default(),
        )?;
        Ok(json!({"text":text}))
    }
}

#[cfg(test)]
mod tests;
