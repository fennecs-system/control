//! Bot approval state machine, observer/gene tool gating, MCP tool execution,
//! auto-approval, operator decisions, and HTTP endpoints.
use super::*;

pub(super) const MAX_APPROVALS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum Decision {
    Pending,
    Approved,
    Denied,
}

/// What an approval's saved `decision` and `acknowledged` mean together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApprovalState {
    /// Awaiting the operator. An acknowledgement saved on a pending approval
    /// (no build writes one) is ignored: it stays pending.
    Pending,
    /// Decided; the requester has not been told yet.
    Decided,
    /// Decided and reported: the requester's next request replaces it.
    Acknowledged,
}
/// An agent's request to run a chat as a bot. Granting it is the operator's
/// decision; the request itself carries no authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Approval {
    pub(super) id: String,
    pub(super) chat: String,
    pub(super) requester: String,
    pub(super) origin: String,
    pub(super) every_minutes: Option<u64>,
    pub(super) room: bool,
    pub(super) decision: Decision,
    pub(super) acknowledged: bool,
}
impl Approval {
    pub(super) fn state(&self) -> ApprovalState {
        match (self.decision, self.acknowledged) {
            (Decision::Pending, _) => ApprovalState::Pending,
            (Decision::Approved | Decision::Denied, false) => ApprovalState::Decided,
            (Decision::Approved | Decision::Denied, true) => ApprovalState::Acknowledged,
        }
    }
    /// Records that the requester was told; a pending approval cannot be.
    pub(super) fn acknowledge(&mut self) {
        if self.decision != Decision::Pending {
            self.acknowledged = true;
        }
    }
    fn summary(&self) -> Value {
        json!({"request_id":self.id,"chat_id":self.chat,"every_minutes":self.every_minutes,"room":self.room,
            "decision":match self.decision { Decision::Pending => "pending", Decision::Approved => "approved", Decision::Denied => "denied" }})
    }
}

pub(crate) fn digest_id(parts: &[&str]) -> String {
    digest(parts)
}
/// The conditions currently observed for team `root` (one phrase each), or
/// `None` when no advisor or antibody observes it.
pub(crate) fn conditions(state: &State, root: &str) -> Option<Vec<String>> {
    state.bots.teams.get(root).map(lifecycle::Team::conditions)
}
pub(super) fn digest(parts: &[&str]) -> String {
    let joined = parts.join("\u{0}");
    ring::digest::digest(&ring::digest::SHA256, joined.as_bytes()).as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// The top-level chat `chat` was spawned from, directly or through children.
pub(super) fn root<'a>(state: &'a State, chat: &str) -> Option<&'a str> {
    let mut session = state.chats.iter().find(|session| session.id == chat)?;
    for _ in 0..64 {
        let Some(parent) = session.parent_chat.as_deref() else {
            return Some(session.id.as_str());
        };
        session = state.chats.iter().find(|candidate| candidate.id == parent)?;
    }
    None
}
/// The catalogue tool the `advisor` lens offers.
pub(crate) const ADVISOR_TOOL: &str = "team.advisor";
/// The catalogue tool the `acceptance` lens offers: a judge whose persona's
/// DNA offers it runs as an acceptance check.
pub(crate) const ACCEPTANCE_TOOL: &str = "team.acceptance";
/// The catalogue tool the `monitor` lens offers: a judge whose persona's DNA
/// offers it hears its team's host facts.
pub(crate) const MONITOR_TOOL: &str = "team.monitor";
/// The catalogue tool the `timers` lens offers: without it on the root, a
/// team's agents wait for events only and set no check-in timers.
pub(crate) const TIMER_TOOL: &str = "bot.timer";
pub(crate) const TIMERS_OFF: &str = "This team did not select the timers gene, so agents take no check-in timer: omit every_minutes. Messages, claims and a routine's notifications or exit still wake you.";
pub(crate) const MONITOR_OFF: &str =
    "Monitors are opt-in: select the monitor gene on the root chat (/use monitor) first.";
pub(crate) const ACCEPTANCE_OFF: &str =
    "Acceptance checks are opt-in: select the acceptance gene on the root chat (/use acceptance) first.";
pub(crate) const ADVISOR_OFF: &str =
    "Advisors are opt-in: select the advisor lens on the root chat (/use advisor) first.";
/// Antibody personas keep the antibody opt-in gate.
pub(crate) const ANTIBODY_OFF: &str =
    "Antibodies are opt-in: select the antibody gene on an operator-owned root chat (/use antibody) first.";
