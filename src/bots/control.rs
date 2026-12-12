//! Bot lifecycle control, slash commands, registration, advisor arming, and room links.
use super::*;

/// Typed bot management control shared by `/bot ...` slash commands and
/// `control.bot.manage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Pause,
    Resume,
    Stop,
    RunNow,
    Priority(Priority),
    Threshold(u8),
}

impl Control {
    pub(crate) fn parse_priority(level: &str) -> Result<Priority, &'static str> {
        match level {
            "opportunistic" => Ok(Priority::Opportunistic),
            "normal" => Ok(Priority::Normal),
            "immediate" => Ok(Priority::Immediate),
            _ => Err("Use /bot priority opportunistic, normal or immediate."),
        }
    }

    pub(crate) fn parse_threshold(value: &str) -> Result<u8, &'static str> {
        value
            .parse::<u8>()
            .ok()
            .filter(|v| *v <= 100)
            .ok_or("Use /bot threshold N, with N from 0 to 100.")
    }
}

/// Applies a typed bot control operation, enforcing chat existence and operator
/// `Action::Task` authority.
pub(crate) fn apply_control(state: &mut State, chat: &str, control: Control) -> Result<&'static str, &'static str> {
    apply_control_at(state, chat, control, Now(now_ms()))
}

pub(super) fn apply_control_at(
    state: &mut State,
    chat: &str,
    control: Control,
    now: Now,
) -> Result<&'static str, &'static str> {
    let session = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Chat not found.")?;
    identity::authorize(&session.actor, identity::Action::Task)?;
    let id = bot(chat);
    match control {
        Control::Stop => {
            lifecycle::forget(state, chat);
            let effects = state.bots.supervisor.step(Event::Stop(id), now);
            record(state, effects);
            cancel_queued_turns(state, chat);
            abandon_claims(state, chat, now);
            Ok("Bot stopped. A running turn finishes first.")
        }
        Control::Pause if defined(state, chat) => {
            let effects = state.bots.supervisor.step(Event::Pause(id), now);
            record(state, effects);
            Ok("Bot paused. Events are kept for when it resumes.")
        }
        Control::Resume if defined(state, chat) => {
            let effects = state.bots.supervisor.step(Event::Resume(id), now);
            record(state, effects);
            Ok("Bot resumed.")
        }
        Control::RunNow if defined(state, chat) => {
            let effects = state.bots.supervisor.step(Event::Continue(id), now);
            record(state, effects);
            Ok("Bot run queued now.")
        }
        Control::Priority(priority) if defined(state, chat) => {
            set_priority_at(state, chat, priority, now)?;
            Ok(match priority {
                Priority::Opportunistic => "Bot priority set to opportunistic.",
                Priority::Normal => "Bot priority set to normal.",
                Priority::Immediate => "Bot priority set to immediate.",
            })
        }
        Control::Threshold(threshold) if defined(state, chat) => {
            if threshold > 100 {
                return Err("Use /bot threshold N, with N from 0 to 100.");
            }
            set_surface_threshold_at(state, chat, threshold, now)?;
            Ok("Bot surface threshold updated.")
        }
        Control::Pause | Control::Resume | Control::RunNow | Control::Priority(_) | Control::Threshold(_) => {
            Err("This chat has no bot. Start one with /bot on.")
        }
    }
}

