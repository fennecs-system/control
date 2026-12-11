//! Cancelling from every interface is one operation (`application::cancel`):
//! the same request on the same state has the same effects and transcript
//! record, whichever adapter carried it, and who may cancel what is unchanged.
use super::*;
use crate::application::cancel::Scope;
use crate::runtime::RunStatus;
use crate::store::scripted::{Disk, quick, stage};
use control_journal::writer::Writer;
use serde_json::{Value, json};
use std::collections::HashMap;

/// A starting state, its chat, and what to cancel there.
struct Scenario {
    name: &'static str,
    build: fn() -> (State, String),
    scope: fn(&State) -> Scope,
}

/// A chat with a running turn, a queued one and an active goal.
fn running() -> (State, String) {
    let mut state = State::default();
    let chat = chat::create(&mut state);
    chat::send(&mut state, &chat, "Build a parser", "test").unwrap();
    chat::send(&mut state, &chat, "Add tests", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    state.chats[0].goal = Some(Box::new(
        crate::goal::Goal::parse("stone_placed >= 300 a castle").unwrap(),
    ));
    (state, chat)
}
/// A chat waiting on an answer.
fn waiting() -> (State, String) {
    let mut state = State::default();
    let chat = chat::create(&mut state);
    chat::send(&mut state, &chat, "Ask me first", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Waiting;
    (state, chat)
}
/// A lead whose spawned chat runs a turn and a bot, beside an unrelated chat.
fn team() -> (State, String) {
    let mut state = State::default();
    let lead = chat::create(&mut state);
    chat::send(&mut state, &lead, "Lead", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    let child = chat::create(&mut state);
    state.chats[1].parent_chat = Some(lead.clone());
    chat::send(&mut state, &child, "Work", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Running;
    crate::bots::command(&mut state, &child, "on every 5").unwrap();
    let other = chat::create(&mut state);
    chat::send(&mut state, &other, "Other work", "test").unwrap();
    state.runtime.runs[2].status = RunStatus::Running;
    (state, lead)
}
fn first_run(state: &State) -> Scope {
    Scope::Run(state.runtime.runs[0].id().clone())
}
fn second_run(state: &State) -> Scope {
    Scope::Run(state.runtime.runs[1].id().clone())
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "running turn",
        build: running,
        scope: first_run,
    },
    Scenario {
        name: "queued turn behind a running one",
        build: running,
        scope: second_run,
    },
    Scenario {
        name: "current turn",
        build: running,
        scope: |_| Scope::Current,
    },
    Scenario {
        name: "waiting turn",
        build: waiting,
        scope: first_run,
    },
    Scenario {
        name: "lead's team",
        build: team,
        scope: |_| Scope::All,
    },
];

/// What a cancel changed. Activity and revision counters are left out: every
/// adapter moves them, by how many depends on how it saves.
fn effects(state: &State) -> Value {
    json!({
        "runs": state.runtime.runs.iter().map(|run| (run.id().as_str(), run.status.as_str(), run.result.to_string())).collect::<Vec<_>>(),
        "chats": state.chats.iter().map(|chat| json!({
            "cancelled_through": chat.cancelled_through,
            "goal": chat.goal.as_deref().map(crate::goal::Goal::summary),
            "last": chat.messages.last().map(|m| (m.text.clone(), m.reply.clone())),
        })).collect::<Vec<_>>(),
        "bots": state.chats.iter().filter(|chat| crate::bots::defined(state, &chat.id)).map(|chat| chat.id.clone()).collect::<Vec<_>>(),
    })
}

/// Runs `request` on a store holding `state`, saving to a scripted disk.
fn on_store(state: State, request: impl FnOnce(&Store, &Writer)) -> State {
    let store = Store::new(state);
    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    request(&store, &writer);
    store.read(Clone::clone).unwrap()
}
fn call(state: &mut State, name: &str, arguments: Value) -> Value {
    session_http::rpc_with(
        state,
        |_: &mut State| Ok(()),
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
    )["result"]
        .clone()
}

/// An interface: the state after it carried `scope` to `chat`, or `None`
/// when it cannot express the scope.
type Adapter = fn(State, &str, &Scope) -> Option<State>;

/// The web run rows' Cancel button (`POST /cancel-run`).
fn web_button(state: State, _: &str, scope: &Scope) -> Option<State> {
    let run = match scope {
        Scope::Run(run) => run,
        Scope::Current | Scope::All => return None,
    };
    let form = HashMap::from([("id".to_owned(), run.to_string())]);
    Some(on_store(state, |store, writer| {
        let committed = posts::commit(store, posts::Post::Cancel, &form, stage(writer), || {}).unwrap();
        assert!(matches!(committed, crate::store::Commit::Saved(_)));
    }))
}
/// The web DM composer (`POST /dm/ID`).
fn web_composer(state: State, chat: &str, scope: &Scope) -> Option<State> {
    let form = HashMap::from([("message".to_owned(), scope.command())]);
    Some(on_store(state, |store, writer| {
        let committed = session_http::send_commit(store, chat, "", None, &form, stage(writer), || {}).unwrap();
        assert!(matches!(committed, crate::store::Commit::Saved(_)));
    }))
}
/// The TUI and every client that sends chat text with `control.chat.send`.
fn chat_send(mut state: State, chat: &str, scope: &Scope) -> Option<State> {
    let result = call(
        &mut state,
        "control_chat_send",
        json!({"id":chat,"message":scope.command()}),
    );
    assert_ne!(result["isError"], true, "{result}");
    Some(state)
}
/// The MCP `chat_cancel` tool.
fn mcp_tool(state: State, chat: &str, scope: &Scope) -> Option<State> {
    let arguments = match scope {
        Scope::Current => json!({"id":chat}),
        Scope::Run(run) => json!({"id":chat,"run_id":run.as_str()}),
        Scope::All => json!({"id":chat,"all":true}),
    };
    let mut remote = Operator(state);
    crate::mcp_chat::call(&mut remote, "control_chat_cancel", &arguments, Default::default()).unwrap();
    Some(remote.0)
}
/// The operator endpoint in process, as `Hive` reaches it over loopback.
struct Operator(State);
impl crate::mcp_chat::Remote for Operator {
    fn tool(&mut self, name: &str, arguments: Value) -> std::io::Result<Value> {
        let result = call(&mut self.0, name, arguments);
        if result["isError"] == true {
            return Err(std::io::Error::other(result["content"][0]["text"].to_string()));
        }
        Ok(result["structuredContent"]["data"].clone())
    }
}

const ADAPTERS: &[(&str, Adapter)] = &[
    ("web button", web_button),
    ("web composer", web_composer),
    ("chat send (TUI)", chat_send),
    ("MCP chat_cancel", mcp_tool),
];

#[test]
fn every_interface_cancels_the_same_way() {
    for scenario in SCENARIOS {
        // One build, cloned per interface: ids are minted from the clock.
        let (state, chat) = (scenario.build)();
        let scope = (scenario.scope)(&state);
        let before = effects(&state);
        let outcomes = ADAPTERS
            .iter()
            .filter_map(|(name, adapter)| Some((*name, effects(&adapter(state.clone(), &chat, &scope)?))))
            .collect::<Vec<_>>();
        assert!(outcomes.len() >= 3, "{}: too few interfaces express it", scenario.name);
        let (first, expected) = &outcomes[0];
        assert_ne!(expected, &before, "{}: {first} changed nothing", scenario.name);
        for (name, outcome) in &outcomes[1..] {
            assert_eq!(outcome, expected, "{}: {name} differs from {first}", scenario.name);
        }
    }
}

#[test]
fn a_cancel_records_the_command_stops_the_goal_and_marks_the_chat() {
    let (state, chat) = running();
    let run = state.runtime.runs[0].id().clone();
    let after = web_button(state, &chat, &Scope::Run(run.clone())).unwrap();
    let session = &after.chats[0];
    let last = session.messages.last().unwrap();
    assert_eq!(last.text, format!("/cancel {run}"));
    assert_eq!(last.reply, "Stopping the current run…");
    assert!(
        session
            .goal
            .as_deref()
            .unwrap()
            .summary()
            .contains("stopped: cancelled")
    );
    assert!(session.cancelled_through.is_some());
    assert_eq!(after.runtime.runs[0].status, RunStatus::Cancelling);
    assert_eq!(
        after.runtime.notice, "Stopping the current run…",
        "the web shows the reply"
    );
}

#[test]
fn the_web_button_still_cancels_a_run_outside_any_chat() {
    let mut state = State::default();
    state
        .runtime
        .enqueue("Loose task".into(), runtime::RunKind::Task, "test");
    let run = state.runtime.runs[0].id().clone();
    let after = web_button(state, "", &Scope::Run(run)).unwrap();
    assert_eq!(after.runtime.runs[0].status, RunStatus::Cancelled);
    assert_eq!(after.runtime.notice, "Pending run cancelled.");
}

#[test]
fn a_refused_web_cancel_changes_nothing_but_the_notice() {
    let (mut state, _) = running();
    state.runtime.runs[0].status = RunStatus::Completed;
    let run = state.runtime.runs[0].id().clone();
    let before = effects(&state);
    let after = web_button(state, "", &Scope::Run(run)).unwrap();
    assert_eq!(effects(&after), before);
    assert_eq!(after.runtime.notice, "Run is already finished.");
}

/// Who may cancel what is unchanged: a chat command acts as the chat's actor,
/// the web button as the local operator.
#[test]
fn authorization_follows_the_origin() {
    let (mut state, chat) = running();
    let discord = crate::identity::Actor::DiscordDm {
        user_id: "7".parse().unwrap(),
        channel_id: "8".parse().unwrap(),
    };
    // A chat owned by a Discord DM whose binding is missing: its own commands
    // are refused, whatever the scope, and change nothing.
    state.chats[0].actor = discord.clone();
    let run = state.runtime.runs[0].id().clone();
    let before = effects(&state);
    for scope in [Scope::Current, Scope::Run(run.clone()), Scope::All] {
        let mut sent = state.clone();
        let result = call(
            &mut sent,
            "control_chat_send",
            json!({"id":chat,"message":scope.command()}),
        );
        assert_eq!(result["isError"], true, "{scope:?}: {result}");
        assert_eq!(effects(&sent), before, "{scope:?}");
    }
    // The operator's button reaches the same run.
    let after = web_button(state.clone(), &chat, &Scope::Run(run.clone())).unwrap();
    assert_eq!(after.runtime.runs[0].status, RunStatus::Cancelling);
    // An operator chat reaches another actor's run in it, by every scope.
    state.chats[0].actor = crate::identity::Actor::LocalOperator;
    state.runtime.runs.get_mut(&run).unwrap().actor = discord;
    for scope in [Scope::Current, Scope::Run(run.clone()), Scope::All] {
        let mut sent = state.clone();
        let result = call(
            &mut sent,
            "control_chat_send",
            json!({"id":chat,"message":scope.command()}),
        );
        assert_ne!(result["isError"], true, "{scope:?}: {result}");
        assert_eq!(sent.runtime.runs[0].status, RunStatus::Cancelling, "{scope:?}");
    }
}

#[test]
fn the_mcp_tool_maps_its_options_to_scopes() {
    let (state, chat) = running();
    let queued = state.runtime.runs[1].id().clone();
    let mut remote = Operator(state);
    let mut cancel =
        |arguments: Value| crate::mcp_chat::call(&mut remote, "control_chat_cancel", &arguments, Default::default());
    assert!(cancel(json!({"id":chat,"all":true,"run_id":queued.as_str()})).is_err());
    assert!(
        cancel(json!({"id":chat,"run_id":"r 1"})).is_err(),
        "run ids are single tokens"
    );
    assert_eq!(
        cancel(json!({"id":chat,"run_id":queued.as_str()})).unwrap(),
        "Pending run cancelled."
    );
    assert_eq!(cancel(json!({"id":chat})).unwrap(), "Stopping the current run…");
    assert!(
        cancel(json!({"id":chat,"all":true}))
            .unwrap()
            .starts_with("Cancelled 0 run(s)")
    );
    let texts = remote.0.chats[0]
        .messages
        .iter()
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        texts[2..],
        [format!("/cancel {queued}").as_str(), "/cancel", "/cancel all"]
    );
}
