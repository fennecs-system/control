//! Pure obstacle-avoiding orthogonal SVG edge router shared by the Bots graph
//! and the Factory Floor schematic.
//!
//! Routes directional edges through dedicated horizontal and vertical gutters
//! with multi-lane separation and bend minimization so no edge segment ever
//! crosses over any non-endpoint node bounding box.
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

const STUB: f64 = 12.0;
const CLEARANCE: f64 = 5.0;
const LANE_STEP: f64 = 10.0;
const PERIMETER_PAD: f64 = 24.0;
const CORNER_RADIUS: f64 = 6.0;
const BEND_PENALTY: f64 = 48.0;
const REUSE_PENALTY: f64 = 72.0;
const COORD_MERGE_EPS: f64 = 1.5;
const PORT_MIN: f64 = 0.15;
const PORT_MAX: f64 = 0.85;
const RESERVED_MARGIN: f64 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}
impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(self) -> f64 {
        self.y + self.h
    }
    pub fn cx(self) -> f64 {
        self.x + self.w * 0.5
    }
    pub fn cy(self) -> f64 {
        self.y + self.h * 0.5
    }
    pub fn expand(self, pad: f64) -> Self {
        Self {
            x: self.x - pad,
            y: self.y - pad,
            w: self.w + 2.0 * pad,
            h: self.h + 2.0 * pad,
        }
    }
    pub fn contains_strict(self, p: Point) -> bool {
        p.x > self.x && p.x < self.right() && p.y > self.y && p.y < self.bottom()
    }
    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right() && self.right() > other.x && self.y < other.bottom() && self.bottom() > other.y
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}
impl Side {
    fn is_vertical_exit(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
    fn port_point(self, r: Rect, frac: f64) -> Point {
        let f = frac.clamp(0.15, 0.85);
        match self {
            Self::Top => Point::new(r.x + r.w * f, r.y),
            Self::Bottom => Point::new(r.x + r.w * f, r.bottom()),
            Self::Left => Point::new(r.x, r.y + r.h * f),
            Self::Right => Point::new(r.right(), r.y + r.h * f),
        }
    }
    fn offset(self, p: Point, dist: f64) -> Point {
        match self {
            Self::Top => Point::new(p.x, p.y - dist),
            Self::Bottom => Point::new(p.x, p.y + dist),
            Self::Left => Point::new(p.x - dist, p.y),
            Self::Right => Point::new(p.x + dist, p.y),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutBias {
    /// Tiered vertical graph (Bots process tree + top Connections tier).
    Vertical,
    /// Left-to-right columnar graph (Factory floor).
    Horizontal,
}

#[derive(Clone, Debug)]
pub struct EdgeSpec {
    pub from: usize,
    pub to: usize,
    pub from_side: Option<Side>,
    pub to_side: Option<Side>,
    pub label_width: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutedEdge {
    pub points: Vec<Point>,
    pub svg_path: String,
    pub label: Point,
}

/// An already-occupied port on `(node, side)` at normalized position `frac`,
/// so routed connection arrows spread cleanly away from existing tree edges.
pub type ReservedPort = (usize, Side, f64);

/// Closed-box intersection test between an axis-aligned segment `(a, b)` and
/// `rect` expanded by `pad` (`pad >= 0.0`).
pub fn segment_intersects_rect(a: Point, b: Point, rect: Rect, pad: f64) -> bool {
    let r = rect.expand(pad);
    if (a.y - b.y).abs() <= 1e-6 {
        let y = (a.y + b.y) * 0.5;
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        y >= r.y && y <= r.bottom() && x1 >= r.x && x0 <= r.right()
    } else if (a.x - b.x).abs() <= 1e-6 {
        let x = (a.x + b.x) * 0.5;
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        x >= r.x && x <= r.right() && y1 >= r.y && y0 <= r.bottom()
    } else {
        // Fallback AABB overlap for non-axis-aligned segments.
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        x1 >= r.x && x0 <= r.right() && y1 >= r.y && y0 <= r.bottom()
    }
}

/// True when the open interior of axis-aligned segment `(a, b)` intersects the
/// open interior of `rect` (used to verify endpoint stubs move outward and
/// never cut through their own endpoint node).
pub fn segment_enters_rect_interior(a: Point, b: Point, rect: Rect) -> bool {
    const EPS: f64 = 1e-4;
    if (a.y - b.y).abs() <= 1e-6 {
        let y = (a.y + b.y) * 0.5;
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        y > rect.y + EPS && y < rect.bottom() - EPS && x1 > rect.x + EPS && x0 < rect.right() - EPS
    } else if (a.x - b.x).abs() <= 1e-6 {
        let x = (a.x + b.x) * 0.5;
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        x > rect.x + EPS && x < rect.right() - EPS && y1 > rect.y + EPS && y0 < rect.bottom() - EPS
    } else {
        false
    }
}

/// Routes all `edges` around every node bounding box in `nodes`.
pub fn route_edges(nodes: &[Rect], edges: &[EdgeSpec], bias: LayoutBias, reserved: &[ReservedPort]) -> Vec<RoutedEdge> {
    if edges.is_empty() {
        return Vec::new();
    }
    let sides: Vec<(Side, Side)> = edges.iter().map(|edge| choose_sides(nodes, edge, bias)).collect();
    let (from_fracs, to_fracs) = spread_ports(nodes, edges, &sides, reserved);

    // Precompute every edge's start/exit and end/entry stubs once so we can
    // build a single unified coordinate grid and stamp obstacles once per call.
    let mut endpoints = Vec::with_capacity(edges.len());
    let (mut xs, mut ys) = build_gutters(nodes);
    for (idx, edge) in edges.iter().enumerate() {
        let (from_side, to_side) = sides[idx];
        let start = from_side.port_point(nodes[edge.from], from_fracs[idx]);
        let end = to_side.port_point(nodes[edge.to], to_fracs[idx]);
        let (exit, exit_dist) = compute_stub(nodes, edge.from, start, from_side);
        let (entry, entry_dist) = compute_stub(nodes, edge.to, end, to_side);
        insert_exact(&mut xs, exit.x);
        insert_exact(&mut xs, entry.x);
        insert_exact(&mut ys, exit.y);
        insert_exact(&mut ys, entry.y);
        endpoints.push(EdgeEndpoints {
            start,
            exit,
            exit_dist,
            from_side,
            end,
            entry,
            entry_dist,
            to_side,
        });
    }

    let primary_grid = BaseGrid::new(nodes, &xs, &ys, CLEARANCE);
    let mut fallback_grids: Vec<(f64, BaseGrid)> = Vec::new();
    let mut usage = GridUsage::new(xs.len(), ys.len());
    let mut scratch = SearchScratch::new(xs.len(), ys.len());
    let mut placed_labels: Vec<Rect> = Vec::new();
    let mut routed = Vec::with_capacity(edges.len());

    for (edge, ep) in edges.iter().zip(&endpoints) {
        let sx = exact_index(&xs, ep.exit.x);
        let sy = exact_index(&ys, ep.exit.y);
        let tx = exact_index(&xs, ep.entry.x);
        let ty = exact_index(&ys, ep.entry.y);

        let max_clearance = CLEARANCE.min(ep.exit_dist * 0.45).min(ep.entry_dist * 0.45).max(0.5);
        let mut cell_path = if max_clearance >= CLEARANCE - 1e-6 {
            dijkstra_grid(
                &primary_grid,
                &xs,
                &ys,
                sx,
                sy,
                tx,
                ty,
                ep.from_side,
                ep.to_side,
                &usage,
                &mut scratch,
            )
        } else {
            None
        };

        if cell_path.is_none() {
            for clearance in [max_clearance, 2.0_f64.min(max_clearance), 0.5, 0.05] {
                if (clearance - CLEARANCE).abs() < 1e-6 {
                    continue;
                }
                let grid = get_or_build_grid(&mut fallback_grids, nodes, &xs, &ys, clearance);
                if let Some(path) = dijkstra_grid(
                    grid,
                    &xs,
                    &ys,
                    sx,
                    sy,
                    tx,
                    ty,
                    ep.from_side,
                    ep.to_side,
                    &usage,
                    &mut scratch,
                ) {
                    cell_path = Some(path);
                    break;
                }
            }
        }

        let mut full = Vec::new();
        full.push(ep.start);
        if let Some(cells) = cell_path {
            usage.record_cells(&cells);
            for (ix, iy) in cells {
                full.push(Point::new(xs[ix], ys[iy]));
            }
        } else {
            // Perimeter fallback: guaranteed outside all node bounding boxes.
            let top_y = ys.first().copied().unwrap_or(ep.start.y - PERIMETER_PAD);
            full.push(ep.exit);
            full.push(Point::new(ep.exit.x, top_y));
            full.push(Point::new(ep.entry.x, top_y));
            full.push(ep.entry);
        }
        full.push(ep.end);

        let points = simplify_orthogonal(&full);
        let svg_path = format_rounded_path(&points);
        let label = place_label(&points, nodes, &placed_labels, edge.label_width);
        if edge.label_width > 0.0 {
            placed_labels.push(label_rect(label, edge.label_width));
        }
        routed.push(RoutedEdge {
            points,
            svg_path,
            label,
        });
    }
    routed
}

fn choose_sides(nodes: &[Rect], edge: &EdgeSpec, bias: LayoutBias) -> (Side, Side) {
    if let (Some(f), Some(t)) = (edge.from_side, edge.to_side) {
        return (f, t);
    }
    let a = nodes[edge.from];
    let b = nodes[edge.to];
    let (auto_from, auto_to) = match bias {
        LayoutBias::Vertical => {
            if b.bottom() <= a.y + 1.0 {
                (Side::Top, Side::Bottom)
            } else if a.bottom() <= b.y + 1.0 {
                (Side::Bottom, Side::Top)
            } else {
                // Same horizontal band: direct side-to-side only if no obstacle sits between them.
                let (left, right) = if a.cx() <= b.cx() { (a, b) } else { (b, a) };
                let band_top = a.y.min(b.y);
                let band_bot = a.bottom().max(b.bottom());
                let blocked_between = nodes.iter().enumerate().any(|(i, r)| {
                    i != edge.from
                        && i != edge.to
                        && r.right() > left.right() + 1.0
                        && r.x < right.x - 1.0
                        && r.bottom() > band_top
                        && r.y < band_bot
                });
                if blocked_between {
                    (Side::Top, Side::Top)
                } else if a.cx() <= b.cx() {
                    (Side::Right, Side::Left)
                } else {
                    (Side::Left, Side::Right)
                }
            }
        }
        LayoutBias::Horizontal => {
            if b.x >= a.right() - 1.0 {
                (Side::Right, Side::Left)
            } else if a.x >= b.right() - 1.0 {
                (Side::Left, Side::Right)
            } else {
                // Same column: direct vertical only if no obstacle sits between them.
                let (top, bot) = if a.cy() <= b.cy() { (a, b) } else { (b, a) };
                let col_left = a.x.min(b.x);
                let col_right = a.right().max(b.right());
                let blocked_between = nodes.iter().enumerate().any(|(i, r)| {
                    i != edge.from
                        && i != edge.to
                        && r.bottom() > top.bottom() + 1.0
                        && r.y < bot.y - 1.0
                        && r.right() > col_left
                        && r.x < col_right
                });
                if blocked_between {
                    (Side::Right, Side::Right)
                } else if a.cy() <= b.cy() {
                    (Side::Bottom, Side::Top)
                } else {
                    (Side::Top, Side::Bottom)
                }
            }
        }
    };
    (edge.from_side.unwrap_or(auto_from), edge.to_side.unwrap_or(auto_to))
}

#[derive(Clone, Copy)]
enum MovablePort {
    From(usize, f64),
    To(usize, f64),
}
impl MovablePort {
    fn sort_key(self) -> f64 {
        match self {
            Self::From(_, key) | Self::To(_, key) => key,
        }
    }
}

fn open_intervals(reserved: &[f64], margin: f64) -> Vec<Option<(f64, f64)>> {
    let mut intervals = Vec::with_capacity(reserved.len() + 1);
    for idx in 0..=reserved.len() {
        let lo = if idx == 0 {
            PORT_MIN
        } else {
            (reserved[idx - 1] + margin).max(PORT_MIN)
        };
        let hi = if idx == reserved.len() {
            PORT_MAX
        } else {
            (reserved[idx] - margin).min(PORT_MAX)
        };
        intervals.push((lo <= hi + 1e-9).then_some((lo, hi.max(lo))));
    }
    intervals
}

fn spread_ports(
    nodes: &[Rect],
    edges: &[EdgeSpec],
    sides: &[(Side, Side)],
    reserved: &[ReservedPort],
) -> (Vec<f64>, Vec<f64>) {
    let mut reserved_by_side: HashMap<(usize, Side), Vec<f64>> = HashMap::new();
    for &(node, side, frac) in reserved {
        if node < nodes.len() {
            reserved_by_side
                .entry((node, side))
                .or_default()
                .push(frac.clamp(PORT_MIN, PORT_MAX));
        }
    }
    for list in reserved_by_side.values_mut() {
        list.sort_by(f64::total_cmp);
        list.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    }

    let mut groups: HashMap<(usize, Side), Vec<MovablePort>> = HashMap::new();
    for (idx, (edge, &(from_side, to_side))) in edges.iter().zip(sides).enumerate() {
        let from_key = if from_side.is_vertical_exit() {
            nodes[edge.to].cx()
        } else {
            nodes[edge.to].cy()
        };
        let to_key = if to_side.is_vertical_exit() {
            nodes[edge.from].cx()
        } else {
            nodes[edge.from].cy()
        };
        groups
            .entry((edge.from, from_side))
            .or_default()
            .push(MovablePort::From(idx, from_key));
        groups
            .entry((edge.to, to_side))
            .or_default()
            .push(MovablePort::To(idx, to_key));
    }

    let mut from_fracs = vec![0.5; edges.len()];
    let mut to_fracs = vec![0.5; edges.len()];

    for ((node, side), mut list) in groups {
        list.sort_by(|a, b| a.sort_key().total_cmp(&b.sort_key()));
        let fixed = reserved_by_side.get(&(node, side)).map_or(&[][..], Vec::as_slice);
        if fixed.is_empty() {
            let count = list.len();
            for (slot, item) in list.iter().enumerate() {
                let frac = if count == 1 {
                    0.5
                } else {
                    0.2 + 0.6 * (slot as f64) / ((count - 1) as f64)
                };
                match *item {
                    MovablePort::From(idx, _) => from_fracs[idx] = frac,
                    MovablePort::To(idx, _) => to_fracs[idx] = frac,
                }
            }
            continue;
        }

        // Preserve every reserved fraction strictly by placing movable ports
        // only inside the open intervals partitioned by `fixed`.
        let mut intervals = open_intervals(fixed, RESERVED_MARGIN);
        if intervals.iter().all(Option::is_none) {
            intervals = open_intervals(fixed, 0.02);
        }
        let rect = nodes[node];
        let (side_start, side_len) = if side.is_vertical_exit() {
            (rect.x, rect.w)
        } else {
            (rect.y, rect.h)
        };
        let mut buckets: Vec<Vec<MovablePort>> = vec![Vec::new(); intervals.len()];
        for item in list {
            let mut bucket = fixed.partition_point(|&r| side_start + side_len * r <= item.sort_key());
            if intervals[bucket].is_none() {
                // Spill to the nearest non-empty open interval around the reserved ports.
                if let Some(alt) = (0..intervals.len())
                    .filter(|&b| intervals[b].is_some())
                    .min_by_key(|&b| b.abs_diff(bucket))
                {
                    bucket = alt;
                }
            }
            buckets[bucket].push(item);
        }

        for (bucket, items) in buckets.into_iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            let (lo, hi) = intervals[bucket].unwrap_or((PORT_MIN, PORT_MAX));
            let count = items.len();
            for (slot, item) in items.iter().enumerate() {
                let frac = if count == 1 {
                    (lo + hi) * 0.5
                } else {
                    lo + (hi - lo) * (slot as f64) / ((count - 1) as f64)
                };
                match *item {
                    MovablePort::From(idx, _) => from_fracs[idx] = frac,
                    MovablePort::To(idx, _) => to_fracs[idx] = frac,
                }
            }
        }
    }
    (from_fracs, to_fracs)
}

fn build_gutters(nodes: &[Rect]) -> (Vec<f64>, Vec<f64>) {
    if nodes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let min_x = nodes.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
    let max_x = nodes.iter().map(|r| r.right()).fold(f64::NEG_INFINITY, f64::max);
    let min_y = nodes.iter().map(|r| r.y).fold(f64::INFINITY, f64::min);
    let max_y = nodes.iter().map(|r| r.bottom()).fold(f64::NEG_INFINITY, f64::max);

    let mut xs = Vec::new();
    let mut ys = Vec::new();

    // Guaranteed obstacle-free outer perimeter tracks.
    for lane in 0..3 {
        let offset = PERIMETER_PAD + lane as f64 * LANE_STEP;
        xs.push(min_x - offset);
        xs.push(max_x + offset);
        ys.push(min_y - offset);
        ys.push(max_y + offset);
    }

    // Per-node adjacent side tracks.
    for r in nodes {
        xs.push(r.x - CLEARANCE - 3.0);
        xs.push(r.right() + CLEARANCE + 3.0);
        ys.push(r.y - CLEARANCE - 3.0);
        ys.push(r.bottom() + CLEARANCE + 3.0);
    }

    // Multi-lane tracks in every horizontal gap between X-intervals.
    let mut x_edges: Vec<(f64, f64)> = nodes.iter().map(|r| (r.x, r.right())).collect();
    x_edges.sort_by(|a, b| a.0.total_cmp(&b.0));
    add_gap_tracks(&x_edges, &mut xs);

    // Multi-lane tracks in every vertical gap between Y-intervals.
    let mut y_edges: Vec<(f64, f64)> = nodes.iter().map(|r| (r.y, r.bottom())).collect();
    y_edges.sort_by(|a, b| a.0.total_cmp(&b.0));
    add_gap_tracks(&y_edges, &mut ys);

    dedup_coords(&mut xs);
    dedup_coords(&mut ys);
    (xs, ys)
}

fn add_gap_tracks(sorted_intervals: &[(f64, f64)], out: &mut Vec<f64>) {
    // Pairwise gaps (handles staggered trees where global merge would hide
    // gaps between siblings in one tier).
    let mut rights: Vec<f64> = sorted_intervals.iter().map(|&(_, r)| r).collect();
    let mut lefts: Vec<f64> = sorted_intervals.iter().map(|&(l, _)| l).collect();
    rights.sort_by(f64::total_cmp);
    lefts.sort_by(f64::total_cmp);
    dedup_coords(&mut rights);
    dedup_coords(&mut lefts);

    for &r in &rights {
        if let Some(&l) = lefts.iter().find(|&&l| l >= r + 2.0 * CLEARANCE) {
            let gap = l - r;
            let mid = (r + l) * 0.5;
            out.push(mid);
            for k in 1..=3 {
                let d = k as f64 * LANE_STEP;
                if mid - d >= r + CLEARANCE + 2.0 && mid + d <= l - CLEARANCE - 2.0 {
                    out.push(mid - d);
                    out.push(mid + d);
                }
            }
            if gap > 2.0 * (CLEARANCE + 2.0) {
                out.push(r + CLEARANCE + 2.0);
                out.push(l - CLEARANCE - 2.0);
            }
        }
    }
}

fn dedup_coords(coords: &mut Vec<f64>) {
    coords.sort_by(f64::total_cmp);
    let mut kept: Vec<f64> = Vec::with_capacity(coords.len());
    for c in coords.iter().copied() {
        if !c.is_finite() {
            continue;
        }
        if kept.last().is_none_or(|&prev| (c - prev).abs() > COORD_MERGE_EPS) {
            kept.push(c);
        }
    }
    *coords = kept;
}

fn compute_stub(nodes: &[Rect], owner: usize, start: Point, side: Side) -> (Point, f64) {
    let mut avail = f64::INFINITY;
    for (idx, r) in nodes.iter().enumerate() {
        if idx == owner {
            continue;
        }
        match side {
            Side::Top => {
                if start.x >= r.x - 1.0 && start.x <= r.right() + 1.0 && r.bottom() <= start.y {
                    avail = avail.min(start.y - r.bottom());
                }
            }
            Side::Bottom => {
                if start.x >= r.x - 1.0 && start.x <= r.right() + 1.0 && r.y >= start.y {
                    avail = avail.min(r.y - start.y);
                }
            }
            Side::Left => {
                if start.y >= r.y - 1.0 && start.y <= r.bottom() + 1.0 && r.right() <= start.x {
                    avail = avail.min(start.x - r.right());
                }
            }
            Side::Right => {
                if start.y >= r.y - 1.0 && start.y <= r.bottom() + 1.0 && r.x >= start.x {
                    avail = avail.min(r.x - start.x);
                }
            }
        }
    }
    let dist = if avail.is_finite() {
        STUB.min(avail * 0.45).max(1.0)
    } else {
        STUB
    };
    (side.offset(start, dist), dist)
}

struct EdgeEndpoints {
    start: Point,
    exit: Point,
    exit_dist: f64,
    from_side: Side,
    end: Point,
    entry: Point,
    entry_dist: f64,
    to_side: Side,
}

fn insert_exact(sorted: &mut Vec<f64>, val: f64) -> usize {
    match sorted.binary_search_by(|c| c.total_cmp(&val)) {
        Ok(i) => i,
        Err(i) => {
            if i > 0 && (sorted[i - 1] - val).abs() <= 1e-4 {
                return i - 1;
            }
            if i < sorted.len() && (sorted[i] - val).abs() <= 1e-4 {
                return i;
            }
            sorted.insert(i, val);
            i
        }
    }
}

fn exact_index(sorted: &[f64], target: f64) -> usize {
    let i = sorted.partition_point(|&c| c < target);
    let left = i.saturating_sub(1);
    let right = i.min(sorted.len().saturating_sub(1));
    if (sorted[left] - target).abs() <= (sorted[right] - target).abs() {
        left
    } else {
        right
    }
}

/// Precomputed obstacle-free traversability over the shared orthogonal grid.
/// Stamped once per layout via binary-search range bounds so routing `E` edges
/// never re-scans `nodes` per edge.
struct BaseGrid {
    nx: usize,
    ny: usize,
    h_open: Vec<bool>,
    v_open: Vec<bool>,
}
impl BaseGrid {
    fn new(nodes: &[Rect], xs: &[f64], ys: &[f64], clearance: f64) -> Self {
        let nx = xs.len();
        let ny = ys.len();
        let mut h_open = vec![true; ny * nx.saturating_sub(1)];
        let mut v_open = vec![true; nx * ny.saturating_sub(1)];

        if nx >= 2 && ny >= 1 {
            for &rect in nodes {
                let r = rect.expand(clearance);
                let iy_start = ys.partition_point(|&y| y < r.y);
                let iy_end = ys.partition_point(|&y| y <= r.bottom());
                if iy_start < iy_end {
                    let ix_lo = xs.partition_point(|&x| x < r.x).saturating_sub(1);
                    let ix_hi = xs.partition_point(|&x| x <= r.right()).min(nx - 1);
                    if ix_lo < ix_hi {
                        for iy in iy_start..iy_end {
                            let row = iy * (nx - 1);
                            h_open[(row + ix_lo)..(row + ix_hi)].fill(false);
                        }
                    }
                }
            }
        }
        if ny >= 2 && nx >= 1 {
            for &rect in nodes {
                let r = rect.expand(clearance);
                let ix_start = xs.partition_point(|&x| x < r.x);
                let ix_end = xs.partition_point(|&x| x <= r.right());
                if ix_start < ix_end {
                    let iy_lo = ys.partition_point(|&y| y < r.y).saturating_sub(1);
                    let iy_hi = ys.partition_point(|&y| y <= r.bottom()).min(ny - 1);
                    if iy_lo < iy_hi {
                        for ix in ix_start..ix_end {
                            let col = ix * (ny - 1);
                            v_open[(col + iy_lo)..(col + iy_hi)].fill(false);
                        }
                    }
                }
            }
        }

        Self { nx, ny, h_open, v_open }
    }
    #[inline]
    fn h_idx(&self, iy: usize, ix: usize) -> usize {
        iy * (self.nx - 1) + ix
    }
    #[inline]
    fn v_idx(&self, ix: usize, iy: usize) -> usize {
        ix * (self.ny - 1) + iy
    }
}

fn get_or_build_grid<'a>(
    cache: &'a mut Vec<(f64, BaseGrid)>,
    nodes: &[Rect],
    xs: &[f64],
    ys: &[f64],
    clearance: f64,
) -> &'a BaseGrid {
    if let Some(pos) = cache.iter().position(|(c, _)| (*c - clearance).abs() < 1e-6) {
        return &cache[pos].1;
    }
    cache.push((clearance, BaseGrid::new(nodes, xs, ys, clearance)));
    &cache.last().expect("just pushed").1
}

/// Incremental per-grid-segment lane usage so parallel edges fan out across
/// separate tracks in O(1) without hashing or linear span scans.
struct GridUsage {
    nx: usize,
    ny: usize,
    h_count: Vec<u16>,
    v_count: Vec<u16>,
}
impl GridUsage {
    fn new(nx: usize, ny: usize) -> Self {
        Self {
            nx,
            ny,
            h_count: vec![0; ny * nx.saturating_sub(1)],
            v_count: vec![0; nx * ny.saturating_sub(1)],
        }
    }
    fn record_cells(&mut self, cells: &[(usize, usize)]) {
        for win in cells.windows(2) {
            let ((x0, y0), (x1, y1)) = (win[0], win[1]);
            if y0 == y1 && x0 != x1 {
                let idx = y0 * (self.nx - 1) + x0.min(x1);
                self.h_count[idx] = self.h_count[idx].saturating_add(1);
            } else if x0 == x1 && y0 != y1 {
                let idx = x0 * (self.ny - 1) + y0.min(y1);
                self.v_count[idx] = self.v_count[idx].saturating_add(1);
            }
        }
    }
}

/// Reusable A* buffers across edges with O(1) epoch reset.
struct SearchScratch {
    dist: Vec<f64>,
    prev: Vec<usize>,
    seen: Vec<u32>,
    epoch: u32,
    heap: BinaryHeap<HeapState>,
}
impl SearchScratch {
    fn new(nx: usize, ny: usize) -> Self {
        let total = nx * ny * 2;
        Self {
            dist: vec![f64::INFINITY; total],
            prev: vec![usize::MAX; total],
            seen: vec![0; total],
            epoch: 0,
            heap: BinaryHeap::new(),
        }
    }
    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.seen.fill(0);
            self.epoch = 1;
        }
        self.heap.clear();
    }
    #[inline]
    fn dist(&self, id: usize) -> f64 {
        if self.seen[id] == self.epoch {
            self.dist[id]
        } else {
            f64::INFINITY
        }
    }
    #[inline]
    fn set(&mut self, id: usize, cost: f64, parent: usize) {
        self.seen[id] = self.epoch;
        self.dist[id] = cost;
        self.prev[id] = parent;
    }
}

