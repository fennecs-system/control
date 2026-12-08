//! The Bots page process tree and connections graph: steering chats, the
//! agents and bots they spawned, the services and processes those own, and
//! shared bot connections (rooms, external hosts, operator ports, and direct
//! bot-to-bot links), drawn in server-rendered SVG with obstacle-avoiding
//! routed arrows.
use crate::State;
use crate::bots::flows::{Endpoint, FlowKind, Host, PortName, RoomName};
use crate::runtime::RunStatus;
use control_web::routing::{EdgeSpec, LayoutBias, Point, Rect, ReservedPort, RoutedEdge, Side, route_edges};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const WIDTH: f64 = 172.0;
const HEIGHT: f64 = 60.0;
const H_GAP: f64 = 36.0;
const V_GAP: f64 = 84.0;
const TREE_GAP: f64 = 44.0;
const CONN_GAP: f64 = 96.0;
const CONN_H_GAP: f64 = 32.0;
const PAD_X: f64 = 36.0;
const PAD_Y: f64 = 36.0;
const MAX_TREES: usize = 8;
const MAX_DEPTH: usize = 16;
/// Inset of a box's text from its left edge.
const PAD: f64 = 12.0;
/// Room the title leaves at the right for the active dot.
const LIVE_DOT: f64 = 18.0;
/// Monospace characters of a label at `font` px (the CSS sizes of
/// `.pt-title` and `.pt-detail`) that fit in `room` px: glyphs are about 0.6em
/// wide, so the clip follows the box width rather than a fixed count.
fn fits(room: f64, font: f64) -> usize {
    (room / (font * 0.6)) as usize
}

/// Tidy layout of an ordered tree rooted at 0: Buchheim, Jünger and Leipert's
/// linear-time form of Walker's algorithm, the n-ary generalisation of
/// Reingold–Tilford. Parents are centred over their children, siblings keep
/// their order, identical subtrees are drawn identically and adjacent nodes on
/// a level are at least one unit apart. Returns (x in units, depth) per node.
pub(crate) fn layout(children: &[Vec<usize>]) -> Vec<(f64, usize)> {
    let n = children.len();
    if n == 0 {
        return Vec::new();
    }
    let mut walk = Walk {
        children,
        parent: vec![None; n],
        number: vec![0; n],
        prelim: vec![0.0; n],
        modifier: vec![0.0; n],
        shift: vec![0.0; n],
        change: vec![0.0; n],
        thread: vec![None; n],
        ancestor: (0..n).collect(),
    };
    for (v, kids) in children.iter().enumerate() {
        for (number, &w) in kids.iter().enumerate() {
            walk.parent[w] = Some(v);
            walk.number[w] = number;
        }
    }
    walk.first_walk(0);
    let mut placed = vec![(0.0, 0); n];
    walk.second_walk(0, 0.0, 0, &mut placed);
    let left = placed.iter().map(|(x, _)| *x).fold(f64::INFINITY, f64::min);
    placed.iter_mut().for_each(|(x, _)| *x -= left);
    placed
}

