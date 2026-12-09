//! A DM's transcript in two steps: [`transcript`] copies what it shows out of
//! state and the history journal under the state lock, and
//! [`Transcript::render`] builds the page from that copy alone.
//!
//! The panels other modules own (previews, GitHub publications, the project
//! folder panel) are copied as the HTML those modules render; giving them
//! their own views is later work.
use super::{RunStatus, command_html, command_text, escape, response_from_run, valid_id};
use crate::{
    State,
    runtime::RunKind,
    usage::{Activity, StatusPart},
};
use control_context::{
    agent_policy::MessageSpeaker,
    commands::{self, Kind},
};
use std::collections::{HashMap, HashSet};

const MAX_LIVE_STEPS: usize = 8;
const LIVE_STEP_CHARS: usize = 100;
const SUBAGENT_STEP_CHARS: usize = 80;

pub struct Transcript {
    id: String,
    /// Preview links and the GitHub panel, rendered by their modules.
    panels: String,
    listener: Option<(String, String)>,
    bot: Option<String>,
    entries: Vec<Entry>,
    parent_running: bool,
    subagents: Vec<SubagentStatus>,
    agents: Vec<(String, Activity)>,
    /// Every attempt's events, already rendered (see [`events_html`]), back
    /// to back; each attempt keeps its range.
    events: String,
    /// The project panel when no message carries it.
    project: Option<String>,
    /// The newest published output, for the artifact pane to notice.
    output: Option<String>,
}
enum Entry {
    Note { label: String, note: String },
    Notice(String),
    Turn(Box<Turn>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnState {
    Default,
    Running,
    Queued,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StepState {
    Running,
    Done,
    Failed,
}
impl StepState {
    fn parse(status: &str) -> Self {
        match status.trim().to_ascii_lowercase().as_str() {
            "in_progress" | "running" | "queued" | "pending" | "started" => Self::Running,
            "failed" | "error" | "cancelled" | "blocked" | "interrupted" => Self::Failed,
            _ => Self::Done,
        }
    }
    fn class(self) -> &'static str {
        match self {
            Self::Running => "step-running",
            Self::Done => "step-done",
            Self::Failed => "step-failed",
        }
    }
    fn symbol(self) -> &'static str {
        match self {
            Self::Running => "●",
            Self::Done => "✓",
            Self::Failed => "✕",
        }
    }
}
struct LiveStep {
    state: StepState,
    label: String,
}
struct LiveSteps {
    earlier: usize,
    steps: Vec<LiveStep>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum SubagentState {
    Running,
    Queued,
    WaitingDecision,
    Completed,
    Failed,
    Cancelled,
}
impl SubagentState {
    fn from_run(status: &RunStatus) -> Self {
        match status {
            RunStatus::Running | RunStatus::Cancelling => Self::Running,
            RunStatus::Queued => Self::Queued,
            RunStatus::Waiting => Self::WaitingDecision,
            RunStatus::Completed | RunStatus::Continued | RunStatus::Unrecognised(_) => Self::Completed,
            RunStatus::Failed | RunStatus::Blocked | RunStatus::Interrupted => Self::Failed,
            RunStatus::Cancelled => Self::Cancelled,
        }
    }
    fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Queued | Self::WaitingDecision)
    }
    fn sort_key(self) -> u8 {
        match self {
            Self::Running => 0,
            Self::WaitingDecision => 1,
            Self::Queued => 2,
            Self::Failed => 3,
            Self::Cancelled => 4,
            Self::Completed => 5,
        }
    }
    fn row_class(self) -> &'static str {
        match self {
            Self::Running => "subagent-running",
            Self::Queued => "subagent-queued",
            Self::WaitingDecision => "subagent-waiting",
            Self::Completed => "subagent-done",
            Self::Failed => "subagent-failed",
            Self::Cancelled => "subagent-cancelled",
        }
    }
    fn symbol(self) -> &'static str {
        match self {
            Self::Running => "●",
            Self::Queued => "◌",
            Self::WaitingDecision => "?",
            Self::Completed => "✓",
            Self::Failed => "✕",
            Self::Cancelled => "–",
        }
    }
}
struct SubagentStatus {
    chat_id: String,
    title: String,
    state: SubagentState,
    current_step: Option<String>,
}
struct Turn {
    position: usize,
    input: (MessageSpeaker, String),
    status: &'static str,
    state: TurnState,
    /// Execution order when queued; drives `.dm-queue` display order.
    queue_order: Option<u64>,
    /// Why a queued turn waits: dispatch is paused, or its account is held.
    hold: Option<String>,
    /// Live tool/command checklist for the latest attempt of an active turn.
    live_steps: Option<LiveSteps>,
    body: Body,
    /// The folder request's panel, on the message that asked for it.
    project: Option<Project>,
    delegated: Option<String>,
    run: Option<String>,
    attempts: Vec<Attempt>,
    commands: Vec<Activity>,
}
enum Body {
    Decision,
    Question(Box<crate::design::Question>),
    Child(String),
    Reply(String),
}
struct Project {
    /// A `/open` request shows only the folder panel.
    replaces_body: bool,
    part: ProjectPart,
}
enum ProjectPart {
    Importing,
    ApprovedPendingTurn,
    Requested,
    Panel(String),
}
struct Attempt {
    parts: Vec<StatusPart>,
    traced: bool,
    events: Result<std::ops::Range<usize>, String>,
}

