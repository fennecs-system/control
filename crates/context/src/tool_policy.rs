//! Pure tool policy, shared by the server and standalone TUI.
//! This classifies calls; execution and actor authorization stay in the brokers.
/// Host policy, never a caller-supplied MCP annotation. Unknown tools fail
/// closed. Isolated execution still starts work, so it is fenced after yield.
pub fn after_handoff(name: &str) -> bool {
    matches!(
        name,
        "control_turn_context"
            | "control_turn_handoff"
            | "control_history_read"
            | "control_guidance"
            | "control_tool_search"
            | "control_service_status"
            | "control_service_exec_status"
            | "control_port_status"
            | "control_bot_status"
            | "control_workspace_status"
            | "control_watch_status"
            | "control_watch_events"
            | "control_room_list"
            | "control_room_read"
            | "control_room_plan"
            | "control_room_notifications"
            | "control_intel_brief"
            | "control_search_path"
            | "control_knowledge_read"
            | "control_knowledge_search"
            | "control_knowledge_lookup"
            | "control_packages_search"
            | "control_package_read"
            | "control_agent_result"
            | "control_agent_spawn_status"
            | "control_github_read"
            | "control_models_list"
            | "control_channels_list"
    )
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Chat,
    Lens,
    Knowledge,
    Room,
    Artifacts,
    Project,
    Github,
    Toolbox,
    Browser,
    Package,
    Integration,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bridge {
    Hidden,
    Read,
    Local,
    Forward,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub name: &'static str,
    pub route: Route,
    pub checkpoint: bool,
    pub bridge: Bridge,
    pub http: bool,
}
macro_rules! policies {
    ($($name:literal => ($route:ident, $checkpoint:literal, $bridge:ident, $http:literal)),* $(,)?) => {
        pub const POLICIES: &[Policy] = &[$(Policy {name:$name, route:Route::$route, checkpoint:$checkpoint, bridge:Bridge::$bridge, http:$http}),*];
    };
}
policies! {
    "control.google" => (Integration,false,Forward,true),
    "control.secrets" => (Integration,false,Forward,true),
    "control.vault.request_unlock" => (Integration,false,Forward,true),
    "control.github.open_pr" => (Integration,false,Hidden,true),
    "control.github.merge_pr" => (Integration,false,Hidden,true),
    "control.github.workflow_dispatch" => (Integration,false,Hidden,true),
    "control_google_doc" => (Integration,false,Forward,true),
    "control_google_sheet" => (Integration,false,Forward,true),
    "control.chats.list" => (Chat,false,Read,true),
    "control.chat.create" => (Chat,true,Hidden,true),
    "control.chat.schedule" => (Chat,true,Hidden,true),
    "control.chat.schedule.manage" => (Chat,true,Hidden,true),
    "control.chat.lenses" => (Chat,true,Hidden,true),
    "control.chat.persona" => (Chat,true,Hidden,true),
    "control.personas.list" => (Chat,false,Read,true),
    "control.persona.read" => (Chat,false,Read,true),
    "control.chat.rename" => (Chat,true,Hidden,true),
    "control.chat.delete" => (Chat,true,Hidden,true),
    "control.state.prune" => (Chat,true,Hidden,true),
    "control.chat.read" => (Chat,false,Read,true),
    "control.requests.list" => (Chat,false,Hidden,true),
    "control.gates.list" => (Chat,false,Read,true),
    "control.models.list" => (Chat,false,Read,true),
    "control.models.default" => (Chat,false,Hidden,true),
    "control.chat.ask" => (Chat,true,Hidden,true),
    "control.chat.withdraw" => (Chat,true,Hidden,true),
    "control.run.scores" => (Chat,false,Read,true),
    "control.intel.brief" => (Chat,false,Read,true),
    "control.history.search" => (Chat,false,Read,true),
    "control.factory.graph" => (Chat,false,Read,true),
    "control.factory.apply" => (Chat,true,Hidden,true),
    "control.chat.send" => (Chat,true,Hidden,true),
    "control.services.list" => (Chat,false,Hidden,true),
    "control.services.stop" => (Chat,true,Hidden,true),
    "control.lenses.list" => (Lens,false,Read,true),
    "control.lens.read" => (Lens,false,Read,true),
    "control.lenses.resolve" => (Lens,false,Read,true),
    "control.knowledge.search" => (Knowledge,false,Read,true),
    "control.knowledge.read" => (Knowledge,false,Read,true),
    "control.knowledge.lookup" => (Knowledge,false,Read,true),
    "control.knowledge.list" => (Knowledge,false,Read,true),
    "control.knowledge.proposals" => (Knowledge,false,Read,true),
    "control.knowledge.propose" => (Knowledge,true,Forward,true),
    "control.knowledge.folders" => (Knowledge,false,Read,true),
    "control.knowledge.folder.create" => (Knowledge,true,Forward,true),
    "control.knowledge.move" => (Knowledge,true,Forward,true),
    "control.rooms.list" => (Room,false,Read,true),
    "control.room.read" => (Room,false,Read,true),
    "control.room.post" => (Room,true,Hidden,true),
    "control.project.request" => (Project,true,Forward,true),
    "control_github_open_pr" => (Github,true,Forward,true),
    "control_github_read" => (Github,false,Read,true),
    "control_github_write" => (Github,true,Forward,true),
    "control.web.search" => (Toolbox,false,Local,true),
    "control.rust.run" => (Toolbox,false,Local,true),
    "control.rust.bench" => (Toolbox,false,Local,true),
    "control.solve" => (Toolbox,false,Local,true),
    "control.model.generate" => (Toolbox,false,Local,true),
    "control.search.path" => (Toolbox,false,Local,true),
    "control.lambda.run" => (Toolbox,false,Local,true),
    "control.artifacts.list" => (Artifacts,false,Read,true),
    "control.artifact.read" => (Artifacts,false,Read,true),
    "control.browser.capture" => (Browser,false,Local,false),
    "control.packages.search" => (Package,false,Read,true),
    "control.package.read" => (Package,false,Read,true),
    "control.package.import" => (Package,true,Hidden,true),
    "control.package.revoke" => (Package,true,Hidden,true),
    "control.gate.decide" => (Chat,true,Hidden,true),
    "control.accounts.list" => (Chat,false,Read,true),
    "control.accounts.clear" => (Chat,false,Hidden,true),
    "control.bots.list" => (Chat,false,Read,true),
    "control.bot.manage" => (Chat,true,Hidden,true),
    "control.room.claims" => (Room,false,Read,true),
    "control.room.claim.release" => (Room,true,Hidden,true),
    "control.room.plan" => (Room,false,Read,true),
    "control.knowledge.graph" => (Knowledge,false,Read,true),
    "control.knowledge.neighbors" => (Knowledge,false,Read,true),
    "control.knowledge.subgraph" => (Knowledge,false,Read,true),
    "control.knowledge.stale" => (Knowledge,false,Read,true),
    "control.knowledge.save" => (Knowledge,true,Hidden,true),
    "control.runs.list" => (Chat,false,Read,true),
    "control.run.cancel" => (Chat,true,Hidden,true),
    "control.run.retry" => (Chat,true,Hidden,true),
    "control.limits.read" => (Chat,false,Read,true),
    "control.limits.set" => (Chat,true,Hidden,true),
    "control.usage.stats" => (Chat,false,Read,true),
    "control.chat.model" => (Chat,true,Hidden,true),
    "control.channels.bindings" => (Chat,false,Read,true),
    "control.channel.bind" => (Chat,false,Hidden,true),
    "control.channel.unbind" => (Chat,false,Hidden,true),
    "control.policy.get" => (Chat,false,Read,true),
    "control.policy.set" => (Chat,true,Hidden,true),
    "control.hooks.list" => (Chat,false,Read,true),
    "control.hooks.lambda.set" => (Chat,true,Hidden,true),
    "control.chat.hooks" => (Chat,true,Hidden,true),
}
pub fn lookup(name: &str) -> Option<&'static Policy> {
    POLICIES.iter().find(|p| p.name == name)
}
pub fn checkpoint(name: &str) -> bool {
    lookup(name).is_some_and(|p| p.checkpoint)
}

#[cfg(test)]
mod tests;
