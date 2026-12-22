pub(crate) mod retained;

use crate::identity::Actor;
use crate::runtime::RunStatus;
use control_web::usage as view;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

pub use control_ai::{Accounting, Activity, StatusPart, Tokens, attempt_status};

/// An attempt's lifecycle status, saved as its lowercase name. Unlike a run,
/// an attempt is never queued, cancelling or continued.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptStatus {
    /// No status recorded: saved as the empty string, as `String::default()` was.
    #[default]
    #[serde(rename = "")]
    Unset,
    Running,
    Completed,
    Waiting,
    Blocked,
    Failed,
    Interrupted,
    Cancelled,
    /// A saved status no current code writes, kept verbatim so old state and
    /// history still load and save unchanged.
    #[serde(untagged)]
    Unrecognised(String),
}
impl AttemptStatus {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Unset => "",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Unrecognised(status) => status,
        }
    }
}
impl std::fmt::Display for AttemptStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
/// A failed or paused turn's outcome becomes its attempt's status.
impl From<control_agent::Status> for AttemptStatus {
    fn from(status: control_agent::Status) -> Self {
        use control_agent::Status;
        match status {
            Status::Blocked => Self::Blocked,
            Status::Failed => Self::Failed,
            Status::Cancelled => Self::Cancelled,
            Status::Waiting => Self::Waiting,
            Status::Interrupted => Self::Interrupted,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Attempt {
    /// Reconstructed from the durable run on each admission.
    #[serde(skip)]
    pub(crate) turn_access: Option<crate::programs::TurnAccess>,
    /// None means the default policy: bounded ordinary attempts, unlimited
    /// approved persistent agents. Explicit operator limits always take priority.
    pub explicit_timeout_seconds: Option<u64>,
    /// The bot turn limit captured at admission, applied while the chat is an
    /// approved persistent bot and no explicit limit is set. None: unlimited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_timeout_seconds: Option<u64>,
    /// The local-model turn limit captured at admission, applied to every
    /// attempt on the local backend (chats and bots) when no explicit limit is
    /// set. None: unlimited (or captured before the setting existed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination: Option<crate::attempt_control::Termination>,
    // `recovery` and `github_source` are boxed: rare and large, and every
    // finished run keeps its attempts in memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Box<crate::recovery::Candidate>>,
    #[serde(skip_serializing_if = "crate::history::Spilled::is_unset")]
    pub turn_mailbox: crate::history::Spilled<Option<Box<control_context::turn_mailbox::Mailbox>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_trace: Option<Box<crate::turn_context::TraceRef>>,
    /// Backend fit checks, absent for old attempts and opaque provider loops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_pressure: Option<Box<control_ai::ContextPressure>>,
    pub github_source: Option<Box<crate::github::Source>>,
    pub command_jobs: Vec<crate::command_jobs::Job>,
    pub review_only: bool,
    pub project: Option<String>,
    pub project_parent: Option<String>,
    pub project_base: Option<String>,
    pub project_checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub project_read_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_read_only_mounts: Vec<String>,
    pub backend: crate::backend::Backend,
    /// The account its run captured at admission, kept with its usage so it
    /// can be accounted per account. Absent: the implicit `default` account.
    #[serde(skip_serializing_if = "crate::accounts::AccountName::is_implicit")]
    pub account: crate::accounts::AccountName,
    pub image: Option<String>,
    pub node_id: Option<String>,
    pub parent_artifact: Option<String>,
    pub artifact: Option<String>,
    pub workspace_id: Option<String>,
    pub activity: Vec<Activity>,
    /// Tool calls the finished attempt made, counted before its activity
    /// moves to the journal, for a goal's progress check (`crate::goal`).
    #[serde(skip_serializing_if = "crate::goal::ToolCalls::is_zero")]
    pub tool_calls: crate::goal::ToolCalls,
    /// Line of the chat's history journal holding this finished attempt's
    /// activity, once it has left state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<u64>,
    pub omitted_history: usize,
    pub started_unix: u64,
    pub elapsed_ms: u64,
    pub provider: String,
    pub model: String,
    pub status: AttemptStatus,
    pub tokens: Option<Tokens>,
    /// How far `tokens` can be trusted. Absent on records from before it was kept.
    #[serde(skip_serializing_if = "Accounting::is_unrecorded")]
    pub accounting: Accounting,
    /// The model the provider says served the attempt, when it says
    /// (`model` is the requested one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    /// Advisory notes already appended to this attempt's tool results.
    #[serde(skip_serializing_if = "crate::worker_tools::nudges::Nudges::is_clear")]
    pub nudges: crate::worker_tools::nudges::Nudges,
    /// Core-tool listing profile frozen at attempt dispatch so `tools/list`,
    /// `control_tool_search`, and the deferred index stay aligned even if chat
    /// settings (room, lenses, bot) change mid-attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_profile: Option<crate::worker_tools::deferred::Profile>,
    /// A local turn's latest reasoning when it was cut off, bounded, for the
    /// host checkpoint the worker builds next. Never saved with the attempt.
    #[serde(skip)]
    pub interrupted_reasoning: Option<String>,
    /// The provider failure the backend classified, for the host to act on
    /// (a usage limit cools the account down). Never saved with the attempt.
    #[serde(skip)]
    pub cause: Option<control_agent::Cause>,
    /// Transient `pre_turn` hook note injected into the composed model input.
    #[serde(skip)]
    pub pre_turn_note: Option<String>,
    /// Transient Tier A `choose_effort` policy decision applied to this attempt.
    #[serde(skip)]
    pub policy_effort: Option<control_policy::EffortLevel>,
}
impl Attempt {
    /// The workspace checkpoint identifier representing this attempt's published
    /// state for handoff, continuity, and pause/resume matching. A zero-edit or
    /// read-only turn on an initial project seed creates no checkpoint directory
    /// and remains anchored at its grant ID.
    pub(crate) fn checkpoint_ref(&self) -> Option<&str> {
        self.project_checkpoint
            .as_deref()
            .or(self.artifact.as_deref())
            .or_else(|| {
                self.project_parent
                    .is_none()
                    .then_some(self.project.as_deref())
                    .flatten()
            })
    }
    /// Records what the provider reported, whatever the attempt's outcome.
    pub fn record_usage(&mut self, usage: control_ai::Usage) {
        self.accounting = usage.accounting();
        self.tokens = usage.tokens;
        if usage.model.is_some() {
            self.reported_model = usage.model;
        }
    }
    /// Still in progress: its tokens, if any, are the totals reported so far.
    pub fn running(&self) -> bool {
        self.status == AttemptStatus::Running
    }
    /// The attempt's compact status line; see [`attempt_status`].
    pub fn status(&self, index: usize) -> Vec<StatusPart> {
        attempt_status(
            index,
            self.tokens,
            self.accounting,
            self.running(),
            self.omitted_history,
        )
    }
    /// Callers expose this only for successfully completed runs. The accepted
    /// handoff is the single retained source, not a duplicated summary field.
    pub(crate) fn task_progress(&self) -> Option<&str> {
        self.turn_mailbox.as_ref()?.accepted()?.progress.as_deref()
    }
    pub fn new() -> Self {
        let model = default_model();
        Self {
            started_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            provider: "OpenAI / Codex".into(),
            model,
            status: AttemptStatus::Running,
            ..Self::default()
        }
    }
}
pub fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
}
pub fn default_model() -> String {
    std::env::var("CONTROL_CODEX_MODEL")
        .ok()
        .filter(|s| valid_model(s))
        .unwrap_or_else(|| "gpt-6.1-sol".into())
}

/// Keep numeric accounting and a bounded selection of command/activity fields.
#[cfg(test)]
pub fn capture(reader: impl std::io::Read) -> Option<Tokens> {
    control_ai::json_lines_usage(reader, control_ai::codex::Codex::default(), |_| {})
        .1
        .tokens
}

#[derive(Default)]
struct Summary {
    tokens: Tokens,
    attempts: u64,
    measured: u64,
    completed: u64,
    failed: u64,
    interrupted: u64,
    partial: u64,
    no_call: u64,
    /// Attempts still running: their tokens are the totals reported so far.
    running: u64,
    /// Running attempts with nothing reported yet: pending, not unknown.
    pending: u64,
}
impl Summary {
    fn add(&mut self, attempt: &Attempt) {
        self.attempts += 1;
        if attempt.running() {
            self.running += 1;
            self.pending += u64::from(attempt.tokens.is_none());
        }
        match attempt.accounting {
            // A running total is a lower bound until the attempt ends: counted as running.
            Accounting::Partial if !attempt.running() => self.partial += 1,
            // No model call: counted as measured with nothing to add.
            Accounting::NotLaunched if attempt.tokens.is_none() => self.measured += 1,
            _ => {}
        }
        if attempt.accounting == Accounting::NotLaunched {
            self.no_call += 1;
        }
        match attempt.status {
            AttemptStatus::Completed => self.completed += 1,
            AttemptStatus::Failed => self.failed += 1,
            AttemptStatus::Interrupted => self.interrupted += 1,
            AttemptStatus::Unset
            | AttemptStatus::Running
            | AttemptStatus::Waiting
            | AttemptStatus::Blocked
            | AttemptStatus::Cancelled
            | AttemptStatus::Unrecognised(_) => {}
        }
        if let Some(tokens) = attempt.tokens {
            self.measured += 1;
            self.tokens.add(tokens);
        }
    }
}

fn actor_label(actor: &Actor) -> String {
    match actor {
        Actor::LocalOperator => "Local operator".into(),
        Actor::DiscordDm { user_id, .. } | Actor::Discord { user_id, .. } => {
            format!("Discord {user_id}")
        }
        Actor::Unknown => "Unknown".into(),
    }
}

fn to_view_summary(sum: &Summary) -> view::Summary {
    view::Summary {
        attempts: sum.attempts,
        measured: sum.measured,
        running: sum.running,
        pending: sum.pending,
        partial: sum.partial,
        no_call: sum.no_call,
        completed: sum.completed,
        failed: sum.failed,
        interrupted: sum.interrupted,
        tokens: view::TokenCounts {
            input_tokens: sum.tokens.input_tokens,
            cached_input_tokens: sum.tokens.cached_input_tokens,
            output_tokens: sum.tokens.output_tokens,
        },
    }
}

/// An attempt in progress, as the Usage page lists it.
fn running_of(run: &crate::runtime::Run) -> Option<view::RunningAttempt> {
    let attempt = run.attempts.last().filter(|a| a.running())?;
    Some(view::RunningAttempt {
        run: run.id().as_str().to_owned(),
        provider: attempt.provider.clone(),
        model: attempt.model.clone(),
        served: attempt.reported_model.clone().filter(|m| *m != attempt.model),
        tokens: attempt.tokens.map(|t| view::TokenCounts {
            input_tokens: t.input_tokens,
            cached_input_tokens: t.cached_input_tokens,
            output_tokens: t.output_tokens,
        }),
        unrecorded: attempt.accounting.is_unrecorded(),
    })
}

/// The Usage page: node totals (DMs, runs, genes) above model usage.
pub fn render(state: &crate::State) -> String {
    Page::of(state).render(today())
}
/// The current UTC day, which ends the Usage page's activity grid.
pub(crate) fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86400)
}
/// What the Usage page shows: attempt totals summed while state is read, so
/// `control_web::usage` renders it after the state lock is released.
pub(crate) struct Page(view::Page);
impl Page {
    pub(crate) fn of(state: &crate::State) -> Self {
        let runtime = &state.runtime;
        let mut overall = Summary::default();
        let mut people: BTreeMap<String, Summary> = BTreeMap::new();
        let mut models: BTreeMap<String, Summary> = BTreeMap::new();
        let mut days: BTreeMap<String, Summary> = BTreeMap::new();
        let mut daily: BTreeMap<u64, u64> = BTreeMap::new();
        let legacy = runtime
            .runs
            .iter()
            .filter(|run| run.attempts.is_empty() && !matches!(run.status, RunStatus::Queued | RunStatus::Running))
            .count();
        let running = runtime.runs.iter().rev().filter_map(running_of).collect();
        let mut runs = runtime.runs.len();
        let mut last_retired = None;
        retained::visit(runtime, true, |id, _, _, actor, attempt| {
            if actor.is_none() && last_retired != Some(id) {
                runs += 1;
                last_retired = Some(id);
            }
            let person = actor.map(actor_label).unwrap_or_else(|| "Pruned workers".into());
            overall.add(attempt);
            people.entry(person).or_default().add(attempt);
            models
                .entry(format!("{} · {}", attempt.provider, attempt.model))
                .or_default()
                .add(attempt);
            days.entry(day_label(attempt.started_unix)).or_default().add(attempt);
            if let Some(tokens) = attempt.tokens {
                *daily.entry(attempt.started_unix / 86400).or_default() += tokens.input_tokens + tokens.output_tokens;
            }
        });
        Self(view::Page {
            chats: state.chats.len(),
            runs,
            genes: state.lens_library.current().len(),
            overall: to_view_summary(&overall),
            people: people.iter().map(|(k, v)| (k.clone(), to_view_summary(v))).collect(),
            models: models.iter().map(|(k, v)| (k.clone(), to_view_summary(v))).collect(),
            days: days.iter().map(|(k, v)| (k.clone(), to_view_summary(v))).collect(),
            daily,
            running,
            legacy,
        })
    }
    /// The page, its activity grid ending on UTC day `today`.
    pub(crate) fn render(&self, today: u64) -> String {
        self.0.render(today)
    }
}