struct Walk<'a> {
    children: &'a [Vec<usize>],
    parent: Vec<Option<usize>>,
    number: Vec<usize>,
    prelim: Vec<f64>,
    modifier: Vec<f64>,
    shift: Vec<f64>,
    change: Vec<f64>,
    thread: Vec<Option<usize>>,
    ancestor: Vec<usize>,
}
impl Walk<'_> {
    fn left_sibling(&self, v: usize) -> Option<usize> {
        let parent = self.parent[v]?;
        (self.number[v] > 0).then(|| self.children[parent][self.number[v] - 1])
    }
    fn leftmost_sibling(&self, v: usize) -> usize {
        self.parent[v].map_or(v, |parent| self.children[parent][0])
    }
    fn next_left(&self, v: usize) -> Option<usize> {
        self.children[v].first().copied().or(self.thread[v])
    }
    fn next_right(&self, v: usize) -> Option<usize> {
        self.children[v].last().copied().or(self.thread[v])
    }
    fn first_walk(&mut self, v: usize) {
        let children = self.children;
        let kids = &children[v];
        if kids.is_empty() {
            self.prelim[v] = self.left_sibling(v).map_or(0.0, |w| self.prelim[w] + 1.0);
            return;
        }
        let mut default_ancestor = kids[0];
        for &w in kids {
            self.first_walk(w);
            default_ancestor = self.apportion(w, default_ancestor);
        }
        self.execute_shifts(v);
        let midpoint = (self.prelim[kids[0]] + self.prelim[kids[kids.len() - 1]]) / 2.0;
        match self.left_sibling(v) {
            Some(w) => {
                self.prelim[v] = self.prelim[w] + 1.0;
                self.modifier[v] = self.prelim[v] - midpoint;
            }
            None => self.prelim[v] = midpoint,
        }
    }
    /// Pushes `v`'s subtree right until its left contour clears the right
    /// contour of its left siblings, spreading the shift over the subtrees in
    /// between so small siblings stay evenly spaced.
    fn apportion(&mut self, v: usize, mut default_ancestor: usize) -> usize {
        let Some(w) = self.left_sibling(v) else {
            return default_ancestor;
        };
        let (mut vip, mut vop, mut vim, mut vom) = (v, v, w, self.leftmost_sibling(v));
        let (mut sip, mut sop, mut sim, mut som) = (
            self.modifier[vip],
            self.modifier[vop],
            self.modifier[vim],
            self.modifier[vom],
        );
        while let (Some(right), Some(left)) = (self.next_right(vim), self.next_left(vip)) {
            let (Some(outer_left), Some(outer_right)) = (self.next_left(vom), self.next_right(vop)) else {
                break;
            };
            (vim, vip, vom, vop) = (right, left, outer_left, outer_right);
            self.ancestor[vop] = v;
            let shift = (self.prelim[vim] + sim) - (self.prelim[vip] + sip) + 1.0;
            if shift > 0.0 {
                let ancestor = self.ancestor_of(vim, v, default_ancestor);
                self.move_subtree(ancestor, v, shift);
                sip += shift;
                sop += shift;
            }
            sim += self.modifier[vim];
            sip += self.modifier[vip];
            som += self.modifier[vom];
            sop += self.modifier[vop];
        }
        if self.next_right(vim).is_some() && self.next_right(vop).is_none() {
            self.thread[vop] = self.next_right(vim);
            self.modifier[vop] += sim - sop;
        }
        if self.next_left(vip).is_some() && self.next_left(vom).is_none() {
            self.thread[vom] = self.next_left(vip);
            self.modifier[vom] += sip - som;
            default_ancestor = v;
        }
        default_ancestor
    }
    fn ancestor_of(&self, vim: usize, v: usize, default_ancestor: usize) -> usize {
        let ancestor = self.ancestor[vim];
        if self.parent[ancestor] == self.parent[v] {
            ancestor
        } else {
            default_ancestor
        }
    }
    fn move_subtree(&mut self, wm: usize, wp: usize, shift: f64) {
        let subtrees = (self.number[wp] - self.number[wm]) as f64;
        self.change[wp] -= shift / subtrees;
        self.shift[wp] += shift;
        self.change[wm] += shift / subtrees;
        self.prelim[wp] += shift;
        self.modifier[wp] += shift;
    }
    fn execute_shifts(&mut self, v: usize) {
        let (mut shift, mut change) = (0.0, 0.0);
        for &w in self.children[v].iter().rev() {
            self.prelim[w] += shift;
            self.modifier[w] += shift;
            change += self.change[w];
            shift += self.shift[w] + change;
        }
    }
    fn second_walk(&self, v: usize, m: f64, depth: usize, placed: &mut [(f64, usize)]) {
        placed[v] = (self.prelim[v] + m, depth);
        for &w in &self.children[v] {
            self.second_walk(w, m + self.modifier[v], depth + 1, placed);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Steering,
    Bot,
    Agent,
    Service,
    Process,
    Room,
    External,
    Operator,
    Peer,
}
struct Node {
    kind: Kind,
    chat_id: Option<String>,
    title: String,
    detail: String,
    href: Option<String>,
    active: bool,
    /// The page search matched this chat by name or objective.
    matched: bool,
}
struct Tree {
    nodes: Vec<Node>,
    children: Vec<Vec<usize>>,
}
impl Tree {
    fn add(&mut self, parent: Option<usize>, node: Node) -> usize {
        self.nodes.push(node);
        self.children.push(Vec::new());
        let index = self.nodes.len() - 1;
        if let Some(parent) = parent {
            self.children[parent].push(index);
        }
        index
    }
}

/// The latest run status of every chat that has run, in one pass over runs,
/// so the page costs O(chats + runs) rather than a run scan per chat.
type Latest<'a> = std::collections::HashMap<&'a str, &'a RunStatus>;
fn latest_statuses(state: &State) -> Latest<'_> {
    state
        .runtime
        .runs
        .iter()
        .filter_map(|run| Some((run.chat_id.as_deref()?, &run.status)))
        .collect()
}
fn busy(status: Option<&RunStatus>) -> bool {
    status.is_some_and(RunStatus::is_active)
}

