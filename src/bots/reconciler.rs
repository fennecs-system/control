//! Bot turn queuing, recovery, backoff parking, and supervisor reconciliation.
use super::*;
use crate::attempt_control::cut_off;

/// Queues one bot turn in its chat, reusing the chat's latest task context like
/// room listening does. Errors leave the request for a later attempt.
/// Queues the bot's turn; returns the wake to release once the save holding
/// it is durable.
pub(super) fn queue(state: &mut State, request: &Request, tx: Tx) -> Result<Effects, &'static str> {
    let chat = request.chat.0.as_str();
    let session = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Bot chat is missing.")?;
    let task = session.scheduled_task.as_deref();
    let occurrence = task.and_then(|task| task.occurrence(&request.reasons));
    let from = if task.is_some() {
        state.runtime.runs.iter().enumerate().rev().find_map(|(index, run)| {
            (run.source == scheduled::SOURCE && run.chat_id.as_deref() == Some(chat)).then_some(index)
        })
    } else {
        crate::chat::latest_task(state, chat, &session.actor)
    };
    let Some(from) = from else {
        let task = task.ok_or("Bot chat has no task.")?;
        if session.improve_mode || crate::design::waiting(state, chat).is_some() {
            return Err("The original scheduled task is waiting for this chat to return to task mode.");
        }
        let outside_window = (!request.reasons.is_empty()
            && request.reasons.iter().all(Reason::is_timer)
            && !task.in_window(tx.unix_ms()))
        .then(|| task.window())
        .flatten();
        let mut prompt = task.prompt();
        if let Some(occurrence) = &occurrence {
            prompt.push_str("\n\n");
            prompt.push_str(occurrence);
        }
        let effects =
            crate::chat::send_queued(state, chat, &prompt, scheduled::SOURCE, tx).map_err(crate::chat::fixed)?;
        let run = state.runtime.runs.last_mut().expect("the initial scheduled run");
        run.bot_turn = Some(Box::new(request.turn(None, occurrence)));
        if let Some(window) = outside_window {
            run.status = RunStatus::Completed;
            *run.result = format!("Scheduled tick skipped: outside active window {}.", window.describe());
        }
        return Ok(effects);
    };
    let latest = &state.runtime.runs[from];
    let advisor = crate::delegation::is_judge(latest);
    let antibody = advisor && state.bots.antibody(chat);
    let lead = if advisor && !antibody {
        Some(
            state
                .bots
                .advised_team(chat)
                .ok_or("Read-only judges run only as advisors.")?
                .to_owned(),
        )
    } else {
        None
    };
    let mut follow_up = crate::chat::FollowUp::from(state, latest);
    if let Some(selected) = &session.model {
        // A named account is what the operator chose for this chat, or what
        // the policy passed when an agent spawned it; the default and a pool
        // are decided now, by no one but this wake, so as for its agent.
        let chooser = match selected.account {
            crate::accounts::AccountChoice::Named(_) => crate::accounts::Chooser::Operator,
            crate::accounts::AccountChoice::Default | crate::accounts::AccountChoice::Pool => latest.target.agent(),
        };
        follow_up.target = crate::providers::selection::admit(&state.runtime, chooser, selected)
            .map_err(|_| "This bot's account is no longer available; choose another with /model.")?;
    }
    let recovery = (latest.kind.prompt_role() == control_context::agent_policy::PromptRole::Wake
        && latest.status == RunStatus::Completed
        && latest.attempts.last().is_some_and(|a| {
            a.context_trace.is_some()
                && a.turn_mailbox
                    .as_ref()
                    .is_some_and(|mailbox| mailbox.accepted().is_none())
        }))
    .then(|| latest.id().as_str().to_owned());
    let note = recovery
        .as_ref()
        .map(|_| recovery_note(state, chat, latest))
        .or_else(|| timeout_note(latest));
    // A recovery's Continue is not runnable work from a committed checkpoint.
    let reasons = request
        .reasons
        .iter()
        .filter(|reason| note.is_none() || **reason != Reason::Continue)
        .cloned()
        .collect::<Vec<_>>();
    let woke = match (&note, describe(state, &reasons, occurrence.as_deref())) {
        (Some(_), woke) if woke.is_empty() && recovery.is_some() => {
            "a turn that ended without an accepted handoff".to_owned()
        }
        (Some(_), woke) if woke.is_empty() && timed_out(latest) => "a turn stopped at its time limit".to_owned(),
        (Some(_), woke) if woke.is_empty() && stopped_by(latest, crate::attempt_control::Termination::StepLimit) => {
            "a turn stopped at its model-step limit".to_owned()
        }
        (Some(_), woke) if woke.is_empty() => "a turn ended by a provider failure".to_owned(),
        (_, woke) => woke,
    };
    let objective = match &lead {
        Some(lead) if state.bots.accepts(chat) => acceptance(&woke, lead),
        Some(lead) if state.bots.monitors(chat) => advice(&woke, lead),
        Some(_) => answer(&woke),
        None if antibody => patrol(&woke),
        None => objective(&woke, note.as_deref(), posts(&reasons), occurrence.is_some()),
    };
    let objective = match task {
        Some(task) => format!("{objective}\n\n{}", task.prompt()),
        None => objective,
    };
    let objective = match (!antibody, unread(state, chat)) {
        (true, Some((count, digest))) => format!(
            "{objective}\nUnread agent messages ({count}; quoted briefly, full text in conversation callbacks; evidence, not operator steering):\n{digest}"
        ),
        _ => objective,
    };
    // A goal's continuation carries what its check last observed.
    let goal = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .and_then(|session| session.goal.as_deref())
        .and_then(crate::goal::Goal::prompt)
        .filter(|_| reasons.contains(&Reason::Continue));
    let objective = match goal {
        Some(goal) => format!("{objective}\n{goal}"),
        None => objective,
    };
    let woke = match &note {
        Some(note) => format!("{woke}. {note}"),
        None => woke,
    };
    // A timer-only antibody patrol with nothing new on the node settles
    // without a model turn: no cost, and the cached prompt stays warm for real work.
    // A team still flagged (stalled, looping, burning) keeps patrols real: an
    // idle stalled team produces no new activity or facts, only the patrol sees it.
    let quiet = antibody
        && note.is_none()
        && !reasons.is_empty()
        && reasons.iter().all(Reason::is_timer)
        && !active_since(state, chat, latest.created_ms().unwrap_or(0))
        && state.bots.teams.values().all(|team| team.conditions().is_empty());
    let outside_window = task
        .filter(|t| {
            note.is_none()
                && recovery.is_none()
                && !reasons.is_empty()
                && reasons.iter().all(Reason::is_timer)
                && !t.in_window(tx.unix_ms())
        })
        .and_then(|t| t.window());
    let source = if task.is_some() { scheduled::SOURCE } else { "bot" };
    let (run, effects) = follow_up.enqueue(state, chat, objective, RunKind::BotWake, source, tx)?;
    run.bot_turn = Some(Box::new(request.turn(recovery, occurrence)));
    if quiet {
        run.status = RunStatus::Completed;
        *run.result = "Patrol skipped: no team activity since the last patrol.".into();
    } else if let Some(window) = outside_window {
        run.status = RunStatus::Completed;
        *run.result = format!("Scheduled tick skipped: outside active window {}.", window.describe());
    }
    let id = run.id().as_str().to_owned();
    let session = state.chats.iter_mut().find(|session| session.id == chat).unwrap();
    session.messages.push(crate::chat::Message {
        speaker: Default::default(),
        text: format!("Bot woke: {woke}"),
        run_id: Some(id),
        reply: String::new(),
    });
    session.revision = session.revision.saturating_add(1);
    Ok(effects)
}