/// Everything the transcript of chat `id` shows, read in one critical section.
pub fn transcript(state: &State, id: &str) -> Result<Transcript, &'static str> {
    let session = super::viewable(&state.chats, id)?;
    let runs = crate::conversation::Conversation::of(state, session);
    let holds = crate::providers::accounts::Holds::of(&state.runtime);
    let project_message = crate::projects::message_index(session);
    let mut events = String::new();
    let mut parent_running = false;
    let entries = session
        .messages
        .iter()
        .enumerate()
        .map(|(position, message)| {
            let run = message.run_id.as_deref().and_then(|id| runs.run(id));
            let (run_status, run_reply) = response_from_run(message, run);
            // An observer's note is retained evidence with no reply: one distinct box.
            if run.is_some_and(|r| r.source.as_str() == "advisor-note") {
                let (label, note) = message.text.split_once('\n').unwrap_or((message.text.as_str(), ""));
                return Entry::Note {
                    label: label.to_owned(),
                    note: note.to_owned(),
                };
            }
            // A Control notice without a run (operator decisions): one status line.
            if message.is_notice(run) {
                return Entry::Notice(control_context::agent_policy::notice_line(&message.text));
            }
            let state_kind = match run_status {
                RunStatus::Running => TurnState::Running,
                RunStatus::Queued => TurnState::Queued,
                _ => TurnState::Default,
            };
            let status = match run_status {
                RunStatus::Queued if run.is_some_and(|r| r.kind == RunKind::Steering) => "Queued · next turn",
                RunStatus::Queued if state.runtime.paused.is_some() => "Queued · dispatch paused",
                RunStatus::Queued => "Queued",
                RunStatus::Running => "Working…",
                RunStatus::Waiting if run.is_some_and(|r| r.delegation.is_some()) => "Delegated work",
                RunStatus::Waiting => "Your decision",
                RunStatus::Cancelling => "Stopping…",
                RunStatus::Cancelled => "Cancelled",
                RunStatus::Blocked => "Blocked",
                RunStatus::Failed => "Failed",
                RunStatus::Interrupted => "Interrupted",
                RunStatus::Completed | RunStatus::Continued | RunStatus::Unrecognised(_) => "",
            };
            let held = run.and_then(|run| holds.held(run));
            let hold = state
                .runtime
                .paused
                .clone()
                .filter(|_| *run_status == RunStatus::Queued)
                .or(held);
            let folder_request = message.run_id.is_none() && commands::tail(message.text.trim(), Kind::Open).is_some();
            let opened = session
                .project
                .as_ref()
                .and_then(|p| p.mounts.iter().find(|m| m.message_index == Some(position)));
            let folder_reply = folder_request.then(|| {
                opened
                    .map(|m| format!("Opened /workspace/{}", m.name))
                    .unwrap_or_else(|| {
                        if message.reply == crate::projects::DISMISSED {
                            message.reply.clone()
                        } else {
                            "Folder request replaced by a later request.".into()
                        }
                    })
            });
            let reply = folder_reply.as_deref().unwrap_or(run_reply);
            let question = run
                .filter(|r| matches!(r.status, RunStatus::Running | RunStatus::Waiting | RunStatus::Continued))
                .and_then(|r| {
                    r.question.as_ref().filter(|q| {
                        r.attempts
                            .last()
                            .is_some_and(|a| a.workspace_id.as_deref() == Some(&q.generation))
                    })
                });
            let body = match question {
                Some(_) if *run_status == RunStatus::Waiting => Body::Decision,
                Some(question) => Body::Question(question.clone()),
                None => reply
                    .strip_prefix("Agent conversation: ")
                    .and_then(crate::url_names::dm_route)
                    .filter(|child| {
                        valid_id(child)
                            && state
                                .chats
                                .iter()
                                .any(|c| c.id == *child && c.parent_chat.as_deref() == Some(id))
                    })
                    .map_or_else(|| Body::Reply(reply.to_owned()), |child| Body::Child(child.to_owned())),
            };
            let project = (project_message == Some(position)).then(|| Project {
                replaces_body: folder_request,
                part: if session.project.as_ref().is_some_and(|p| p.pending || p.grant.is_none()) {
                    if crate::projects::importing(id).is_some() {
                        ProjectPart::Importing
                    } else if session.project.as_ref().is_some_and(|p| p.approved_pending_turn) {
                        ProjectPart::ApprovedPendingTurn
                    } else {
                        ProjectPart::Requested
                    }
                } else {
                    ProjectPart::Panel(crate::projects::panel(&state.chats, id))
                },
            });
            let delegated = run
                .and_then(|r| r.delegation.as_ref())
                .and_then(|d| d.state().child())
                .and_then(|run_id| state.runtime.runs.get(run_id))
                .and_then(|r| r.chat_id.as_deref())
                .filter(|child| valid_id(child))
                .map(str::to_owned);
            let active_turn = matches!(run_status, RunStatus::Running | RunStatus::Cancelling);
            parent_running |= active_turn;
            let mut live_steps = None;
            let attempts = run
                .map(|run| {
                    let attempt_count = run.attempts.len();
                    run.attempts
                        .iter()
                        .enumerate()
                        .map(|(index, attempt)| {
                            let is_live_attempt = active_turn && index + 1 == attempt_count;
                            let attempt_events = crate::history::activity(run.chat_id.as_deref(), attempt)
                                .map(|activity| {
                                    if is_live_attempt {
                                        live_steps = live_steps_from(&activity);
                                    }
                                    events_html(&mut events, position, index, run_reply, &activity, is_live_attempt)
                                })
                                .map_err(|error| error.to_string());
                            Attempt {
                                parts: attempt.status(index),
                                traced: attempt.context_trace.is_some(),
                                events: attempt_events,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Entry::Turn(Box::new(Turn {
                position,
                input: (message.speaker(run), message.text.clone()),
                status,
                state: state_kind,
                queue_order: run.filter(|r| r.status == RunStatus::Queued).map(|r| r.queue_order),
                hold,
                live_steps,
                body,
                project,
                delegated,
                run: run.map(|r| r.id().as_str().to_owned()),
                attempts,
                commands: message
                    .run_id
                    .as_deref()
                    .map(|run| crate::services::command_activity(state, run).collect())
                    .unwrap_or_default(),
            }))
        })
        .collect();
    let subagents = collect_subagents(state, id, &session.actor);
    if !parent_running && subagents.iter().any(|subagent| subagent.state.is_active()) {
        parent_running = state.runtime.runs.iter().any(|run| {
            run.chat_id.as_deref() == Some(id)
                && run.actor == session.actor
                && matches!(run.status, RunStatus::Running | RunStatus::Cancelling)
        });
    }
    Ok(Transcript {
        id: id.to_owned(),
        output: crate::artifacts::newest(state, session),
        panels: format!(
            "{}{}",
            crate::previews::links(&state.previews, id),
            crate::github::panel(&state.github_publications, &state.runtime.runs, id)
        ),
        listener: crate::rooms::listener_status(state, id).map(|listener| {
            (
                listener["room"].as_str().unwrap_or("").to_owned(),
                listener["state"].as_str().unwrap_or("").to_owned(),
            )
        }),
        bot: crate::bots::status(state, id),
        entries,
        parent_running,
        subagents,
        events,
        agents: super::agent_activity(state, id)
            .into_iter()
            .map(|entry| (entry.chat.to_owned(), entry.activity))
            .collect(),
        project: (project_message.is_none()
            && session
                .project
                .as_ref()
                .is_some_and(|p| !p.pending && p.grant.is_some()))
        .then(|| crate::projects::panel(&state.chats, id)),
    })
}

impl Transcript {
    pub fn render(&self) -> String {
        let id = self.id.as_str();
        // The events are most of the page; reserve for them once.
        let mut html = String::with_capacity(self.events.len() + 512 * (self.entries.len() + 2));
        html.push_str("<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><link rel='stylesheet' href='/style.css'><link rel='stylesheet' href='/runtime.css'><link rel='stylesheet' href='/workspace.css'></head><body class='transcript'");
        if let Some(output) = &self.output {
            html.push_str(&format!(" data-artifact='{}'", escape(output)));
        }
        html.push('>');
        html.push_str(&self.panels);
        if let Some((room, state)) = &self.listener {
            html.push_str(&format!(
                "<p class='message-status'>Room #{} · {}</p>",
                escape(room),
                escape(state)
            ));
        }
        if let Some(bot) = &self.bot {
            html.push_str(&format!("<p class='message-status'>{}</p>", escape(bot)));
        }
        let is_queue_card = |turn: &Turn| {
            turn.state == TurnState::Queued
                && turn.run.is_some()
                && turn.attempts.is_empty()
                && turn.commands.is_empty()
        };
        let mut queued: Vec<&Turn> = self
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Turn(turn) if is_queue_card(turn) => Some(turn.as_ref()),
                _ => None,
            })
            .collect();
        let grouped_queue = queued.len() >= 2;
        if grouped_queue {
            queued.sort_by_key(|turn| (turn.queue_order.unwrap_or(u64::MAX), turn.position));
        }
        let mut deferred_project: Option<&ProjectPart> = None;
        for entry in &self.entries {
            match entry {
                Entry::Note { label, note } => html.push_str(&format!("<article class='advisor-note' aria-label='Observer note'><p class='advisor-note-label'>{} · read-only evidence</p><p class='preserve'>{}</p></article>", escape(label), escape(note))),
                Entry::Notice(line) => html.push_str(&format!(
                    "<p class='message-status preserve' aria-label='Control notice'>{}</p>",
                    escape(line)
                )),
                Entry::Turn(turn) if grouped_queue && is_queue_card(turn) => {
                    if let Some(project) = &turn.project {
                        deferred_project = Some(&project.part);
                    }
                }
                Entry::Turn(turn) => turn.render(id, &self.events, &mut html),
            }
        }
        if let Some(part) = deferred_project {
            render_project_part(part, &mut html);
        }
        if !self.subagents.is_empty() {
            let any_active = self.subagents.iter().any(|subagent| subagent.state.is_active());
            if any_active {
                let (summary, head_class) = subagents_summary(&self.subagents, self.parent_running);
                html.push_str(&format!(
                    "<section class='dm-subagents' aria-label='Subagents' data-transcript-key='dm-subagents'><p class='{head_class}' role='status'>{summary}</p>"
                ));
                render_subagent_list(&self.subagents, &mut html);
                html.push_str("</section>");
            } else {
                html.push_str(&format!(
                    "<details class='run-activity' data-transcript-key='subagents'><summary>Subagents · {} done</summary>",
                    self.subagents.len()
                ));
                render_subagent_list(&self.subagents, &mut html);
                html.push_str("</details>");
            }
        }
        if !self.agents.is_empty() {
            let agents = self
                .agents
                .iter()
                .map(|(chat, _)| chat)
                .collect::<std::collections::HashSet<_>>()
                .len();
            html.push_str(&format!("<details class='run-activity' data-transcript-key='agent-activity'><summary>Agent activity · {agents} active {}</summary>",if agents == 1 {"agent"} else {"agents"}));
            for (chat, activity) in &self.agents {
                html.push_str(&format!(
                    "<p class='message-status'><a target='_top' href='/dm/{}'>View agent ↗</a></p>{}",
                    escape(chat),
                    command_html(activity)
                ));
            }
            html.push_str("</details>");
        }
        if let Some(panel) = &self.project {
            html.push_str(panel);
        }
        if grouped_queue {
            render_queue_section(id, &queued, &mut html);
        }
        html.push_str("<div id='latest'></div></body></html>");
        html
    }
}

fn render_project_part(part: &ProjectPart, html: &mut String) {
    match part {
        ProjectPart::Importing => {
            html.push_str("<p class='message-status' role='status'>Importing folder… · see Requests</p>");
        }
        ProjectPart::ApprovedPendingTurn => {
            html.push_str("<p class='message-status' role='status'>Approved · mounting after current turn</p>");
        }
        ProjectPart::Requested => {
            html.push_str("<p class='message-status'>Folder request · see Requests</p>");
        }
        ProjectPart::Panel(panel) => html.push_str(panel),
    }
}

fn render_queue_section(id: &str, queued: &[&Turn], html: &mut String) {
    html.push_str(&format!(
        "<section class='dm-queue' aria-label='Queued turns' data-transcript-key='dm-queue' data-queue-reorder='/dm/{id}/queue'><div class='dm-queue-head'><span class='message-status turn-status turn-queued' role='status'>Queued · {}</span><span class='dm-queue-hint muted'>Drag to reorder</span></div><p class='dm-queue-error' role='alert' hidden></p><ol class='dm-queue-list'>",
        queued.len()
    ));
    let total = queued.len();
    for (index, turn) in queued.iter().enumerate() {
        let run_id = escape(turn.run.as_deref().unwrap_or(""));
        let (text_attrs, text) = match &turn.input {
            (MessageSpeaker::User, text) => ("class='preserve'", command_text(text)),
            (MessageSpeaker::Control, text) => ("class='preserve muted' aria-label='Control update'", escape(text)),
        };
        let status_note = if !turn.status.is_empty() && turn.status != "Queued" {
            format!("<p class='message-status'>{}</p>", turn.status)
        } else {
            String::new()
        };
        let hold = turn
            .hold
            .as_deref()
            .map(|reason| format!("<p class='message-status'>{}</p>", escape(reason)))
            .unwrap_or_default();
        let up_disabled = if index == 0 { " disabled" } else { "" };
        let down_disabled = if index + 1 == total { " disabled" } else { "" };
        html.push_str(&format!(
            "<li class='queued-turn' data-queue-run='{run_id}' data-transcript-key='queued-{run_id}'><span class='queue-grip' aria-hidden='true' title='Drag to reorder'>⋮⋮</span><span class='queue-pos' aria-hidden='true'></span><div class='queued-turn-body'><p {text_attrs}>{text}</p>{status_note}{hold}</div><form class='queue-move-form' method='post' action='/dm/{id}/queue'><input type='hidden' name='move_id' value='{run_id}'><button type='submit' name='direction' value='up' class='queue-move-btn' aria-label='Move up' title='Move up'{up_disabled}>↑</button><button type='submit' name='direction' value='down' class='queue-move-btn' aria-label='Move down' title='Move down'{down_disabled}>↓</button></form></li>"
        ));
    }
    html.push_str("</ol></section>");
}

impl Turn {
    fn render(&self, id: &str, events: &str, html: &mut String) {
        let position = self.position;
        let status = if self.status.is_empty() {
            String::new()
        } else {
            let status_class = match self.state {
                TurnState::Running => "message-status turn-status turn-working",
                TurnState::Queued => "message-status turn-status turn-queued",
                TurnState::Default => "message-status",
            };
            format!("<span class='{status_class}' role='status'>{}</span>", self.status)
        };
        let status = match &self.hold {
            Some(reason) => format!("{status}<p class='message-status'>{}</p>", escape(reason)),
            None => status,
        };
        let body = match &self.body {
            Body::Decision => "<p class='message-status'>Decision requested · see Requests</p>".to_owned(),
            Body::Question(question) => crate::design::render(question, id, false),
            Body::Child(child) => {
                format!("<p class='preserve'><a href='/dm/{child}' target='_top'>Agent conversation ↗</a></p>")
            }
            Body::Reply(reply) => format!("<p class='preserve'>{}</p>", escape(reply)),
        };
        let body = match &self.project {
            Some(project) => {
                let mut combined = if project.replaces_body { String::new() } else { body };
                render_project_part(&project.part, &mut combined);
                combined
            }
            None => body,
        };
        let input = match &self.input {
            (MessageSpeaker::User, text) => format!(
                "<article class='user-message' aria-label='You'><p class='preserve'>{}</p></article>",
                command_text(text)
            ),
            (MessageSpeaker::Control, text) => format!(
                "<p class='message-status' aria-label='Control update'>{}</p>",
                escape(text)
            ),
        };
        let live_steps = self.live_steps.as_ref().map(render_live_steps).unwrap_or_default();
        let article_class = match self.state {
            TurnState::Running => "assistant-message turn-running",
            TurnState::Queued | TurnState::Default => "assistant-message",
        };
        html.push_str(&format!(
            "{input}<article class='{article_class}' aria-label='Control'>{status}{live_steps}{body}</article>"
        ));
        if let Some(child) = &self.delegated {
            html.push_str(&format!(
                "<p class='message-status'><a href='/dm/{}' target='_top'>Delegated conversation ↗</a></p>",
                escape(child)
            ));
        }
        for (index, attempt) in self.attempts.iter().enumerate() {
            // One compact line per attempt; titles carry the full wording.
            let parts = &attempt.parts;
            let input = self.run.as_deref().filter(|_| attempt.traced).map(|run| format!("<a target='_top' href='/dm/{}/context?run={}&amp;attempt={}' title='Control input for attempt {}'>input ↗</a>",escape(id),escape(run),index+1,index+1));
            if parts.len() > 1 || input.is_some() {
                let mut line = parts
                    .iter()
                    .map(|p| format!("<span title='{}'>{}</span>", escape(&p.title), escape(&p.text)))
                    .collect::<Vec<_>>();
                line.extend(input);
                html.push_str(&format!(
                    "<p class='message-status attempt-status'>{}</p>",
                    line.join(" · ")
                ));
            }
            match &attempt.events {
                Ok(range) => html.push_str(&events[range.clone()]),
                Err(error) => html.push_str(&format!("<p class='message-status' role='alert'>{}</p>", escape(error))),
            }
        }
        if !self.commands.is_empty() {
            html.push_str(&format!("<details class='run-activity' data-transcript-key='{position}-commands'><summary>Commands · {}</summary>",self.commands.len()));
            for event in &self.commands {
                html.push_str(&command_html(event));
            }
            html.push_str("</details>");
        }
    }
}

/// One attempt's file changes, messages (other than the run's reply) and
/// other events. Built while the view is copied: the events are the bulk of
/// a transcript, and copying them to render later costs more than rendering
/// them once.
fn events_html(
    html: &mut String,
    position: usize,
    index: usize,
    reply: &str,
    events: &[Activity],
    is_live_attempt: bool,
) -> std::ops::Range<usize> {
    let start = html.len();
    for event in events.iter().filter(|event| event.kind == "file_change") {
        let patch = &event.output;
        if patch.is_empty() {
            continue;
        }
        let mut body = String::new();
        for line in patch.lines() {
            let class = match control_diff::kind(line) {
                control_diff::Kind::Add => "diff-add",
                control_diff::Kind::Remove => "diff-remove",
                control_diff::Kind::Header => "diff-header",
                control_diff::Kind::Context => "diff-context",
            };
            body.push_str("<span class='diff-line ");
            body.push_str(class);
            body.push_str("'>");
            crate::escape_into(&mut body, line);
            body.push_str("</span>");
        }
        html.push_str(&format!("<details class='edit-diff' data-transcript-key='{position}-{index}-diff-{}'><summary>Changes · attempt {} <span>{}</span></summary><pre aria-label='File changes'>{body}</pre></details>",escape(&event.id),index+1,escape(&event.text)));
    }
    for event in events
        .iter()
        .filter(|event| event.kind == "message" && event.text.trim() != reply.trim())
    {
        html.push_str(&format!("<article class='assistant-message' data-transcript-key='{position}-{index}-message-{}'><p class='preserve'>{}</p></article>",escape(&event.id),escape(&event.text)));
    }
    let step_events: Vec<&Activity> = events.iter().filter(|event| is_step_activity(event)).collect();
    if !step_events.is_empty() {
        let label = if is_live_attempt { "Step output" } else { "Steps" };
        let count = step_events.len();
        let summary = if index == 0 {
            format!("{label} · {count}")
        } else {
            format!("{label} · {count} · attempt {}", index + 1)
        };
        html.push_str(&format!(
            "<details class='run-activity' data-transcript-key='{position}-{index}-activity'><summary>{summary}</summary>"
        ));
        for (event_index, event) in step_events.into_iter().enumerate() {
            html.push_str(&format!("<details class='command-activity' data-transcript-key='{position}-{index}-event-{event_index}'><summary><span>{}</span> <code>{}</code></summary><pre>{}</pre></details>", escape(&event.status), escape(&event.text), escape(&event.output)));
        }
        html.push_str("</details>");
    }
    start..html.len()
}

fn is_step_activity(event: &Activity) -> bool {
    event.kind != "file_change" && event.kind != "message"
}

fn single_line_truncate(text: &str, max_chars: usize) -> String {
    let mut single = String::new();
    for part in text.split_whitespace() {
        if !single.is_empty() {
            single.push(' ');
        }
        single.push_str(part);
    }
    if single.chars().count() <= max_chars {
        return single;
    }
    let keep = max_chars.saturating_sub(1);
    let mut truncated: String = single.chars().take(keep).collect();
    let trimmed_len = truncated.trim_end().len();
    truncated.truncate(trimmed_len);
    truncated.push('…');
    truncated
}

fn step_label(event: &Activity, max_chars: usize) -> String {
    let label = single_line_truncate(&event.text, max_chars);
    if label.is_empty() {
        single_line_truncate(&event.kind, max_chars)
    } else {
        label
    }
}

fn live_steps_from(events: &[Activity]) -> Option<LiveSteps> {
    let steps: Vec<&Activity> = events.iter().filter(|event| is_step_activity(event)).collect();
    if steps.is_empty() {
        return None;
    }
    let earlier = steps.len().saturating_sub(MAX_LIVE_STEPS);
    let visible = steps[earlier..]
        .iter()
        .map(|event| LiveStep {
            state: StepState::parse(&event.status),
            label: step_label(event, LIVE_STEP_CHARS),
        })
        .collect();
    Some(LiveSteps {
        earlier,
        steps: visible,
    })
}

fn render_live_steps(live: &LiveSteps) -> String {
    let mut out = String::from("<ol class='live-steps' aria-label='Current steps'>");
    if live.earlier > 0 {
        out.push_str(&format!(
            "<li class='live-steps-earlier'>+{} earlier {}</li>",
            live.earlier,
            if live.earlier == 1 { "step" } else { "steps" }
        ));
    }
    for step in &live.steps {
        out.push_str(&format!(
            "<li class='{}'><span class='step-icon' aria-hidden='true'>{}</span><code>{}</code></li>",
            step.state.class(),
            step.state.symbol(),
            escape(&step.label)
        ));
    }
    out.push_str("</ol>");
    out
}

fn subagent_run_rank(status: &RunStatus) -> Option<u8> {
    match status {
        RunStatus::Queued => Some(0),
        RunStatus::Cancelling => Some(1),
        RunStatus::Waiting => Some(2),
        RunStatus::Running => Some(3),
        RunStatus::Completed
        | RunStatus::Blocked
        | RunStatus::Failed
        | RunStatus::Interrupted
        | RunStatus::Cancelled
        | RunStatus::Continued
        | RunStatus::Unrecognised(_) => None,
    }
}

fn current_step_for_run(state: &State, run: &crate::runtime::Run) -> Option<String> {
    if let Some(attempt) = run.attempts.last()
        && let Ok(activity) = crate::history::activity(run.chat_id.as_deref(), attempt)
    {
        let running = activity
            .iter()
            .rev()
            .find(|event| is_step_activity(event) && StepState::parse(&event.status) == StepState::Running);
        let latest = running.or_else(|| activity.iter().rev().find(|event| is_step_activity(event)));
        if let Some(event) = latest {
            return Some(step_label(event, SUBAGENT_STEP_CHARS));
        }
    }
    crate::services::command_activity(state, run.id())
        .last()
        .map(|event| step_label(&event, SUBAGENT_STEP_CHARS))
}

fn collect_subagents(state: &State, id: &str, actor: &crate::identity::Actor) -> Vec<SubagentStatus> {
    if !state
        .chats
        .iter()
        .any(|chat| chat.actor == *actor && chat.parent_chat.as_deref() == Some(id))
    {
        return Vec::new();
    }
    let mut descendant_ids = HashSet::from([id]);
    loop {
        let before = descendant_ids.len();
        for chat in &state.chats {
            if chat.actor == *actor
                && valid_id(&chat.id)
                && chat
                    .parent_chat
                    .as_deref()
                    .is_some_and(|parent| descendant_ids.contains(parent))
            {
                descendant_ids.insert(chat.id.as_str());
            }
        }
        if descendant_ids.len() == before {
            break;
        }
    }
    descendant_ids.remove(id);
    if descendant_ids.is_empty() {
        return Vec::new();
    }

    let mut active_runs: HashMap<&str, &crate::runtime::Run> = HashMap::new();
    let mut latest_runs: HashMap<&str, &crate::runtime::Run> = HashMap::new();
    for run in state.runtime.runs.iter() {
        if run.actor != *actor {
            continue;
        }
        let Some(chat_id) = run.chat_id.as_deref() else {
            continue;
        };
        if !descendant_ids.contains(chat_id) {
            continue;
        }
        latest_runs.insert(chat_id, run);
        if let Some(rank) = subagent_run_rank(&run.status) {
            let replace = active_runs
                .get(chat_id)
                .and_then(|current| subagent_run_rank(&current.status))
                .is_none_or(|current_rank| rank >= current_rank);
            if replace {
                active_runs.insert(chat_id, run);
            }
        }
    }

    let callsigns = crate::callsigns::all(&state.chats);
    let mut subagents = Vec::new();
    for (index, chat) in state.chats.iter().enumerate() {
        if chat.actor != *actor || !descendant_ids.contains(chat.id.as_str()) {
            continue;
        }
        let run = active_runs
            .get(chat.id.as_str())
            .copied()
            .or_else(|| {
                chat.messages
                    .iter()
                    .rev()
                    .find_map(|m| m.run_id.as_deref())
                    .and_then(|run_id| state.runtime.runs.get(run_id))
                    .filter(|r| r.actor == *actor)
            })
            .or_else(|| latest_runs.get(chat.id.as_str()).copied());
        let Some(run) = run else {
            continue;
        };
        let sub_state = SubagentState::from_run(&run.status);
        let current_step = (sub_state == SubagentState::Running)
            .then(|| current_step_for_run(state, run))
            .flatten();
        subagents.push(SubagentStatus {
            chat_id: chat.id.clone(),
            title: crate::callsigns::label(chat, callsigns[index]).into_owned(),
            state: sub_state,
            current_step,
        });
    }
    subagents.sort_by_key(|subagent| subagent.state.sort_key());
    subagents
}

fn subagents_summary(subagents: &[SubagentStatus], parent_running: bool) -> (String, &'static str) {
    let mut running = 0usize;
    let mut queued = 0usize;
    let mut waiting = 0usize;
    for subagent in subagents {
        match subagent.state {
            SubagentState::Running => running += 1,
            SubagentState::Queued => queued += 1,
            SubagentState::WaitingDecision => waiting += 1,
            SubagentState::Completed | SubagentState::Failed | SubagentState::Cancelled => {}
        }
    }
    let active = running + queued + waiting;
    let mut parts = Vec::new();
    if !parent_running {
        parts.push(format!(
            "Waiting on {active} {}",
            if active == 1 { "subagent" } else { "subagents" }
        ));
    }
    if running > 0 {
        if running >= 2 {
            parts.push(format!("{running} running in parallel"));
        } else {
            parts.push("1 running".to_owned());
        }
    }
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting on you"));
    }
    let head_class = if running > 0 {
        "dm-subagents-head subagents-running"
    } else if waiting > 0 {
        "dm-subagents-head subagents-waiting"
    } else {
        "dm-subagents-head subagents-queued"
    };
    (parts.join(" · "), head_class)
}

fn render_subagent_list(subagents: &[SubagentStatus], html: &mut String) {
    html.push_str("<ul class='subagent-list'>");
    for subagent in subagents {
        let detail = match subagent.state {
            SubagentState::Running => match &subagent.current_step {
                Some(step) => format!("Working · <code>{}</code>", escape(step)),
                None => "Working…".to_owned(),
            },
            SubagentState::Queued => "Queued".to_owned(),
            SubagentState::WaitingDecision => "Waiting for your decision".to_owned(),
            SubagentState::Completed => "Done".to_owned(),
            SubagentState::Failed => "Failed".to_owned(),
            SubagentState::Cancelled => "Cancelled".to_owned(),
        };
        html.push_str(&format!(
            "<li class='subagent-row {}'><span class='subagent-icon' aria-hidden='true'>{}</span><a target='_top' href='/dm/{}'>{}</a><span class='subagent-detail'>{detail}</span></li>",
            subagent.state.row_class(),
            subagent.state.symbol(),
            escape(&subagent.chat_id),
            escape(&subagent.title),
        ));
    }
    html.push_str("</ul>");
}