#[derive(Default)]
struct StatsBucket {
    summary: Summary,
    elapsed_ms: u64,
    unrecorded: u64,
}

impl StatsBucket {
    fn add(&mut self, attempt: &Attempt) {
        self.summary.add(attempt);
        self.elapsed_ms = self.elapsed_ms.saturating_add(attempt.elapsed_ms);
        if attempt.tokens.is_none() && !attempt.running() && attempt.accounting != Accounting::NotLaunched {
            self.unrecorded += 1;
        }
    }

    fn rank(&self) -> std::cmp::Reverse<(u64, u64)> {
        let tokens = self.summary.tokens;
        std::cmp::Reverse((
            tokens.input_tokens.saturating_add(tokens.output_tokens),
            self.summary.attempts,
        ))
    }

    fn to_json(&self) -> serde_json::Value {
        let input = self.summary.tokens.input_tokens;
        let cached = self.summary.tokens.cached_input_tokens;
        let output = self.summary.tokens.output_tokens;
        serde_json::json!({
            "attempts": self.summary.attempts,
            "measured": self.summary.measured,
            "unrecorded": self.unrecorded,
            "running": self.summary.running,
            "completed": self.summary.completed,
            "failed": self.summary.failed,
            "interrupted": self.summary.interrupted,
            "partial": self.summary.partial,
            "no_call": self.summary.no_call,
            "input_tokens": input,
            "cached_input_tokens": cached,
            "output_tokens": output,
            "total_tokens": input.saturating_add(output),
            "elapsed_ms": self.elapsed_ms,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageScope<'a> {
    Node,
    Team(&'a str),
}

/// Pure lock-free token and timing aggregation per provider, model/account, and
/// chat over an optional time window (`1h`, `24h`, `7d`, `30d`, `all`).
pub(crate) fn stats_json(
    state: &crate::State,
    arguments: &serde_json::Value,
    now_unix: u64,
) -> Result<serde_json::Value, &'static str> {
    stats_json_scoped(state, arguments, now_unix, UsageScope::Node)
}

pub(crate) fn stats_json_scoped(
    state: &crate::State,
    arguments: &serde_json::Value,
    now_unix: u64,
    scope: UsageScope<'_>,
) -> Result<serde_json::Value, &'static str> {
    let window = arguments["window"].as_str().unwrap_or("all");
    let cutoff = match window {
        "1h" => Some(now_unix.saturating_sub(3_600)),
        "24h" => Some(now_unix.saturating_sub(86_400)),
        "7d" => Some(now_unix.saturating_sub(7 * 86_400)),
        "30d" => Some(now_unix.saturating_sub(30 * 86_400)),
        "all" => None,
        _ => return Err("Window must be one of: 1h, 24h, 7d, 30d, all."),
    };
    let team_chats: Option<std::collections::HashSet<&str>> = match scope {
        UsageScope::Node => None,
        UsageScope::Team(chat_id) => Some(crate::chat::Lineage::of(&state.chats).team(chat_id)),
    };
    let chat_filter = match arguments["chat"].as_str().filter(|s| !s.is_empty()) {
        Some(id) if crate::chat::valid_id(id) => {
            if let Some(allowed) = &team_chats
                && !allowed.contains(id)
            {
                return Err("Read usage stats for your own team; only an approved antibody reads other teams.");
            }
            Some(id)
        }
        Some(_) => return Err("Invalid chat ID."),
        None => None,
    };
    let provider_filter = arguments["provider"].as_str().map(str::trim).filter(|s| !s.is_empty());

    let mut totals = StatsBucket::default();
    let mut by_provider: BTreeMap<&'static str, StatsBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<(&'static str, String, String), StatsBucket> = BTreeMap::new();
    let mut by_chat: BTreeMap<String, StatsBucket> = BTreeMap::new();
    let mut by_task: BTreeMap<&str, (u64, StatsBucket)> = BTreeMap::new();
    let mut matched_runs: u64 = 0;

    let mut last_run = None;
    retained::visit(&state.runtime, team_chats.is_none(), |id, task, chat, _, attempt| {
        if let Some(allowed) = &team_chats
            && !chat.is_some_and(|id| allowed.contains(id))
        {
            return;
        }
        if let Some(want_chat) = chat_filter
            && chat != Some(want_chat)
        {
            return;
        }
        if let Some(min_ts) = cutoff
            && attempt.started_unix < min_ts
        {
            return;
        }
        let backend_id = attempt.backend.id();
        if let Some(want_provider) = provider_filter
            && !backend_id.eq_ignore_ascii_case(want_provider)
            && !attempt.provider.eq_ignore_ascii_case(want_provider)
        {
            return;
        }
        let (runs, usage) = by_task.entry(task).or_default();
        usage.add(attempt);
        if last_run != Some(id) {
            *runs += 1;
            last_run = Some(id);
            matched_runs += 1;
        }
        totals.add(attempt);
        by_provider.entry(backend_id).or_default().add(attempt);
        let model_name = attempt
            .reported_model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or(&attempt.model)
            .to_owned();
        let account_name = attempt.account.as_str().to_owned();
        by_model
            .entry((backend_id, model_name, account_name))
            .or_default()
            .add(attempt);
        if let Some(chat_id) = chat {
            by_chat.entry(chat_id.to_owned()).or_default().add(attempt);
        }
    });

    let providers_out: Vec<serde_json::Value> = by_provider
        .into_iter()
        .map(|(provider, bucket)| {
            let mut obj = bucket.to_json();
            obj["provider"] = serde_json::json!(provider);
            obj
        })
        .collect();

    let models_out: Vec<serde_json::Value> = by_model
        .into_iter()
        .map(|((provider, model, account), bucket)| {
            let mut obj = bucket.to_json();
            obj["provider"] = serde_json::json!(provider);
            obj["model"] = serde_json::json!(model);
            obj["account"] = serde_json::json!(account);
            obj
        })
        .collect();

    let titles: std::collections::HashMap<&str, String> = state
        .chats
        .iter()
        .zip(crate::callsigns::all(&state.chats))
        .map(|(chat, cs)| (chat.id.as_str(), crate::callsigns::label(chat, cs).into_owned()))
        .collect();
    let mut chat_rows: Vec<(String, StatsBucket)> = by_chat.into_iter().collect();
    // Stable sorts keep the map's ID order for ties.
    chat_rows.sort_by_key(|(_, bucket)| bucket.rank());
    let chats_out: Vec<serde_json::Value> = chat_rows
        .into_iter()
        .take(50)
        .map(|(chat_id, bucket)| {
            let mut obj = bucket.to_json();
            obj["title"] = serde_json::json!(titles.get(chat_id.as_str()).cloned().unwrap_or_default());
            obj["chat_id"] = serde_json::json!(chat_id);
            obj
        })
        .collect();

    let mut tasks: Vec<_> = by_task.into_iter().collect();
    tasks.sort_by_key(|(_, (_, bucket))| bucket.rank());
    let tasks_out: Vec<_> = tasks
        .iter()
        .take(10)
        .map(|(task, (runs, bucket))| {
            let mut row = bucket.to_json();
            row["task_id"] = serde_json::json!(task);
            row["runs"] = serde_json::json!(runs);
            row
        })
        .collect();

    let mut totals_json = totals.to_json();
    totals_json["tasks"] = serde_json::json!(tasks.len());
    totals_json["runs"] = serde_json::json!(matched_runs);
    if scope == UsageScope::Node && state.runtime.retired_usage.truncated() {
        totals_json["pruned_history_truncated"] = serde_json::json!(true);
    }

    Ok(serde_json::json!({
        "window": window,
        "now_unix": now_unix,
        "cutoff_unix": cutoff,
        "totals": totals_json,
        "by_provider": providers_out,
        "by_model": models_out,
        "by_chat": chats_out,
        "by_task": tasks_out,
    }))
}

const MAX_CHAT_STATS_ROWS: usize = 50;

pub(crate) fn chat_stats_url(chat: &str) -> String {
    format!("{}/stats", crate::url_names::dm(chat))
}

fn build_chat_stats(state: &crate::State, session: &crate::chat::Session) -> view::ChatStats {
    let chat_id = session.id.as_str();
    let subtree = crate::chat::Lineage::of(&state.chats).subtree([chat_id]);
    let mut child_stats: BTreeMap<&str, (u64, StatsBucket)> = state
        .chats
        .iter()
        .filter(|c| c.id != chat_id && c.actor == session.actor && subtree.contains(c.id.as_str()))
        .map(|c| (c.id.as_str(), (0u64, StatsBucket::default())))
        .collect();

    let mut runs: u64 = 0;
    let mut totals = StatsBucket::default();
    let mut by_model: BTreeMap<(String, String, String), StatsBucket> = BTreeMap::new();

    for run in state.runtime.runs.iter() {
        let Some(run_chat) = run.chat_id.as_deref() else {
            continue;
        };
        if run_chat == chat_id {
            runs += 1;
            for attempt in &run.attempts {
                totals.add(attempt);
                let provider = if attempt.provider.is_empty() {
                    attempt.backend.label().to_owned()
                } else {
                    attempt.provider.clone()
                };
                let model = attempt
                    .reported_model
                    .as_deref()
                    .filter(|m| !m.is_empty())
                    .unwrap_or(&attempt.model)
                    .to_owned();
                let account = attempt.account.as_str().to_owned();
                by_model.entry((provider, model, account)).or_default().add(attempt);
            }
        } else if let Some((child_runs, bucket)) = child_stats.get_mut(run_chat) {
            *child_runs += 1;
            for attempt in &run.attempts {
                bucket.add(attempt);
            }
        }
    }

    let titles: std::collections::HashMap<&str, String> = if child_stats.is_empty() {
        std::collections::HashMap::new()
    } else {
        state
            .chats
            .iter()
            .zip(crate::callsigns::all(&state.chats))
            .filter(|(c, _)| child_stats.contains_key(c.id.as_str()))
            .map(|(chat, cs)| (chat.id.as_str(), crate::callsigns::label(chat, cs).into_owned()))
            .collect()
    };

    let mut model_rows: Vec<((String, String, String), StatsBucket)> = by_model.into_iter().collect();
    model_rows.sort_by(|a, b| {
        let ta =
            a.1.summary
                .tokens
                .input_tokens
                .saturating_add(a.1.summary.tokens.output_tokens);
        let tb =
            b.1.summary
                .tokens
                .input_tokens
                .saturating_add(b.1.summary.tokens.output_tokens);
        tb.cmp(&ta)
            .then_with(|| b.1.summary.attempts.cmp(&a.1.summary.attempts))
            .then_with(|| a.0.cmp(&b.0))
    });
    let models = model_rows
        .into_iter()
        .take(MAX_CHAT_STATS_ROWS)
        .map(|((provider, model, account), bucket)| view::ModelStats {
            provider,
            model,
            account,
            summary: to_view_summary(&bucket.summary),
            elapsed_ms: bucket.elapsed_ms,
            unrecorded: bucket.unrecorded,
        })
        .collect();

    let mut child_rows: Vec<(&str, u64, StatsBucket)> = child_stats
        .into_iter()
        .map(|(id, (r, bucket))| (id, r, bucket))
        .collect();
    child_rows.sort_by(|a, b| {
        let ta =
            a.2.summary
                .tokens
                .input_tokens
                .saturating_add(a.2.summary.tokens.output_tokens);
        let tb =
            b.2.summary
                .tokens
                .input_tokens
                .saturating_add(b.2.summary.tokens.output_tokens);
        tb.cmp(&ta).then_with(|| b.1.cmp(&a.1)).then_with(|| a.0.cmp(b.0))
    });
    let children = child_rows
        .into_iter()
        .take(MAX_CHAT_STATS_ROWS)
        .map(|(id, child_runs, bucket)| view::ChildChatStats {
            chat_id: id.to_owned(),
            title: titles.get(id).cloned().unwrap_or_else(|| id.to_owned()),
            runs: child_runs,
            summary: to_view_summary(&bucket.summary),
            elapsed_ms: bucket.elapsed_ms,
            unrecorded: bucket.unrecorded,
        })
        .collect();

    view::ChatStats {
        chat_id: session.id.clone(),
        runs,
        summary: to_view_summary(&totals.summary),
        elapsed_ms: totals.elapsed_ms,
        unrecorded: totals.unrecorded,
        models,
        children,
    }
}

/// Bounded per-chat stats view copied under the state lock; authorization runs
/// after release (`identity::Unchecked::check`), matching `/dm/{id}/memory`.
pub(crate) fn chat_stats(
    state: &crate::State,
    id: &str,
) -> Result<crate::identity::Unchecked<view::ChatStats>, &'static str> {
    let session = state.chats.iter().find(|c| c.id == id).ok_or("Chat not found")?;
    Ok(crate::identity::Unchecked::new(
        session.actor.clone(),
        build_chat_stats(state, session),
    ))
}