/// Whether the task tree rooted at `top` opted in to the observer `tool`
/// names: the root chat's selected lenses (ticked in the UI or with `/use`)
/// offer it. This is availability, not authority: without it that observer
/// has no option and hears nothing; with it, operator bot approval still
/// decides whether one runs.
pub(crate) fn offered(state: &State, top: &str, tool: &str) -> bool {
    state
        .chats
        .iter()
        .find(|session| session.id == top && session.parent_chat.is_none())
        .is_some_and(|session| {
            crate::lens_library::offers(&state.lens_library, &crate::chat::selected_lenses(session), tool)
        })
}
/// Whether the tree rooted at `top` opted in to any team observer: an
/// advisor, a monitor or an acceptance check.
pub(crate) fn team_observer_offered(state: &State, top: &str) -> bool {
    [ADVISOR_TOOL, MONITOR_TOOL, ACCEPTANCE_TOOL]
        .iter()
        .any(|tool| offered(state, top, tool))
}
/// The gene a team observer with this DNA needs on its root, as its tool and
/// the refusal that names it. A judge without observer DNA is the advisor.
pub(crate) fn team_gene(state: &State, lenses: &[String]) -> (&'static str, &'static str) {
    let offers = |tool| crate::lens_library::offers(&state.lens_library, lenses, tool);
    if offers(ACCEPTANCE_TOOL) {
        (ACCEPTANCE_TOOL, ACCEPTANCE_OFF)
    } else if offers(MONITOR_TOOL) {
        (MONITOR_TOOL, MONITOR_OFF)
    } else {
        (ADVISOR_TOOL, ADVISOR_OFF)
    }
}
/// The tool of the team observer `chat`'s judge would run as, once its root
/// offers that observer's own gene.
pub(crate) fn team_gate(state: &State, chat: &str) -> Result<&'static str, &'static str> {
    let (tool, off) = team_gene(
        state,
        crate::personas::captured(&state.runtime.runs, chat).map_or(&[][..], |bundle| &bundle.lenses),
    );
    if offered_for(state, chat, tool) {
        Ok(tool)
    } else {
        Err(off)
    }
}
/// The catalogue tool the `antibody` lens offers.
pub(crate) const ANTIBODY_TOOL: &str = "node.antibody";
/// Whether the tree rooted at `top` opted in to antibodies: the root chat is
/// the local operator's (an antibody reads every team on the node) and its
/// selected lenses offer [`ANTIBODY_TOOL`]. Availability, not authority: the
/// operator's bot approval still decides whether one runs.
pub(crate) fn antibody_offered(state: &State, top: &str) -> bool {
    state
        .chats
        .iter()
        .find(|session| session.id == top && session.parent_chat.is_none())
        .is_some_and(|session| {
            session.actor == identity::Actor::LocalOperator
                && crate::lens_library::offers(
                    &state.lens_library,
                    &crate::chat::selected_lenses(session),
                    ANTIBODY_TOOL,
                )
        })
}
/// [`antibody_offered`] for the task tree `chat` belongs to.
pub(crate) fn antibody_offered_for(state: &State, chat: &str) -> bool {
    root(state, chat).is_some_and(|top| antibody_offered(state, top))
}
/// Whether any approved antibody runs whose tree still selects the lens.
/// Without one the node computes no node-wide facts.
pub(crate) fn antibodies_active(state: &State) -> bool {
    state.bots.supervisor.definitions().any(|definition| {
        definition.restart == Restart::Permanent
            && lifecycle::immune(definition)
            && antibody_offered_for(state, &definition.chat.0)
    })
}
/// [`offered`] for the task tree `chat` belongs to.
pub(crate) fn offered_for(state: &State, chat: &str, tool: &str) -> bool {
    root(state, chat).is_some_and(|top| offered(state, top, tool))
}
/// [`team_observer_offered`] for the task tree `chat` belongs to.
pub(crate) fn team_observer_offered_for(state: &State, chat: &str) -> bool {
    root(state, chat).is_some_and(|top| team_observer_offered(state, top))
}
/// Whether two chats of one actor belong to the same top-level conversation:
/// a lead, its helpers and every agent they spawned.
fn related(state: &State, chat: &str, requester: &str, actor: &identity::Actor) -> bool {
    state
        .chats
        .iter()
        .any(|session| session.id == chat && &session.actor == actor)
        && root(state, chat).is_some_and(|top| root(state, requester) == Some(top))
}