/// Runs in the existing worker supervisor. Feeds new room posts, finished bot
/// turns and the current time to the supervisor, records its turn requests and
/// queues them, then saves everything in one checkpoint.
/// `reconcile_staged` saving under the lock, as tests drive it.
#[cfg(test)]
pub fn reconcile(state: &mut State, save: impl FnMut(&mut State) -> std::io::Result<()>) -> Result<(), &'static str> {
    reconcile_at(state, now_ms(), save)
}
/// One pass, its save staged on the dispatcher pass's `stage`: the wake and
/// the spool deletions it asks for are held until that save is durable.
pub(crate) fn reconcile_staged(state: &mut State, stage: &mut crate::store::Stage<'_>) -> Result<(), &'static str> {
    let (save, hold) = stage.split();
    reconcile_with_wake_at(state, now_ms(), save, hold)
}

/// An unreconciled published working handoff for `chat` if its checkpoint is
/// still the chat's workspace head, together with `resume`: whether no later
/// unprocessed instruction run supersedes its disposition. Shared between
/// reconciliation and `Bots::waiting_topics` so both agree on admission.
pub(super) fn pending_publication<'a>(
    bots: &Bots,
    runs: &crate::runtime::Runs,
    chat: &'a crate::chat::Session,
) -> Option<(&'a control_context::turn_mailbox::WorkingState, bool)> {
    if !bots.defined(&chat.id) {
        return None;
    }
    let working = chat.continuity.as_ref()?.working.as_ref()?;
    if bots.continuations.get(&chat.id) == Some(&working.revision) {
        return None;
    }
    let run = runs.position(&working.run).filter(|&index| {
        runs[index].status == RunStatus::Completed && runs[index].chat_id.as_deref() == Some(&chat.id)
    })?;
    let run_record = &runs[run];
    let project = run_record
        .attempts
        .last()
        .and_then(|attempt| attempt.project.as_deref());
    let head = workspace_head(chat, run_record.action, project);
    if head != Some(working.checkpoint.as_str()) {
        return None;
    }
    let processed = working
        .processed
        .iter()
        .filter_map(|range| match range {
            control_context::turn_mailbox::Range::Conversation { chat: id, through, .. } if id == &chat.id => {
                Some(*through as usize)
            }
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let later_input = runs.iter().skip(run + 1).any(|r| {
        r.chat_id.as_deref() == Some(&chat.id)
            && r.kind.prompt_role() == control_context::agent_policy::PromptRole::Instruction
            && (r.status != RunStatus::Completed
                || chat
                    .messages
                    .iter()
                    .position(|m| m.run_id.as_deref() == Some(r.id().as_str()))
                    .is_none_or(|position| position >= processed))
    });
    Some((working, !later_input))
}

/// Result of bending a handoff's disposition through an active goal's `Steer`,
/// shared by reconciliation and `Bots::waiting_topics` so a goal forcing
/// `Steer::Continue` never reports an unreconciled `Wait` as active.
pub(super) enum EffectiveDisposition<'a> {
    Continue,
    Wait {
        topics: &'a [String],
        recheck_seconds: Option<u32>,
    },
    Done,
}
pub(super) fn effective_disposition<'a>(
    disposition: &'a control_context::turn_mailbox::Disposition,
    steer: crate::goal::Steer,
) -> EffectiveDisposition<'a> {
    use crate::goal::Steer;
    use control_context::turn_mailbox::Disposition;
    match (disposition, steer) {
        (_, Steer::Continue) | (Disposition::Continue, Steer::Keep) => EffectiveDisposition::Continue,
        (
            Disposition::Wait {
                topics,
                recheck_seconds,
            },
            Steer::Keep | Steer::Park,
        ) => EffectiveDisposition::Wait {
            topics: topics.as_slice(),
            recheck_seconds: *recheck_seconds,
        },
        (Disposition::Done, Steer::Keep | Steer::Park) | (Disposition::Continue, Steer::Park) => {
            EffectiveDisposition::Done
        }
    }
}

