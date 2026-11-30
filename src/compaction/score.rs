//! Why each Memory Tree item is in or out of the next turn's history.
//!
//! The selector keeps no relevance score. It walks the items newest first
//! (appended entries, the recent verbatim entries, then summary blocks growing
//! older) and admits each while the running byte total stays within the
//! history budget; the first item over budget closes the window. A [`Score`]
//! is exactly those inputs, and the selector and every view go through
//! [`select`], so what the operator and agents see is the rule that ran, not
//! an estimate. Selection reads no clock: age does not decide anything.
//!
//! [`Compression`] is the other per-node number: a measurement of how a
//! summary was folded. It decides nothing.
use super::{Edits, View, ViewNode};
use crate::conversation::{Item, Window};
use control_comonad::{Block, cut};
use serde::Serialize;

/// A size in bytes, as the history budget counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct Bytes(pub usize);

/// Position among the items the selector considers; 0 is the newest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct Rank(pub usize);

/// The selector's inputs for one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Score {
    pub rank: Rank,
    /// What the item costs: an entry's rendered bytes, or a summary's text
    /// plus [`SUMMARY_FRAMING`].
    #[serde(rename = "cost_bytes")]
    pub cost: Bytes,
    /// Bytes of every newer item, all admitted before this one.
    #[serde(rename = "newer_bytes")]
    pub newer: Bytes,
}
impl Score {
    /// The running total once this item is admitted.
    pub(crate) fn total(self) -> Bytes {
        Bytes(self.newer.0.saturating_add(self.cost.0))
    }
}

/// An item the selector reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Its running total is within the budget.
    Within(Score),
    /// The first item whose running total exceeds the budget. The selector
    /// stops here: it and every older item stay out.
    OverBudget(Score),
}
impl Standing {
    fn within(self) -> bool {
        matches!(self, Self::Within(_))
    }
}

/// Bytes a summary costs beyond its text: the framing a turn renders around it.
pub(crate) const SUMMARY_FRAMING: usize = 128;
fn summary_cost(node: &ViewNode) -> Bytes {
    Bytes(node.response.text.len() + SUMMARY_FRAMING)
}

/// The admission rule over newest-first `(item, cost)` pairs. Lazy: it never
/// pulls a candidate (or computes its cost) past the first one over budget.
pub(crate) fn admit<T, I: Iterator<Item = (T, Bytes)>>(candidates: I, budget: Bytes) -> Admit<I> {
    Admit {
        candidates,
        budget,
        rank: 0,
        newer: Some(Bytes(0)),
    }
}
pub(crate) struct Admit<I> {
    candidates: I,
    budget: Bytes,
    rank: usize,
    /// `None` once an item went over budget.
    newer: Option<Bytes>,
}
impl<T, I: Iterator<Item = (T, Bytes)>> Iterator for Admit<I> {
    type Item = (T, Standing);
    fn next(&mut self) -> Option<Self::Item> {
        let newer = self.newer?;
        let (item, cost) = self.candidates.next()?;
        let score = Score {
            rank: Rank(self.rank),
            cost,
            newer,
        };
        self.rank += 1;
        let total = score.total();
        Some(if total <= self.budget {
            self.newer = Some(total);
            (item, Standing::Within(score))
        } else {
            self.newer = None;
            (item, Standing::OverBudget(score))
        })
    }
}

/// Why the next turn does not start from the published tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub(crate) enum Fallback {
    /// No summary tree is published yet.
    NoView,
    /// The published tree is for other settings, model or history.
    Stale,
    /// The history the tree summarised has changed since.
    SourcesChanged,
    /// A summary block the budget reached is not built yet.
    Unsummarised { start: u64, end: u64 },
}

/// Which view the next turn starts from, before the budget applies.
pub(crate) enum Gate<'v> {
    /// No compactor serves the DM: the node's default history view.
    Off,
    Fallback(Fallback),
    Tree(&'v View),
}
/// The selector's checks in its order. `sources` rehashes the history the
/// tree covers; a page passes `|_| true` rather than scan the whole journal.
pub(crate) fn gate<'v>(
    runtime: &'v crate::runtime::Runtime,
    session: &crate::chat::Session,
    current: usize,
    sources: impl FnOnce(&View) -> bool,
) -> Gate<'v> {
    if super::policy(runtime, session).0.is_none() {
        return Gate::Off;
    }
    let Some(view) = runtime.compaction.views.get(&session.id) else {
        return Gate::Fallback(Fallback::NoView);
    };
    if current < view.count || super::identity(runtime, session).is_none_or(|(id, _)| id != view.identity) {
        return Gate::Fallback(Fallback::Stale);
    }
    if !sources(view) {
        return Gate::Fallback(Fallback::SourcesChanged);
    }
    Gate::Tree(view)
}

pub(crate) enum Basis<'v> {
    Off,
    Tree(&'v View),
    Recent(Fallback),
}
/// What the next turn starts from: every item the selector reached, newest
/// first, through the first one over budget.
pub(crate) struct NextTurn<'v> {
    pub basis: Basis<'v>,
    pub budget: Bytes,
    pub scored: Vec<(Block, Standing)>,
}

