//! Wake selection belongs to the watch tool, not the generic supervisor.
//! Pure decision functions only: no clocks, I/O, or locks.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// High-level wake salience policy deciding which watch frames wake the owning
/// chat. Process exits and source gaps always wake the owner regardless of mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// Wake ONLY on host-observed process crash/exit (and source gaps), never
    /// on stdout/stderr lines or FD 3 notifications. Use for persistent
    /// infrastructure daemons, gateways, proxies, and servers.
    ExitOnly,
    /// Default salience: wake on process exit/crash, source gaps, terminal
    /// completion/failure outcomes, or explicit urgent/escalation notifications,
    /// while suppressing routine intermediate progress heartbeats (which stay
    /// spooled and inspectable via `control_watch_events` / `control_watch_status`).
    #[default]
    Terminal,
    /// Explicit opt-in preserving legacy wake-on-every-notification behavior
    /// (and every stdout line when `notifications=false` without `wake_policy`).
    All,
}

/// Coarse salience classification of one notification payload under
/// [`WakeMode::Terminal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationClass {
    /// Explicit terminal outcome (`completed`/`failed`/crash) or urgent/escalation.
    Salient,
    /// Routine intermediate progress, heartbeat, or running-status telemetry.
    Progress,
    /// Custom workload payload without progress or urgency markers.
    Unclassified,
}

impl WakeMode {
    /// Whether a stdout/stderr line wakes the owning chat.
    pub fn admits_line(self, line_policy: &WakePolicy, notification_channel: bool, line: &[u8]) -> bool {
        match self {
            Self::ExitOnly => false,
            Self::Terminal | Self::All => !notification_channel && line_policy.admits(line),
        }
    }

    /// Whether an explicit FD 3 notification wakes the owning chat when no
    /// custom `Salience` filter is configured on the watch.
    pub fn admits_notification(self, payload: &[u8]) -> bool {
        match self {
            Self::ExitOnly => false,
            Self::Terminal => classify_notification(payload) != NotificationClass::Progress,
            Self::All => true,
        }
    }
}

/// Pure classifier distinguishing routine intermediate progress/heartbeat
/// notifications from terminal outcomes and explicit urgent/escalation signals.
///
/// Precedence is safety-first: explicit urgent, escalation, error, or terminal
/// markers always win over progress fields (so e.g.
/// `{"status":"completed","progress":100}` or `{"event":"progress","urgent":true}`
/// always wakes). Custom schemas with neither marker return
/// [`NotificationClass::Unclassified`] so domain-specific payloads still wake.
pub fn classify_notification(payload: &[u8]) -> NotificationClass {
    let trimmed = trim_ascii(payload);
    if trimmed.is_empty() {
        return NotificationClass::Progress;
    }
    if trimmed.first() == Some(&b'{')
        && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(trimmed)
    {
        return classify_json(&map);
    }
    classify_text(trimmed)
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

const MAX_JSON_DEPTH: usize = 4;

fn classify_json(map: &serde_json::Map<String, Value>) -> NotificationClass {
    // 1. Urgent / escalation / error / terminal markers anywhere within bounded
    //    depth always take precedence over progress fields.
    if has_salient_json(map, MAX_JSON_DEPTH) {
        return NotificationClass::Salient;
    }

    // 2. Explicit progress / heartbeat / routine status state at top level.
    let mut has_progress_field = false;
    for (key, value) in map {
        if (is_state_key(key) || is_severity_key(key))
            && let Some(text) = value.as_str()
            && is_progress_state(text)
        {
            return NotificationClass::Progress;
        }
        if is_progress_field_key(key) && !value.is_null() {
            has_progress_field = true;
        }
    }

    // 3. Pure progress telemetry (e.g. `{"progress":75}` or `{"step":2,"total":5}`)
    //    is suppressed only when every other key is harmless telemetry/envelope
    //    metadata — never when custom domain/result keys are present.
    if has_progress_field
        && map
            .keys()
            .all(|key| is_progress_field_key(key) || is_progress_envelope_key(key))
    {
        return NotificationClass::Progress;
    }

    NotificationClass::Unclassified
}

fn has_salient_json(map: &serde_json::Map<String, Value>, depth: usize) -> bool {
    for (key, value) in map {
        if is_urgent_flag_key(key) && value == &Value::Bool(true) {
            return true;
        }
        if is_error_key(key) && is_present_error(value) {
            return true;
        }
        if is_exit_key(key) && !value.is_null() {
            return true;
        }
        if is_severity_key(key)
            && let Some(text) = value.as_str()
            && is_salient_severity(text)
        {
            return true;
        }
        if is_state_key(key)
            && let Some(text) = value.as_str()
            && is_salient_state(text)
        {
            return true;
        }
    }
    if depth > 0 {
        for value in map.values() {
            if has_salient_value(value, depth - 1) {
                return true;
            }
        }
    }
    false
}

fn has_salient_value(value: &Value, depth: usize) -> bool {
    match value {
        Value::Object(nested) => has_salient_json(nested, depth),
        Value::Array(items) => depth > 0 && items.iter().any(|item| has_salient_value(item, depth - 1)),
        _ => false,
    }
}

fn classify_text(bytes: &[u8]) -> NotificationClass {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return NotificationClass::Progress;
    }

    // Check explicit key=value tokens first so e.g. `status=failed`, `urgent=true`,
    // `error=disk_full`, or `exit_code=137` always wins over a leading `progress` tag.
    let mut saw_progress_kv = false;
    for token in trimmed.split_whitespace() {
        if let Some((raw_key, raw_val)) = token.split_once('=') {
            let key = raw_key.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            let val = raw_val.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            if is_urgent_flag_key(key) && val.eq_ignore_ascii_case("true") {
                return NotificationClass::Salient;
            }
            if is_error_key(key) && is_present_error_text(val) {
                return NotificationClass::Salient;
            }
            if is_exit_key(key) && is_present_exit_text(val) {
                return NotificationClass::Salient;
            }
            if is_severity_key(key) && is_salient_severity(val) {
                return NotificationClass::Salient;
            }
            if is_state_key(key) && is_salient_state(val) {
                return NotificationClass::Salient;
            }
            if (is_state_key(key) || is_severity_key(key)) && is_progress_state(val) {
                saw_progress_kv = true;
            }
        }
    }

    // Inspect an optional leading `[tag]` or `tag:` / `tag ` prefix.
    let (tag, rest) = split_leading_tag(trimmed);
    if !tag.is_empty() {
        if is_salient_severity(tag) || is_salient_state(tag) {
            return NotificationClass::Salient;
        }
        if tag.eq_ignore_ascii_case("status") {
            let next = first_word(rest);
            if is_salient_state(next) || is_salient_severity(next) {
                return NotificationClass::Salient;
            }
            if is_progress_state(next) {
                return NotificationClass::Progress;
            }
        }
        if is_progress_state(tag) {
            return NotificationClass::Progress;
        }
    }

    if saw_progress_kv {
        return NotificationClass::Progress;
    }
    NotificationClass::Unclassified
}