/// Worker tool entry point: agents request bots and read their state.
pub(crate) fn execute(shared: &Store, attempt: &AttemptRef<'_>, call: BotCall) -> io::Result<Value> {
    // Read outside the state lock.
    let policy = crate::permissions::read().auto_approval;
    shared
        .staged(|state, stage| handle_with(state, attempt, call, |state| stage.save(state), &policy))?
        .wait()
        .map_err(io::Error::from)?
}
#[cfg(test)]
pub(super) fn handle(
    state: &mut State,
    attempt: &AttemptRef<'_>,
    call: BotCall,
    save: impl Fn(&mut State) -> io::Result<()>,
) -> io::Result<Value> {
    handle_with(state, attempt, call, save, &AutoApproval::default())
}
pub(super) fn handle_with(
    state: &mut State,
    attempt: &AttemptRef<'_>,
    call: BotCall,
    mut save: impl FnMut(&mut State) -> io::Result<()>,
    policy: &AutoApproval,
) -> io::Result<Value> {
    let run = state
        .runtime
        .runs
        .get(attempt.run)
        .filter(|run| {
            run.status == RunStatus::Running
                && run.attempts.last().and_then(|a| a.workspace_id.as_deref()) == Some(attempt.generation)
        })
        .ok_or_else(|| io::Error::other("Attempt is not active"))?;
    identity::authorize(&run.actor, run.action).map_err(io::Error::other)?;
    if crate::delegation::is_judge(run) {
        return Err(io::Error::other("Judges cannot request bots"));
    }
    let requester = run
        .chat_id
        .clone()
        .ok_or_else(|| io::Error::other("A chat is required"))?;
    let (origin, actor) = (run.id().as_str().to_owned(), run.actor.clone());
    match call {
        BotCall::Pause => {
            if !defined(state, &requester) {
                return Err(io::Error::other("This chat has no bot to pause"));
            }
            let previous = state.bots.clone();
            let notice = state.runtime.notice.clone();
            let effects = state.bots.supervisor.step(Event::Pause(bot(&requester)), Now(now_ms()));
            record(state, effects);
            if let Err(error) = save(state) {
                state.bots = previous;
                state.runtime.notice = notice;
                return Err(error);
            }
            Ok(
                json!({"paused":true,"chat_id":requester,"resume":"The operator can use /bot resume in this chat. Services and pending events are retained."}),
            )
        }
        BotCall::Status { chat_id } => {
            let chat = chat_id.unwrap_or_else(|| requester.clone());
            if !related(state, &chat, &requester, &actor) {
                return Err(io::Error::other("Read bot state only for chats in this conversation"));
            }
            let requests = state
                .bots
                .approvals
                .iter()
                .filter(|a| a.requester == requester)
                .map(Approval::summary)
                .collect::<Vec<_>>();
            Ok(json!({"chat_id":chat,"bot":status(state, &chat),"requests":requests}))
        }
        BotCall::Request {
            chat_id,
            every_minutes,
            room,
        } => {
            // An agent's own timer is opt-in per team; a persona's schedule
            // (an antibody's patrol) is that persona's gene.
            if every_minutes.is_some()
                && !offered_for(state, &chat_id, TIMER_TOOL)
                && !crate::personas::observes_node(state, &chat_id)
            {
                return Err(io::Error::other(TIMERS_OFF));
            }
            // A persona's schedule behaviour is the default interval.
            let every_minutes = every_minutes.or_else(|| crate::personas::schedule(&state.runtime.runs, &chat_id));
            if !attempt.nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || attempt.nonce.is_empty()
                || attempt.nonce.len() > 128
            {
                return Err(io::Error::other("Invalid request identity"));
            }
            let id = format!(
                "bot-{}",
                digest(&[attempt.run, attempt.generation, attempt.nonce, &chat_id])
            );
            if let Some(existing) = state.bots.approvals.iter().find(|a| a.id == id) {
                return Ok(existing.summary());
            }
            let target = state
                .chats
                .iter()
                .find(|session| session.id == chat_id)
                .ok_or_else(|| io::Error::other("Chat not found"))?;
            if !related(state, &chat_id, &requester, &actor) {
                return Err(io::Error::other("Request bots only for chats in this conversation"));
            }
            if every_minutes.is_some_and(|m| !(1..=MAX_INTERVAL_MINUTES).contains(&m)) {
                return Err(io::Error::other("every_minutes must be 1–1440"));
            }
            let linked = target.room.as_deref().is_some_and(crate::rooms::valid);
            // A read-only judge becomes its team's advisor: host facts, no timer or room.
            let advisor = judge_chat(state, &chat_id);
            let antibody = advisor && crate::personas::observes_node(state, &chat_id);
            if antibody && crate::personas::observer_offered(state, &chat_id) == Some(false) {
                return Err(io::Error::other(ANTIBODY_OFF));
            }
            if advisor && !antibody {
                team_gate(state, &chat_id).map_err(io::Error::other)?;
            }
            if advisor && !antibody && every_minutes.is_some() {
                return Err(io::Error::other(
                    "A team observer wakes on its team's questions, facts or completion; omit every_minutes",
                ));
            }
            if let Some(pending) = state
                .bots
                .approvals
                .iter()
                .find(|a| a.chat == chat_id && a.decision == Decision::Pending)
            {
                if pending.requester == requester {
                    let mut value = pending.summary();
                    value["status"] = json!("already_pending");
                    value["note"] = json!(
                        "A bot request for this chat is already pending operator approval; do not retry control_bot_request or duplicate it with control_design_ask. Yield if approval blocks further work, or check state with control_bot_status."
                    );
                    return Ok(value);
                }
                let owner = crate::callsigns::name_or_id(&state.chats, &pending.requester);
                return Err(io::Error::other(format!(
                    "A bot request ({}) for this chat is already pending from {owner} ({}); only that requester is resumed when the operator decides, so do not yield waiting for it or duplicate it with control_design_ask. Continue your work or check state with control_bot_status.",
                    pending.id, pending.requester
                )));
            }
            if state.bots.persists(&chat_id) {
                let existing_request_id = state
                    .bots
                    .approvals
                    .iter()
                    .rev()
                    .find(|a| a.chat == chat_id && a.decision == Decision::Approved)
                    .map(|a| a.id.clone());
                let mut value = json!({
                    "status": "already_running",
                    "bot_id": chat_id,
                    "chat_id": chat_id,
                    "bot": status(state, &chat_id),
                    "note": "This chat already runs as a persistent bot; no new request is needed and do not file a control_design_ask. Continue your task or check state with control_bot_status."
                });
                if let Some(request_id) = existing_request_id {
                    value["request_id"] = json!(request_id);
                }
                return Ok(value);
            }
            if defined(state, &chat_id) && !state.bots.temporary(&chat_id) {
                return Err(io::Error::other(
                    "That chat's bot is stopping; wait for it to finish stopping before requesting a new one",
                ));
            }
            let timers = offered_for(state, &chat_id, TIMER_TOOL) || crate::personas::observes_node(state, &chat_id);
            if !advisor && !(room && linked) && every_minutes.is_none() && watch_sources(state, &chat_id).is_empty() {
                let message = match (linked, timers) {
                    (true, true) => "No wake source selected; pass room=true, give every_minutes or start a watch",
                    (true, false) => {
                        "No wake source selected; pass room=true or start a watch (timers are not enabled for this team)"
                    }
                    (false, true) => "The chat has no room or watch to wake it; give every_minutes or start a watch",
                    (false, false) => {
                        "The chat has no room or watch to wake it; link a room or start a watch (timers are not enabled for this team)"
                    }
                };
                return Err(io::Error::other(message));
            }
            if !state
                .runtime
                .runs
                .iter()
                .any(|run| run.chat_id.as_deref() == Some(chat_id.as_str()))
            {
                return Err(io::Error::other(
                    "The chat has no task yet; give it one before it becomes a bot",
                ));
            }
            if crate::rooms::listening(state, &chat_id) {
                return Err(io::Error::other(
                    "That chat listens to its room; it must turn off /listen first",
                ));
            }
            if state
                .bots
                .approvals
                .iter()
                .filter(|a| a.decision == Decision::Pending)
                .count()
                >= MAX_APPROVALS
            {
                return Err(io::Error::other("Too many pending bot requests; wait for the operator"));
            }
            let previous = state.bots.clone();
            // An automatic approval starts the bot, which touches the chats and rooms too.
            let checkpoint = (policy.mode == Mode::Auto).then(|| {
                crate::chat::Checkpoint::capture(state, &[requester.as_str(), chat_id.as_str()].into_iter().collect())
            });
            let decisions = state.auto_decisions.clone();
            state
                .bots
                .approvals
                .retain(|a| a.state() != ApprovalState::Acknowledged);
            let approval = Approval {
                id,
                chat: chat_id,
                requester: requester.clone(),
                origin,
                every_minutes,
                room: room && linked && !advisor,
                decision: Decision::Pending,
                acknowledged: false,
            };
            let id = approval.id.clone();
            let mut value = approval.summary();
            value["approval"] = json!(format!(
                "Waiting for the operator: approve in this chat or with /bot allow {} (also over Discord). End your turn; you will be resumed with the decision.",
                approval.id
            ));
            state.bots.approvals.push(approval);
            bump(state, &requester);
            if let Some(rule) = auto_decide(state, &id, policy, Now(now_ms())) {
                value = state
                    .bots
                    .approvals
                    .iter()
                    .find(|a| a.id == id)
                    .map_or(value, Approval::summary);
                value["decided_by"] = json!("policy");
                value["rule"] = json!(rule);
                value["approval"] = json!(
                    "Approved automatically by the node's policy: the chat now runs as a persistent bot. Continue your task."
                );
            }
            if let Err(error) = save(state) {
                match checkpoint {
                    Some(checkpoint) => checkpoint.restore(state),
                    None => state.bots = previous,
                }
                state.auto_decisions = decisions;
                return Err(error);
            }
            Ok(value)
        }
    }
}
/// A spawned persona's wake behaviours (schedule, room) file the bot request
/// `control_bot_request` would, on behalf of the spawning chat, for the operator
/// to approve like any other. Nothing runs until approval. `None` when the
/// persona asks for no wake or the request cannot be filed now (the agent can
/// still request one itself).
pub(crate) fn persona_request(
    state: &mut State,
    requester: &str,
    origin: &str,
    chat: &str,
    behaviours: &[control_context::persona::Behaviour],
) -> Option<String> {
    use control_context::persona::Behaviour;
    let every_minutes = behaviours.iter().find_map(|b| match b {
        Behaviour::Schedule { every_minutes } => Some(*every_minutes),
        _ => None,
    });
    let linked = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .and_then(|session| session.room.as_deref())
        .is_some_and(crate::rooms::valid);
    let advisor = judge_chat(state, chat);
    let room = behaviours.contains(&Behaviour::Room) && linked && !advisor;
    if (every_minutes.is_none() && !room)
        || every_minutes.is_some_and(|m| !(1..=MAX_INTERVAL_MINUTES).contains(&m))
        || (defined(state, chat) && !state.bots.temporary(chat))
        || state
            .bots
            .approvals
            .iter()
            .any(|a| a.chat == chat && a.decision == Decision::Pending)
        || state
            .bots
            .approvals
            .iter()
            .filter(|a| a.decision == Decision::Pending)
            .count()
            >= MAX_APPROVALS
    {
        return None;
    }
    let id = format!("bot-{}", digest(&["persona", origin, chat]));
    state
        .bots
        .approvals
        .retain(|a| a.state() != ApprovalState::Acknowledged);
    state.bots.approvals.push(Approval {
        id: id.clone(),
        chat: chat.into(),
        requester: requester.into(),
        origin: origin.into(),
        every_minutes,
        room,
        decision: Decision::Pending,
        acknowledged: false,
    });
    bump(state, requester);
    Some(id)
}
/// Whether a chat's latest task is a read-only judge, so it can only advise.
pub(super) fn judge_chat(state: &State, chat: &str) -> bool {
    state
        .runtime
        .runs
        .iter()
        .rev()
        .find(|run| run.chat_id.as_deref() == Some(chat))
        .is_some_and(crate::delegation::is_judge)
}
fn bump(state: &mut State, chat: &str) {
    if let Some(session) = state.chats.iter_mut().find(|session| session.id == chat) {
        session.revision = session.revision.saturating_add(1);
    }
}