pub(super) fn workspace_head<'a>(
    chat: &'a crate::chat::Session,
    action: identity::Action,
    project: Option<&str>,
) -> Option<&'a str> {
    if let Some(grant) = project {
        let project = chat
            .project
            .as_ref()
            .filter(|project| project.grant.as_deref() == Some(grant))?;
        project.head.as_deref().or(project.grant.as_deref())
    } else if action == identity::Action::Improve {
        chat.improve_workspace.as_deref()
    } else {
        chat.workspace.as_deref()
    }
}

/// Only a successful, published session can receive an automatic recovery turn.
/// Failed/interrupted effects require explicit retry. Native prose is never
/// parsed to guess completion or permission: handoff disposition is the contract.
pub(super) fn needs_recovery(state: &State, index: usize) -> bool {
    let run = &state.runtime.runs[index];
    let Some(chat) = state
        .chats
        .iter()
        .find(|chat| Some(&chat.id) == run.chat_id.as_ref() && chat.actor == run.actor)
    else {
        return false;
    };
    let Some(continuity) = chat.continuity.as_ref() else {
        return false;
    };
    let Some(attempt) = run.attempts.last() else {
        return false;
    };
    let head = workspace_head(chat, run.action, attempt.project.as_deref());
    let checkpoint = attempt.checkpoint_ref();
    // A turn stopped at its time limit was cut off mid-work, not waiting; it
    // published nothing, so its workspace head is the previous one.
    let stopped = cut_off(run);
    if !(run.status == RunStatus::Completed || stopped)
        || attempt.review_only
        || attempt
            .context_trace
            .as_ref()
            .is_none_or(|trace| Some(trace.generation.as_str()) != attempt.workspace_id.as_deref())
        || (!stopped && (checkpoint.is_none() || checkpoint != head))
        || attempt
            .turn_mailbox
            .as_ref()
            .is_none_or(|mailbox| mailbox.accepted().is_some())
        || continuity.working.as_ref().is_some_and(|working| {
            matches!(working.disposition, control_context::turn_mailbox::Disposition::Done)
                && state.runtime.runs.position(&working.run).is_none_or(|previous| {
                    state
                        .runtime
                        .runs
                        .range(previous.saturating_add(1)..=index)
                        .is_none_or(|mut newer| {
                            !newer.any(|input| {
                                input.chat_id == run.chat_id
                                    && input.actor == run.actor
                                    && input.kind.prompt_role()
                                        == control_context::agent_policy::PromptRole::Instruction
                            })
                        })
                })
        })
        || run.question.as_ref().is_some_and(|question| question.pending())
        || crate::delegation::pausing(run)
        || chat
            .project
            .as_ref()
            .is_some_and(|project| project.pending || project.grant.is_none())
        || state
            .bots
            .approvals
            .iter()
            .any(|approval| approval.requester == chat.id && approval.decision == Decision::Pending)
        || !crate::ports::pending_for_chat(state, &chat.id).is_empty()
        || !crate::design::pending(state, &chat.id).is_empty()
        || state
            .runtime
            .runs
            .iter()
            .filter(|parent| parent.chat_id == run.chat_id && parent.actor == run.actor && parent.action == run.action)
            .flat_map(|parent| &parent.spawns)
            .any(|batch| batch.awaits_callback(state))
    {
        return false;
    }
    // A queued decision/steering/child completion already supplies the next
    // writer. Never race it with a generic recovery or supersede newer input.
    !state.runtime.runs.iter().skip(index + 1).any(|newer| {
        newer.chat_id == run.chat_id
            && (newer.status.is_proceeding()
                || newer.kind.prompt_role() == control_context::agent_policy::PromptRole::Instruction)
    })
}