#[derive(Clone, Copy)]
struct HeapState {
    cost: f64,
    est: f64,
    ix: usize,
    iy: usize,
    dir: usize, // 0 = horizontal, 1 = vertical
}
impl PartialEq for HeapState {
    fn eq(&self, other: &Self) -> bool {
        self.est.to_bits() == other.est.to_bits()
    }
}
impl Eq for HeapState {}
impl Ord for HeapState {
    fn cmp(&self, other: &Self) -> Ordering {
        other.est.total_cmp(&self.est)
    }
}
impl PartialOrd for HeapState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::too_many_arguments)]
fn dijkstra_grid(
    grid: &BaseGrid,
    xs: &[f64],
    ys: &[f64],
    sx: usize,
    sy: usize,
    tx: usize,
    ty: usize,
    from_side: Side,
    to_side: Side,
    usage: &GridUsage,
    scratch: &mut SearchScratch,
) -> Option<Vec<(usize, usize)>> {
    let (nx, ny) = (grid.nx, grid.ny);
    if nx == 0 || ny == 0 {
        return None;
    }

    scratch.reset();
    let state_id = |ix: usize, iy: usize, dir: usize| (iy * nx + ix) * 2 + dir;
    let start_dir = usize::from(from_side.is_vertical_exit());
    let goal_dir = usize::from(to_side.is_vertical_exit());
    let goal_x = xs[tx];
    let goal_y = ys[ty];

    let s_id = state_id(sx, sy, start_dir);
    scratch.set(s_id, 0.0, usize::MAX);
    scratch.heap.push(HeapState {
        cost: 0.0,
        est: (xs[sx] - goal_x).abs() + (ys[sy] - goal_y).abs(),
        ix: sx,
        iy: sy,
        dir: start_dir,
    });

    let mut best_goal_id = None;
    let mut best_goal_cost = f64::INFINITY;

    while let Some(cur) = scratch.heap.pop() {
        let cid = state_id(cur.ix, cur.iy, cur.dir);
        if cur.cost > scratch.dist(cid) + 1e-9 {
            continue;
        }
        if cur.est > best_goal_cost {
            break;
        }
        if cur.ix == tx && cur.iy == ty {
            let finish_bend = if cur.dir == goal_dir { 0.0 } else { BEND_PENALTY * 0.5 };
            let total_cost = cur.cost + finish_bend;
            if total_cost < best_goal_cost {
                best_goal_cost = total_cost;
                best_goal_id = Some(cid);
            }
            continue;
        }

        let neighbors = [
            (cur.ix > 0).then(|| (cur.ix - 1, cur.iy, 0usize, grid.h_idx(cur.iy, cur.ix - 1))),
            (cur.ix + 1 < nx).then(|| (cur.ix + 1, cur.iy, 0usize, grid.h_idx(cur.iy, cur.ix))),
            (cur.iy > 0).then(|| (cur.ix, cur.iy - 1, 1usize, grid.v_idx(cur.ix, cur.iy - 1))),
            (cur.iy + 1 < ny).then(|| (cur.ix, cur.iy + 1, 1usize, grid.v_idx(cur.ix, cur.iy))),
        ];
        for (nix, niy, ndir, seg_idx) in neighbors.into_iter().flatten() {
            let (open, used) = if ndir == 0 {
                (grid.h_open[seg_idx], usage.h_count[seg_idx])
            } else {
                (grid.v_open[seg_idx], usage.v_count[seg_idx])
            };
            if !open {
                continue;
            }
            let len = if ndir == 0 {
                (xs[nix] - xs[cur.ix]).abs()
            } else {
                (ys[niy] - ys[cur.iy]).abs()
            };
            let bend = if cur.dir == ndir { 0.0 } else { BEND_PENALTY };
            let ncost = cur.cost + len + bend + f64::from(used) * REUSE_PENALTY;
            let nid = state_id(nix, niy, ndir);
            if ncost < scratch.dist(nid) {
                scratch.set(nid, ncost, cid);
                let h = (xs[nix] - goal_x).abs() + (ys[niy] - goal_y).abs();
                scratch.heap.push(HeapState {
                    cost: ncost,
                    est: ncost + h,
                    ix: nix,
                    iy: niy,
                    dir: ndir,
                });
            }
        }
    }

    let mut cur_id = best_goal_id?;
    let mut rev_cells = Vec::new();
    while cur_id != usize::MAX {
        let cell = cur_id / 2;
        let iy = cell / nx;
        let ix = cell % nx;
        rev_cells.push((ix, iy));
        if cur_id == s_id {
            break;
        }
        cur_id = scratch.prev[cur_id];
    }
    rev_cells.reverse();
    Some(rev_cells)
}

