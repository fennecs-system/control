//! The knowledge graph as the page draws it: which nodes, which edges, and a
//! deterministic force layout.
//!
//! Nodes are entries plus one ghost per unresolved link target. At most `cap`
//! nodes are drawn: entries with the most links first (ties in entry order),
//! then ghosts linked from drawn entries. The layout starts from fixed spiral
//! positions and runs a fixed number of Fruchterman–Reingold steps, so the same
//! entries always land in the same places. Cost: O(nodes² × [`ITERATIONS`]).
use crate::{Index, Name, Target};
use std::collections::BTreeMap;

/// Force-layout steps.
pub const ITERATIONS: usize = 200;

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
    let degree = (0..index.len())
        .map(|i| index.links(i).len() + index.backlinks(i).count())
        .collect::<Vec<_>>();
    let mut order: Vec<usize> = (0..index.len()).collect();
    order.sort_by(|a, b| degree[*b].cmp(&degree[*a]).then(a.cmp(b)));
    order.truncate(cap);
    order.sort_unstable();
    let hidden = index.len() - order.len();
    let ghosts: Vec<Name> = order
        .iter()
        .flat_map(|&i| index.links(i))
        .filter_map(|target| match target {
            Target::Unresolved(name) => Some(name.clone()),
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
        .flat_map(|&from| index.links(from).iter().map(move |target| (from, target)))
        .filter_map(|(from, target)| {
            let to = match target {
                Target::Entry(to) => position.get(to).copied(),
                Target::Unresolved(name) => ghost(name),
            }?;
            let from = position[&from];
            (from != to).then_some((from, to))
        })
        .collect();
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