/// Task trees with something to show: a bot, a live service or an active turn
/// anywhere below the steering chat. Most recent first. A non-empty `search`
/// keeps only trees with a chat whose shown name or objective contains it
/// (case-insensitively) and marks those chats.
fn forest(state: &State, search: &str) -> Vec<Tree> {
    let ids: std::collections::HashSet<&str> = state.chats.iter().map(|chat| chat.id.as_str()).collect();
    let owners: std::collections::HashSet<&str> = state
        .services
        .iter()
        .filter(|s| s.live())
        .map(|s| s.resource.owner.chat.as_str())
        .collect();
    let needle = search.to_lowercase();
    let mut graph = Index {
        kids: std::collections::HashMap::new(),
        latest: latest_statuses(state),
        matches: std::collections::HashSet::new(),
    };
    for chat in &state.chats {
        if let Some(parent) = chat.parent_chat.as_deref().filter(|parent| ids.contains(parent)) {
            graph.kids.entry(parent).or_default().push(chat.id.as_str());
        }
    }
    // Shown names, derived once a tree has something to show (or at once
    // when searching, since a search matches them).
    let mut names: Option<Names<'_>> = None;
    let all_names = || {
        state
            .chats
            .iter()
            .zip(crate::callsigns::all(&state.chats))
            .map(|(chat, callsign)| (chat.id.as_str(), crate::callsigns::label(chat, callsign)))
            .collect::<Names<'_>>()
    };
    if !needle.is_empty() {
        let shown = names.insert(all_names());
        graph.matches = state
            .chats
            .iter()
            .filter(|chat| {
                chat.title.to_lowercase().contains(&needle)
                    || shown
                        .get(chat.id.as_str())
                        .is_some_and(|name| name.to_lowercase().contains(&needle))
            })
            .map(|chat| chat.id.as_str())
            .collect();
    }
    let (kids, latest, matches) = (&graph.kids, &graph.latest, &graph.matches);
    let relevant =
        |chat: &str| crate::bots::defined(state, chat) || busy(latest.get(chat).copied()) || owners.contains(chat);
    let roots = state
        .chats
        .iter()
        .rev()
        .filter(|chat| chat.parent_chat.as_deref().is_none_or(|parent| !ids.contains(parent)))
        .map(|chat| chat.id.as_str());
    let mut trees = Vec::new();
    for root in roots {
        let mut subtree = vec![root];
        let mut index = 0;
        while index < subtree.len() {
            if let Some(children) = kids.get(subtree[index]) {
                subtree.extend(children.iter().copied());
            }
            index += 1;
        }
        if !subtree.iter().any(|chat| relevant(chat))
            || (!needle.is_empty() && !subtree.iter().any(|chat| matches.contains(chat)))
        {
            continue;
        }
        let mut tree = Tree {
            nodes: Vec::new(),
            children: Vec::new(),
        };
        let names = names.get_or_insert_with(all_names);
        add_chat(state, &graph, names, &mut tree, None, root, 0);
        trees.push(tree);
        if trees.len() == MAX_TREES {
            break;
        }
    }
    trees
}
type Names<'a> = std::collections::HashMap<&'a str, std::borrow::Cow<'a, str>>;
/// What every node of a page's trees reads: children and latest statuses by chat.
struct Index<'a> {
    kids: std::collections::HashMap<&'a str, Vec<&'a str>>,
    latest: Latest<'a>,
    /// Chats the page search matched; empty without a search.
    matches: std::collections::HashSet<&'a str>,
}
fn add_chat(
    state: &State,
    index: &Index<'_>,
    names: &Names<'_>,
    tree: &mut Tree,
    parent: Option<usize>,
    chat: &str,
    depth: usize,
) {
    let kids = &index.kids;
    let status = index.latest.get(chat).copied();
    let bot = crate::bots::status(state, chat);
    let kind = if parent.is_none() {
        Kind::Steering
    } else if bot.is_some() {
        Kind::Bot
    } else {
        Kind::Agent
    };
    let detail = bot.unwrap_or_else(|| status.map_or("no turns".into(), |status| format!("turn {status}")));
    let node = tree.add(
        parent,
        Node {
            kind,
            chat_id: Some(chat.to_owned()),
            title: names.get(chat).map_or(chat, |name| name.as_ref()).to_owned(),
            detail,
            href: crate::chat::valid_id(chat).then(|| format!("/dm/{chat}")),
            active: busy(status),
            matched: index.matches.contains(chat),
        },
    );
    if depth >= MAX_DEPTH {
        return;
    }
    let children = kids.get(chat).cloned().unwrap_or_default();
    for child in children {
        add_chat(state, index, names, tree, Some(node), child, depth + 1);
    }
    for service in state
        .services
        .iter()
        .filter(|s| s.live() && s.resource.owner.chat.as_str() == chat)
    {
        let id = service.resource.id.as_str();
        let running = matches!(service.resource.phase, control_core::resources::Phase::Running(_));
        let shape = service.shape_name();
        let service_node = tree.add(
            Some(node),
            Node {
                kind: Kind::Service,
                chat_id: None,
                title: format!(
                    "{shape} service {}",
                    id.trim_start_matches("svc-").chars().take(6).collect::<String>()
                ),
                detail: format!("{} · {}", service.phase_name(), service.label()),
                // Straight to its card, where it stops in one click.
                href: Some(format!("/tools/services#{id}")),
                active: running,
                matched: false,
            },
        );
        for watch in state.watches.iter().filter(|w| w.service == id && w.active()) {
            tree.add(
                Some(service_node),
                Node {
                    kind: Kind::Process,
                    chat_id: None,
                    title: watch.name.clone(),
                    detail: if watch.permanent {
                        "watch · restarts".into()
                    } else {
                        "watch".into()
                    },
                    href: None,
                    active: true,
                    matched: false,
                },
            );
        }
        for command in service.running_commands() {
            tree.add(
                Some(service_node),
                Node {
                    kind: Kind::Process,
                    chat_id: None,
                    title: command,
                    detail: "command".into(),
                    href: None,
                    active: true,
                    matched: false,
                },
            );
        }
    }
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.lines().next().unwrap_or_default();
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(limit - 1).collect::<String>())
    }
}