/// The selection. `entries` is the DM's length, `current` the position the
/// turn answers, and `cost` an entry's rendered bytes (`None` past the end).
pub(crate) fn select<'v>(
    gate: Gate<'v>,
    entries: usize,
    current: usize,
    recent: u64,
    budget: Bytes,
    cost: impl Fn(usize) -> Option<Bytes>,
) -> NextTurn<'v> {
    let recent_view = |why| NextTurn {
        basis: Basis::Recent(why),
        budget,
        // Newest entries by bytes; entries that render nothing take no room.
        scored: admit(
            (0..current.min(entries))
                .rev()
                .map_while(|at| {
                    cost(at).map(|bytes| {
                        (
                            Block {
                                start: at as u64,
                                level: 0,
                            },
                            bytes,
                        )
                    })
                })
                .filter(|(_, bytes)| bytes.0 > 0),
            budget,
        )
        .collect(),
    };
    let view = match gate {
        Gate::Off => {
            return NextTurn {
                basis: Basis::Off,
                budget,
                scored: Vec::new(),
            };
        }
        Gate::Fallback(why) => return recent_view(why),
        Gate::Tree(view) => view,
    };
    let covered = view.count;
    let candidates = (covered..current)
        .rev()
        .map(|at| Block {
            start: at as u64,
            level: 0,
        })
        .chain(cut(covered as u64, recent))
        .map(|block| {
            let bytes = if block.is_item() {
                cost(block.start as usize).unwrap_or_default()
            } else {
                // A block without a summary costs nothing here; reaching it
                // makes the whole turn fall back below.
                node(view, block).map_or(Bytes(0), summary_cost)
            };
            (block, bytes)
        });
    let scored: Vec<_> = admit(candidates, budget).collect();
    match scored
        .iter()
        .find(|(block, standing)| standing.within() && !block.is_item() && node(view, *block).is_none())
    {
        Some((block, _)) => recent_view(Fallback::Unsummarised {
            start: block.start,
            end: block.end(),
        }),
        None => NextTurn {
            basis: Basis::Tree(view),
            budget,
            scored,
        },
    }
}
fn node(view: &View, block: Block) -> Option<&ViewNode> {
    view.nodes
        .iter()
        .find(|n| n.start == block.start && n.level == block.level)
}

/// Why one block or entry is in or out of the next turn, as every interface
/// shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub(crate) enum Reason {
    /// Within the history byte budget.
    Within(Score),
    /// The first item over the budget: it and everything older stay out.
    OverBudget(Score),
    /// Older than the first item over the budget.
    PastBudget,
    /// Dropped from the agent's view by the operator.
    Dropped,
    /// Pinned verbatim by the operator, outside the budget.
    Pinned,
    /// The turn uses the recent-entries view instead of the tree.
    NotUsed { fallback: Fallback },
    /// The Memory Tree is off for this DM; the node's default view applies.
    Off,
}
impl Reason {
    /// Whether the agent sees the item in its next turn.
    pub(crate) fn in_context(self) -> bool {
        matches!(self, Self::Within(_) | Self::Pinned)
    }
    pub(crate) fn score(self) -> Option<Score> {
        match self {
            Self::Within(score) | Self::OverBudget(score) => Some(score),
            _ => None,
        }
    }
    /// The page's wording.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Within(_) => "In next turn: within history budget".into(),
            Self::OverBudget(_) => "Out: over history budget (the selector stops here)".into(),
            Self::PastBudget => "Out: older than the history budget reaches".into(),
            Self::Dropped => "Out: dropped from agent view".into(),
            Self::Pinned => "In next turn: pinned verbatim".into(),
            Self::NotUsed { fallback } => format!("Out: next turn uses recent entries ({})", fallback.label()),
            Self::Off => "Memory Tree off: the default history view applies".into(),
        }
    }
}
impl Fallback {
    pub(crate) fn label(self) -> String {
        match self {
            Self::NoView => "no summary tree published yet".into(),
            Self::Stale => "the summary tree is for other settings".into(),
            Self::SourcesChanged => "summarised history changed".into(),
            Self::Unsummarised { start, end } => format!("entries {start}–{end} not summarised yet"),
        }
    }
}

/// Totals for a listing's header.
#[derive(Serialize)]
pub(crate) struct Summary {
    pub basis: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
    pub budget_bytes: Bytes,
    pub used_bytes: Bytes,
}

