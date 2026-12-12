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
            | "control_usage_stats"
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
    "control_google" => (Integration,false,Forward,true),
    "control_secrets" => (Integration,false,Forward,true),
    "control_vault_request_unlock" => (Integration,false,Forward,true),
    "control_github_create_pr" => (Integration,false,Hidden,true),
    "control_github_merge_pr" => (Integration,false,Hidden,true),
    "control_github_workflow_dispatch" => (Integration,false,Hidden,true),
    "control_google_doc" => (Integration,false,Forward,true),
    "control_google_sheet" => (Integration,false,Forward,true),
    "control_chats_list" => (Chat,false,Read,true),
    "control_chat_create" => (Chat,true,Hidden,true),
    "control_chat_schedule" => (Chat,true,Hidden,true),
    "control_chat_schedule_manage" => (Chat,true,Hidden,true),
    "control_chat_lenses" => (Chat,true,Hidden,true),
    "control_chat_persona" => (Chat,true,Hidden,true),
    "control_personas_list" => (Chat,false,Read,true),
    "control_persona_read" => (Chat,false,Read,true),
    "control_chat_rename" => (Chat,true,Hidden,true),
    "control_chat_delete" => (Chat,true,Hidden,true),
    "control_state_prune" => (Chat,true,Hidden,true),
    "control_chat_read" => (Chat,false,Read,true),
    "control_requests_list" => (Chat,false,Hidden,true),
    "control_gates_list" => (Chat,false,Read,true),
    "control_models_list" => (Chat,false,Read,true),
    "control_models_default" => (Chat,false,Hidden,true),
    "control_chat_ask" => (Chat,true,Hidden,true),
    "control_chat_withdraw" => (Chat,true,Hidden,true),
    "control_run_scores" => (Chat,false,Read,true),
    "control_intel_brief" => (Chat,false,Read,true),
    "control_history_search" => (Chat,false,Read,true),
    "control_factory_graph" => (Chat,false,Read,true),
    "control_factory_export" => (Chat,false,Read,true),
    "control_factory_apply" => (Chat,true,Hidden,true),
    "control_factory_destroy" => (Chat,true,Hidden,true),
    "control_program_submit" => (Chat,true,Hidden,true),
    "control_program_status" => (Chat,false,Read,true),
    "control_program_control" => (Chat,true,Hidden,true),
    "control_chat_send" => (Chat,true,Hidden,true),
    "control_services_list" => (Chat,false,Hidden,true),
    "control_services_stop" => (Chat,true,Hidden,true),
    "control_lenses_list" => (Lens,false,Read,true),
    "control_lens_read" => (Lens,false,Read,true),
    "control_lenses_resolve" => (Lens,false,Read,true),
    "control_knowledge_search" => (Knowledge,false,Read,true),
    "control_knowledge_read" => (Knowledge,false,Read,true),
    "control_knowledge_lookup" => (Knowledge,false,Read,true),
    "control_knowledge_list" => (Knowledge,false,Read,true),
    "control_knowledge_proposals" => (Knowledge,false,Read,true),
    "control_knowledge_propose" => (Knowledge,true,Forward,true),
    "control_knowledge_folders" => (Knowledge,false,Read,true),
    "control_knowledge_folder_create" => (Knowledge,true,Forward,true),
    "control_knowledge_move" => (Knowledge,true,Forward,true),
    "control_rooms_list" => (Room,false,Read,true),
    "control_room_read" => (Room,false,Read,true),
    "control_room_post" => (Room,true,Hidden,true),
    "control_project_request" => (Project,true,Forward,true),
    "control_github_open_pr" => (Github,true,Forward,true),
    "control_github_read" => (Github,false,Read,true),
    "control_github_write" => (Github,true,Forward,true),
    "control_web_search" => (Toolbox,false,Local,true),
    "control_rust_run" => (Toolbox,false,Local,true),
    "control_rust_bench" => (Toolbox,false,Local,true),
    "control_solve" => (Toolbox,false,Local,true),
    "control_model_generate" => (Toolbox,false,Local,true),
    "control_search_path" => (Toolbox,false,Local,true),
    "control_lambda_run" => (Toolbox,false,Local,true),
    "control_artifacts_list" => (Artifacts,false,Read,true),
    "control_artifact_read" => (Artifacts,false,Read,true),
    "control_browser_capture" => (Browser,false,Local,false),
    "control_packages_search" => (Package,false,Read,true),
    "control_package_read" => (Package,false,Read,true),
    "control_package_import" => (Package,true,Hidden,true),
    "control_package_revoke" => (Package,true,Hidden,true),
    "control_gate_decide" => (Chat,true,Hidden,true),
    "control_accounts_list" => (Chat,false,Read,true),
    "control_accounts_clear" => (Chat,false,Hidden,true),
    "control_bots_list" => (Chat,false,Read,true),
    "control_bot_manage" => (Chat,true,Hidden,true),
    "control_room_claims" => (Room,false,Read,true),
    "control_room_claim_release" => (Room,true,Hidden,true),
    "control_room_plan" => (Room,false,Read,true),
    "control_knowledge_graph" => (Knowledge,false,Read,true),
    "control_knowledge_neighbors" => (Knowledge,false,Read,true),
    "control_knowledge_subgraph" => (Knowledge,false,Read,true),
    "control_knowledge_stale" => (Knowledge,false,Read,true),
    "control_knowledge_save" => (Knowledge,true,Hidden,true),
    "control_runs_list" => (Chat,false,Read,true),
    "control_run_cancel" => (Chat,true,Hidden,true),
    "control_run_retry" => (Chat,true,Hidden,true),
    "control_limits_read" => (Chat,false,Read,true),
    "control_limits_set" => (Chat,true,Hidden,true),
    "control_usage_stats" => (Chat,false,Read,true),
    "control_chat_model" => (Chat,true,Hidden,true),
    "control_channels_bindings" => (Chat,false,Read,true),
    "control_channel_bind" => (Chat,false,Hidden,true),
    "control_channel_unbind" => (Chat,false,Hidden,true),
    "control_policy_get" => (Chat,false,Read,true),
    "control_policy_set" => (Chat,true,Hidden,true),
    "control_hooks_list" => (Chat,false,Read,true),
    "control_hooks_lambda_set" => (Chat,true,Hidden,true),
    "control_hooks_defaults" => (Chat,true,Hidden,true),
    "control_chat_hooks" => (Chat,true,Hidden,true),
}
pub fn lookup(name: &str) -> Option<&'static Policy> {
    POLICIES.iter().find(|p| p.name == name)
}
pub fn checkpoint(name: &str) -> bool {
    lookup(name).is_some_and(|p| p.checkpoint)
}

#[cfg(test)]
mod tests;
