//! Grant requests: an agent asks for access to one thing, the operator
//! allows or denies, and approval *is* the grant. Generic over the subject,
//! so clients show and decide every kind from the same few strings and only
//! the core interprets what a subject grants. No I/O and no clock: the
//! caller supplies ids and the time.
//!
//! There is no automatic path: [`Grants::decide`] needs a [`ByOperator`],
//! which only the operator's own decision surfaces construct.
use serde::{Deserialize, Serialize};
use std::fmt;

/// What can be granted. `kind`, `subject` and `detail` are what every
/// client shows (one line each, already free of control characters).
pub trait Subject: Clone + PartialEq {
    /// The request kind, e.g. "Google document".
    fn kind(&self) -> &'static str;
    /// What is asked for, e.g. a document id.
    fn subject(&self) -> String;
    /// How, e.g. "read-write".
    fn detail(&self) -> String;
    /// Whether an existing grant already covers this request.
    fn covered_by(&self, granted: &Self) -> bool;
}

/// A chat id, as the core spells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat(pub String);

/// A request's id, supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestId(pub String);

/// Seconds since the Unix epoch, from the caller's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnixSeconds(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request<S> {
    pub id: RequestId,
    pub chat: Chat,
    pub subject: S,
    pub asked: UnixSeconds,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grant<S> {
    pub chat: Chat,
    pub subject: S,
    pub request: RequestId,
    pub at: UnixSeconds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
}

/// Proof that a person decided: the operator's web form, TUI or a typed
/// chat command. Automatic approval policies and agents have none.
#[derive(Debug)]
pub struct ByOperator(());
impl ByOperator {
    /// For the operator's own decision surfaces only.
    pub fn person() -> Self {
        Self(())
    }
}

/// What asking came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A new request now waits for the operator.
    Requested(RequestId),
    /// The same request was already waiting.
    AlreadyPending(RequestId),
    /// An existing grant covers it; nothing to ask.
    Granted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No pending request with that id in that chat.
    NotPending,
    /// The chat has as many requests waiting as it may.
    TooMany,
}
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotPending => "No pending grant request with that ID in this conversation.",
            Self::TooMany => "This conversation already has 8 grant requests waiting for the operator.",
        })
    }
}
impl std::error::Error for Refusal {}

/// Requests a chat may have waiting at once.
const PENDING_PER_CHAT: usize = 8;
/// Decided requests kept for the record.
const DECIDED_KEPT: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound = "S: Serialize + serde::de::DeserializeOwned")]
pub struct Grants<S> {
    #[serde(default)]
    requests: Vec<Request<S>>,
    #[serde(default)]
    granted: Vec<Grant<S>>,
}
impl<S> Default for Grants<S> {
    fn default() -> Self {
        Self {
            requests: Vec::new(),
            granted: Vec::new(),
        }
    }
}

impl<S: Subject> Grants<S> {
    /// Asks for `subject` in `chat`; `id` names the new request if one is made.
    pub fn ask(&mut self, chat: &Chat, subject: S, id: RequestId, now: UnixSeconds) -> Result<Asked, Refusal> {
        if self.granted(chat).any(|granted| subject.covered_by(granted)) {
            return Ok(Asked::Granted);
        }
        if let Some(waiting) = self.pending(chat).find(|request| request.subject == subject) {
            return Ok(Asked::AlreadyPending(waiting.id.clone()));
        }
        if self.pending(chat).count() >= PENDING_PER_CHAT {
            return Err(Refusal::TooMany);
        }
        self.requests.push(Request {
            id: id.clone(),
            chat: chat.clone(),
            subject,
            asked: now,
            status: Status::Pending,
        });
        Ok(Asked::Requested(id))
    }

    /// The operator's decision on a pending request whose chat is `in_scope`
    /// (where it was decided: that chat or its team). Allowing it grants its
    /// subject to the chat that asked.
    pub fn decide(
        &mut self,
        _: ByOperator,
        in_scope: impl Fn(&Chat) -> bool,
        id: &RequestId,
        decision: Decision,
        now: UnixSeconds,
    ) -> Result<&Request<S>, Refusal> {
        let index = self
            .requests
            .iter()
            .position(|r| &r.id == id && in_scope(&r.chat) && r.status == Status::Pending)
            .ok_or(Refusal::NotPending)?;
        let request = &mut self.requests[index];
        request.status = match decision {
            Decision::Allow => Status::Approved,
            Decision::Deny => Status::Denied,
        };
        if decision == Decision::Allow {
            let grant = Grant {
                chat: request.chat.clone(),
                subject: request.subject.clone(),
                request: request.id.clone(),
                at: now,
            };
            self.granted
                .retain(|g| !(g.chat == grant.chat && g.subject.covered_by(&grant.subject)));
            self.granted.push(grant);
        }
        self.trim();
        Ok(self.requests.iter().find(|r| &r.id == id).expect("just decided"))
    }

    /// Forgets old decided requests; pending ones and grants stay.
    fn trim(&mut self) {
        let decided = self.requests.iter().filter(|r| r.status != Status::Pending).count();
        let mut excess = decided.saturating_sub(DECIDED_KEPT);
        self.requests.retain(|r| {
            let drop = excess > 0 && r.status != Status::Pending;
            excess -= usize::from(drop);
            !drop
        });
    }

    pub fn is_empty(&self) -> bool {
        self.requests.is_empty() && self.granted.is_empty()
    }

    pub fn pending<'a>(&'a self, chat: &'a Chat) -> impl Iterator<Item = &'a Request<S>> + 'a {
        self.requests
            .iter()
            .filter(move |r| &r.chat == chat && r.status == Status::Pending)
    }

    pub fn granted<'a>(&'a self, chat: &'a Chat) -> impl Iterator<Item = &'a S> + 'a {
        self.granted.iter().filter(move |g| &g.chat == chat).map(|g| &g.subject)
    }

    /// Removes any permanent grant for `chat` matching `predicate` (used when
    /// a time-bounded lease expires or is explicitly revoked elsewhere).
    pub fn revoke(&mut self, chat: &Chat, predicate: impl Fn(&S) -> bool) {
        self.granted.retain(|g| !(&g.chat == chat && predicate(&g.subject)));
    }

    /// Every request waiting, oldest first.
    pub fn waiting(&self) -> impl Iterator<Item = &Request<S>> {
        self.requests.iter().filter(|r| r.status == Status::Pending)
    }
}

#[cfg(test)]
mod tests;