impl NextTurn<'_> {
    fn standing(&self, block: Block) -> Option<Standing> {
        self.scored.iter().find(|(b, _)| *b == block).map(|(_, s)| *s)
    }
    /// Why `block` (an entry when level 0) is in or out. An entry the
    /// published tree folds is never a candidate itself: callers pass the
    /// covering summary block, or an entry the cut keeps verbatim.
    pub(crate) fn reason(&self, block: Block, edits: &Edits) -> Reason {
        let entry = block.is_item();
        if entry && edits.dropped(block.start) {
            return Reason::Dropped;
        }
        match (self.standing(block), &self.basis) {
            (Some(Standing::Within(score)), _) => Reason::Within(score),
            _ if entry && edits.pinned(block.start) => Reason::Pinned,
            (Some(Standing::OverBudget(score)), _) => Reason::OverBudget(score),
            (None, Basis::Off) => Reason::Off,
            (None, Basis::Recent(fallback)) if !entry => Reason::NotUsed { fallback: *fallback },
            (None, Basis::Recent(_) | Basis::Tree(_)) => Reason::PastBudget,
        }
    }
    /// Entries of `start..end` the agent sees verbatim: within budget and not
    /// dropped, or pinned. Reads the scored items and pins, never the range.
    pub(crate) fn verbatim_in(&self, start: u64, end: u64, edits: &Edits) -> u64 {
        let range = start..end;
        let within = self
            .scored
            .iter()
            .filter(|(b, s)| b.is_item() && range.contains(&b.start) && s.within() && !edits.dropped(b.start))
            .count();
        let pinned = edits
            .pins
            .iter()
            .filter(|at| range.contains(*at) && !edits.dropped(**at))
            .filter(|at| {
                !matches!(
                    self.standing(Block { start: **at, level: 0 }),
                    Some(Standing::Within(_))
                )
            })
            .count();
        (within + pinned) as u64
    }
    pub(crate) fn summary(&self) -> Summary {
        let (basis, fallback) = match self.basis {
            Basis::Off => ("off", None),
            Basis::Tree(_) => ("tree", None),
            Basis::Recent(fallback) => ("recent", Some(fallback)),
        };
        Summary {
            basis,
            fallback,
            budget_bytes: self.budget,
            used_bytes: self
                .scored
                .iter()
                .filter_map(|(_, s)| match s {
                    Standing::Within(score) => Some(score.total()),
                    Standing::OverBudget(_) => None,
                })
                .max()
                .unwrap_or_default(),
        }
    }
    /// The turn's window before operator edits; `None` when the Memory Tree
    /// is off and the node's default view applies.
    pub(crate) fn window(&self, current: usize) -> Option<Window> {
        let within = self.scored.iter().filter(|(_, s)| s.within()).map(|(b, _)| *b);
        let mut items: Vec<Item> = match self.basis {
            Basis::Off => return None,
            Basis::Recent(_) => within.map(|b| Item::Entry(b.start as usize)).collect(),
            Basis::Tree(view) => within
                .filter_map(|b| {
                    if b.is_item() {
                        Some(Item::Entry(b.start as usize))
                    } else {
                        node(view, b).map(|n| Item::Summary(b, n.response.text.clone()))
                    }
                })
                .collect(),
        };
        let kept = items.iter().filter(|i| matches!(i, Item::Entry(_))).count();
        items.reverse();
        Some(Window {
            items,
            omitted: current.saturating_sub(kept),
        })
    }
}

/// The next turn as a page or listing shows it: the selector over the DM's
/// managed-context entries (the task view a turn renders), without
/// rehashing the summarised history. Entry costs are rendered only up to the
/// first item over budget, as the selector does.
pub(crate) fn next_turn<'v>(runtime: &'v crate::runtime::Runtime, session: &crate::chat::Session) -> NextTurn<'v> {
    let len = session.messages.len();
    let settings = &runtime.compaction.settings;
    select(
        gate(runtime, session, len, |_| true),
        len,
        len,
        settings.recent_entries,
        Bytes(settings.history_bytes),
        |at| {
            session.messages.get(at).map(|message| {
                let run = message.run_id.as_deref().and_then(|id| runtime.runs.get(id));
                Bytes(crate::conversation::Entry::source(message, run).render().len())
            })
        },
    )
}

/// How a summary was folded: a measurement, not an input to selection.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(crate) struct Compression {
    /// Input bytes per summary byte.
    #[serde(serialize_with = "two_decimals")]
    pub ratio: f64,
    /// Character entropy of the summary: low for padded or repetitive prose,
    /// high for terse fact lists.
    #[serde(serialize_with = "two_decimals")]
    pub bits_per_char: f64,
}
impl Compression {
    pub(crate) fn of(input_bytes: usize, text: &str) -> Self {
        Self {
            ratio: input_bytes as f64 / text.len().max(1) as f64,
            bits_per_char: entropy(text),
        }
    }
}
/// Listings stay short and stable.
fn two_decimals<S: serde::Serializer>(x: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_f64((x * 100.0).round() / 100.0)
}
/// Character entropy of `text` in bits per character.
fn entropy(text: &str) -> f64 {
    let counts = text
        .chars()
        .fold(std::collections::HashMap::<char, u32>::new(), |mut counts, c| {
            *counts.entry(c).or_default() += 1;
            counts
        });
    let total: u32 = counts.values().sum();
    counts
        .values()
        .map(|&n| {
            let p = f64::from(n) / f64::from(total.max(1));
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests;