/// The operator's decision, from the chat panel or `/bot allow|deny ID` in the
/// requesting or target chat. Approval starts the bot; the requester resumes later.
pub(super) fn decide(
    state: &mut State,
    id: &str,
    allow: bool,
    chat: Option<&str>,
    now: Now,
) -> Result<&'static str, &'static str> {
    let index = state
        .bots
        .approvals
        .iter()
        .position(|a| a.id == id && a.decision == Decision::Pending && chat.is_none_or(|chat| visible(state, a, chat)))
        .ok_or("No pending bot request with that ID in this conversation.")?;
    let approval = state.bots.approvals[index].clone();
    let session = state
        .chats
        .iter()
        .find(|session| session.id == approval.requester)
        .ok_or("Requesting chat is missing.")?;
    identity::authorize(&session.actor, identity::Action::Task)?;
    if allow {
        start(state, &approval.chat, approval.every_minutes, approval.room, now)?;
    }
    state.bots.approvals[index].decision = if allow { Decision::Approved } else { Decision::Denied };
    bump(state, &approval.requester);
    Ok(if allow {
        "Bot request approved; the chat now runs as a bot."
    } else {
        "Bot request denied."
    })
}

/// Persistent bots running now (approved and not stopping), by chat.
pub(crate) fn active(state: &State) -> Vec<&str> {
    state
        .bots
        .supervisor
        .definitions()
        .map(|definition| definition.chat.0.as_str())
        .filter(|chat| state.bots.persists(chat))
        .collect()
}
/// What the approval policy decides a bot request on.
fn facts<'a>(state: &'a State, approval: &Approval) -> Option<crate::auto_approval::BotFacts<'a>> {
    let session = state.chats.iter().find(|session| session.id == approval.requester)?;
    let top = root(state, &approval.requester)?;
    let lead = state.chats.iter().find(|session| session.id == top)?;
    let tree = crate::chat::Lineage::of(&state.chats).tree(top);
    let bots = active(state);
    Some(crate::auto_approval::BotFacts {
        actor: &session.actor,
        operator_tree: lead.parent_chat.is_none()
            && lead.actor == session.actor
            && identity::authorize(&lead.actor, identity::Action::Task).is_ok(),
        observer: judge_chat(state, &approval.chat),
        task_chats: tree.len(),
        spawn_limit: state.runtime.execution.max_agents_per_root,
        task_bots: bots.iter().filter(|chat| tree.contains(**chat)).count(),
        node_bots: bots.len(),
    })
}
/// Applies the node's automatic approval policy (`crate::auto_approval`) to
/// the pending request `id`. When the rules approve, the operator's decision
/// is made at once and recorded with the policy as decider; the requester
/// learns it from its tool result, so no decision turn follows. Returns the
/// rule, or `None` when the request stays with the operator.
fn auto_decide(state: &mut State, id: &str, policy: &AutoApproval, now: Now) -> Option<&'static str> {
    use crate::auto_approval::{Request, Verdict, classify};
    if policy.mode != Mode::Auto {
        return None;
    }
    let approval = state
        .bots
        .approvals
        .iter()
        .find(|a| a.id == id && a.decision == Decision::Pending)?
        .clone();
    let Verdict::Approve(rule) = classify(policy, &Request::Bot(facts(state, &approval)?)) else {
        return None;
    };
    let checkpoint = crate::chat::Checkpoint::capture(
        state,
        &[approval.requester.as_str(), approval.chat.as_str()]
            .into_iter()
            .collect(),
    );
    if decide(state, id, true, None, now).is_err() {
        checkpoint.restore(state);
        return None;
    }
    state
        .bots
        .approvals
        .iter_mut()
        .filter(|a| a.id == id)
        .for_each(Approval::acknowledge);
    let what = format!(
        "persistent bot {} ({})",
        crate::callsigns::name_or_id(&state.chats, &approval.chat),
        approval.chat
    );
    crate::auto_approval::record(state, policy, "bot", id, &approval.requester, what, rule);
    Some(rule)
}