fn simplify_orthogonal(points: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(points.len());
    for &p in points {
        if out
            .last()
            .is_some_and(|last| (last.x - p.x).abs() < 1e-4 && (last.y - p.y).abs() < 1e-4)
        {
            continue;
        }
        while out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            let same_x = (a.x - b.x).abs() < 1e-4 && (b.x - p.x).abs() < 1e-4;
            let same_y = (a.y - b.y).abs() < 1e-4 && (b.y - p.y).abs() < 1e-4;
            if same_x || same_y {
                out.pop();
            } else {
                break;
            }
        }
        out.push(p);
    }
    out
}

fn format_rounded_path(points: &[Point]) -> String {
    if points.len() < 2 {
        return String::new();
    }
    let mut d = format!("M{:.1} {:.1}", points[0].x, points[0].y);
    for i in 1..(points.len() - 1) {
        let prev = points[i - 1];
        let curr = points[i];
        let next = points[i + 1];
        let dx_in = curr.x - prev.x;
        let dy_in = curr.y - prev.y;
        let len_in = dx_in.hypot(dy_in);
        let dx_out = next.x - curr.x;
        let dy_out = next.y - curr.y;
        let len_out = dx_out.hypot(dy_out);
        let r = CORNER_RADIUS.min(len_in * 0.4).min(len_out * 0.4);
        if r >= 1.0 {
            let bx = curr.x - (dx_in / len_in) * r;
            let by = curr.y - (dy_in / len_in) * r;
            let ax = curr.x + (dx_out / len_out) * r;
            let ay = curr.y + (dy_out / len_out) * r;
            d.push_str(&format!(
                " L{bx:.1} {by:.1} Q{:.1} {:.1} {ax:.1} {ay:.1}",
                curr.x, curr.y
            ));
        } else {
            d.push_str(&format!(" L{:.1} {:.1}", curr.x, curr.y));
        }
    }
    let last = points[points.len() - 1];
    d.push_str(&format!(" L{:.1} {:.1}", last.x, last.y));
    d
}

