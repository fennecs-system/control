use super::*;
use crate::State;

fn chat_with_turns(statuses: &[RunStatus]) -> (State, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    for (index, status) in statuses.iter().enumerate() {
        crate::chat::send(&mut state, &chat, &format!("Turn {index}"), "test").unwrap();
        state.runtime.runs[index].status = status.clone();
    }
    (state, chat)
}
fn planned(state: &State, cancel: Cancel) -> Result<Plan, &'static str> {
    plan(cancel, &state.runtime.runs, &state.chats, |_| false)
}
fn id(state: &State, index: usize) -> RunId {
    state.runtime.runs[index].id().clone()
}

#[test]
fn scopes_parse_from_and_render_to_the_command() {
    for (argument, scope) in [
        ("", Scope::Current),
        ("  ", Scope::Current),
        ("all", Scope::All),
        (" r-1 ", Scope::Run("r-1".into())),
    ] {
        assert_eq!(Scope::parse(argument), scope);
    }
    for scope in [Scope::Current, Scope::All, Scope::Run("r-1".into())] {
        let command = scope.command();
        let argument = command.strip_prefix("/cancel").unwrap();
        assert_eq!(Scope::parse(argument), scope, "{command}");
    }
}

#[test]
fn current_prefers_the_running_turn_then_the_oldest_queued() {
    let (state, chat) = chat_with_turns(&[RunStatus::Queued, RunStatus::Running]);
    let current = |state: &State| {
        planned(
            state,
            Cancel::Chat {
                chat: chat.clone(),
                scope: Scope::Current,
            },
        )
        .unwrap()
    };
    let plan = current(&state);
    assert_eq!(plan.runs, [id(&state, 1)]);
    assert_eq!(plan.reply, Reply::Stopping);
    assert_eq!(plan.marked, std::slice::from_ref(&chat));
    assert_eq!(plan.through, state.runtime.runs[1].queue_order);
    assert_eq!(plan.record.as_ref().unwrap().command, "/cancel");
    let (state, chat) = chat_with_turns(&[RunStatus::Completed, RunStatus::Queued, RunStatus::Queued]);
    let plan = planned(
        &state,
        Cancel::Chat {
            chat,
            scope: Scope::Current,
        },
    )
    .unwrap();
    assert_eq!(plan.runs, [id(&state, 1)]);
    assert_eq!(plan.reply, Reply::Cancelled);
}

#[test]
fn a_run_button_is_the_chat_command_as_the_operator() {
    let (state, chat) = chat_with_turns(&[RunStatus::Running, RunStatus::Queued]);
    let queued = id(&state, 1);
    let button = planned(&state, Cancel::Run(queued.clone())).unwrap();
    let command = planned(
        &state,
        Cancel::Chat {
            chat,
            scope: Scope::Run(queued.clone()),
        },
    )
    .unwrap();
    assert_eq!(button, command, "the chat's actor is the operator here");
    assert_eq!(button.record.unwrap().command, format!("/cancel {queued}"));
}

#[test]
fn refusals_name_why() {
    let (mut state, chat) = chat_with_turns(&[RunStatus::Completed]);
    let done = id(&state, 0);
    assert_eq!(planned(&state, Cancel::Run("missing".into())), Err("Run not found."));
    assert_eq!(
        planned(&state, Cancel::Run(done.clone())),
        Err("Run is already finished.")
    );
    for scope in [Scope::Current, Scope::Run(done)] {
        assert_eq!(
            planned(
                &state,
                Cancel::Chat {
                    chat: chat.clone(),
                    scope
                }
            ),
            Err("No matching pending run in this chat.")
        );
    }
    assert_eq!(
        planned(
            &state,
            Cancel::Chat {
                chat: "missing".into(),
                scope: Scope::All
            }
        ),
        Err("Chat not found.")
    );
    // A run elsewhere is not this chat's.
    let other = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &other, "Elsewhere", "test").unwrap();
    assert!(
        planned(
            &state,
            Cancel::Chat {
                chat,
                scope: Scope::Run(id(&state, 1))
            }
        )
        .is_err()
    );
}

#[test]
fn a_run_outside_any_chat_records_nothing() {
    let mut state = State::default();
    state
        .runtime
        .enqueue("Loose".into(), crate::runtime::RunKind::Task, "test");
    let plan = planned(&state, Cancel::Run(id(&state, 0))).unwrap();
    assert_eq!(plan.record, None);
    assert!(plan.marked.is_empty());
    assert_eq!(plan.actor, Actor::LocalOperator);
}

#[test]
fn all_reaches_spawned_chats_their_bots_and_only_the_actors_runs() {
    let (mut state, lead) = chat_with_turns(&[RunStatus::Completed]);
    let child = crate::chat::create(&mut state);
    state.chats[1].parent_chat = Some(lead.clone());
    crate::chat::send(&mut state, &child, "Work", "test").unwrap();
    crate::chat::send(&mut state, &child, "More", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Running;
    let other = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &other, "Elsewhere", "test").unwrap();
    let discord = Actor::DiscordDm {
        user_id: "7".parse().unwrap(),
        channel_id: "8".parse().unwrap(),
    };
    let all = |state: &State| {
        plan(
            Cancel::Chat {
                chat: lead.clone(),
                scope: Scope::All,
            },
            &state.runtime.runs,
            &state.chats,
            |chat| chat == child,
        )
        .unwrap()
    };
    let plan = all(&state);
    assert_eq!(plan.runs, [id(&state, 1), id(&state, 2)]);
    assert_eq!(plan.marked, [lead.clone(), child.clone()]);
    assert_eq!(plan.bots, std::slice::from_ref(&child));
    assert_eq!(
        plan.reply,
        Reply::All {
            runs: 2,
            bots: 1,
            chats: 2
        }
    );
    // A chat that is not the operator's reaches only its actor's runs.
    state.chats[0].actor = discord.clone();
    let more = id(&state, 2);
    state.runtime.runs.get_mut(&more).unwrap().actor = discord;
    assert_eq!(all(&state).runs, [id(&state, 2)]);
}