/// Resumes each requesting agent once all its requests are decided, if the
/// requesting turn (or its continuation) is still the latest in that chat;
/// otherwise records the decisions in the chat without a new turn.
pub(super) fn advance(state: &mut State) -> (bool, bool) {
    let mut changed = false;
    let mut resumed = false;
    let requesters = state
        .bots
        .approvals
        .iter()
        .filter(|a| a.state() == ApprovalState::Decided)
        .map(|a| a.requester.clone())
        .collect::<std::collections::BTreeSet<_>>();
    for requester in requesters {
        let mine = |a: &&Approval| a.requester == requester;
        if state
            .bots
            .approvals
            .iter()
            .filter(mine)
            .any(|a| a.decision == Decision::Pending)
        {
            continue;
        }
        let decided = state
            .bots
            .approvals
            .iter()
            .filter(mine)
            .filter(|a| a.state() == ApprovalState::Decided)
            .cloned()
            .collect::<Vec<_>>();
        let lines = decided
            .iter()
            .map(|a| {
                let title = crate::callsigns::name_or_id(&state.chats, &a.chat);
                format!(
                    "{title} ({}): {}",
                    a.chat,
                    if a.decision == Decision::Approved {
                        "approved, now a persistent bot"
                    } else {
                        "denied"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let origins = decided.iter().map(|a| a.origin.as_str()).collect::<Vec<_>>();
        let task = state
            .runtime
            .runs
            .iter()
            .rev()
            .find(|run| run.chat_id.as_deref() == Some(requester.as_str()))
            .map(|run| run.objective.clone())
            .unwrap_or_default();
        let outcome = crate::approvals::resume(
            state,
            crate::approvals::Decisions {
                chat: &requester,
                origins: &origins,
                heading: crate::application::approval_resume::BOT_DECISIONS,
                lines: &lines,
                instruction: "Continue the original task. Approved chats now sleep until room messages or their timers wake them.",
                task: &task,
                kind: RunKind::BotDecision,
                source: "bot",
                grants: Vec::new(),
            },
        );
        if outcome == crate::approvals::Outcome::Wait {
            continue;
        }
        resumed |= matches!(outcome, crate::approvals::Outcome::Resumed(_));
        for approval in state
            .bots
            .approvals
            .iter_mut()
            .filter(|a| a.requester == requester && a.decision != Decision::Pending)
        {
            approval.acknowledge();
        }
        changed = true;
    }
    (changed, resumed)
}

fn visible(state: &State, approval: &Approval, chat: &str) -> bool {
    let Some(viewer) = state.chats.iter().find(|session| session.id == chat) else {
        return false;
    };
    state
        .chats
        .iter()
        .any(|requester| requester.id == approval.requester && requester.actor == viewer.actor)
        && (approval.chat == chat || crate::chat::Lineage::of(&state.chats).within(&approval.requester, chat))
}
fn pending_approvals<'a>(state: &'a State, chat: &'a str) -> impl Iterator<Item = &'a Approval> {
    state
        .bots
        .approvals
        .iter()
        .filter(move |a| a.decision == Decision::Pending && visible(state, a, chat))
}
pub(crate) fn pending_count(state: &State, chat: &str) -> usize {
    pending_approvals(state, chat).count()
}
/// Requesting chats of every pending request, for the node-wide view.
pub(crate) fn pending_chats(state: &State) -> impl Iterator<Item = &str> {
    state
        .bots
        .approvals
        .iter()
        .filter(|a| a.decision == Decision::Pending)
        .map(|a| a.requester.as_str())
}
/// Typed summary of a pending bot approval for operator gate listings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingGate {
    pub(crate) id: String,
    pub(crate) chat_id: String,
    pub(crate) requester: String,
    pub(crate) actor: identity::Actor,
    pub(crate) name: String,
    pub(crate) room: bool,
    pub(crate) judge: bool,
    pub(crate) every_minutes: Option<u64>,
    pub(crate) detail: String,
}
fn describe_sources(room: bool, judge: bool, every_minutes: Option<u64>) -> String {
    let mut sources = Vec::new();
    if room {
        sources.push("room messages".to_owned());
    }
    if judge {
        sources.push("its team (read-only observer)".to_owned());
    }
    if let Some(minutes) = every_minutes {
        sources.push(format!("every {minutes} min"));
    }
    sources.join(" and ")
}
/// Every pending bot approval once across the node, as typed gate metadata.
/// Approvals whose requesting chat is missing fail closed and are omitted,
/// matching `decide`.
pub(crate) fn pending_all(state: &State) -> Vec<PendingGate> {
    state
        .bots
        .approvals
        .iter()
        .filter(|a| a.decision == Decision::Pending)
        .filter_map(|a| {
            let actor = state.chats.iter().find(|c| c.id == a.requester)?.actor.clone();
            let judge = judge_chat(state, &a.chat);
            let sources = describe_sources(a.room, judge, a.every_minutes);
            let detail = if sources.is_empty() {
                format!("up to {TURNS_PER_WINDOW} turns/hour")
            } else {
                format!("{sources} · up to {TURNS_PER_WINDOW} turns/hour")
            };
            Some(PendingGate {
                id: a.id.clone(),
                chat_id: a.chat.clone(),
                requester: a.requester.clone(),
                actor,
                name: crate::callsigns::name_or_id(&state.chats, &a.chat).into_owned(),
                room: a.room,
                judge,
                every_minutes: a.every_minutes,
                detail,
            })
        })
        .collect()
}
pub(crate) fn decision_revision(state: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for approval in &state.bots.approvals {
        (&approval.id, &approval.requester, &approval.chat, approval.decision).hash(&mut hash);
    }
    hash.finish()
}
/// A pending bot request as the chat's requests panel shows it.
pub(crate) struct Pending {
    id: String,
    /// The chat that would run as the bot, by its name.
    title: String,
    room: bool,
    judge: bool,
    every_minutes: Option<u64>,
}
/// Pending requests from this chat and its same-actor descendants.
pub(crate) fn pending(state: &State, chat: &str) -> Vec<Pending> {
    pending_approvals(state, chat)
        .map(|a| Pending {
            id: a.id.clone(),
            title: crate::callsigns::name_or_id(&state.chats, &a.chat).into_owned(),
            room: a.room,
            judge: judge_chat(state, &a.chat),
            every_minutes: a.every_minutes,
        })
        .collect()
}
pub(crate) fn pending_panel(pending: &[Pending], chat: &str) -> String {
    pending.iter().map(|a| {
        let sources = describe_sources(a.room, a.judge, a.every_minutes);
        format!("<article class='assistant-message port-request' data-transcript-key='bot-{}'><h3>Bot request · {}</h3><p>{} · up to {TURNS_PER_WINDOW} turns/hour</p><form class='decision-form' method='post' action='/tools/bots' target='_top'><input type='hidden' name='id' value='{}'><input type='hidden' name='return_chat' value='{}'><button class='primary' name='allow' value='yes'>Allow bot</button><button name='deny' value='yes' formnovalidate>Deny</button><p role='alert' hidden></p></form></article>",
            crate::escape(&a.id), crate::escape(&a.title), crate::escape(&sources), crate::escape(&a.id), crate::escape(chat))
    }).collect()
}
pub(crate) fn pending_json(state: &State, chat: &str) -> Value {
    Value::from(
        pending_approvals(state, chat)
            .map(|a| {
                let mut summary = a.summary();
                summary["name"] = json!(crate::callsigns::name_or_id(&state.chats, &a.chat));
                summary
            })
            .collect::<Vec<_>>(),
    )
}

/// Single checkpointed bot-approval decision path shared by `POST /tools/bots`
/// and `control.gate.decide` (`kind=bot`).
pub(crate) fn decide_operator(
    shared: &Store,
    id: &str,
    allow: bool,
    chat: &str,
    submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> Result<&'static str, std::borrow::Cow<'static, str>> {
    shared
        .staged_with(
            |state, stage| {
                let checkpoint = {
                    let targets = state
                        .bots
                        .approvals
                        .iter()
                        .filter(|a| a.id == id)
                        .flat_map(|a| [a.chat.as_str(), a.requester.as_str()])
                        .collect();
                    crate::chat::Checkpoint::capture(state, &targets)
                };
                let result = decide(state, id, allow, Some(chat), Now(now_ms()));
                if result.is_err() || stage.save(state).is_err() {
                    checkpoint.restore(state);
                    return result.and(Err("Could not save the decision. Try again."));
                }
                result
            },
            submit,
        )
        .map_err(|_| std::borrow::Cow::Borrowed("State unavailable"))?
        .wait()
        .map_err(|unsaved| std::borrow::Cow::Owned(unsaved.to_string()))?
        .map_err(Into::into)
}

/// `POST /tools/bots` from the chat panel: allow or deny, then return to the chat.
pub(crate) fn http(shared: &Store, method: &str, path: &str, body: &[u8]) -> Option<crate::server::routes::Response> {
    http_with_save(shared, method, path, body, crate::storage::submit)
}
/// `http`, staging the decision's save by `submit` (tests script the disk).
/// It is waited for after the lock is released; the reply leaves once the
/// decision is durable.
pub(super) fn http_with_save(
    shared: &Store,
    method: &str,
    path: &str,
    body: &[u8],
    submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> Option<crate::server::routes::Response> {
    if path != "/tools/bots" {
        return None;
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let asynchronous = fields.get("response").is_some_and(|value| value == "json");
    let chat = fields
        .get("return_chat")
        .filter(|id| crate::chat::valid_id(id))
        .cloned();
    let result = (|| -> Result<(), std::borrow::Cow<'static, str>> {
        if method != "POST" {
            return Err("Use POST".into());
        }
        let id = fields.get("id").ok_or("Missing request ID")?;
        let chat = chat.as_deref().ok_or("Missing chat")?;
        decide_operator(shared, id, fields.contains_key("allow"), chat, submit).map(|_| ())
    })();
    let response = match (result, chat) {
        (result, _) if asynchronous => {
            let (status, value) = match result {
                Ok(()) => ("200 OK", json!({"ok":true})),
                Err(error) => ("400 Bad Request", json!({"error":error})),
            };
            crate::server::routes::Response::built(
                status,
                "application/json",
                value.to_string().as_bytes(),
                "",
                control_http::Policy::Page,
            )
        }
        (Ok(()), Some(chat)) => crate::server::routes::Response::built(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: /dm/{chat}\r\n"),
            control_http::Policy::Page,
        ),
        (Ok(()), None) => {
            crate::server::routes::Response::built("204 No Content", "text/plain", b"", "", control_http::Policy::Page)
        }
        (Err(error), back) => crate::server::routes::Response::built(
            "400 Bad Request",
            "text/html; charset=utf-8",
            crate::error_page(&error, &back.map_or("/".to_owned(), |chat| format!("/dm/{chat}"))).as_bytes(),
            "",
            control_http::Policy::Page,
        ),
    };
    Some(response)
}
