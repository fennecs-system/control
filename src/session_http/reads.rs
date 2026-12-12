//! The operator MCP tools that only read state, in two steps: `view` copies
//! what a call answers out of one critical section, and the answer is
//! finished after release: Discord actors authorized (their policy is read
//! from disk), artifact manifests and files read, the reply encoded. `/mcp`
//! serves them through `read_reply`; the in-process operator MCP
//! (`session_http::rpc`) runs the same steps under the lock it holds.
use crate::{State, chat, identity};
use serde_json::{Value, value::RawValue};

/// A read-only tool call, its arguments checked before locking.
pub(crate) enum ReadTool {
    Chats(Result<chat::ListOptions, &'static str>),
    /// The chat id argument, or why it is refused (likewise below).
    Chat(Result<String, &'static str>),
    /// Waiting questions' ages count from this reading of the clock.
    Requests(crate::design::UnixSeconds),
    Gates(crate::design::UnixSeconds),
    Models,
    Scores(Result<String, &'static str>),
    Services(Result<String, &'static str>, bool),
    Artifacts(Result<crate::artifacts::Call, &'static str>),
    /// A tool whose whole answer the view computes.
    Lookup(Lookup, String, Value),
    HistorySearch(Value),
    FactoryGraph(String),
    FactoryExport,
    FactoryPlan(Value),
    FactoryDestroyPlan(Value),
    ProgramStatus(Value),
    ProgramSubmitDryRun(Value),
    AccountsList,
    BotsList,
    RoomClaims(Value),
    RoomPlan(Value),
    KnowledgeGraph,
    KnowledgeNeighbors(Value),
    KnowledgeSubgraph(Value),
    KnowledgeStale,
    RunsList(Value),
    LimitsRead,
    UsageStats(Value),
    ChannelsBindings(Value),
    PolicyGet,
    HooksList,
}
/// The families answered in full under the lock.
pub(crate) enum Lookup {
    Personas,
    Lenses,
    Knowledge,
    Rooms,
}
impl ReadTool {
    /// `None` for a tool that is not a read-only one.
    pub(crate) fn of(name: &str, arguments: &Value) -> Option<Self> {
        let chat = || chat::chat_id(arguments).map(str::to_owned);
        let lookup = |family| Some(Self::Lookup(family, name.to_owned(), arguments.clone()));
        Some(match name {
            "control_chats_list" => Self::Chats(chat::ListOptions::parse(arguments)),
            "control_chat_read" => Self::Chat(chat()),
            "control_requests_list" => Self::Requests(crate::design::UnixSeconds::now()),
            "control_gates_list" => Self::Gates(crate::design::UnixSeconds::now()),
            "control_models_list" => Self::Models,
            "control_run_scores" => Self::Scores(chat()),
            "control_services_list" => Self::Services(chat(), arguments["team"] == true),
            "control_artifacts_list" | "control_artifact_read" => {
                Self::Artifacts(crate::artifacts::Call::of(name == "control_artifacts_list", arguments))
            }
            "control_personas_list" | "control_persona_read" => return lookup(Lookup::Personas),
            "control_lenses_list" | "control_lens_read" | "control_lenses_resolve" => {
                return lookup(Lookup::Lenses);
            }
            "control_rooms_list" | "control_room_read" => return lookup(Lookup::Rooms),
            "control_history_search" => Self::HistorySearch(arguments.clone()),
            "control_factory_graph" => Self::FactoryGraph(arguments["search"].as_str().unwrap_or("").to_owned()),
            "control_factory_export" => Self::FactoryExport,
            "control_factory_apply" if arguments["dry_run"] == true => Self::FactoryPlan(arguments.clone()),
            "control_factory_destroy" if arguments["dry_run"] == true => Self::FactoryDestroyPlan(arguments.clone()),
            "control_program_status" => Self::ProgramStatus(arguments.clone()),
            "control_program_submit" if arguments["dry_run"] == true => Self::ProgramSubmitDryRun(arguments.clone()),
            "control_accounts_list" => Self::AccountsList,
            "control_bots_list" => Self::BotsList,
            "control_room_claims" => Self::RoomClaims(arguments.clone()),
            "control_room_plan" => Self::RoomPlan(arguments.clone()),
            "control_knowledge_graph" => Self::KnowledgeGraph,
            "control_knowledge_neighbors" => Self::KnowledgeNeighbors(arguments.clone()),
            "control_knowledge_subgraph" => Self::KnowledgeSubgraph(arguments.clone()),
            "control_knowledge_stale" => Self::KnowledgeStale,
            "control_runs_list" => Self::RunsList(arguments.clone()),
            "control_limits_read" => Self::LimitsRead,
            "control_usage_stats" => Self::UsageStats(arguments.clone()),
            "control_channels_bindings" => Self::ChannelsBindings(arguments.clone()),
            "control_policy_get" => Self::PolicyGet,
            "control_hooks_list" => Self::HooksList,
            name if crate::knowledge_tools::reads(name) => return lookup(Lookup::Knowledge),
            _ => return None,
        })
    }
    /// Copies what the call answers; refusals that need only state come here.
    pub(crate) fn view(self, state: &State) -> Result<Viewed, &'static str> {
        Ok(match self {
            Self::Chats(options) => {
                let options = options?;
                Viewed::Chats(chat::Listing::of_filtered(state, &options))
            }
            Self::Chat(chat) => Viewed::Value(chat.and_then(|chat| chat::detail(state, &chat))?),
            Self::Requests(now) => Viewed::Requests(chat::Waiting::of(state, now)),
            Self::Gates(now) => Viewed::Gates(crate::inference::Gates::of(state, now)),
            Self::Models => Viewed::Value(crate::inference::models_summary(&state.runtime)),
            Self::Scores(chat) => Viewed::Checked(chat.and_then(|chat| crate::scores::view(state, &chat))?),
            Self::Services(chat, team) => Viewed::Services(
                crate::services::operator::list(&state.services, &state.chats, &chat?, team)
                    .map_err(|_| "Chat not found.")?,
            ),
            Self::Artifacts(call) => Viewed::Artifacts(call?.view(state)?),
            Self::HistorySearch(args) => Viewed::Value(crate::factory::history_search(state, &args)?),
            Self::FactoryGraph(search) => {
                Viewed::FactoryGraph(crate::factory::graph_of(state, &search, crate::bots::now_ms()))
            }
            Self::FactoryExport => Viewed::Value(crate::factory::export(state)?),
            Self::FactoryPlan(args) => Viewed::Value(crate::factory::plan_only(state, &args)?),
            Self::FactoryDestroyPlan(args) => Viewed::Value(crate::factory::destroy_plan_only(state, &args)?),
            Self::ProgramStatus(args) => Viewed::Value(crate::programs::status_read(state, &args)?),
            Self::ProgramSubmitDryRun(args) => Viewed::Value(crate::programs::submit_dry_run(state, &args)?),
            Self::AccountsList => Viewed::Value(crate::operator_tools::accounts_list(state)),
            Self::BotsList => Viewed::Value(crate::operator_tools::bots_list(state)),
            Self::RoomClaims(args) => Viewed::Value(crate::operator_tools::room_claims(state, &args)?),
            Self::RoomPlan(args) => Viewed::Value(crate::operator_tools::room_plan(state, &args)?),
            Self::KnowledgeGraph => Viewed::Value(crate::operator_tools::knowledge_graph(state)),
            Self::KnowledgeNeighbors(args) => Viewed::Value(crate::operator_tools::knowledge_neighbors(state, &args)?),
            Self::KnowledgeSubgraph(args) => Viewed::Value(crate::operator_tools::knowledge_subgraph(state, &args)?),
            Self::KnowledgeStale => Viewed::Value(crate::operator_tools::knowledge_stale(state)),
            Self::RunsList(args) => Viewed::Value(crate::operator_tools::runs_list(state, &args)?),
            Self::LimitsRead => Viewed::Value(crate::operator_tools::limits_read(state)),
            Self::UsageStats(args) => Viewed::Value(crate::operator_tools::usage_stats(state, &args)?),
            Self::ChannelsBindings(args) => Viewed::ChannelsBindings(args),
            Self::PolicyGet => Viewed::Value(crate::hooks::policy_get(state)),
            Self::HooksList => Viewed::Value(crate::hooks::hooks_list(state)),
            Self::Lookup(family, name, arguments) => Viewed::Value(match family {
                Lookup::Personas => crate::personas::read(&state.personas, &name, &arguments),
                Lookup::Lenses => crate::lens_library::tool(crate::lens_library::Sources::of(state), &name, &arguments),
                Lookup::Knowledge => {
                    crate::knowledge_tools::read(&state.documents, &state.collective.proposals, None, &name, &arguments)
                }
                Lookup::Rooms => crate::rooms::lookup(state, &name, &arguments),
            }?),
        })
    }
}
/// What a read-only call answers, copied out of state. Plain owned values:
/// none can reach the state.
pub(crate) enum Viewed {
    Chats(chat::Listing),
    Value(Value),
    Checked(identity::Unchecked<Value>),
    /// As `Checked`, but a refused actor reads as a missing chat.
    Services(identity::Unchecked<Value>),
    Requests(chat::Waiting),
    Gates(crate::inference::Gates),
    Artifacts(crate::artifacts::Listed),
    FactoryGraph(crate::factory::Graph),
    ChannelsBindings(Value),
}
impl Viewed {
    /// The tool's data, after the checks and file reads that need no state.
    pub(crate) fn value(self) -> Result<Value, &'static str> {
        match self {
            // Plain data with string keys: encoding cannot fail.
            Self::Chats(listing) => Ok(serde_json::to_value(listing).expect("a chat listing encodes")),
            Self::Value(value) => Ok(value),
            Self::Checked(value) => value.check(identity::authorize),
            Self::Services(value) => value.check(identity::authorize).map_err(|_| "Chat not found."),
            Self::Requests(waiting) => Ok(waiting.authorized()),
            Self::Gates(gates) => Ok(gates.authorized()),
            Self::Artifacts(listed) => listed.answer(),
            Self::FactoryGraph(graph) => Ok(serde_json::to_value(graph).expect("factory graph encodes")),
            Self::ChannelsBindings(args) => crate::operator_tools::channels_bindings(&args),
        }
    }
    /// The data encoded once, as `value(..).to_string()` writes it.
    pub(crate) fn raw(self) -> Result<Box<RawValue>, &'static str> {
        // Plain data with string keys: encoding cannot fail.
        Ok(match self {
            Self::Chats(listing) => serde_json::value::to_raw_value(&listing),
            Self::FactoryGraph(graph) => serde_json::value::to_raw_value(&graph),
            other => serde_json::value::to_raw_value(&other.value()?),
        }
        .expect("read tool data encodes"))
    }
}