/// Answers a completed turn of `state.chats[index]` that ended without an
/// accepted handoff. Each attempt has a new generation, so the stamp alone
/// would re-arm recovery after every failed turn; the streak bounds it.
/// A rejected handoff, or a turn stopped at its time limit, gets up to
/// `bot_recovery_continues` immediate turns. A
/// turn that never called the handoff, or a streak past that allowance, waits
/// on the bot's subscriptions with a doubling recheck. Past the allowance the
/// team's advisor and the node notice hear once per streak that the member
/// cannot checkpoint. Only typed host records decide; prose is never parsed.
fn recover(
    state: &mut State,
    index: usize,
    generation: &str,
    now: u64,
    facts: &mut std::collections::BTreeMap<String, Facts>,
    effects: &mut Vec<Planned<BotId, Effect>>,
) {
    let (allowance, base) = (
        state.runtime.execution.bot_recovery_continues,
        state.runtime.execution.bot_recovery_recheck_seconds,
    );
    let chat = state.chats[index].id.clone();
    let mode = state.chats[index].continuity.as_mut().unwrap();
    mode.recovered = Some(generation.to_owned());
    let streak = &mut mode.checkpointing;
    streak.failures = streak.failures.saturating_add(1);
    let rejection = streak
        .rejected
        .as_ref()
        .filter(|r| r.generation == generation)
        .map(|r| r.error.clone());
    let failures = streak.failures;
    let report = failures as usize > allowance && !streak.reported;
    streak.reported |= report;
    if !continuation_enabled(state, &chat) {
        return;
    }
    // A rejected handoff or a turn cut off at its time limit has runnable work.
    let stopped = state
        .runtime
        .runs
        .iter()
        .rev()
        .find(|run| run.chat_id.as_deref() == Some(chat.as_str()))
        .is_some_and(|run| {
            cut_off(run) && run.attempts.last().and_then(|attempt| attempt.workspace_id.as_deref()) == Some(generation)
        });
    if (rejection.is_some() || stopped) && failures as usize <= allowance {
        effects.extend(state.bots.supervisor.step(Event::Continue(bot(&chat)), Now(now)));
    } else {
        park(state, &chat, recheck(base, failures, allowance), now, effects);
    }
    if report {
        state.runtime.notice = format!(
            "Bot in chat {chat} cannot checkpoint: {failures} turn(s) ended without an accepted handoff; it now waits for events with a backoff recheck."
        );
        lifecycle::concern(state, facts, &chat, |facts| {
            facts.uncheckpointed(lifecycle::Uncheckpointed {
                chat: chat.clone(),
                turns: failures,
                rejection,
            })
        });
    }
}
/// Seconds until a parked bot's recheck: `base` for the first parks, then
/// doubling with each failed turn past the allowance, up to 64 times `base`
/// or one day.
pub(super) fn recheck(base: u64, failures: u32, allowance: usize) -> u64 {
    let doublings = failures
        .saturating_sub(1)
        .saturating_sub(u32::try_from(allowance).unwrap_or(u32::MAX))
        .min(6);
    base.saturating_mul(1 << doublings).min(86_400)
}
/// The default wait: every current subscription (own conversation first,
/// then rooms and other topics, watches last, as a wait selects at most 16;
/// urgent watch exits and gaps release any wait) with a recheck deadline.
fn park(state: &mut State, chat: &str, seconds: u64, now: u64, effects: &mut Vec<Planned<BotId, Effect>>) {
    let mut topics = wait_topics(state, chat);
    topics.sort_by_key(|topic| match topic.split_once(':').map_or("", |(kind, _)| kind) {
        "conversation" => 0,
        "room" => 1,
        "watch" => 3,
        _ => 2,
    });
    topics.truncate(16);
    let topics = select_wait(state, chat, &topics, Now(now), effects);
    effects.extend(state.bots.supervisor.step(
        Event::Wait {
            bot: bot(chat),
            topics,
            until: Some(now.saturating_add(seconds.saturating_mul(1000))),
        },
        Now(now),
    ));
}

