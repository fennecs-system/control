//! Watch operations for a calling attempt: authority, ownership, the runner's
//! `watch-put`/`watch-rm`, and reads from the local spool.
use super::{MAX_WATCHES, WakeMode, Watch, WatchCall};
use crate::application::effects::Effects;
use crate::runtime::RunStatus;
use crate::store::{Save, Store};
use crate::{State, identity, tool_registry::AttemptRef, watch_frame::Event};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    ops::ControlFlow,
    time::{Duration, Instant},
};

fn fail(message: &str) -> io::Error {
    io::Error::other(message.to_owned())
}
fn digest(parts: &[&str]) -> String {
    ring::digest::digest(&ring::digest::SHA256, parts.join("\u{0}").as_bytes()).as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn node() -> io::Result<control_core::resources::NodeId> {
    control_core::resources::NodeId::try_from(crate::config::node_id().map_err(io::Error::other)?)
        .map_err(io::Error::other)
}
/// Runs a runner subcommand in the service, feeding `input` on stdin.
fn runner(service: &crate::services::Service, arguments: &[&str], input: &str) -> io::Result<Option<i32>> {
    let isolation = crate::engine::isolation();
    let (container, user) = crate::services::exec_target(isolation, service)?;
    let runner = control_isolation::ExecSpec {
        container,
        user: Some(user),
        input: control_isolation::Input::Attached,
        argv: ["control-service-runner"]
            .iter()
            .chain(arguments)
            .map(|word| (*word).to_owned())
            .collect(),
        ..Default::default()
    };
    let mut child = isolation.exec(
        &runner,
        control_isolation::Streams::new(
            control_isolation::Stream::Piped,
            control_isolation::Stream::Null,
            control_isolation::Stream::Null,
        ),
    )?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes())?;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail("The service did not answer in time"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wakes(armed: bool, bot: bool, wake_mode: WakeMode) -> &'static str {
    match (armed, bot, wake_mode) {
        (true, _, WakeMode::ExitOnly) => {
            "Only process exits or source gaps wake this chat once, after the current turn; stdout/stderr and notifications stay logged without waking."
        }
        (false, true, WakeMode::ExitOnly) => {
            "Only process exits and source gaps wake this chat; stdout/stderr and notifications stay logged without waking."
        }
        (true, _, _) => {
            "The next salient notification, policy-selected line, exit or source gap wakes this chat once, after the current turn. Keep working while useful independent actions remain; yield when genuinely waiting rather than busy-polling."
        }
        (false, true, _) => {
            "Salient notifications, policy-selected lines, exits and source gaps already wake this chat."
        }
        (false, false, _) => {
            "This chat is not a bot, so this routine will not wake it: for ongoing work request persistence with control_bot_request {} so every event wakes you; otherwise pass wake=\"terminal\" or call control_watch_wake to be woken once, or read events with control_watch_events."
        }
    }
}

/// A failed arm must restore observations as well as the bot subscription.
struct Pending(Vec<Watch>);
impl Pending {
    fn capture(watches: &[Watch], chat: &str) -> Self {
        Self(watches.iter().filter(|w| w.chat == chat).cloned().collect())
    }
    fn restore(self, watches: &mut [Watch]) {
        for previous in self.0 {
            if let Some(w) = watches.iter_mut().find(|w| w.id == previous.id) {
                w.lines = previous.lines;
                w.notifications = previous.notifications;
                w.exits = previous.exits;
                w.gap = previous.gap;
            }
        }
    }
}

/// Keep recent completed evidence, and never retire unoffered observations.
fn retire(watches: &mut Vec<Watch>, chat: &str, protected: impl Fn(&str) -> bool) -> Vec<Watch> {
    let mut retired = Vec::new();
    let mut finished = 0;
    for watch in std::mem::take(watches).into_iter().rev() {
        if watch.chat == chat && !watch.active() {
            finished += 1;
        }
        if watch.chat == chat
            && !watch.active()
            && finished > 16
            && watch.lines == 0
            && watch.pending_notifications() == 0
            && watch.held_notifications() == 0
            && watch.exits.is_empty()
            && watch.gap.is_none()
            && !protected(&watch.id)
        {
            retired.push(watch);
        } else {
            watches.push(watch);
        }
    }
    watches.reverse();
    retired.reverse();
    retired
}

fn arm_saved(state: &mut State, chat: &str, save: impl FnOnce(&mut State) -> io::Result<()>) -> io::Result<bool> {
    let bots = state.bots.clone();
    let notice = state.runtime.notice.clone();
    let pending = Pending::capture(&state.watches, chat);
    let armed = crate::bots::arm(state, chat).map_err(fail)?;
    if armed && let Err(error) = save(state) {
        state.bots = bots;
        state.runtime.notice = notice;
        pending.restore(&mut state.watches);
        return Err(error);
    }
    Ok(armed)
}

pub(super) fn execute(shared: &Store, attempt: &AttemptRef<'_>, call: WatchCall) -> io::Result<Value> {
    let node = node()?;
    let caller = shared.read(|state| -> io::Result<_> {
        let run = state
            .runtime
            .runs
            .get(attempt.run)
            .filter(|run| {
                run.status == RunStatus::Running
                    && run.attempts.last().and_then(|a| a.workspace_id.as_deref()) == Some(attempt.generation)
            })
            .ok_or_else(|| fail("Attempt is not active"))?;
        identity::authorize(&run.actor, run.action).map_err(io::Error::other)?;
        if crate::delegation::is_judge(run) {
            return Err(fail("Judges cannot use watches"));
        }
        run.chat_id.as_ref().ok_or_else(|| fail("A chat is required"))?;
        Ok(run.clone())
    })??;
    let chat = caller.chat_id.clone().unwrap_or_default();
    let reachable = |state: &State, watch: &Watch| {
        watch.chat == chat
            || state.services.iter().any(|service| {
                service.resource.id.as_str() == watch.service
                    && crate::services::accessible(crate::chat::Lineage::of(&state.chats), service, &node, &caller)
            })
    };
    match call {
        WatchCall::Start {
            service_id,
            name,
            command,
            permanent,
            wake,
            wake_mode,
            wake_policy,
            notifications,
            salience,
        } => {
            let id = format!(
                "w-{}",
                digest(&[attempt.run, attempt.generation, attempt.nonce, &service_id, &name])
            );
            // Break: this request's watch, started before.
            let (found, seen) = shared.read_seen(|state| -> io::Result<ControlFlow<Value, _>> {
                if let Some(existing) = state.watches.iter().find(|watch| watch.id == id) {
                    return Ok(ControlFlow::Break(existing.brief()));
                }
                if state
                    .watches
                    .iter()
                    .filter(|watch| watch.chat == chat && watch.active())
                    .count()
                    >= MAX_WATCHES
                {
                    return Err(fail("This chat already runs 8 watches; stop one first"));
                }
                let service = state
                    .services
                    .iter()
                    .find(|service| {
                        service.resource.id.as_str() == service_id
                            && crate::services::accessible(
                                crate::chat::Lineage::of(&state.chats),
                                service,
                                &node,
                                &caller,
                            )
                    })
                    .ok_or_else(|| fail("Service is not owned by this chat or its team"))?
                    .binding_snapshot();
                let proxy = crate::ports::proxy_exports(&state.ports, &service);
                Ok(ControlFlow::Continue((service, proxy)))
            })?;
            let (service, proxy) = match found? {
                ControlFlow::Break(existing) => {
                    // The watch it shows may not be durable yet.
                    seen.wait();
                    return Ok(existing);
                }
                ControlFlow::Continue(found) => found,
            };
            // Approved egress brings HTTPS_PROXY, as for exec, when it fits the runner's bound.
            let launched = if command.len() + proxy.len() <= 16_000 {
                format!("{proxy}{command}")
            } else {
                command.clone()
            };
            if !crate::services::supports_watches(crate::engine::isolation(), &service)? {
                return Err(fail(
                    "This service's image predates watches; start a new service from rebuilt worker images",
                ));
            }
            let mut arguments = vec!["watch-put", &id, if permanent { "permanent" } else { "transient" }];
            if notifications {
                arguments.push("notify-v1");
            }
            match runner(&service, &arguments, &launched)? {
                Some(0) => {}
                Some(2) if notifications => {
                    return Err(fail(
                        "This service runner does not support notifications; start a new service from rebuilt worker images",
                    ));
                }
                Some(3) => return Err(fail("This service already supervises 8 watches")),
                _ => return Err(fail("The service rejected the watch")),
            }
            let watch = Watch {
                id: id.clone(),
                name,
                chat: chat.clone(),
                service: service_id,
                generation: service.resource.generation.get(),
                permanent,
                command: command.chars().take(200).collect(),
                stopped: false,
                wake_mode,
                wake_policy,
                notification_channel: notifications,
                notifications: None,
                suppressed_notifications: 0,
                salience: salience.map(|filter| Box::new(super::Salience::new(filter))),
                created_by: Some(super::Creator {
                    run: attempt.run.into(),
                    attempt: attempt.generation.into(),
                }),
                seen: 0,
                lines: 0,
                line_seq: 0,
                wake_seq: None,
                gap: None,
                exits: Vec::new(),
                last_exit: None,
                recent: Vec::new(),
            };
            let summary = watch.brief();
            // Answered, and the retired watches' spools discarded, once durable.
            let staged = shared.staged(|state, mut stage| -> io::Result<(bool, bool)> {
                let finished = {
                    let State { watches, bots, .. } = &mut *state;
                    retire(watches, &chat, |id| bots.retains_watch(id))
                };
                state.watches.push(watch);
                let bots = wake.then(|| state.bots.clone());
                let notice = state.runtime.notice.clone();
                let pending = Pending::capture(&state.watches, &chat);
                let discard = Effects::discard(finished.iter().map(|old| old.id.clone()).collect());
                let saved = if wake {
                    crate::bots::arm(state, &chat).map_err(fail)
                } else {
                    Ok(false)
                }
                .and_then(|armed| stage.save_then(state, discard).map(|()| armed));
                match saved {
                    Ok(armed) => Ok((armed, crate::bots::defined(state, &chat))),
                    Err(error) => {
                        if let Some(bots) = bots {
                            state.bots = bots;
                        }
                        state.runtime.notice = notice;
                        state.watches.retain(|watch| watch.id != id);
                        state.watches.extend(finished);
                        pending.restore(&mut state.watches);
                        Err(error)
                    }
                }
            })?;
            let (armed, bot) = match staged.wait()? {
                Ok(answer) => answer,
                Err(error) => {
                    let _ = runner(&service, &["watch-rm", &id], "");
                    return Err(error);
                }
            };
            let mut value = summary;
            value["wakes"] = json!(wakes(armed, bot, wake_mode));
            Ok(value)
        }
        WatchCall::Wake => shared
            .staged(|state, stage| {
                let armed = arm_saved(state, &chat, |state| stage.save(state))?;
                Ok(json!({"armed":armed,"wakes":wakes(armed, true, WakeMode::Terminal)}))
            })?
            .wait()?,
        WatchCall::Status { watch_id } => shared.read(|state| {
            let watches = state
                .watches
                .iter()
                .filter(|watch| watch_id.as_ref().is_none_or(|id| &watch.id == id) && reachable(state, watch))
                .map(Watch::summary)
                .collect::<Vec<_>>();
            if watch_id.is_some() && watches.is_empty() {
                return Err(fail("Watch not found in this chat"));
            }
            Ok(json!({"watches":watches}))
        })?,
        WatchCall::Events {
            watch_id,
            after,
            include_logs,
        } => {
            let (seen, logs, read, salience) = shared.read(|state| -> io::Result<_> {
                let watch = state
                    .watches
                    .iter()
                    .find(|watch| watch.id == watch_id)
                    .filter(|watch| reachable(state, watch))
                    .ok_or_else(|| fail("Watch not found in this chat"))?;
                let (seen, logs) = (watch.seen, include_logs || !watch.notification_channel);
                let read = super::delivery::prepare_view(state, attempt, &watch_id, after, logs)?;
                if read.after > seen {
                    return Err(fail("Watch cursor is beyond observed evidence"));
                }
                Ok((seen, logs, read, watch.salience.as_ref().map(|s| s.counts())))
            })??;
            let page = super::page(&watch_id, read.after, read.maximum.unwrap_or(seen), logs);
            let (events, cursor, source_gap) = (page.events, page.cursor, page.gap || read.gap);
            // The receipt is handed out once the delivery it records is durable.
            let receipt = shared
                .staged(|state, stage| {
                    super::delivery::record(state, attempt, &watch_id, &read, cursor, source_gap, |state| {
                        stage.save(state)
                    })
                })?
                .wait()??;
            let events = events.into_iter().map(|(frame, truncated)| match frame.event {
                Event::Line(line) => json!({"seq":frame.seq,"line":String::from_utf8_lossy(&line),"truncated":truncated}),
                Event::Notification(payload) => json!({"seq":frame.seq,"notification":String::from_utf8_lossy(&payload),"truncated":truncated}),
                Event::Exit { code, signal, restarts, gave_up } => json!({"seq":frame.seq,"exit":{"code":code,"signal":signal,"restarts":restarts,"gave_up":gave_up}}),
            }).collect::<Vec<_>>();
            // The tool description carries the standing evidence and receipt rules.
            Ok(
                json!({"events":events,"includes_logs":logs,"cursor":cursor,"more":cursor<read.maximum.unwrap_or(seen),"source_gap":source_gap,"receipt":receipt.as_deref().map(crate::turn_context::receipt_handle),"salience":salience}),
            )
        }
        WatchCall::Stop { watch_id } => {
            let service = shared.read(|state| -> io::Result<_> {
                let watch = state
                    .watches
                    .iter()
                    .find(|watch| watch.id == watch_id)
                    .filter(|watch| reachable(state, watch))
                    .ok_or_else(|| fail("Watch not found in this chat"))?;
                Ok(state
                    .services
                    .iter()
                    .find(|service| {
                        service.resource.id.as_str() == watch.service
                            && service.resource.generation.get() == watch.generation
                    })
                    .map(|service| service.binding_snapshot()))
            })??;
            if let Some(service) = &service
                && service.resource.phase.container().is_some()
                && runner(service, &["watch-rm", &watch_id], "")? != Some(0)
            {
                return Err(fail("The service could not stop the watch"));
            }
            shared
                .staged(|state, stage| {
                    let index = state
                        .watches
                        .iter()
                        .position(|watch| watch.id == watch_id)
                        .ok_or_else(|| fail("Watch not found in this chat"))?;
                    let previous = state.watches[index].stopped;
                    state.watches[index].stopped = true;
                    if let Err(error) = stage.save(state) {
                        state.watches[index].stopped = previous;
                        return Err(error);
                    }
                    Ok(state.watches[index].brief())
                })?
                .wait()?
        }
    }
}

#[cfg(test)]
mod tests;