/// The drawing's key, shown directly beneath the Bots graph.
pub(crate) const LEGEND: &str = "Bright purple: steering chats and bots · grey: agents · lavender: services and connections · arrows: bot connections · dashed: watches, commands and external hosts · dot: active. Drag to pan; scroll or pinch to zoom.";

/// The toolbar slot for the drawing's zoom buttons. It stays hidden and empty
/// until the client attaches the canvas whose id it names and mounts the
/// buttons into it, so a page without the client shows no gap.
pub(crate) const ZOOM_SLOT: &str = "<div class='canvas-controls' data-canvas-controls='process-tree' role='group' aria-label='Tree zoom' hidden></div>";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum FlowEnd {
    Chat(String),
    Room(String),
    External(String),
    Operator,
}

#[derive(Clone, Debug)]
struct GraphFlow {
    from: FlowEnd,
    to: FlowEnd,
    label: String,
    count: u64,
    active: bool,
}

fn flow_end(end: &Endpoint) -> FlowEnd {
    match end {
        Endpoint::Chat(id) => FlowEnd::Chat(id.0.clone()),
        Endpoint::Room(RoomName(name)) => FlowEnd::Room(name.clone()),
        Endpoint::External(Host(host)) => FlowEnd::External(host.clone()),
        Endpoint::Operator => FlowEnd::Operator,
    }
}

fn flow_caption(kind: &FlowKind, count: u64) -> String {
    let base = match kind {
        FlowKind::Message => "msg".to_owned(),
        FlowKind::Note => "note".to_owned(),
        FlowKind::Post => "post".to_owned(),
        FlowKind::Hears => "hears".to_owned(),
        FlowKind::Port(PortName(name)) => format!("port {name}"),
        FlowKind::Web => "web".to_owned(),
    };
    if count > 1 || (count == 1 && matches!(kind, FlowKind::Hears)) {
        format!("{base} ({count})")
    } else {
        base
    }
}