/// `/bot on [every N]`, `/bot off`, `/bot pause` and `/bot resume`. Reached only
/// through the authenticated chat command route, never from room text or tools.
pub(crate) fn command(state: &mut State, chat: &str, option: &str) -> Result<&'static str, &'static str> {
    command_at(state, chat, option, Now(now_ms()))
}
pub(super) fn command_at(state: &mut State, chat: &str, option: &str, now: Now) -> Result<&'static str, &'static str> {
    let session = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Chat not found.")?;
    identity::authorize(&session.actor, identity::Action::Task)?;
    let words = option.split_whitespace().collect::<Vec<_>>();
    match words.as_slice() {
        ["off"] => apply_control_at(state, chat, Control::Stop, now),
        ["pause"] => apply_control_at(state, chat, Control::Pause, now),
        ["resume"] => apply_control_at(state, chat, Control::Resume, now),
        ["priority", level] if defined(state, chat) => {
            apply_control_at(state, chat, Control::Priority(Control::parse_priority(level)?), now)
        }
        ["threshold", value] if defined(state, chat) => {
            apply_control_at(state, chat, Control::Threshold(Control::parse_threshold(value)?), now)
        }
        ["priority", ..] if defined(state, chat) => Err("Use /bot priority opportunistic, normal or immediate."),
        ["threshold", ..] if defined(state, chat) => Err("Use /bot threshold N, with N from 0 to 100."),
        ["priority" | "threshold", ..] => Err("This chat has no bot. Start one with /bot on."),
        ["allow", id] => decide(state, id, true, Some(chat), now),
        ["deny", id] => decide(state, id, false, Some(chat), now),
        [] | ["on"] | ["on", "every", _] | ["every", _] => {
            let minutes = match words.last() {
                Some(value) if words.len() > 1 => Some(
                    value
                        .parse::<u64>()
                        .ok()
                        .filter(|m| (1..=MAX_INTERVAL_MINUTES).contains(m))
                        .ok_or("Use /bot on every N, with N from 1 to 1440 minutes.")?,
                ),
                _ => None,
            };
            start(state, chat, minutes, true, now)
        }
        _ => Err("Use /bot on [every N], /bot pause, /bot resume or /bot off."),
    }
}

pub(super) fn start(
    state: &mut State,
    chat: &str,
    minutes: Option<u64>,
    room: bool,
    now: Now,
) -> Result<&'static str, &'static str> {
    let fresh = !defined(state, chat);
    if crate::rooms::listening(state, chat) {
        return Err("Room listening is on. Stop it with /listen off before starting a bot.");
    }
    let session = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Chat not found.")?;
    let origin = state
        .runtime
        .runs
        .iter()
        .rev()
        .find(|run| run.chat_id.as_deref() == Some(chat) && run.actor == session.actor)
        .ok_or("Give this chat a task before starting a bot.")?;
    identity::authorize(&session.actor, origin.action)?;
    if crate::delegation::is_judge(origin) {
        return advise(state, chat, minutes, now);
    }
    let bootstrap = fresh
        && matches!(origin.status, RunStatus::Running | RunStatus::Completed)
        && origin.attempts.last().is_some_and(|attempt| {
            !attempt.review_only && attempt.workspace_id.as_deref().is_some_and(crate::chat::valid_id)
        });
    let schedule = minutes.map(|minutes| Source::Timer {
        every_ms: minutes * 60_000,
    });
    define(state, chat, schedule, room, fresh, now)?;
    if bootstrap {
        let effects = state.bots.supervisor.step(Event::Continue(bot(chat)), now);
        record(state, effects);
    }
    Ok("Bot started. It sleeps until room messages or its timer wake it.")
}

pub(super) fn define(
    state: &mut State,
    chat: &str,
    schedule: Option<Source>,
    room: bool,
    fresh: bool,
    now: Now,
) -> Result<(), &'static str> {
    let mut sources = Vec::new();
    if let Some(room) = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .and_then(|session| session.room.as_deref())
        .filter(|linked| room && crate::rooms::valid(linked))
    {
        sources.push(Source::Topic(self::room(room)));
    }
    if let Some(schedule) = schedule {
        sources.push(schedule);
    }
    sources.extend(watch_sources(state, chat));
    if sources.is_empty() {
        return Err("Link a room, start a watch or give an interval, for example /bot on every 10.");
    }
    let had_room = state
        .bots
        .supervisor
        .definitions()
        .find(|d| d.chat.0 == chat)
        .is_some_and(|d| {
            d.sources
                .iter()
                .any(|s| matches!(s, Source::Topic(t) if t.kind == "room"))
        });
    crate::rooms::ensure_inbox(state, chat)?;
    if fresh || (!had_room && room) {
        crate::rooms::start_at_edge(state, chat)?;
    }
    if state.bots.supervisor.definitions().next().is_none() {
        state.bots.room_cursor = state.collective.posts.len();
    }
    let (priority, surface_threshold) = if fresh {
        (Priority::Normal, 0)
    } else {
        state
            .bots
            .supervisor
            .definitions()
            .find(|d| d.chat.0 == chat)
            .map_or((Priority::Normal, 0), |d| (d.priority, d.surface_threshold))
    };
    let definition = Definition {
        bot: bot(chat),
        chat: ChatId(chat.into()),
        sources,
        budget: Budget {
            cooldown_ms: COOLDOWN_MS,
            window_ms: WINDOW_MS,
            turns_per_window: TURNS_PER_WINDOW,
        },
        restart: Restart::Permanent,
        defer_ms: Some(digest_ms(state)),
        priority,
        surface_threshold,
    };
    definition.validate()?;
    let effects = state.bots.supervisor.step(Event::Define(definition), now);
    record(state, effects);
    if state.bots.supervisor.status(&bot(chat)) == Some(Status::Stopping) {
        return Err("The previous bot is still finishing its turn. Try again shortly.");
    }
    if (fresh || (!had_room && room))
        && let Some(name) = state
            .chats
            .iter()
            .find(|c| c.id == chat)
            .and_then(|c| c.room.as_deref())
    {
        let effects = state.bots.supervisor.step(
            Event::StartAt {
                bot: bot(chat),
                topic: self::room(name),
                after: state.collective.posts.len() as u64,
            },
            now,
        );
        record(state, effects);
    }
    Ok(())
}