fn label_rect(anchor: Point, width: f64) -> Rect {
    let w = width.max(20.0);
    Rect::new(anchor.x - w * 0.5, anchor.y - 11.0, w, 13.0)
}

fn place_label(points: &[Point], nodes: &[Rect], placed: &[Rect], label_width: f64) -> Point {
    if points.len() < 2 {
        return points.first().copied().unwrap_or(Point::new(0.0, 0.0));
    }
    let mut best: Option<(f64, Point)> = None;
    let seg_count = points.len() - 1;
    let samples = [0.5_f64, 0.35, 0.65, 0.25, 0.75];

    for (idx, win) in points.windows(2).enumerate() {
        let (a, b) = (win[0], win[1]);
        let len = (b.x - a.x).hypot(b.y - a.y);
        if len < 6.0 {
            continue;
        }
        let horiz = (a.y - b.y).abs() <= 1e-6;
        let interior = seg_count <= 1 || (idx > 0 && idx + 1 < seg_count);
        for &t in &samples {
            let mut p = Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
            if horiz {
                p.y -= 5.0;
            }
            let box_r = label_rect(p, label_width);
            let hits_node = nodes.iter().any(|&n| box_r.intersects(n));
            let hits_label = placed.iter().any(|&l| box_r.intersects(l));
            let mut score = len;
            if len >= label_width {
                score += 65.0;
            }
            if horiz && len >= label_width * 0.7 {
                score += 55.0;
            }
            if interior {
                score += 40.0;
            }
            if (t - 0.5).abs() < 1e-6 {
                score += 10.0;
            }
            if hits_node {
                score -= 1000.0;
            }
            if hits_label {
                score -= 300.0;
            }
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, p));
            }
        }
    }
    best.map_or_else(
        || {
            Point::new(
                (points[0].x + points[1].x) * 0.5,
                (points[0].y + points[1].y) * 0.5 - 5.0,
            )
        },
        |(_, p)| p,
    )
}

#[cfg(test)]
mod tests;