fn extract_flows(flows: &crate::bots::connections::Flows) -> (Vec<GraphFlow>, HashMap<String, String>) {
    let mut dedup: BTreeMap<(FlowEnd, FlowEnd, FlowKind), u64> = BTreeMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    for bot in flows.bots() {
        names
            .entry(bot.bot.0.clone())
            .or_insert_with(|| flows.chat_name(&bot.bot).to_owned());
        for flow in &bot.flows {
            for end in [&flow.from, &flow.to] {
                if let Endpoint::Chat(chat) = end {
                    names
                        .entry(chat.0.clone())
                        .or_insert_with(|| flows.chat_name(chat).to_owned());
                }
            }
            let from = flow_end(&flow.from);
            let to = flow_end(&flow.to);
            if from == to {
                continue;
            }
            dedup
                .entry((from, to, flow.kind.clone()))
                .and_modify(|count| *count = (*count).max(flow.count.0))
                .or_insert(flow.count.0);
        }
    }
    let items = dedup
        .into_iter()
        .map(|((from, to, kind), count)| {
            let label = flow_caption(&kind, count);
            let active = count > 0 || !matches!(kind, FlowKind::Hears);
            GraphFlow {
                from,
                to,
                label,
                count,
                active,
            }
        })
        .collect();
    (items, names)
}

/// The SVG drawing, or None when no task tree has a bot, service or active turn
/// (that `search` matches, when it is not empty). Matched chats are marked
/// `pt-match`; the rest of a searched drawing is dimmed.
#[cfg(test)]
pub(crate) fn render(state: &State, search: &str) -> Option<String> {
    Forest::of(state, search).render()
}

/// The trees and connection flows a page draws, copied out of state so the
/// drawing can be laid out and rendered after the state lock is released.
pub(crate) struct Forest {
    trees: Vec<Tree>,
    flows: Vec<GraphFlow>,
    chat_names: HashMap<String, String>,
    searching: bool,
}
impl Forest {
    #[cfg(test)]
    pub(crate) fn of(state: &State, search: &str) -> Self {
        let flows = crate::bots::connections::Flows::of(state, search);
        Self::of_with_flows(state, search, &flows)
    }
    pub(crate) fn of_with_flows(state: &State, search: &str, flows: &crate::bots::connections::Flows) -> Self {
        let (graph_flows, chat_names) = extract_flows(flows);
        Self {
            trees: forest(state, search),
            flows: graph_flows,
            chat_names,
            searching: !search.is_empty(),
        }
    }
    /// The drawing, or None without trees (see [`render`]).
    pub(crate) fn render(&self) -> Option<String> {
        let scene = layout_scene(&self.trees, &self.flows, &self.chat_names)?;
        Some(render_scene(&scene, self.searching))
    }
}

pub(crate) struct PlacedNode {
    kind: Kind,
    title: String,
    detail: String,
    href: Option<String>,
    active: bool,
    matched: bool,
    pub(crate) rect: Rect,
}

pub(crate) struct PlacedFlow {
    #[cfg(test)]
    pub(crate) from: usize,
    #[cfg(test)]
    pub(crate) to: usize,
    pub(crate) label: String,
    pub(crate) count: u64,
    pub(crate) active: bool,
    pub(crate) routed: RoutedEdge,
}

pub(crate) struct Scene {
    pub(crate) nodes: Vec<PlacedNode>,
    tree_edges: Vec<(Point, Point)>,
    pub(crate) flows: Vec<PlacedFlow>,
    levels: usize,
    view_box: Rect,
}

