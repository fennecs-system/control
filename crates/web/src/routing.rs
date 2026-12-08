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
    let (base_xs, base_ys) = build_gutters(nodes);
    let mut usage: UsageMap = HashMap::new();
    let mut placed_labels: Vec<Rect> = Vec::new();
    let mut routed = Vec::with_capacity(edges.len());

    for (idx, edge) in edges.iter().enumerate() {
        let (from_side, to_side) = sides[idx];
        let from_rect = nodes[edge.from];
        let to_rect = nodes[edge.to];
        let start = from_side.port_point(from_rect, from_fracs[idx]);
        let end = to_side.port_point(to_rect, to_fracs[idx]);

        let points = route_single(
            nodes, edge.from, edge.to, start, from_side, end, to_side, &base_xs, &base_ys, &mut usage,
        );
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
enum Attachment {
    From(usize, f64),
    To(usize, f64),
    Reserved(f64),
}
impl Attachment {
    fn sort_key(self) -> f64 {
        match self {
            Self::From(_, key) | Self::To(_, key) | Self::Reserved(key) => key,
        }
    }
}

fn spread_ports(
    nodes: &[Rect],
    edges: &[EdgeSpec],
    sides: &[(Side, Side)],
    reserved: &[ReservedPort],
) -> (Vec<f64>, Vec<f64>) {
    let mut groups: HashMap<(usize, Side), Vec<Attachment>> = HashMap::new();
    for &(node, side, frac) in reserved {
        if let Some(&rect) = nodes.get(node) {
            let key = if side.is_vertical_exit() {
                rect.x + rect.w * frac
            } else {
                rect.y + rect.h * frac
            };
            groups.entry((node, side)).or_default().push(Attachment::Reserved(key));
        }
    }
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
            .push(Attachment::From(idx, from_key));
        groups
            .entry((edge.to, to_side))
            .or_default()
            .push(Attachment::To(idx, to_key));
    }

    let mut from_fracs = vec![0.5; edges.len()];
    let mut to_fracs = vec![0.5; edges.len()];

    for list in groups.values_mut() {
        list.sort_by(|a, b| a.sort_key().total_cmp(&b.sort_key()));
        let count = list.len();
        for (slot, item) in list.iter().enumerate() {
            let frac = if count == 1 {
                0.5
            } else {
                0.2 + 0.6 * (slot as f64) / ((count - 1) as f64)
            };
            match *item {
                Attachment::From(idx, _) => from_fracs[idx] = frac,
                Attachment::To(idx, _) => to_fracs[idx] = frac,
                Attachment::Reserved(_) => {}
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

type UsageMap = HashMap<(bool, i32), Vec<(f64, f64)>>;

fn insert_exact(sorted: &mut Vec<f64>, val: f64) -> usize {
    for (i, &c) in sorted.iter().enumerate() {
        if (c - val).abs() <= 1e-4 {
            return i;
        }
        if c > val {
            sorted.insert(i, val);
            return i;
        }
    }
    sorted.push(val);
    sorted.len() - 1
}

#[allow(clippy::too_many_arguments)]
fn route_single(
    nodes: &[Rect],
    from_idx: usize,
    to_idx: usize,
    start: Point,
    from_side: Side,
    end: Point,
    to_side: Side,
    base_xs: &[f64],
    base_ys: &[f64],
    usage: &mut UsageMap,
) -> Vec<Point> {
    let (exit, exit_dist) = compute_stub(nodes, from_idx, start, from_side);
    let (entry, entry_dist) = compute_stub(nodes, to_idx, end, to_side);

    let mut xs = base_xs.to_vec();
    let mut ys = base_ys.to_vec();
    insert_exact(&mut xs, exit.x);
    insert_exact(&mut xs, entry.x);
    insert_exact(&mut ys, exit.y);
    insert_exact(&mut ys, entry.y);

    let sx = nearest_index(&xs, exit.x);
    let sy = nearest_index(&ys, exit.y);
    let tx = nearest_index(&xs, entry.x);
    let ty = nearest_index(&ys, entry.y);

    let max_clearance = CLEARANCE.min(exit_dist * 0.45).min(entry_dist * 0.45).max(0.5);
    let mut interior = None;
    for clearance in [max_clearance, 2.0_f64.min(max_clearance), 0.5, 0.05] {
        if let Some(path) = dijkstra_grid(nodes, &xs, &ys, sx, sy, tx, ty, from_side, to_side, clearance, usage) {
            interior = Some(path);
            break;
        }
    }

    let mut full = Vec::new();
    full.push(start);
    if let Some(path) = interior {
        full.extend(path);
    } else {
        // Perimeter fallback: guaranteed outside all node bounding boxes.
        let top_y = ys.first().copied().unwrap_or(start.y - PERIMETER_PAD);
        full.push(exit);
        full.push(Point::new(exit.x, top_y));
        full.push(Point::new(entry.x, top_y));
        full.push(entry);
    }
    full.push(end);

    let simplified = simplify_orthogonal(&full);
    record_usage(&simplified, usage);
    simplified
}

fn nearest_index(sorted: &[f64], target: f64) -> usize {
    sorted
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - target).abs().total_cmp(&(*b - target).abs()))
        .map_or(0, |(i, _)| i)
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
    nodes: &[Rect],
    xs: &[f64],
    ys: &[f64],
    sx: usize,
    sy: usize,
    tx: usize,
    ty: usize,
    from_side: Side,
    to_side: Side,
    clearance: f64,
    usage: &UsageMap,
) -> Option<Vec<Point>> {
    let nx = xs.len();
    let ny = ys.len();
    if nx == 0 || ny == 0 {
        return None;
    }

    // Precompute segment traversability once per grid pass.
    let mut h_open = vec![false; ny * nx.saturating_sub(1)];
    for iy in 0..ny {
        let y = ys[iy];
        for ix in 0..nx.saturating_sub(1) {
            let a = Point::new(xs[ix], y);
            let b = Point::new(xs[ix + 1], y);
            let clear = !nodes.iter().any(|&r| segment_intersects_rect(a, b, r, clearance));
            h_open[iy * (nx - 1) + ix] = clear;
        }
    }
    let mut v_open = vec![false; nx * ny.saturating_sub(1)];
    for ix in 0..nx {
        let x = xs[ix];
        for iy in 0..ny.saturating_sub(1) {
            let a = Point::new(x, ys[iy]);
            let b = Point::new(x, ys[iy + 1]);
            let clear = !nodes.iter().any(|&r| segment_intersects_rect(a, b, r, clearance));
            v_open[ix * (ny - 1) + iy] = clear;
        }
    }

    let total = nx * ny * 2;
    let state_id = |ix: usize, iy: usize, dir: usize| (iy * nx + ix) * 2 + dir;
    let mut dist = vec![f64::INFINITY; total];
    let mut prev = vec![usize::MAX; total];
    let mut heap = BinaryHeap::new();

    let start_dir = usize::from(from_side.is_vertical_exit());
    let goal_dir = usize::from(to_side.is_vertical_exit());
    let goal_x = xs[tx];
    let goal_y = ys[ty];

    let s_id = state_id(sx, sy, start_dir);
    dist[s_id] = 0.0;
    heap.push(HeapState {
        cost: 0.0,
        est: (xs[sx] - goal_x).abs() + (ys[sy] - goal_y).abs(),
        ix: sx,
        iy: sy,
        dir: start_dir,
    });

    let mut best_goal_id = None;
    let mut best_goal_cost = f64::INFINITY;

    while let Some(cur) = heap.pop() {
        let cid = state_id(cur.ix, cur.iy, cur.dir);
        if cur.cost > dist[cid] + 1e-9 {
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

        // Horizontal neighbors (dir = 0)
        if cur.ix > 0 && h_open[cur.iy * (nx - 1) + (cur.ix - 1)] {
            let nix = cur.ix - 1;
            let len = (xs[cur.ix] - xs[nix]).abs();
            let reuse = overlap_count(usage, true, ys[cur.iy], xs[nix], xs[cur.ix]) as f64 * REUSE_PENALTY;
            let bend = if cur.dir == 0 { 0.0 } else { BEND_PENALTY };
            let ncost = cur.cost + len + bend + reuse;
            let nid = state_id(nix, cur.iy, 0);
            if ncost < dist[nid] {
                dist[nid] = ncost;
                prev[nid] = cid;
                let h = (xs[nix] - goal_x).abs() + (ys[cur.iy] - goal_y).abs();
                heap.push(HeapState {
                    cost: ncost,
                    est: ncost + h,
                    ix: nix,
                    iy: cur.iy,
                    dir: 0,
                });
            }
        }
        if cur.ix + 1 < nx && h_open[cur.iy * (nx - 1) + cur.ix] {
            let nix = cur.ix + 1;
            let len = (xs[nix] - xs[cur.ix]).abs();
            let reuse = overlap_count(usage, true, ys[cur.iy], xs[cur.ix], xs[nix]) as f64 * REUSE_PENALTY;
            let bend = if cur.dir == 0 { 0.0 } else { BEND_PENALTY };
            let ncost = cur.cost + len + bend + reuse;
            let nid = state_id(nix, cur.iy, 0);
            if ncost < dist[nid] {
                dist[nid] = ncost;
                prev[nid] = cid;
                let h = (xs[nix] - goal_x).abs() + (ys[cur.iy] - goal_y).abs();
                heap.push(HeapState {
                    cost: ncost,
                    est: ncost + h,
                    ix: nix,
                    iy: cur.iy,
                    dir: 0,
                });
            }
        }

        // Vertical neighbors (dir = 1)
        if cur.iy > 0 && v_open[cur.ix * (ny - 1) + (cur.iy - 1)] {
            let niy = cur.iy - 1;
            let len = (ys[cur.iy] - ys[niy]).abs();
            let reuse = overlap_count(usage, false, xs[cur.ix], ys[niy], ys[cur.iy]) as f64 * REUSE_PENALTY;
            let bend = if cur.dir == 1 { 0.0 } else { BEND_PENALTY };
            let ncost = cur.cost + len + bend + reuse;
            let nid = state_id(cur.ix, niy, 1);
            if ncost < dist[nid] {
                dist[nid] = ncost;
                prev[nid] = cid;
                let h = (xs[cur.ix] - goal_x).abs() + (ys[niy] - goal_y).abs();
                heap.push(HeapState {
                    cost: ncost,
                    est: ncost + h,
                    ix: cur.ix,
                    iy: niy,
                    dir: 1,
                });
            }
        }
        if cur.iy + 1 < ny && v_open[cur.ix * (ny - 1) + cur.iy] {
            let niy = cur.iy + 1;
            let len = (ys[niy] - ys[cur.iy]).abs();
            let reuse = overlap_count(usage, false, xs[cur.ix], ys[cur.iy], ys[niy]) as f64 * REUSE_PENALTY;
            let bend = if cur.dir == 1 { 0.0 } else { BEND_PENALTY };
            let ncost = cur.cost + len + bend + reuse;
            let nid = state_id(cur.ix, niy, 1);
            if ncost < dist[nid] {
                dist[nid] = ncost;
                prev[nid] = cid;
                let h = (xs[cur.ix] - goal_x).abs() + (ys[niy] - goal_y).abs();
                heap.push(HeapState {
                    cost: ncost,
                    est: ncost + h,
                    ix: cur.ix,
                    iy: niy,
                    dir: 1,
                });
            }
        }
    }

    let mut cur_id = best_goal_id?;
    let mut rev_points = Vec::new();
    while cur_id != usize::MAX {
        let cell = cur_id / 2;
        let iy = cell / nx;
        let ix = cell % nx;
        rev_points.push(Point::new(xs[ix], ys[iy]));
        if cur_id == s_id {
            break;
        }
        cur_id = prev[cur_id];
    }
    rev_points.reverse();
    Some(rev_points)
}

fn overlap_count(usage: &UsageMap, horiz: bool, fixed: f64, lo: f64, hi: f64) -> usize {
    let bucket = fixed.round() as i32;
    let mut count = 0;
    for b in (bucket - 1)..=(bucket + 1) {
        if let Some(spans) = usage.get(&(horiz, b)) {
            for &(a, b) in spans {
                if lo < b - 0.5 && hi > a + 0.5 {
                    count += 1;
                }
            }
        }
    }
    count
}

fn record_usage(points: &[Point], usage: &mut UsageMap) {
    for win in points.windows(2) {
        let (a, b) = (win[0], win[1]);
        if (a.x - b.x).abs() + (a.y - b.y).abs() < 1.0 {
            continue;
        }
        let horiz = (a.y - b.y).abs() <= 1e-6;
        if horiz {
            let bucket = a.y.round() as i32;
            usage
                .entry((true, bucket))
                .or_default()
                .push((a.x.min(b.x), a.x.max(b.x)));
        } else {
            let bucket = a.x.round() as i32;
            usage
                .entry((false, bucket))
                .or_default()
                .push((a.y.min(b.y), a.y.max(b.y)));
        }
    }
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
