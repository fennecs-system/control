//! Keep accounting when prune drops a one-shot run. A ring changes one slot
//! per attempt even after wraparound. Snapshot parts share all untouched rows.
use super::{Accounting, Actor, Attempt, AttemptStatus, Tokens};
use crate::runtime::{Run, Runtime};
use control_journal::snapshot::Part;
use serde::{Deserialize, Serialize};

const LIMIT: usize = 1024;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Retired {
    slots: Vec<Part<Receipt>>,
    evicted: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub task: String,
    pub run: String,
    pub chat: String,
    pub attempt: Reading,
}

/// Allow-list only the dimensions and counters used by usage projections.
#[derive(Deserialize, Serialize)]
pub(crate) struct Reading {
    pub started_unix: u64,
    pub elapsed_ms: u64,
    pub backend: crate::backend::Backend,
    pub account: crate::accounts::AccountName,
    pub model: String,
    pub reported_model: Option<String>,
    pub status: AttemptStatus,
    pub tokens: Option<Tokens>,
    pub accounting: Accounting,
}

impl Retired {
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Receipt> {
        let first = (self.evicted % LIMIT as u64) as usize;
        let (old, recent) = self.slots.split_at(first.min(self.slots.len()));
        recent.iter().chain(old).map(|part| &**part)
    }

    pub(crate) fn truncated(&self) -> bool {
        self.evicted != 0
    }

    // Called only on the transition out of the run ledger, in the same
    // transaction. Retrying a prune cannot see the same run a second time.
    pub(crate) fn record(&mut self, run: &Run, chat: &str) {
        for a in &run.attempts {
            let receipt = Receipt {
                task: crate::delegation::root(run).to_owned(),
                run: run.id().as_str().to_owned(),
                chat: chat.to_owned(),
                attempt: Reading {
                    started_unix: a.started_unix,
                    elapsed_ms: a.elapsed_ms,
                    backend: a.backend,
                    account: a.account.clone(),
                    model: if super::valid_model(&a.model) {
                        a.model.clone()
                    } else {
                        String::new()
                    },
                    reported_model: a.reported_model.as_ref().filter(|m| super::valid_model(m)).cloned(),
                    status: match &a.status {
                        AttemptStatus::Unrecognised(_) => AttemptStatus::Unset,
                        status => status.clone(),
                    },
                    tokens: a.tokens,
                    accounting: a.accounting,
                },
            };
            if self.slots.len() < LIMIT {
                self.slots.push(receipt.into());
            } else {
                self.slots[(self.evicted % LIMIT as u64) as usize] = receipt.into();
                self.evicted += 1;
            }
        }
    }
}

/// Visit each run's contiguous attempts once. Only node-wide projections can
/// read retired rows, since their former team lineage no longer exists.
pub(crate) fn visit<'a>(
    runtime: &'a Runtime,
    node: bool,
    mut add: impl FnMut(&'a str, &'a str, Option<&'a str>, Option<&Actor>, &Attempt),
) {
    for run in runtime.runs.iter() {
        for attempt in &run.attempts {
            add(
                run.id().as_str(),
                crate::delegation::root(run),
                run.chat_id.as_deref(),
                Some(&run.actor),
                attempt,
            );
        }
    }
    if node {
        for receipt in runtime.retired_usage.iter() {
            let a = &receipt.attempt;
            let attempt = Attempt {
                started_unix: a.started_unix,
                elapsed_ms: a.elapsed_ms,
                backend: a.backend,
                account: a.account.clone(),
                provider: a.backend.label().to_owned(),
                model: a.model.clone(),
                reported_model: a.reported_model.clone(),
                status: a.status.clone(),
                tokens: a.tokens,
                accounting: a.accounting,
                ..Attempt::default()
            };
            add(&receipt.run, &receipt.task, Some(&receipt.chat), None, &attempt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{Page, UsageScope, stats_json, stats_json_scoped};
    use serde_json::json;

    #[test]
    fn ephemeral_prune_moves_only_usage_once_and_preserves_node_filters() {
        let mut state = crate::State::default();
        let root = crate::chat::create(&mut state);
        let chat = crate::chat::create(&mut state);
        let session = state.chats.last_mut().unwrap();
        session.parent_chat = Some(root.clone());
        session.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
        state
            .runtime
            .enqueue("private prompt".into(), crate::runtime::RunKind::Spawned, "test");
        let run = state.runtime.runs.last_mut().unwrap();
        run.chat_id = Some(chat.clone());
        run.status = crate::runtime::RunStatus::Completed;
        let backend = crate::backend::Backend::Claude;
        run.attempts.push(Attempt {
            backend,
            provider: backend.label().into(),
            model: "sonnet".into(),
            reported_model: Some("claude-sonnet".into()),
            project: Some("private path".into()),
            started_unix: 9_000,
            elapsed_ms: 123,
            status: AttemptStatus::Completed,
            accounting: Accounting::Reported,
            tokens: Some(Tokens {
                input_tokens: 42,
                ..Tokens::default()
            }),
            ..Attempt::default()
        });
        run.attempts.push(Attempt::default());
        let filter = json!({"window": "1h", "provider": backend.label(), "chat": chat});
        let before = stats_json(&state, &filter, 10_000).unwrap();
        assert_eq!(before["totals"]["input_tokens"], 42);
        crate::cleanup::prune_chats(&mut state, false);
        crate::cleanup::prune_chats(&mut state, false);
        assert!(state.runtime.runs.is_empty());
        let saved = serde_json::to_string(&state.runtime).unwrap();
        assert!(!saved.contains("private"));
        state.runtime = serde_json::from_str(&saved).unwrap();
        let after = stats_json(&state, &filter, 10_000).unwrap();
        for key in ["totals", "by_model", "by_provider", "by_task"] {
            assert_eq!(before[key], after[key]);
        }
        let all = stats_json(&state, &json!({}), 10_000).unwrap();
        assert_eq!(all["totals"]["runs"], 1);
        assert_eq!(all["totals"]["attempts"], 2);
        assert_eq!(Page::of(&state).0.overall.attempts, 2);
        let team = stats_json_scoped(&state, &json!({}), 10_000, UsageScope::Team(&root)).unwrap();
        assert_eq!(team["totals"]["attempts"], 0);
        assert!(stats_json_scoped(&state, &filter, 10_000, UsageScope::Team(&root)).is_err());
    }

    #[test]
    fn ring_replaces_only_the_oldest_attempt_and_reports_truncation() {
        let mut state = crate::State::default();
        state
            .runtime
            .enqueue("task".into(), crate::runtime::RunKind::Task, "test");
        let runtime = &mut *state.runtime;
        let run = runtime.runs.last_mut().unwrap();
        run.attempts = (0..=LIMIT)
            .map(|i| Attempt {
                started_unix: i as u64,
                ..Attempt::default()
            })
            .collect();
        runtime.retired_usage.record(run, "chat");
        runtime.runs = Default::default();
        let rows = runtime.retired_usage.iter();
        assert!(rows.map(|r| r.attempt.started_unix).eq(1..=LIMIT as u64));
        let all = stats_json(&state, &json!({}), 10_000).unwrap();
        assert_eq!(all["totals"]["pruned_history_truncated"], true);
        assert_eq!(all["totals"]["attempts"], LIMIT);
    }
}