fn layout_scene(trees: &[Tree], flows: &[GraphFlow], chat_names: &HashMap<String, String>) -> Option<Scene> {
    if trees.is_empty() {
        return None;
    }
    // Trees grow up from one shared baseline at the bottom, with each generation
    // a level above it. Shared connection terminals sit in a dedicated canopy
    // tier across the top when flows are present.
    let placements = trees.iter().map(|tree| layout(&tree.children)).collect::<Vec<_>>();
    let tree_levels = placements
        .iter()
        .flatten()
        .map(|(_, depth)| depth + 1)
        .max()
        .unwrap_or(1);

    let mut nodes: Vec<PlacedNode> = Vec::new();
    let mut tree_edges: Vec<(Point, Point)> = Vec::new();
    let mut reserved_ports: Vec<ReservedPort> = Vec::new();
    let mut chat_to_node: HashMap<String, usize> = HashMap::new();
    let mut offset = 0.0_f64;

    for (tree, placed) in trees.iter().zip(&placements) {
        let base_idx = nodes.len();
        let span = placed.iter().map(|(x, _)| *x).fold(0.0, f64::max);
        let at = |index: usize| {
            let (x, depth) = placed[index];
            (
                offset + x * (WIDTH + H_GAP),
                (tree_levels - 1 - depth) as f64 * (HEIGHT + V_GAP),
            )
        };
        for (index, node) in tree.nodes.iter().enumerate() {
            let (x, y) = at(index);
            let global_idx = nodes.len();
            if let Some(chat_id) = &node.chat_id {
                chat_to_node.insert(chat_id.clone(), global_idx);
            }
            nodes.push(PlacedNode {
                kind: node.kind,
                title: node.title.clone(),
                detail: node.detail.clone(),
                href: node.href.clone(),
                active: node.active,
                matched: node.matched,
                rect: Rect::new(x, y, WIDTH, HEIGHT),
            });
        }
        for (parent, children) in tree.children.iter().enumerate() {
            let p_idx = base_idx + parent;
            let p_rect = nodes[p_idx].rect;
            if !children.is_empty() {
                reserved_ports.push((p_idx, Side::Top, 0.5));
            }
            for &child in children {
                let c_idx = base_idx + child;
                let c_rect = nodes[c_idx].rect;
                reserved_ports.push((c_idx, Side::Bottom, 0.5));
                tree_edges.push((
                    Point::new(p_rect.cx(), p_rect.y),
                    Point::new(c_rect.cx(), c_rect.bottom()),
                ));
            }
        }
        offset += (span + 1.0) * (WIDTH + H_GAP) - H_GAP + TREE_GAP;
    }

    // Collect relevant flows that connect to at least one visible tree node,
    // and promote non-tree endpoints (rooms, externals, operator, peer chats)
    // into first-class connection terminal nodes across the top tier.
    let mut endpoint_to_node: HashMap<FlowEnd, usize> = chat_to_node
        .iter()
        .map(|(chat, &idx)| (FlowEnd::Chat(chat.clone()), idx))
        .collect();

    let mut terminal_peers: BTreeMap<FlowEnd, BTreeSet<usize>> = BTreeMap::new();
    let mut relevant_flows: Vec<&GraphFlow> = Vec::new();
    for flow in flows {
        let from_tree = endpoint_to_node.get(&flow.from).copied();
        let to_tree = endpoint_to_node.get(&flow.to).copied();
        if from_tree.is_none() && to_tree.is_none() {
            continue;
        }
        relevant_flows.push(flow);
        if from_tree.is_none() {
            let entry = terminal_peers.entry(flow.from.clone()).or_default();
            if let Some(peer) = to_tree {
                entry.insert(peer);
            }
        }
        if to_tree.is_none() {
            let entry = terminal_peers.entry(flow.to.clone()).or_default();
            if let Some(peer) = from_tree {
                entry.insert(peer);
            }
        }
    }

    let has_terminals = !terminal_peers.is_empty();
    if has_terminals {
        let shift_y = HEIGHT + CONN_GAP;
        for node in &mut nodes {
            node.rect.y += shift_y;
        }
        for (a, b) in &mut tree_edges {
            a.y += shift_y;
            b.y += shift_y;
        }

        let forest_center_x = (offset - TREE_GAP).max(WIDTH) * 0.5;
        let mut ordered: Vec<(f64, FlowEnd, usize)> = terminal_peers
            .into_iter()
            .map(|(end, peers)| {
                let desired_cx = if peers.is_empty() {
                    forest_center_x
                } else {
                    let sum: f64 = peers.iter().map(|&idx| nodes[idx].rect.cx()).sum();
                    sum / peers.len() as f64
                };
                (desired_cx, end, peers.len())
            })
            .collect();
        ordered.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let stride = WIDTH + CONN_H_GAP;
        let desired_xs: Vec<f64> = ordered.iter().map(|(cx, _, _)| cx - WIDTH * 0.5).collect();
        let mut xs = desired_xs.clone();
        for i in 1..xs.len() {
            xs[i] = xs[i].max(xs[i - 1] + stride);
        }
        // Recenter the packed row toward the mean desired X while preserving spacing.
        if !xs.is_empty() {
            let desired_mean = desired_xs.iter().sum::<f64>() / desired_xs.len() as f64;
            let actual_mean = xs.iter().sum::<f64>() / xs.len() as f64;
            let delta = desired_mean - actual_mean;
            for x in &mut xs {
                *x += delta;
            }
        }

        for ((_, end, peer_count), x) in ordered.into_iter().zip(xs) {
            let (kind, title, detail, href) = terminal_meta(&end, peer_count, chat_names);
            let idx = nodes.len();
            endpoint_to_node.insert(end, idx);
            nodes.push(PlacedNode {
                kind,
                title,
                detail,
                href,
                active: false,
                matched: false,
                rect: Rect::new(x, 0.0, WIDTH, HEIGHT),
            });
        }
    }

    let rects: Vec<Rect> = nodes.iter().map(|n| n.rect).collect();
    let mut flow_specs: Vec<EdgeSpec> = Vec::new();
    let mut flow_meta: Vec<&GraphFlow> = Vec::new();
    for flow in relevant_flows {
        let (Some(&from), Some(&to)) = (endpoint_to_node.get(&flow.from), endpoint_to_node.get(&flow.to)) else {
            continue;
        };
        if from == to {
            continue;
        }
        let label_width = flow.label.chars().count() as f64 * 6.2 + 12.0;
        flow_specs.push(EdgeSpec {
            from,
            to,
            from_side: None,
            to_side: None,
            label_width,
        });
        flow_meta.push(flow);
    }

    let routed = route_edges(&rects, &flow_specs, LayoutBias::Vertical, &reserved_ports);
    let mut placed_flows = Vec::with_capacity(routed.len());
    for ((spec, meta), route) in flow_specs.into_iter().zip(flow_meta).zip(routed) {
        #[cfg(not(test))]
        let _ = spec;
        placed_flows.push(PlacedFlow {
            #[cfg(test)]
            from: spec.from,
            #[cfg(test)]
            to: spec.to,
            label: meta.label.clone(),
            count: meta.count,
            active: meta.active,
            routed: route,
        });
    }

    let mut min_x = nodes.iter().map(|n| n.rect.x).fold(f64::INFINITY, f64::min);
    let mut min_y = nodes.iter().map(|n| n.rect.y).fold(f64::INFINITY, f64::min);
    let mut max_x = nodes.iter().map(|n| n.rect.right()).fold(f64::NEG_INFINITY, f64::max);
    let mut max_y = nodes.iter().map(|n| n.rect.bottom()).fold(f64::NEG_INFINITY, f64::max);

    for flow in &placed_flows {
        for p in &flow.routed.points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let half_w = flow.label.chars().count() as f64 * 3.1 + 8.0;
        min_x = min_x.min(flow.routed.label.x - half_w);
        max_x = max_x.max(flow.routed.label.x + half_w);
        min_y = min_y.min(flow.routed.label.y - 12.0);
        max_y = max_y.max(flow.routed.label.y + 6.0);
    }

    let view_box = Rect::new(
        min_x - PAD_X,
        min_y - PAD_Y,
        (max_x - min_x) + 2.0 * PAD_X,
        (max_y - min_y) + 2.0 * PAD_Y,
    );
    let levels = tree_levels + usize::from(has_terminals);

    Some(Scene {
        nodes,
        tree_edges,
        flows: placed_flows,
        levels,
        view_box,
    })
}

