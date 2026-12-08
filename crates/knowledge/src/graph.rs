//! The knowledge graph: typed edges, pure query algorithms (`neighbors`,
//! `subgraph`, `stale`), and the deterministic force layout the Knowledge page
//! draws.
//!
//! Nodes are entries plus (for page drawing) one ghost per unresolved link
//! target. At most `cap` nodes are drawn: entries with the most links first
//! (ties in entry order), then ghosts linked from drawn entries. The layout
//! starts from fixed spiral positions and runs a fixed number of
//! Fruchterman–Reingold steps, so the same entries always land in the same
//! places. Cost: O(nodes² × [`ITERATIONS`]).
pub use crate::EdgeKind;
use crate::{Entry, Index, Name, Target};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Force-layout steps.
pub const ITERATIONS: usize = 200;

/// Minimum and maximum BFS depth for [`Graph::neighbors`].
pub const MIN_NEIGHBOR_DEPTH: usize = 1;
pub const MAX_NEIGHBOR_DEPTH: usize = 3;

/// Minimum and maximum node count for [`Graph::subgraph`].
pub const MIN_SUBGRAPH_NODES: usize = 1;
pub const MAX_SUBGRAPH_NODES: usize = 100;

/// A resolved directed typed edge between two distinct entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
}

/// An outgoing `[[wikilink]]` or typed frontmatter relation whose target does
/// not match any entry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnresolvedEdge {
    pub from: usize,
    pub target: Name,
    pub kind: EdgeKind,
}

/// One node discovered by [`Graph::neighbors`], with its shortest-path hop
/// count from the root (`0` for the root itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NeighborNode {
    pub index: usize,
    pub distance: usize,
}

/// Result of a bounded BFS [`Graph::neighbors`] query.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Neighborhood {
    pub root: usize,
    pub depth: usize,
    pub nodes: Vec<NeighborNode>,
    pub edges: Vec<Edge>,
}

/// Result of a bounded induced [`Graph::subgraph`] query.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Subgraph {
    pub seeds: Vec<usize>,
    pub missing_seeds: Vec<String>,
    pub max_nodes: usize,
    pub truncated: bool,
    pub nodes: Vec<usize>,
    pub edges: Vec<Edge>,
}

/// Why a note was flagged by [`Graph::stale`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "snake_case"))]
pub enum StaleReason {
    /// Another note carries a `supersedes` edge targeting this note.
    Superseded { by: usize },
    /// This note participates in a `contradicts` edge (either direction).
    Contradiction { other: usize, outgoing: bool },
    /// This note carries an unresolved `[[wikilink]]` or typed frontmatter target.
    UnresolvedTarget { edge_kind: EdgeKind, target: Name },
}

/// One entry in a [`StaleReport`], with every reason it is flagged.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StaleNote {
    pub index: usize,
    pub reasons: Vec<StaleReason>,
}

/// Deterministic staleness report produced by [`Graph::stale`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StaleReport {
    pub notes: Vec<StaleNote>,
}

