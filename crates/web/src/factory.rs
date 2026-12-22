//! Factorio-style technical schematic data types and pure SVG/HTML renderer
//! for the Factory Floor (`GET /bots/factory`). Zero `State` dependency, zero
//! authored JS, backed strictly by typed `Graph` projections.
use crate::html::escape;
use crate::navigation::{BotsTab, bots_toolbar_tab};
use crate::routing::{EdgeSpec, LayoutBias, Rect, RoutedEdge, route_edges};
use control_bot::Priority;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Serialize)]
pub struct Power {
    pub slots_in_use: usize,
    pub slots_capacity: usize,
    pub queued_runs: usize,
    pub satisfaction_pct: u8,
    pub local_endpoints: usize,
    pub cooling_accounts: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub priority: Priority,
    pub surface_threshold: u8,
    pub pending_events: usize,
    pub room: Option<String>,
    pub tokens: u64,
    pub turns: u64,
    pub budget_used: u32,
    pub budget_cap: u32,
    pub active_run: bool,
    pub stalled: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Belt {
    pub from: String,
    pub from_label: String,
    pub from_kind: String,
    pub to: String,
    pub to_label: String,
    pub to_kind: String,
    pub kind: String,
    pub count: u64,
    pub backpressure: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Signal {
    pub severity: &'static str,
    pub kind: &'static str,
    pub target: String,
    pub message: String,
    pub href: String,
}

/// What stopping a service costs, asked before any stop form submits.
pub const STOP_SERVICE_CONFIRM: &str =
    "Stop this service? Its container and any files outside /workspace are removed. The DM's /workspace is kept.";

/// One live persistent service: what holds capacity and who started it.
#[derive(Clone, Debug, Serialize)]
pub struct Service {
    pub id: String,
    pub label: String,
    pub chat: String,
    pub owner: String,
    pub phase: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct Graph {
    pub power: Power,
    pub machines: Vec<Machine>,
    pub belts: Vec<Belt>,
    pub signals: Vec<Signal>,
    pub services: Vec<Service>,
}

const NODE_W: f64 = 204.0;
const NODE_H: f64 = 68.0;
const COL_GAP: f64 = 148.0;
const ROW_GAP: f64 = 44.0;
const PAD_X: f64 = 44.0;
const PAD_Y: f64 = 44.0;

pub const ZOOM_SLOT: &str = "<div class='canvas-controls' data-canvas-controls='factory-floor' role='group' aria-label='Factory zoom' hidden></div>";

fn compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn valid_chat_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn render_page(graph: &Graph, search: &str) -> String {
    let clear = if search.is_empty() {
        ""
    } else {
        "<a href='/bots/factory'>Clear</a>"
    };
    let search_form = format!(
        "<form class='bots-search' method='get' action='/bots/factory' role='search'><input type='search' name='q' value='{}' maxlength='100' placeholder='Filter machines by name or room' aria-label='Filter machines by name or room'><button>Filter</button>{clear}</form>",
        escape(search),
    );
    let has_floor = !graph.machines.is_empty() || !graph.belts.is_empty();
    let zoom = if has_floor { ZOOM_SLOT } else { "" };

    let power = &graph.power;
    let power_class = if power.satisfaction_pct < 100 {
        "factory-power degraded"
    } else {
        "factory-power"
    };
    let cooling = if power.cooling_accounts > 0 {
        format!(
            "<span><a href='/?view=models'>Rate-limited <strong>{}</strong></a></span>",
            power.cooling_accounts,
        )
    } else {
        String::new()
    };
    let power_bar = format!(
        "<div class='{power_class}' role='status' aria-label='Node capacity'>\
        <span>Slots <strong>{}/{}</strong> ({}%)</span>\
        <span>Queued <strong>{}</strong></span>\
        <span>Machines <strong>{}</strong></span>\
        <span>Local models <strong>{}</strong></span>\
        {cooling}\
        <span class='factory-links'><a href='/bots/factory.json'>factory.json</a><a href='/bots/factory/graph.json'>graph.json</a></span>\
        </div>",
        power.slots_in_use,
        power.slots_capacity,
        power.satisfaction_pct,
        power.queued_runs,
        graph.machines.len(),
        power.local_endpoints,
    );

    let floor = if has_floor {
        render_svg(graph)
    } else {
        "<p class='forest-empty'>No active bots or running workers on the factory floor. Start one with <code>/bot on</code> in a DM or apply a blueprint with <code>control apply factory.json</code>.</p>".to_owned()
    };

    let signals = render_signals(graph);
    let services = render_services(graph);

    format!(
        "<div class='section-heading'><h2>Bots</h2></div>{}{power_bar}{floor}{services}{signals}",
        bots_toolbar_tab(BotsTab::Factory, &search_form, zoom),
    )
}

/// Live services with the services page's stop, so an unneeded one is one click
/// from the floor it shows up on.
fn render_services(graph: &Graph) -> String {
    if graph.services.is_empty() {
        return String::new();
    }
    let items: String = graph
        .services
        .iter()
        .map(|service| {
            let owner = if valid_chat_id(&service.chat) {
                format!(
                    "<a href='{}'>{}</a>",
                    escape(&control_url_names::dm(&service.chat)),
                    escape(&service.owner)
                )
            } else {
                format!("<span>{}</span>", escape(&service.owner))
            };
            format!(
                "<li class='factory-service' data-service='{id}'><code>{}</code>{owner}<span class='muted'>{}</span><form method='post' action='/tools/services' data-confirm=\"{STOP_SERVICE_CONFIRM}\"><input type='hidden' name='id' value='{id}'><input type='hidden' name='return' value='factory'><button>Stop</button></form></li>",
                escape(&service.label),
                escape(service.phase),
                id = escape(&service.id),
            )
        })
        .collect();
    format!(
        "<section class='factory-services' aria-label='Services'><div class='factory-services-head'><h3 class='form-title'>Services</h3><a href='/tools/services'>All services ↗</a></div><ul>{items}</ul></section>"
    )
}

fn render_signals(graph: &Graph) -> String {
    if graph.signals.is_empty() {
        return String::new();
    }
    let items: String = graph
        .signals
        .iter()
        .map(|s| {
            format!(
                "<li class='factory-signal {}'><a href='{}'>{}</a></li>",
                escape(s.severity),
                escape(&s.href),
                escape(&s.message),
            )
        })
        .collect();
    format!(
        "<section class='factory-signals' aria-label='Factory signals'><h3 class='form-title'>Signals</h3><ul>{items}</ul></section>"
    )
}

struct Placed {
    id: String,
    label: String,
    sub: String,
    href: Option<String>,
    kind: &'static str,
    status: String,
    priority_tag: Option<&'static str>,
    budget_ratio: Option<f64>,
    x: f64,
    y: f64,
}

struct PlacedBelt {
    belt_idx: usize,
    #[cfg(test)]
    from: usize,
    #[cfg(test)]
    to: usize,
    caption: String,
    route: RoutedEdge,
}

struct FactoryLayout {
    nodes: Vec<Placed>,
    belts: Vec<PlacedBelt>,
    view_x: f64,
    view_y: f64,
    view_w: f64,
    view_h: f64,
}

fn layout_factory(graph: &Graph) -> FactoryLayout {
    let mut rooms: BTreeMap<String, String> = BTreeMap::new();
    let mut externals: BTreeMap<String, (String, &'static str)> = BTreeMap::new();

    for m in &graph.machines {
        if let Some(room) = &m.room {
            rooms.insert(format!("room:{room}"), format!("#{room}"));
        }
    }
    for belt in &graph.belts {
        collect_non_machine(
            &belt.from,
            &belt.from_label,
            &belt.from_kind,
            &mut rooms,
            &mut externals,
        );
        collect_non_machine(&belt.to, &belt.to_label, &belt.to_kind, &mut rooms, &mut externals);
    }

    let mut nodes: Vec<Placed> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    let col_x = |col: usize| PAD_X + col as f64 * (NODE_W + COL_GAP);
    let row_y = |row: usize| PAD_Y + row as f64 * (NODE_H + ROW_GAP);

    let has_rooms = !rooms.is_empty();
    let machine_col = usize::from(has_rooms);
    let sink_col = machine_col + 1;

    for (row, (id, label)) in rooms.into_iter().enumerate() {
        let href = Some(format!(
            "/?view=rooms&channel={}",
            id.strip_prefix("room:").unwrap_or(&id)
        ));
        index.insert(id.clone(), nodes.len());
        nodes.push(Placed {
            id,
            label,
            sub: "room bus".into(),
            href,
            kind: "room",
            status: "bus".into(),
            priority_tag: None,
            budget_ratio: None,
            x: col_x(0),
            y: row_y(row),
        });
    }

    for (row, m) in graph.machines.iter().enumerate() {
        let key = format!("chat:{}", m.id);
        index.insert(key.clone(), nodes.len());
        nodes.push(place_machine(key, m, col_x(machine_col), row_y(row)));
    }

    for (row, (id, (label, kind))) in externals.into_iter().enumerate() {
        index.insert(id.clone(), nodes.len());
        nodes.push(Placed {
            id,
            label,
            sub: kind.into(),
            href: None,
            kind,
            status: "external".into(),
            priority_tag: None,
            budget_ratio: None,
            x: col_x(sink_col),
            y: row_y(row),
        });
    }

    let rects: Vec<Rect> = nodes.iter().map(|n| Rect::new(n.x, n.y, NODE_W, NODE_H)).collect();
    let mut active_belts: Vec<(usize, &Belt, String)> = Vec::new();
    let mut specs: Vec<EdgeSpec> = Vec::new();
    for (belt_idx, belt) in graph.belts.iter().enumerate() {
        let (Some(&from_i), Some(&to_i)) = (index.get(&belt.from), index.get(&belt.to)) else {
            continue;
        };
        if from_i == to_i {
            continue;
        }
        let caption = if belt.count > 0 {
            format!("{} ({})", belt.kind, belt.count)
        } else {
            belt.kind.clone()
        };
        let label_width = caption.chars().count() as f64 * 6.4 + 12.0;
        specs.push(EdgeSpec {
            from: from_i,
            to: to_i,
            from_side: None,
            to_side: None,
            label_width,
        });
        active_belts.push((belt_idx, belt, caption));
    }

    let routed = route_edges(&rects, &specs, LayoutBias::Horizontal, &[]);
    let mut min_x = nodes.iter().map(|n| n.x).fold(0.0_f64, f64::min);
    let mut min_y = nodes.iter().map(|n| n.y).fold(0.0_f64, f64::min);
    let mut max_x = nodes.iter().map(|n| n.x + NODE_W).fold(320.0_f64, f64::max);
    let mut max_y = nodes.iter().map(|n| n.y + NODE_H).fold(240.0_f64, f64::max);

    let mut belts = Vec::with_capacity(routed.len());
    for ((belt_idx, _belt, caption), route) in active_belts.into_iter().zip(routed) {
        for p in &route.points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let half_w = caption.chars().count() as f64 * 3.2 + 8.0;
        min_x = min_x.min(route.label.x - half_w);
        max_x = max_x.max(route.label.x + half_w);
        min_y = min_y.min(route.label.y - 12.0);
        max_y = max_y.max(route.label.y + 6.0);
        #[cfg(test)]
        let spec = &specs[belts.len()];
        belts.push(PlacedBelt {
            belt_idx,
            #[cfg(test)]
            from: spec.from,
            #[cfg(test)]
            to: spec.to,
            caption,
            route,
        });
    }

    let view_x = (min_x - PAD_X).min(0.0);
    let view_y = (min_y - PAD_Y).min(0.0);
    let view_w = (max_x + PAD_X - view_x).max(360.0);
    let view_h = (max_y + PAD_Y - view_y).max(260.0);

    FactoryLayout {
        nodes,
        belts,
        view_x,
        view_y,
        view_w,
        view_h,
    }
}

pub fn render_svg(graph: &Graph) -> String {
    let layout = layout_factory(graph);

    let mut edges_svg = String::new();
    for placed in &layout.belts {
        edges_svg.push_str(&render_belt(
            &graph.belts[placed.belt_idx],
            &placed.caption,
            &placed.route,
        ));
    }

    let mut nodes_svg = String::new();
    for node in &layout.nodes {
        nodes_svg.push_str(&render_node(node));
    }

    format!(
        "<div class='graph-frame factory-floor' id='factory-floor' data-canvas='center' data-canvas-grid role='region' aria-label='Factory floor schematic' tabindex='0'>\
        <svg class='factory-svg' viewBox='{:.0} {:.0} {:.0} {:.0}' role='img' aria-label='Factory floor topology'>\
        <defs><marker id='belt-arrow' viewBox='0 0 10 10' refX='8' refY='5' markerWidth='6' markerHeight='6' orient='auto-start-reverse'><path d='M 0 1 L 10 5 L 0 9 z' fill='currentColor'/></marker></defs>\
        <g class='factory-belts'>{edges_svg}</g>\
        <g class='factory-machines'>{nodes_svg}</g>\
        </svg></div>\
        <p class='graph-hint'>{} machines · {} belts. Drag to pan; scroll or pinch to zoom; click a machine to open its DM.</p>",
        layout.view_x,
        layout.view_y,
        layout.view_w,
        layout.view_h,
        graph.machines.len(),
        graph.belts.len(),
    )
}

fn collect_non_machine(
    id: &str,
    label: &str,
    kind: &str,
    rooms: &mut BTreeMap<String, String>,
    externals: &mut BTreeMap<String, (String, &'static str)>,
) {
    match kind {
        "room" => {
            rooms.entry(id.to_owned()).or_insert_with(|| label.to_owned());
        }
        "external" => {
            externals
                .entry(id.to_owned())
                .or_insert_with(|| (label.to_owned(), "external"));
        }
        "operator" => {
            externals
                .entry(id.to_owned())
                .or_insert_with(|| (label.to_owned(), "operator"));
        }
        _ => {}
    }
}

fn place_machine(id: String, m: &Machine, x: f64, y: f64) -> Placed {
    let priority_tag = match m.priority {
        Priority::Opportunistic => Some("opp"),
        Priority::Immediate => Some("imm"),
        Priority::Normal => None,
    };
    let budget_ratio = (m.budget_cap > 0).then(|| (f64::from(m.budget_used) / f64::from(m.budget_cap)).min(1.0));
    let sub = if m.tokens > 0 {
        format!("{} · {} tok · {}t", m.status, compact_tokens(m.tokens), m.turns)
    } else if m.pending_events > 0 {
        format!("{} · {} pending", m.status, m.pending_events)
    } else {
        format!("{} · {}", m.kind, m.status)
    };
    Placed {
        id,
        label: m.name.clone(),
        sub,
        href: valid_chat_id(&m.id).then(|| format!("/dm/{}", m.id)),
        kind: "machine",
        status: if m.stalled { "stalled".into() } else { m.status.clone() },
        priority_tag,
        budget_ratio,
        x,
        y,
    }
}

fn render_belt(belt: &Belt, caption: &str, route: &RoutedEdge) -> String {
    let stroke_w = if belt.count >= 20 {
        3.0
    } else if belt.count >= 5 {
        2.2
    } else {
        1.5
    };
    let class = if belt.backpressure > 0 {
        "belt backpressure"
    } else if belt.count == 0 {
        "belt idle"
    } else {
        "belt active"
    };
    format!(
        "<g class='{class}'><path d='{}' fill='none' stroke-width='{stroke_w:.1}' marker-end='url(#belt-arrow)'/><text class='belt-label' x='{:.1}' y='{:.1}' text-anchor='middle'>{}</text></g>",
        route.svg_path,
        route.label.x,
        route.label.y,
        escape(caption),
    )
}

fn render_node(node: &Placed) -> String {
    let title = truncate(&node.label, if node.priority_tag.is_some() { 16 } else { 22 });
    let sub = truncate(&node.sub, 28);
    let x = node.x;
    let y = node.y;
    let lamp_class = format!("lamp {}", escape(&node.status));
    let priority = match node.priority_tag {
        Some(tag) => format!(
            "<text class='machine-priority' x='{:.1}' y='{:.1}' text-anchor='end'>{tag}</text>",
            x + NODE_W - 10.0,
            y + 22.0
        ),
        None => String::new(),
    };
    let meter = match node.budget_ratio {
        Some(ratio) => {
            let fill_w = (NODE_W - 20.0) * ratio;
            format!(
                "<rect class='budget-track' x='{:.1}' y='{:.1}' width='{:.1}' height='4' rx='2'/>\
                 <rect class='budget-fill' x='{:.1}' y='{:.1}' width='{fill_w:.1}' height='4' rx='2'/>",
                x + 10.0,
                y + NODE_H - 12.0,
                NODE_W - 20.0,
                x + 10.0,
                y + NODE_H - 12.0,
            )
        }
        None => String::new(),
    };
    let inner = format!(
        "<rect class='machine-box {}' x='{x:.1}' y='{y:.1}' width='{NODE_W:.1}' height='{NODE_H:.1}' rx='6'/>\
         <circle class='{lamp_class}' cx='{:.1}' cy='{:.1}' r='4.5'/>\
         <text class='machine-title' x='{:.1}' y='{:.1}'>{}</text>\
         {priority}\
         <text class='machine-sub' x='{:.1}' y='{:.1}'>{}</text>\
         {meter}",
        escape(node.kind),
        x + 16.0,
        y + 20.0,
        x + 28.0,
        y + 24.0,
        escape(&title),
        x + 16.0,
        y + 44.0,
        escape(&sub),
    );
    match &node.href {
        Some(href) => format!("<a class='machine-node' href='{}'>{inner}</a>", escape(href)),
        None => format!("<g class='machine-node' data-id='{}'>{inner}</g>", escape(&node.id)),
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let prefix: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests;