fn terminal_meta(
    end: &FlowEnd,
    peer_count: usize,
    chat_names: &HashMap<String, String>,
) -> (Kind, String, String, Option<String>) {
    let bots_word = if peer_count == 1 { "bot" } else { "bots" };
    match end {
        FlowEnd::Room(room) => (
            Kind::Room,
            format!("#{room}"),
            format!("room · {peer_count} {bots_word}"),
            Some(format!("/?view=rooms&channel={room}")),
        ),
        FlowEnd::External(host) => (
            Kind::External,
            host.clone(),
            format!("external · {peer_count} {bots_word}"),
            None,
        ),
        FlowEnd::Operator => (
            Kind::Operator,
            "Operator machine".into(),
            format!("port · {peer_count} {bots_word}"),
            None,
        ),
        FlowEnd::Chat(chat) => (
            Kind::Peer,
            chat_names.get(chat).cloned().unwrap_or_else(|| chat.clone()),
            "chat · connection".into(),
            crate::chat::valid_id(chat).then(|| format!("/dm/{chat}")),
        ),
    }
}

fn render_scene(scene: &Scene, searching: bool) -> String {
    let mut body = String::new();
    if !scene.flows.is_empty() {
        body.push_str("<defs><marker id='pt-arrow' viewBox='0 0 10 10' refX='8.5' refY='5' markerWidth='6' markerHeight='6' orient='auto-start-reverse'><path d='M 0 1 L 10 5 L 0 9 z' fill='currentColor'/></marker></defs>");
    }
    for &(from, to) in &scene.tree_edges {
        let middle = (from.y + to.y) * 0.5;
        body.push_str(&format!(
            "<path class='pt-edge' d='M{:.1} {:.1}C{:.1} {middle:.1} {:.1} {middle:.1} {:.1} {:.1}'/>",
            from.x, from.y, from.x, to.x, to.x, to.y
        ));
    }
    if !scene.flows.is_empty() {
        body.push_str("<g class='pt-flows'>");
        for flow in &scene.flows {
            let class = if flow.active { "pt-flow" } else { "pt-flow pt-flow-idle" };
            let stroke_w = if flow.count >= 5 { "2.0" } else { "1.5" };
            body.push_str(&format!(
                "<g class='{class}'><path d='{}' stroke-width='{stroke_w}' marker-end='url(#pt-arrow)'/></g>",
                flow.routed.svg_path
            ));
        }
        body.push_str("</g>");
    }
    for node in &scene.nodes {
        let class = match node.kind {
            Kind::Steering => "pt-steering",
            Kind::Bot => "pt-bot",
            Kind::Agent => "pt-agent",
            Kind::Service => "pt-service",
            Kind::Process => "pt-process",
            Kind::Room => "pt-conn pt-room",
            Kind::External => "pt-conn pt-external",
            Kind::Operator => "pt-conn pt-operator",
            Kind::Peer => "pt-conn pt-peer",
        };
        let rx = match node.kind {
            Kind::Room | Kind::External | Kind::Operator => "8",
            _ => "3",
        };
        let full = format!("{} — {}", node.title, node.detail);
        let mut group = format!(
            "<g class='pt-node {class}{}' transform='translate({:.1} {:.1})'><title>{}</title><rect width='{WIDTH}' height='{HEIGHT}' rx='{rx}'/><text class='pt-title' x='{PAD}' y='24'>{}</text><text class='pt-detail' x='{PAD}' y='44'>{}</text>{}</g>",
            if node.matched { " pt-match" } else { "" },
            node.rect.x,
            node.rect.y,
            crate::escape(&full),
            crate::escape(&clip(&node.title, fits(WIDTH - PAD - LIVE_DOT, 12.0))),
            crate::escape(&clip(&node.detail, fits(WIDTH - 2.0 * PAD, 10.0))),
            if node.active {
                format!("<circle class='pt-live' cx='{}' cy='14' r='3'/>", WIDTH - PAD)
            } else {
                String::new()
            },
        );
        if let Some(href) = &node.href {
            group = format!("<a href='{}'>{group}</a>", crate::escape(href));
        }
        body.push_str(&group);
    }
    if !scene.flows.is_empty() {
        body.push_str("<g class='pt-flow-labels'>");
        for flow in &scene.flows {
            body.push_str(&format!(
                "<text class='pt-flow-label' x='{:.1}' y='{:.1}' text-anchor='middle'>{}</text>",
                flow.routed.label.x,
                flow.routed.label.y,
                crate::escape(&flow.label),
            ));
        }
        body.push_str("</g>");
    }
    format!(
        "<div class='process-tree' id='process-tree' role='region' aria-label='Bots and connections graph' tabindex='0' data-canvas='center' data-levels='{}'><svg{} preserveAspectRatio='xMidYMid meet' role='img' aria-label='Bots graph: steering chats, agents, bots, services, processes and connections' viewBox='{:.0} {:.0} {:.0} {:.0}'>{body}</svg></div>",
        scene.levels.min(6),
        if searching { " class='searching'" } else { "" },
        scene.view_box.x,
        scene.view_box.y,
        scene.view_box.w,
        scene.view_box.h,
    )
}

#[cfg(test)]
mod tests;