fn format_chat_stats_summary(stats: &view::ChatStats) -> String {
    let url = chat_stats_url(&stats.chat_id);
    let s = &stats.summary;
    let unknown_only = s.attempts > 0 && s.measured <= s.no_call && (stats.unrecorded > 0 || s.pending > 0);
    let tokens = if unknown_only {
        "tokens unrecorded".to_owned()
    } else {
        format!(
            "{} in ({} cached) · {} out",
            s.tokens.input_tokens, s.tokens.cached_input_tokens, s.tokens.output_tokens
        )
    };
    let mut extras = Vec::new();
    if stats.unrecorded > 0 {
        extras.push(format!("{} unrecorded", stats.unrecorded));
    }
    if s.partial > 0 {
        extras.push(format!("{} partial", s.partial));
    }
    if s.running > 0 {
        extras.push(format!("{} running", s.running));
    }
    let extra = if extras.is_empty() {
        String::new()
    } else {
        format!(" ({})", extras.join(", "))
    };
    let mut out = format!(
        "Stats: {} run{} · {}/{} measured attempts{extra} · {tokens} · {} elapsed. {url}",
        stats.runs,
        if stats.runs == 1 { "" } else { "s" },
        s.measured,
        s.attempts,
        view::format_elapsed(stats.elapsed_ms),
    );
    if !stats.models.is_empty() {
        let models: Vec<String> = stats
            .models
            .iter()
            .take(4)
            .map(|m| {
                let name = if m.account.is_empty() || m.account == "default" {
                    format!("{} · {}", m.provider, m.model)
                } else {
                    format!("{} · {} ({})", m.provider, m.model, m.account)
                };
                format!("{name}: {}/{}", m.summary.measured, m.summary.attempts)
            })
            .collect();
        let more = if stats.models.len() > 4 {
            format!(" (+{} more)", stats.models.len() - 4)
        } else {
            String::new()
        };
        out.push_str(&format!("\nModels: {}{more}", models.join("; ")));
    }
    if !stats.children.is_empty() {
        out.push_str(&format!("\nSpawned team chats: {} (see {url})", stats.children.len()));
    }
    out
}

/// `/stats`: concise per-chat token, attempt and model summary plus `/dm/{id}/stats` link.
pub(crate) fn command(state: &crate::State, chat: &str, option: &str) -> Result<String, &'static str> {
    let session = state.chats.iter().find(|c| c.id == chat).ok_or("Chat not found.")?;
    crate::identity::authorize(&session.actor, crate::identity::Action::Task)?;
    if !option.trim().is_empty() {
        return Err("Use /stats.");
    }
    Ok(format_chat_stats_summary(&build_chat_stats(state, session)))
}

pub(crate) use control_web::usage::day_label;
#[cfg(test)]
pub(crate) use control_web::usage::heatmap;
#[cfg(test)]
fn outcomes(models: &BTreeMap<String, Summary>) -> String {
    let view_models: BTreeMap<String, view::Summary> =
        models.iter().map(|(k, v)| (k.clone(), to_view_summary(v))).collect();
    view::outcomes(&view_models)
}

#[cfg(test)]
mod tests;
