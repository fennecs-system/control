//! Factorio-style technical schematic renderer for the Factory Floor
//! (`GET /bots/factory`). Pure server-rendered SVG + Control's existing
//! Rust/WASM `data-canvas` pan/zoom/pinch controls — zero authored JS, zero
//! decorative chrome, every element backed by live `factory::Graph` data.
use super::{Belt, Graph, Machine};
use crate::escape;
use control_bot::Priority;
use std::collections::{BTreeMap, HashMap};

const NODE_W: f64 = 204.0;
const NODE_H: f64 = 68.0;
const COL_GAP: f64 = 124.0;
const ROW_GAP: f64 = 28.0;
const PAD_X: f64 = 36.0;
const PAD_Y: f64 = 32.0;

pub(crate) const ZOOM_SLOT: &str = "<div class='canvas-controls' data-canvas-controls='factory-floor' role='group' aria-label='Factory zoom' hidden></div>";

pub(crate) fn render_page(graph: &Graph, search: &str) -> String {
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
    let power_bar = format!(
        "<div class='{power_class}' role='status' aria-label='Node capacity'>\
        <span>Slots <strong>{}/{}</strong> ({}%)</span>\
        <span>Queued <strong>{}</strong></span>\
        <span>Machines <strong>{}</strong></span>\
        <span>Local models <strong>{}</strong></span>\
        <span>Cooling <strong>{}</strong></span>\
        <a href='/bots/factory.json'>JSON</a>\
        </div>",
        power.slots_in_use,
        power.slots_capacity,
        power.satisfaction_pct,
        power.queued_runs,
        graph.machines.len(),
        power.local_endpoints,
        power.cooling_accounts,
    );

    let floor = if has_floor {
        render_svg(graph)
    } else {
        "<p class='forest-empty'>No active bots or running workers on the factory floor. Start one with <code>/bot on</code> in a DM or apply a blueprint with <code>control apply blueprint.json</code>.</p>".to_owned()
    };

    let signals = render_signals(graph);

    format!(
        "<div class='section-heading'><h2>Bots</h2></div>{}{power_bar}{floor}{signals}",
        crate::navigation::bots_toolbar_tab(crate::navigation::BotsTab::Factory, &search_form, zoom),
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

pub(crate) fn render_svg(graph: &Graph) -> String {
    // Column 0: Rooms (inputs / buses)
    // Column 1: Machines (bots & active workers)
    // Column 2: External / Operator sinks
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

    let mut max_x = nodes.iter().map(|n| n.x + NODE_W).fold(320.0_f64, f64::max) + PAD_X;
    let max_y = nodes.iter().map(|n| n.y + NODE_H).fold(180.0_f64, f64::max) + PAD_Y;

    let mut edges_svg = String::new();
    for belt in &graph.belts {
        let (Some(&from_i), Some(&to_i)) = (index.get(&belt.from), index.get(&belt.to)) else {
            continue;
        };
        if from_i == to_i {
            continue;
        }
        if (nodes[from_i].x - nodes[to_i].x).abs() < 1.0 {
            max_x = max_x.max(nodes[from_i].x + NODE_W + 64.0 + PAD_X);
        }
        edges_svg.push_str(&render_belt(&nodes[from_i], &nodes[to_i], belt));
    }

    let mut nodes_svg = String::new();
    for node in &nodes {
        nodes_svg.push_str(&render_node(node));
    }

    format!(
        "<div class='graph-frame factory-floor' id='factory-floor' data-canvas='center' data-canvas-grid role='region' aria-label='Factory floor schematic' tabindex='0'>\
        <svg class='factory-svg' viewBox='0 0 {max_x:.0} {max_y:.0}' role='img' aria-label='Factory floor topology'>\
        <defs><marker id='belt-arrow' viewBox='0 0 10 10' refX='8' refY='5' markerWidth='6' markerHeight='6' orient='auto-start-reverse'><path d='M 0 1 L 10 5 L 0 9 z' fill='currentColor'/></marker></defs>\
        <g class='factory-belts'>{edges_svg}</g>\
        <g class='factory-machines'>{nodes_svg}</g>\
        </svg></div>\
        <p class='graph-hint'>{} machines · {} belts. Drag to pan; scroll or pinch to zoom; click a machine to open its DM.</p>",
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
        format!(
            "{} · {} tok · {}t",
            m.status,
            crate::history_view::compact(m.tokens),
            m.turns
        )
    } else if m.pending_events > 0 {
        format!("{} · {} pending", m.status, m.pending_events)
    } else {
        format!("{} · {}", m.kind, m.status)
    };
    Placed {
        id,
        label: m.name.clone(),
        sub,
        href: crate::chat::valid_id(&m.id).then(|| format!("/dm/{}", m.id)),
        kind: "machine",
        status: if m.stalled { "stalled".into() } else { m.status.clone() },
        priority_tag,
        budget_ratio,
        x,
        y,
    }
}

fn render_belt(from: &Placed, to: &Placed, belt: &Belt) -> String {
    let (x1, y1, x2, y2) = if (from.x - to.x).abs() < 1.0 {
        // Same column (e.g. bot -> bot): route gently on the right side.
        (
            from.x + NODE_W,
            from.y + NODE_H * 0.5,
            to.x + NODE_W,
            to.y + NODE_H * 0.5,
        )
    } else if from.x < to.x {
        (from.x + NODE_W, from.y + NODE_H * 0.5, to.x, to.y + NODE_H * 0.5)
    } else {
        (from.x, from.y + NODE_H * 0.5, to.x + NODE_W, to.y + NODE_H * 0.5)
    };
    let (path, lx, ly) = if (from.x - to.x).abs() < 1.0 {
        let bend = from.x + NODE_W + 46.0;
        (
            format!("M {x1:.1} {y1:.1} C {bend:.1} {y1:.1}, {bend:.1} {y2:.1}, {x2:.1} {y2:.1}"),
            bend - 8.0,
            (y1 + y2) * 0.5,
        )
    } else {
        let mid_x = (x1 + x2) * 0.5;
        (
            format!("M {x1:.1} {y1:.1} C {mid_x:.1} {y1:.1}, {mid_x:.1} {y2:.1}, {x2:.1} {y2:.1}"),
            mid_x,
            (y1 + y2) * 0.5 - 6.0,
        )
    };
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
    let caption = if belt.count > 0 {
        format!("{} ({})", belt.kind, belt.count)
    } else {
        belt.kind.clone()
    };
    format!(
        "<g class='{class}'><path d='{path}' fill='none' stroke-width='{stroke_w:.1}' marker-end='url(#belt-arrow)'/><text class='belt-label' x='{lx:.1}' y='{ly:.1}' text-anchor='middle'>{}</text></g>",
        escape(&caption),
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