/// A read-only judge runs as its team's advisor: a persistent bot whose only
/// source is the lifecycle topic of its task tree. It gets no room inbox, watch,
/// timer or grant; approval (or the operator's `/bot on`) is the authority.
///
/// In a tree whose operator-owned root selected the antibody lens, the judge
/// runs as an antibody instead: it hears the node topic (pathological facts
/// about every team) and may take a patrol timer.
pub(super) fn advise(
    state: &mut State,
    chat: &str,
    minutes: Option<u64>,
    now: Now,
) -> Result<&'static str, &'static str> {
    let team = root(state, chat)
        .filter(|team| *team != chat)
        .ok_or("An advisor must belong to a spawned task tree.")?
        .to_owned();
    // The mode is the captured persona's visibility (else the root's opt-in);
    // each mode keeps its own opt-in gene gate.
    let antibody = crate::personas::observes_node(state, chat);
    if minutes.is_some() && !antibody {
        return Err("A team observer wakes on its team's questions, facts or completion; it takes no timer.");
    }
    if antibody && crate::personas::observer_offered(state, chat) == Some(false) {
        return Err(ANTIBODY_OFF);
    }
    // An acceptance persona (its DNA offers `team.acceptance`) hears only
    // its team's completion; a monitor persona (`team.monitor`) its host
    // facts. Any other team judge is the advisor members ask: it hears none.
    // Each needs its own gene on the root.
    let tool = if antibody {
        ANTIBODY_TOOL
    } else {
        team_gate(state, chat)?
    };
    let (acceptance, monitor) = (tool == ACCEPTANCE_TOOL, tool == MONITOR_TOOL);
    let mut sources = if antibody {
        vec![lifecycle::node_source()]
    } else if acceptance {
        vec![lifecycle::done_source(&team)]
    } else if monitor {
        vec![lifecycle::source(&team)]
    } else {
        vec![lifecycle::ask_source(&team)]
    };
    if let Some(minutes) = minutes {
        sources.push(Source::Timer {
            every_ms: minutes * 60_000,
        });
    }
    let definition = Definition {
        bot: bot(chat),
        chat: ChatId(chat.into()),
        sources,
        budget: Budget {
            cooldown_ms: COOLDOWN_MS,
            window_ms: WINDOW_MS,
            turns_per_window: TURNS_PER_WINDOW,
        },
        restart: Restart::Permanent,
        defer_ms: Some(digest_ms(state)),
        priority: Priority::Normal,
        surface_threshold: 0,
    };
    definition.validate()?;
    if state.bots.supervisor.definitions().next().is_none() {
        state.bots.room_cursor = state.collective.posts.len();
    }
    let effects = state.bots.supervisor.step(Event::Define(definition), now);
    record(state, effects);
    if state.bots.supervisor.status(&bot(chat)) == Some(Status::Stopping) {
        return Err("The previous bot is still finishing its turn. Try again shortly.");
    }
    Ok(if antibody {
        "Antibody started. It sleeps until pathological facts about any team, or its patrol timer, wake it."
    } else if acceptance {
        "Acceptance check started. It sleeps until its team goes quiet with every claim done."
    } else if monitor {
        "Monitor started. It sleeps until host facts about its team wake it."
    } else {
        "Advisor started. It sleeps until a member of its team asks it."
    })
}

