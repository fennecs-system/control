//! How much a swarm may search, as pure decisions: a cap per attempt, a
//! node-wide rate (a token bucket) and a bound on searches in flight. The
//! edge supplies the time and the attempt, and holds the [`Limits`] value.
use std::{collections::HashMap, fmt};

/// Milliseconds on the edge's monotonic clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Millis(pub u64);

/// A number of searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Searches(pub u32);

/// The node-wide rate: up to `burst` at once, then one more per `refill`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub burst: Searches,
    pub refill: Millis,
}

/// Searches in flight at once on the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slots(pub u8);

/// The limits a node applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Searches one attempt may send over its life.
    pub per_attempt: Searches,
    pub node: Rate,
    pub in_flight: Slots,
    /// Attempts whose counts are kept; the least recently seen is forgotten.
    pub attempts_kept: usize,
}
impl Default for Settings {
    /// Conservative for a scraped, best-effort backend shared by a swarm.
    fn default() -> Self {
        Self {
            per_attempt: Searches(20),
            node: Rate {
                burst: Searches(10),
                refill: Millis(3_000),
            },
            in_flight: Slots(2),
            attempts_kept: 4096,
        }
    }
}

/// The attempt a search is made for: a run id. Searches by the operator
/// have none and count only towards the node's rate.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Attempt(pub String);

/// Why a search is not sent. Nothing is charged for a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The attempt has used its whole allowance.
    AttemptCap { cap: Searches },
    /// The node's searches are spent until `retry_after` has passed.
    NodeRate { retry_after: Millis },
    /// Every slot is taken by a search in flight.
    Busy { in_flight: Slots },
}
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AttemptCap { cap } => write!(
                f,
                "Web search refused: this attempt has used all {} of its searches (0 remain). \
                 Work from the results you have or fetch known URLs with control_web_fetch.",
                cap.0
            ),
            Self::NodeRate { retry_after } => write!(
                f,
                "Web search refused: this node's search rate is spent. Retry in {} s.",
                retry_after.0.div_ceil(1000).max(1)
            ),
            Self::Busy { in_flight } => write!(
                f,
                "Web search refused: {} searches are already in flight on this node. Retry in a few seconds.",
                in_flight.0
            ),
        }
    }
}

/// An admitted search's place in flight. Returned to [`Limits::release`]
/// once, however the search ended.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a ticket holds a slot until it is released"]
pub struct Ticket(());

/// What is left after a decision, for the agent to plan with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// None for searches made outside an attempt.
    pub attempt_left: Option<Searches>,
    pub node_left: Searches,
}

#[derive(Clone, Copy, Debug)]
struct Used {
    searches: Searches,
    seen: Millis,
}

/// The node's search accounting. Each method takes the time it is decided at.
#[derive(Debug)]
pub struct Limits {
    settings: Settings,
    tokens: u32,
    /// When the bucket was last brought up to date.
    refilled: Millis,
    in_flight: u8,
    attempts: HashMap<Attempt, Used>,
}
impl Limits {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            tokens: settings.node.burst.0,
            refilled: Millis(0),
            in_flight: 0,
            attempts: HashMap::new(),
        }
    }

    /// The bucket at `now`: whole refills added, the remainder kept.
    fn refill(&mut self, now: Millis) {
        let Rate { burst, refill } = self.settings.node;
        let elapsed = now.0.saturating_sub(self.refilled.0);
        let earned = elapsed / refill.0.max(1);
        let tokens = u64::from(self.tokens).saturating_add(earned).min(u64::from(burst.0));
        self.tokens = u32::try_from(tokens).unwrap_or(burst.0);
        self.refilled = if self.tokens == burst.0 {
            now
        } else {
            Millis(self.refilled.0 + earned * refill.0)
        };
    }

    fn used(&self, attempt: &Attempt) -> Searches {
        self.attempts.get(attempt).map_or(Searches(0), |used| used.searches)
    }

    /// Admits one search for `attempt` at `now`, charging the attempt and
    /// the node, or says why not.
    pub fn admit(&mut self, attempt: Option<&Attempt>, now: Millis) -> Result<Ticket, Refusal> {
        let cap = self.settings.per_attempt;
        if attempt.is_some_and(|attempt| self.used(attempt) >= cap) {
            return Err(Refusal::AttemptCap { cap });
        }
        if self.in_flight >= self.settings.in_flight.0 {
            return Err(Refusal::Busy {
                in_flight: Slots(self.in_flight),
            });
        }
        self.refill(now);
        if self.tokens == 0 {
            let refill = self.settings.node.refill.0;
            return Err(Refusal::NodeRate {
                retry_after: Millis(refill.saturating_sub(now.0.saturating_sub(self.refilled.0))),
            });
        }
        self.tokens -= 1;
        self.in_flight += 1;
        if let Some(attempt) = attempt {
            self.charge(attempt, now);
        }
        Ok(Ticket(()))
    }

    fn charge(&mut self, attempt: &Attempt, now: Millis) {
        if !self.attempts.contains_key(attempt) && self.attempts.len() >= self.settings.attempts_kept {
            let oldest = self
                .attempts
                .iter()
                .min_by_key(|(_, used)| used.seen)
                .map(|(attempt, _)| attempt.clone());
            if let Some(oldest) = oldest {
                self.attempts.remove(&oldest);
            }
        }
        let used = self.attempts.entry(attempt.clone()).or_insert(Used {
            searches: Searches(0),
            seen: now,
        });
        used.searches.0 += 1;
        used.seen = now;
    }

    /// Frees an admitted search's slot. Its charge stands: it reached the network.
    pub fn release(&mut self, ticket: Ticket) {
        let Ticket(()) = ticket;
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// What `attempt` and the node have left at `now`.
    pub fn quota(&mut self, attempt: Option<&Attempt>, now: Millis) -> Quota {
        self.refill(now);
        Quota {
            attempt_left: attempt
                .map(|attempt| Searches(self.settings.per_attempt.0.saturating_sub(self.used(attempt).0))),
            node_left: Searches(self.tokens),
        }
    }
}

#[cfg(test)]
mod tests;