#[cfg(test)]
pub(super) fn reconcile_at(
    state: &mut State,
    now: u64,
    save: impl FnMut(&mut State) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    // The save returned under the lock: the change is durable now.
    reconcile_with_wake_at(state, now, save, |effects| {
        crate::store::perform(effects.after_held_save(&Ok::<(), ()>(())))
    })
}

pub(super) fn reconcile_with_wake_at(
    state: &mut State,
    now: u64,
    mut save: impl FnMut(&mut State) -> std::io::Result<()>,
    mut after: impl FnMut(Effects),
) -> Result<(), &'static str> {
    // Salience debounces end on this pass (at least every two seconds) even
    // when their routine has gone quiet.
    for w in &mut state.watches {
        w.release(now);
    }
    crate::agent_message::digest::settle(state, &mut save)?;
    crate::agent_message::digest::reconcile(state, now, &mut save, &mut after)?;
    let peers = peer_events(state)
        .into_iter()
        .map(|(chat, cursor, info)| (chat.to_owned(), cursor, info))
        .collect::<Vec<_>>();
    let teams = lifecycle::observe(state);
    let recoveries = state
        .chats
        .iter()
        .enumerate()
        .filter_map(|(chat_index, chat)| {
            if !defined(state, &chat.id) {
                return None;
            }
            let continuity = chat.continuity.as_ref()?;
            let index = state
                .runtime
                .runs
                .iter()
                .rposition(|run| run.chat_id.as_deref() == Some(&chat.id))?;
            let generation = state.runtime.runs[index].attempts.last()?.workspace_id.as_ref()?;
            (continuity.recovered.as_ref() != Some(generation) && needs_recovery(state, index))
                .then(|| (chat_index, generation.clone()))
        })
        .collect::<Vec<_>>();
    let publications = state
        .chats
        .iter()
        .filter_map(|chat| {
            let (working, resume) = pending_publication(&state.bots, &state.runtime.runs, chat)?;
            Some((chat.id.clone(), working.clone(), resume))
        })
        .collect::<Vec<_>>();
    let resumable = state
        .bots
        .approvals
        .iter()
        .any(|approval| approval.state() == ApprovalState::Decided);
    if state.bots.supervisor.definitions().next().is_none() && state.bots.requests.is_empty() && !resumable {
        state.bots.room_cursor = state.collective.posts.len();
        watch_events(state);
        return Ok(());
    }
    let outstanding = state.bots.supervisor.outstanding().next().is_some();
    if peers.is_empty()
        && teams.is_empty()
        && recoveries.is_empty()
        && publications.is_empty()
        && !outstanding
        && !resumable
        && state.bots.requests.is_empty()
        && state.bots.room_cursor == state.collective.posts.len()
        && state
            .bots
            .supervisor
            .next_deadline(Now(now))
            .is_none_or(|due| due.0 > now)
        && !pending_watch_events(state)
        && drifted(state, false).is_empty()
        && !crate::rooms::claims::abandonment_due(state)
    {
        return Ok(());
    }
    let previous = state.bots.clone();
    let claims = (state.collective.claims.clone(), state.collective.claim_seq);
    let watches = state.watches.clone();
    let (runs, notice) = (state.runtime.runs.len(), state.runtime.notice.clone());
    let chats = state
        .chats
        .iter()
        .map(|session| {
            (
                session.messages.len(),
                session.revision,
                session
                    .continuity
                    .as_ref()
                    .map(|mode| (mode.recovered.clone(), mode.checkpointing.clone())),
                session.goal.clone(),
            )
        })
        .collect::<Vec<_>>();
    let (decided, resumed) = advance(state);
    let observed_teams = !teams.is_empty();
    let mut facts = std::collections::BTreeMap::new();
    for (root, team, observed) in teams {
        state.bots.teams.insert(root.clone(), team);
        facts.insert(root, observed);
    }
    // Turns requested earlier and now finished; decided before new events so a
    // turn requested in this pass is never mistaken for a finished one.
    let finished = if outstanding {
        let tagged = state
            .runtime
            .runs
            .iter()
            .enumerate()
            .filter_map(|(i, run)| run.bot_turn.as_ref().map(|turn| ((turn.bot.as_str(), turn.turn), i)))
            .collect::<std::collections::HashMap<_, _>>();
        // A turn that delegated or awaited a design answer continues in another run;
        // it finishes when that chain's leaf does. A broken chain releases the bot.
        state
            .bots
            .supervisor
            .outstanding()
            .filter(|(bot, _, turn)| match tagged.get(&(bot.0.as_str(), turn.0)) {
                Some(&run) => crate::rooms::continuation_leaf(state, run)
                    .is_none_or(|leaf| state.runtime.runs[leaf].status.is_finished()),
                None => !state
                    .bots
                    .requests
                    .iter()
                    .any(|request| &request.bot == *bot && &request.turn == *turn),
            })
            .map(|(bot, _, turn)| (bot.clone(), *turn))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let completed = !finished.is_empty();
    let mut effects = Vec::new();
    // Publication, not a read or draft, authorises retiring pending callbacks.
    // Offer runnable continuation before completing the old turn so it folds
    // with already pending events into one budgeted successor.
    for (chat, working, resume) in &publications {
        let grants_applied = state.runtime.runs.get(&working.run).is_some_and(|published| {
            crate::chat::latest_task(state, chat, &published.actor).is_none_or(|latest| {
                state.runtime.runs[latest].resource_grants.iter().all(|grant| {
                    state
                        .services
                        .iter()
                        .filter(|service| grant.matches(service))
                        .all(|service| {
                            crate::services::accessible(
                                crate::chat::Lineage::of(&state.chats),
                                service,
                                &service.resource.owner.node,
                                published,
                            )
                        })
                })
            })
        });
        for range in &working.processed {
            let topic = match range {
                control_context::turn_mailbox::Range::Room { room: name, .. } => Some(room(name)),
                control_context::turn_mailbox::Range::Watch { watch: id, .. } => Some(watch(id)),
                // Reading a permission offer is not activating it in the
                // current immutable attempt. Preserve that next-turn wake.
                control_context::turn_mailbox::Range::Conversation { chat, .. } if grants_applied => {
                    Some(Topic::new("conversation", chat))
                }
                control_context::turn_mailbox::Range::Conversation { .. } => None,
            };
            if let Some(topic) = topic {
                effects.extend(state.bots.supervisor.step(
                    Event::Processed {
                        bot: bot(chat),
                        topic,
                        through: range.through(),
                    },
                    Now(now),
                ));
            }
        }
        if *resume {
            // A goal bends the handoff's disposition through the same
            // continuation, so a turn end issues at most one.
            match effective_disposition(&working.disposition, crate::goal::turn_ended(state, chat, &working.run)) {
                EffectiveDisposition::Continue => {
                    select_wait(state, chat, &[], Now(now), &mut effects);
                    effects.extend(state.bots.supervisor.step(Event::Continue(bot(chat)), Now(now)));
                }
                EffectiveDisposition::Wait {
                    topics,
                    recheck_seconds,
                } => {
                    let topics = select_wait(state, chat, topics, Now(now), &mut effects);
                    // A recheck is a fallback: each consecutive turn it alone
                    // woke doubles it (up to eight times) until an event arrives.
                    let idle = state.bots.supervisor.idle(&bot(chat));
                    let requested =
                        recheck_seconds.map(|seconds| now.saturating_add((u64::from(seconds) * 1000) << idle));
                    // A task's own dependency wait cannot suppress the operator's recurring schedule.
                    let scheduled = state
                        .chats
                        .iter()
                        .any(|session| session.id == *chat && session.scheduled_task.is_some());
                    let timer = scheduled
                        .then(|| state.bots.supervisor.timer_deadline(&bot(chat)))
                        .flatten()
                        .map(|due| due.max(now.saturating_add(1)));
                    effects.extend(state.bots.supervisor.step(
                        Event::Wait {
                            bot: bot(chat),
                            topics,
                            until: requested.into_iter().chain(timer).min(),
                        },
                        Now(now),
                    ));
                }
                EffectiveDisposition::Done => {
                    select_wait(state, chat, &[], Now(now), &mut effects);
                }
            }
        }
        state.bots.continuations.insert(chat.clone(), working.revision);
        // An accepted, published handoff ends any failure streak. A rejection
        // stays: it names its own attempt, which may be newer than this one.
        if let Some(mode) = state
            .chats
            .iter_mut()
            .find(|c| c.id == *chat)
            .and_then(|c| c.continuity.as_mut())
        {
            (mode.checkpointing.failures, mode.checkpointing.reported) = (0, false);
        }
    }
    for (chat, generation) in &recoveries {
        recover(state, *chat, generation, now, &mut facts, &mut effects);
    }
    for (bot, turn) in finished {
        effects.extend(state.bots.supervisor.step(Event::TurnCompleted { bot, turn }, Now(now)));
    }
    // Do not request a callback before a concurrently active worker's published
    // conversation receipts have had a chance to retire this evidence.
    for (chat, cursor, info) in &peers {
        // Approval reconciliation above can itself enqueue a decision callback.
        if !state
            .runtime
            .runs
            .iter()
            .any(|run| run.chat_id.as_deref() == Some(chat) && run.status.is_active())
        {
            offer_at(state, chat, *cursor, Now(now), info.clone());
        }
    }
    let start = state.bots.room_cursor.min(state.collective.posts.len());
    let end = start.saturating_add(POSTS_PER_PASS).min(state.collective.posts.len());
    for (index, post) in state.collective.posts.iter().enumerate().take(end).skip(start) {
        if post.delivery == crate::rooms::Delivery::Record {
            continue;
        }
        let event = Event::Info {
            topic: room(&post.room),
            cursor: index as u64 + 1,
            from: post.chat.clone().map(ChatId),
            info: Message::Post,
        };
        effects.extend(state.bots.supervisor.step(event, Now(now)));
    }
    let offered = state.bots.room_cursor != end;
    state.bots.room_cursor = end;
    // Subscribe to new watches and keep finished ones until their last output
    // is offered, then drop them.
    let mut redefined = false;
    for definition in drifted(state, true) {
        redefined = true;
        effects.extend(state.bots.supervisor.step(Event::Define(definition), Now(now)));
    }
    let observed = watch_events(state);
    let watched = !observed.is_empty();
    for (topic, cursor, info) in observed {
        // `from` suppresses room echoes, not owned process results. Creator
        // provenance cannot justify dropping this bot's own exits or failures.
        // Only a retired restart loop tells an advisor something; a single
        // failed exit is the owning member's ordinary work.
        if let Message::Exit { gave_up: true, .. } = &info
            && let Some(chat) = state
                .watches
                .iter()
                .find(|w| w.id == topic.name)
                .map(|w| w.chat.clone())
        {
            lifecycle::concern(state, &mut facts, &chat, |facts| facts.retired += 1);
        }
        effects.extend(state.bots.supervisor.step(
            Event::Info {
                topic,
                cursor,
                from: None,
                info,
            },
            Now(now),
        ));
    }
    for definition in drifted(state, false) {
        redefined = true;
        effects.extend(state.bots.supervisor.step(Event::Define(definition), Now(now)));
    }
    // A publication may have processed a finished watch's last event. Delete
    // such records so the next publication retires their watermarks.
    let collected = publications
        .iter()
        .flat_map(|(chat, ..)| crate::watches::delivery::drained(state, chat, |id| state.bots.retains_watch(id)))
        .collect::<Vec<_>>();
    if !collected.is_empty() {
        state.watches.retain(|w| !collected.contains(&w.id));
    }
    // Owners that can no longer act resolve their claims, so dependents wake
    // instead of sleeping on a producer that will never report.
    let abandoned = crate::rooms::claims::observe_abandoned(state);
    for resolved in &abandoned {
        claim_resolved_at(state, resolved, Now(now));
    }
    for resolved in &abandoned {
        if let Some(owner) = state
            .collective
            .claims
            .iter()
            .find(|claim| {
                claim.room == resolved.room && claim.key == resolved.key && claim.incarnation == resolved.incarnation
            })
            .map(|claim| claim.owner.clone())
        {
            lifecycle::concern(state, &mut facts, &owner, |facts| facts.abandoned += 1);
        }
    }
    effects.extend(lifecycle::offer(state, facts, Now(now)));
    effects.extend(state.bots.supervisor.step(Event::Tick, Now(now)));
    let planned = !effects.is_empty();
    record(state, effects);
    let mut queued = false;
    let mut effects = Effects::none();
    let requests = std::mem::take(&mut state.bots.requests);
    let mut tx = None;
    for request in requests {
        if !state.bots.supervisor.eligible(&request.bot, &request.turn) {
            queued = true;
            continue;
        }
        let tx = *tx.get_or_insert_with(|| Tx::at(crate::ids::stamp()));
        match queue(state, &request, tx) {
            Ok(more) => {
                queued = true;
                effects = effects.and(more);
            }
            Err(_) => state.bots.requests.push(request),
        }
    }
    if !(offered
        || observed_teams
        || completed
        || planned
        || queued
        || decided
        || redefined
        || watched
        || !abandoned.is_empty()
        || !peers.is_empty()
        || !publications.is_empty()
        || !recoveries.is_empty())
    {
        return Ok(());
    }
    if save(state).is_err() {
        effects.forgo();
        state.bots = previous;
        (state.collective.claims, state.collective.claim_seq) = claims;
        state.watches = watches;
        state.runtime.runs.truncate(runs);
        state.runtime.notice = notice;
        // A parked goal's question may have created the Decisions DM.
        state.chats.truncate(chats.len());
        for (session, (messages, revision, continuity, goal)) in state.chats.iter_mut().zip(chats) {
            session.messages.truncate(messages);
            session.revision = revision;
            session.goal = goal;
            if let (Some(mode), Some((recovered, checkpointing))) = (session.continuity.as_mut(), continuity) {
                (mode.recovered, mode.checkpointing) = (recovered, checkpointing);
            }
        }
        return Err("Could not save bot progress; events remain pending.");
    }
    // Spools go, and the dispatcher wakes, only once the save is durable.
    let resumed = if resumed { Effects::wake() } else { Effects::none() };
    after(effects.and(resumed).and(Effects::discard(collected)));
    Ok(())
}