fn split_leading_tag(text: &str) -> (&str, &str) {
    if let Some(after_open) = text.strip_prefix('[')
        && let Some((tag, rest)) = after_open.split_once(']')
    {
        return (tag.trim(), rest.trim_start_matches([':', ' ', '\t']));
    }
    let end = text
        .find(|c: char| c == ':' || c.is_ascii_whitespace())
        .unwrap_or(text.len());
    let tag = &text[..end];
    let rest = text[end..].trim_start_matches([':', ' ', '\t']);
    (tag, rest)
}

fn first_word(text: &str) -> &str {
    let end = text
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .unwrap_or(text.len());
    &text[..end]
}

fn eq_any_ci(value: &str, candidates: &[&str]) -> bool {
    let trimmed = value.trim();
    candidates.iter().any(|c| trimmed.eq_ignore_ascii_case(c))
}

fn is_urgent_flag_key(key: &str) -> bool {
    eq_any_ci(
        key,
        &[
            "urgent",
            "escalate",
            "escalation",
            "critical",
            "alert",
            "fatal",
            "blocking",
            "blocker",
            "needs_attention",
            "attention",
        ],
    )
}

fn is_error_key(key: &str) -> bool {
    eq_any_ci(key, &["error", "err", "exception", "panic", "crash"])
}

fn is_present_error(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
    }
}

fn is_present_error_text(value: &str) -> bool {
    !value.is_empty() && !eq_any_ci(value, &["null", "none", "false", "0", "ok"])
}

fn is_exit_key(key: &str) -> bool {
    eq_any_ci(key, &["exit_code", "exit", "returncode", "signal"])
}

fn is_present_exit_text(value: &str) -> bool {
    !value.is_empty() && !eq_any_ci(value, &["null", "none"])
}

fn is_severity_key(key: &str) -> bool {
    eq_any_ci(key, &["level", "severity", "priority"])
}

fn is_state_key(key: &str) -> bool {
    eq_any_ci(
        key,
        &["outcome", "status", "state", "event", "type", "kind", "phase", "result"],
    )
}