/// A pure, deterministic typed knowledge graph built from [`Entry`] values or
/// an [`Index`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    len: usize,
    positions: BTreeMap<Name, usize>,
    edges: Vec<Edge>,
    unresolved: Vec<UnresolvedEdge>,
    outgoing: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
    unresolved_by_from: Vec<Vec<usize>>,
}
impl Graph {
    /// Build a typed graph directly from note entries.
    pub fn of(entries: &[Entry<'_>]) -> Self {
        Self::from_index(&Index::of(entries))
    }

    /// Build a typed graph from an already-parsed [`Index`].
    pub fn from_index(index: &Index) -> Self {
        let len = index.len();
        let mut positions = BTreeMap::new();
        for i in 0..len {
            if let Some(name) = index.name(i) {
                positions.entry(name.clone()).or_insert(i);
            }
        }
        let mut edges = Vec::new();
        let mut unresolved = Vec::new();
        let mut outgoing = vec![Vec::new(); len];
        let mut incoming = vec![Vec::new(); len];
        let mut unresolved_by_from = vec![Vec::new(); len];
        let mut seen_edges = BTreeSet::new();
        let mut seen_unresolved = BTreeSet::new();

        for from in 0..len {
            for typed in index.outgoing(from) {
                match typed.target {
                    Target::Entry(to) if to != from => {
                        let edge = Edge {
                            from,
                            to,
                            kind: typed.kind,
                        };
                        if seen_edges.insert(edge) {
                            let edge_idx = edges.len();
                            edges.push(edge);
                            outgoing[from].push(edge_idx);
                            incoming[to].push(edge_idx);
                        }
                    }
                    Target::Entry(_) => {}
                    Target::Unresolved(target) => {
                        let key = (from, target.clone(), typed.kind);
                        if seen_unresolved.insert(key) {
                            let idx = unresolved.len();
                            unresolved.push(UnresolvedEdge {
                                from,
                                target,
                                kind: typed.kind,
                            });
                            unresolved_by_from[from].push(idx);
                        }
                    }
                }
            }
        }

        Self {
            len,
            positions,
            edges,
            unresolved,
            outgoing,
            incoming,
            unresolved_by_from,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Resolve a note name (trimmed, case-insensitive, optional `.md`) to its
    /// entry position.
    pub fn resolve(&self, target: &str) -> Option<usize> {
        let name = Name::of(target)?;
        self.positions.get(&name).copied()
    }

    /// All resolved directed typed edges between distinct entries, in
    /// deterministic entry + appearance order.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// All unresolved outgoing `[[wikilinks]]` and typed frontmatter targets,
    /// in deterministic entry + appearance order.
    pub fn unresolved(&self) -> &[UnresolvedEdge] {
        &self.unresolved
    }

    /// Number of resolved outgoing typed edges from entry `index`.
    pub fn out_degree(&self, index: usize) -> usize {
        self.outgoing.get(index).map_or(0, Vec::len)
    }

    /// Number of resolved incoming typed edges into entry `index`.
    pub fn in_degree(&self, index: usize) -> usize {
        self.incoming.get(index).map_or(0, Vec::len)
    }

    /// Whether entry `index` has no resolved outgoing or incoming typed edges.
    pub fn is_orphan(&self, index: usize) -> bool {
        self.out_degree(index) == 0 && self.in_degree(index) == 0
    }

    /// Bounded BFS (`depth` clamped to `1..=3`) from `target`, traversing both
    /// outgoing and incoming edges matching `kinds` (all kinds when `None`).
    /// Returns `None` if `target` does not match any entry.
    pub fn neighbors(&self, target: &str, depth: usize, kinds: Option<&[EdgeKind]>) -> Option<Neighborhood> {
        let root = self.resolve(target)?;
        self.neighbors_at(root, depth, kinds)
    }

    /// Same as [`Self::neighbors`], starting from an already-resolved entry index.
    pub fn neighbors_at(&self, root: usize, depth: usize, kinds: Option<&[EdgeKind]>) -> Option<Neighborhood> {
        if root >= self.len {
            return None;
        }
        let max_depth = depth.clamp(MIN_NEIGHBOR_DEPTH, MAX_NEIGHBOR_DEPTH);
        let allowed = |kind: EdgeKind| kinds.is_none_or(|filter| filter.contains(&kind));

        let mut distances = BTreeMap::new();
        let mut queue = VecDeque::new();
        distances.insert(root, 0usize);
        queue.push_back((root, 0usize));

        while let Some((current, dist)) = queue.pop_front() {
            if dist >= max_depth {
                continue;
            }
            let mut adjacent = BTreeSet::new();
            for &ei in &self.outgoing[current] {
                let edge = self.edges[ei];
                if allowed(edge.kind) {
                    adjacent.insert(edge.to);
                }
            }
            for &ei in &self.incoming[current] {
                let edge = self.edges[ei];
                if allowed(edge.kind) {
                    adjacent.insert(edge.from);
                }
            }
            for next in adjacent {
                if let std::collections::btree_map::Entry::Vacant(slot) = distances.entry(next) {
                    slot.insert(dist + 1);
                    queue.push_back((next, dist + 1));
                }
            }
        }

        let mut nodes: Vec<NeighborNode> = distances
            .iter()
            .map(|(&index, &distance)| NeighborNode { index, distance })
            .collect();
        nodes.sort_by_key(|n| (n.distance, n.index));

        let edges: Vec<Edge> = self
            .edges
            .iter()
            .copied()
            .filter(|e| allowed(e.kind) && distances.contains_key(&e.from) && distances.contains_key(&e.to))
            .collect();

        Some(Neighborhood {
            root,
            depth: max_depth,
            nodes,
            edges,
        })
    }

    /// Bounded induced subgraph (`max_nodes` clamped to `1..=100`) expanding
    /// breadth-first from `seeds` across outgoing and incoming edges, returning
    /// all selected nodes and every directed typed edge among them.
    pub fn subgraph(&self, seeds: &[String], max_nodes: usize) -> Subgraph {
        let mut resolved = Vec::new();
        let mut missing = Vec::new();
        for seed in seeds {
            match self.resolve(seed) {
                Some(idx) => resolved.push(idx),
                None => missing.push(seed.clone()),
            }
        }
        self.subgraph_at(&resolved, max_nodes, missing)
    }

    /// Same as [`Self::subgraph`], starting from already-resolved seed indices.
    pub fn subgraph_at(&self, seeds: &[usize], max_nodes: usize, missing_seeds: Vec<String>) -> Subgraph {
        let limit = max_nodes.clamp(MIN_SUBGRAPH_NODES, MAX_SUBGRAPH_NODES);
        let mut selected = Vec::new();
        let mut used_seeds = Vec::new();
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::new();
        let mut excess_seeds = false;

        for &seed in seeds {
            if seed >= self.len || seen.contains(&seed) {
                continue;
            }
            if selected.len() >= limit {
                excess_seeds = true;
                continue;
            }
            seen.insert(seed);
            selected.push(seed);
            used_seeds.push(seed);
            queue.push_back(seed);
        }

        while selected.len() < limit {
            let Some(current) = queue.pop_front() else {
                break;
            };
            let mut adjacent = BTreeSet::new();
            for &ei in &self.outgoing[current] {
                adjacent.insert(self.edges[ei].to);
            }
            for &ei in &self.incoming[current] {
                adjacent.insert(self.edges[ei].from);
            }
            for next in adjacent {
                if selected.len() >= limit {
                    break;
                }
                if seen.insert(next) {
                    selected.push(next);
                    queue.push_back(next);
                }
            }
        }

        let truncated = excess_seeds
            || selected.iter().any(|&u| {
                self.outgoing[u].iter().any(|&ei| !seen.contains(&self.edges[ei].to))
                    || self.incoming[u].iter().any(|&ei| !seen.contains(&self.edges[ei].from))
            });

        let edges: Vec<Edge> = self
            .edges
            .iter()
            .copied()
            .filter(|e| seen.contains(&e.from) && seen.contains(&e.to))
            .collect();

        Subgraph {
            seeds: used_seeds,
            missing_seeds,
            max_nodes: limit,
            truncated,
            nodes: selected,
            edges,
        }
    }

    /// Deterministic staleness report flagging every note that is:
    /// (a) superseded by another note (incoming `supersedes` edge),
    /// (b) involved in a `contradicts` edge (outgoing or incoming), or
    /// (c) carrying unresolved `[[wikilinks]]` or unresolved typed edge targets.
    pub fn stale(&self) -> StaleReport {
        let mut notes = Vec::new();
        for index in 0..self.len {
            let mut reasons = Vec::new();
            for &ei in &self.incoming[index] {
                let edge = self.edges[ei];
                if edge.kind == EdgeKind::Supersedes {
                    reasons.push(StaleReason::Superseded { by: edge.from });
                }
            }
            for &ei in &self.outgoing[index] {
                let edge = self.edges[ei];
                if edge.kind == EdgeKind::Contradicts {
                    reasons.push(StaleReason::Contradiction {
                        other: edge.to,
                        outgoing: true,
                    });
                }
            }
            for &ei in &self.incoming[index] {
                let edge = self.edges[ei];
                if edge.kind == EdgeKind::Contradicts {
                    reasons.push(StaleReason::Contradiction {
                        other: edge.from,
                        outgoing: false,
                    });
                }
            }
            for &ui in &self.unresolved_by_from[index] {
                let missing = &self.unresolved[ui];
                reasons.push(StaleReason::UnresolvedTarget {
                    edge_kind: missing.kind,
                    target: missing.target.clone(),
                });
            }
            if !reasons.is_empty() {
                notes.push(StaleNote { index, reasons });
            }
        }
        StaleReport { notes }
    }
}

/// A drawn node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Entry(usize),
    Ghost(Name),
}
/// A point in the unit square.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
/// What the page draws: nodes with positions, and edges between node
/// positions in `nodes`.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
    pub nodes: Vec<(Node, Point)>,
    pub edges: Vec<(usize, usize)>,
    /// Entries left out by the cap.
    pub hidden: usize,
}

/// The drawing of `index`, at most `cap` nodes.
pub fn draw(index: &Index, cap: usize) -> Drawing {
    let typed = Graph::from_index(index);
    let degree = (0..index.len())
        .map(|i| {
            let out_count = index.links(i).len() + index.relations(i).len();
            out_count + typed.in_degree(i)
        })
        .collect::<Vec<_>>();
    let mut order: Vec<usize> = (0..index.len()).collect();
    order.sort_by(|a, b| degree[*b].cmp(&degree[*a]).then(a.cmp(b)));
    order.truncate(cap);
    order.sort_unstable();
    let hidden = index.len() - order.len();
    let ghosts: Vec<Name> = order
        .iter()
        .flat_map(|&i| index.outgoing(i))
        .filter_map(|typed| match typed.target {
            Target::Unresolved(name) => Some(name),
            Target::Entry(_) => None,
        })
        .fold(Vec::new(), crate::distinct)
        .into_iter()
        .take(cap - order.len())
        .collect();
    let position: BTreeMap<usize, usize> = order.iter().enumerate().map(|(at, &i)| (i, at)).collect();
    let ghost = |name: &Name| ghosts.iter().position(|g| g == name).map(|at| order.len() + at);
    let edges: Vec<(usize, usize)> = order
        .iter()
        .flat_map(|&from| index.outgoing(from).map(move |typed| (from, typed.target)))
        .filter_map(|(from, target)| {
            let to = match target {
                Target::Entry(to) => position.get(&to).copied(),
                Target::Unresolved(ref name) => ghost(name),
            }?;
            let from = position[&from];
            (from != to).then_some((from, to))
        })
        .fold(Vec::new(), crate::distinct);
    let nodes: Vec<Node> = order
        .iter()
        .map(|&i| Node::Entry(i))
        .chain(ghosts.into_iter().map(Node::Ghost))
        .collect();
    let points = layout(nodes.len(), &edges);
    Drawing {
        nodes: nodes.into_iter().zip(points).collect(),
        edges,
        hidden,
    }
}

/// Positions for `count` nodes joined by `edges`, scaled into the unit square
/// with a margin. Pure and deterministic.
pub fn layout(count: usize, edges: &[(usize, usize)]) -> Vec<Point> {
    if count == 0 {
        return Vec::new();
    }
    let golden = std::f64::consts::PI * (3.0 - 5f64.sqrt());
    let start: Vec<Point> = (0..count)
        .map(|i| {
            let r = 0.5 * ((i as f64 + 0.5) / count as f64).sqrt();
            let a = i as f64 * golden;
            Point {
                x: 0.5 + r * a.cos(),
                y: 0.5 + r * a.sin(),
            }
        })
        .collect();
    let k = (1.0 / count as f64).sqrt();
    let settled = (0..ITERATIONS).fold(start, |points, step| {
        let heat = 0.1 * (1.0 - step as f64 / ITERATIONS as f64) + 0.002;
        let mut push: Vec<Point> = points
            .iter()
            .enumerate()
            .map(|(i, p)| {
                points
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .fold(Point { x: 0.0, y: 0.0 }, |acc, (j, q)| {
                        let (dx, dy) = separation(p, q, i, j);
                        let d2 = dx * dx + dy * dy;
                        Point {
                            x: acc.x + dx * k * k / d2,
                            y: acc.y + dy * k * k / d2,
                        }
                    })
            })
            .collect();
        for &(a, b) in edges {
            let (dx, dy) = separation(&points[a], &points[b], a, b);
            let d = (dx * dx + dy * dy).sqrt();
            let (fx, fy) = (dx * d / k, dy * d / k);
            push[a] = Point {
                x: push[a].x - fx,
                y: push[a].y - fy,
            };
            push[b] = Point {
                x: push[b].x + fx,
                y: push[b].y + fy,
            };
        }
        points
            .iter()
            .zip(push)
            .map(|(p, f)| {
                // A light pull to the centre keeps separate clusters on screen.
                let (fx, fy) = (f.x - (p.x - 0.5) * 2.0 * k, f.y - (p.y - 0.5) * 2.0 * k);
                let length = (fx * fx + fy * fy).sqrt().max(1e-12);
                let step = length.min(heat);
                Point {
                    x: p.x + fx / length * step,
                    y: p.y + fy / length * step,
                }
            })
            .collect()
    });
    fit(&settled)
}
/// `p - q`, never zero: coincident nodes are told apart by their positions.
fn separation(p: &Point, q: &Point, i: usize, j: usize) -> (f64, f64) {
    let (dx, dy) = (p.x - q.x, p.y - q.y);
    if dx * dx + dy * dy > 1e-12 {
        (dx, dy)
    } else {
        let nudge = if i < j { 1e-4 } else { -1e-4 };
        (nudge, nudge / 2.0)
    }
}
/// Scales points into [0.1, 0.9] across and [0.05, 0.92] down, leaving room
/// for labels.
fn fit(points: &[Point]) -> Vec<Point> {
    let bound = |f: fn(&Point) -> f64| {
        points
            .iter()
            .map(f)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)))
    };
    let (x0, x1) = bound(|p| p.x);
    let (y0, y1) = bound(|p| p.y);
    let scale = |v: f64, lo: f64, hi: f64, from: f64, to: f64| {
        if hi - lo < 1e-9 {
            (from + to) / 2.0
        } else {
            from + (to - from) * (v - lo) / (hi - lo)
        }
    };
    points
        .iter()
        .map(|p| Point {
            x: scale(p.x, x0, x1, 0.1, 0.9),
            y: scale(p.y, y0, y1, 0.05, 0.92),
        })
        .collect()
}