/// A bot whose unlinked chat links itself to a room by posting also hears
/// that room, with the inbox room tools read.
pub(crate) fn link_room(state: &mut State, chat: &str, name: &str) -> Result<(), &'static str> {
    let Some(definition) = state.bots.supervisor.definitions().find(|d| d.chat.0 == chat).cloned() else {
        return Ok(());
    };
    crate::rooms::ensure_inbox(state, chat)?;
    let mut sources = definition
        .sources
        .into_iter()
        .filter(|s| !matches!(s, Source::Topic(t) if t.kind == "room"))
        .collect::<Vec<_>>();
    sources.push(Source::Topic(room(name)));
    let effects = state
        .bots
        .supervisor
        .step(Event::Define(Definition { sources, ..definition }), Now(now_ms()));
    record(state, effects);
    let effects = state.bots.supervisor.step(
        Event::StartAt {
            bot: bot(chat),
            topic: room(name),
            after: state.collective.posts.len() as u64,
        },
        Now(now_ms()),
    );
    record(state, effects);
    Ok(())
}

pub(crate) fn set_priority_at(state: &mut State, chat: &str, priority: Priority, now: Now) -> Result<(), &'static str> {
    let definition = state
        .bots
        .supervisor
        .definitions()
        .find(|d| d.chat.0 == chat)
        .cloned()
        .ok_or("This chat has no bot.")?;
    let next = Definition { priority, ..definition };
    next.validate()?;
    let effects = state.bots.supervisor.step(Event::Define(next), now);
    record(state, effects);
    Ok(())
}

pub(crate) fn set_surface_threshold_at(
    state: &mut State,
    chat: &str,
    surface_threshold: u8,
    now: Now,
) -> Result<(), &'static str> {
    let definition = state
        .bots
        .supervisor
        .definitions()
        .find(|d| d.chat.0 == chat)
        .cloned()
        .ok_or("This chat has no bot.")?;
    let next = Definition {
        surface_threshold,
        ..definition
    };
    next.validate()?;
    let effects = state.bots.supervisor.step(Event::Define(next), now);
    record(state, effects);
    Ok(())
}

/// Arms a one-shot wake: a temporary bot on the chat's watches that ends after
/// one turn. Returns false when the chat already runs as a bot.
pub(crate) fn arm(state: &mut State, chat: &str) -> Result<bool, &'static str> {
    arm_at(state, chat, Now(now_ms()))
}
pub(super) fn arm_at(state: &mut State, chat: &str, now: Now) -> Result<bool, &'static str> {
    let id = bot(chat);
    let restart = state
        .bots
        .supervisor
        .definitions()
        .find(|d| d.bot == id)
        .map(|d| d.restart);
    if let Some(restart) = restart {
        let rearm = restart == Restart::Temporary && state.bots.supervisor.status(&id) == Some(Status::WaitingTurn);
        if rearm {
            let effects = state.bots.supervisor.step(Event::Rearm(id), now);
            record(state, effects);
        }
        return Ok(rearm);
    }
    let sources = watch_sources(state, chat);
    if sources.is_empty() {
        return Err("Start a watch before arming a wake.");
    }
    for w in state.watches.iter_mut().filter(|w| w.chat == chat) {
        w.lines = 0;
        if let Some(notifications) = &mut w.notifications {
            notifications.pending = 0;
        }
        w.exits.clear();
        w.gap = None;
    }
    if state.bots.supervisor.definitions().next().is_none() {
        state.bots.room_cursor = state.collective.posts.len();
    }
    let definition = Definition {
        bot: bot(chat),
        chat: ChatId(chat.into()),
        sources,
        budget: Budget {
            cooldown_ms: 0,
            window_ms: WINDOW_MS,
            turns_per_window: 1,
        },
        restart: Restart::Temporary,
        defer_ms: None,
        priority: Priority::Normal,
        surface_threshold: 0,
    };
    let effects = state.bots.supervisor.step(Event::Define(definition), now);
    record(state, effects);
    Ok(true)
}