fn is_progress_field_key(key: &str) -> bool {
    eq_any_ci(
        key,
        &[
            "progress",
            "percent",
            "pct",
            "percent_complete",
            "progress_pct",
            "heartbeat",
            "step",
            "iteration",
            "tick",
            "eta_seconds",
            "elapsed_seconds",
            "elapsed_ms",
        ],
    )
}

fn is_progress_envelope_key(key: &str) -> bool {
    eq_any_ci(
        key,
        &[
            "total",
            "max",
            "of",
            "count",
            "current",
            "done_count",
            "completed_count",
            "remaining",
            "message",
            "msg",
            "note",
            "detail",
            "ts",
            "timestamp",
            "time",
            "at",
            "uptime",
            "uptime_s",
            "uptime_ms",
            "pid",
            "id",
            "task",
            "task_id",
            "job",
            "job_id",
            "name",
            "watch",
            "worker",
            "unit",
            "rate",
            "bytes",
            "total_bytes",
            "error",
            "err",
            "urgent",
            "escalate",
            "escalation",
        ],
    )
}

fn is_salient_severity(value: &str) -> bool {
    eq_any_ci(
        value,
        &[
            "error",
            "err",
            "fatal",
            "critical",
            "crit",
            "alert",
            "emerg",
            "emergency",
            "urgent",
            "escalation",
            "high",
        ],
    )
}

fn is_salient_state(value: &str) -> bool {
    eq_any_ci(
        value,
        &[
            // Terminal completion / success
            "completed",
            "complete",
            "done",
            "finished",
            "finish",
            "succeeded",
            "succeed",
            "success",
            "passed",
            "pass",
            "resolved",
            "ready",
            "milestone",
            "milestone_reached",
            // Terminal failure / exit
            "failed",
            "fail",
            "failure",
            "error",
            "errored",
            "crash",
            "crashed",
            "exited",
            "exit",
            "stopped",
            "stop",
            "aborted",
            "abort",
            "cancelled",
            "canceled",
            "terminated",
            "killed",
            "timeout",
            "timed_out",
            "exhausted",
            "gave_up",
            "dead",
            "disconnected",
            // Explicit urgent / escalation / intervention
            "urgent",
            "escalate",
            "escalation",
            "blocked",
            "blocker",
            "decision",
            "needs_decision",
            "needs_input",
            "needs_attention",
            "intervention",
            "alert",
            "conflict",
            "stalled",
            "stuck",
            "queue_empty",
        ],
    )
}

fn is_progress_state(value: &str) -> bool {
    eq_any_ci(
        value,
        &[
            "progress",
            "in_progress",
            "in-progress",
            "running",
            "working",
            "active",
            "alive",
            "heartbeat",
            "hb",
            "ping",
            "pong",
            "keepalive",
            "keep_alive",
            "keep-alive",
            "tick",
            "status",
            "status_update",
            "update",
            "started",
            "starting",
            "init",
            "initializing",
            "initialising",
            "booting",
            "pending",
            "queued",
            "waiting",
            "idle",
            "sleeping",
            "polling",
            "checking",
            "scanning",
            "processing",
            "building",
            "compiling",
            "downloading",
            "uploading",
            "syncing",
            "streaming",
            "healthy",
            "health",
            "healthcheck",
            "health_check",
            "health-check",
            "unchanged",
            "no_change",
            "noop",
            "no_op",
            "info",
            "debug",
            "trace",
            "log",
            "telemetry",
            "metric",
            "metrics",
            "checkpoint",
            "step",
            "step_progress",
            "partial",
            "interim",
            "intermediate",
        ],
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WakePolicy {
    AnyLine {},
    ExitOnly {},
    Prefixes {
        #[serde(deserialize_with = "prefixes")]
        prefixes: Vec<String>,
    },
}
impl Default for WakePolicy {
    fn default() -> Self {
        Self::AnyLine {}
    }
}

fn prefixes<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Vec<String>, D::Error> {
    let prefixes = Vec::<String>::deserialize(decoder)?;
    if prefixes.is_empty()
        || prefixes.len() > 8
        || prefixes
            .iter()
            .any(|p| p.is_empty() || p.len() > 128 || p.chars().any(char::is_control))
    {
        return Err(serde::de::Error::custom(
            "Use 1–8 nonempty literal prefixes, each at most 128 bytes without control characters",
        ));
    }
    Ok(prefixes)
}

impl WakePolicy {
    pub fn admits(&self, line: &[u8]) -> bool {
        match self {
            Self::AnyLine {} => true,
            Self::ExitOnly {} => false,
            Self::Prefixes { prefixes } => prefixes.iter().any(|p| line.starts_with(p.as_bytes())),
        }
    }
}

#[cfg(test)]
mod tests;
