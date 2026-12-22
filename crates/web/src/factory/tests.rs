use super::*;
use crate::routing::{segment_enters_rect_interior, segment_intersects_rect};

fn machine(id: &str, name: &str, room: Option<&str>) -> Machine {
    Machine {
        id: id.into(),
        name: name.into(),
        kind: "bot".into(),
        status: "running".into(),
        priority: Priority::Normal,
        surface_threshold: 0,
        pending_events: 0,
        room: room.map(str::to_owned),
        tokens: 1200,
        turns: 2,
        budget_used: 1,
        budget_cap: 10,
        active_run: true,
        stalled: false,
    }
}

#[test]
fn factory_belts_never_cross_over_any_non_endpoint_node() {
    let graph = Graph {
        power: Power {
            slots_in_use: 3,
            slots_capacity: 4,
            queued_runs: 0,
            satisfaction_pct: 100,
            local_endpoints: 0,
            cooling_accounts: 0,
        },
        machines: vec![
            machine("c-a", "Alpha", Some("general")),
            machine("c-b", "Beta", Some("general")),
            machine("c-c", "Gamma", Some("alerts")),
        ],
        belts: vec![
            Belt {
                from: "room:general".into(),
                from_label: "#general".into(),
                from_kind: "room".into(),
                to: "chat:c-a".into(),
                to_label: "Alpha".into(),
                to_kind: "chat".into(),
                kind: "hears".into(),
                count: 2,
                backpressure: 0,
            },
            Belt {
                from: "chat:c-a".into(),
                from_label: "Alpha".into(),
                from_kind: "chat".into(),
                to: "chat:c-c".into(),
                to_label: "Gamma".into(),
                to_kind: "chat".into(),
                kind: "message".into(),
                count: 4,
                backpressure: 0,
            },
            Belt {
                from: "chat:c-c".into(),
                from_label: "Gamma".into(),
                from_kind: "chat".into(),
                to: "external:api.example.com".into(),
                to_label: "api.example.com".into(),
                to_kind: "external".into(),
                kind: "web".into(),
                count: 1,
                backpressure: 0,
            },
            Belt {
                from: "chat:c-b".into(),
                from_label: "Beta".into(),
                from_kind: "chat".into(),
                to: "room:alerts".into(),
                to_label: "#alerts".into(),
                to_kind: "room".into(),
                kind: "post".into(),
                count: 3,
                backpressure: 0,
            },
        ],
        signals: Vec::new(),
        services: Vec::new(),
    };

    let layout = layout_factory(&graph);
    let rects: Vec<Rect> = layout
        .nodes
        .iter()
        .map(|n| Rect::new(n.x, n.y, NODE_W, NODE_H))
        .collect();
    assert_eq!(layout.belts.len(), 4);

    for placed in &layout.belts {
        let pts = &placed.route.points;
        assert!(pts.len() >= 2);
        for (seg_idx, win) in pts.windows(2).enumerate() {
            let (a, b) = (win[0], win[1]);
            for (node_idx, &rect) in rects.iter().enumerate() {
                if node_idx == placed.from || node_idx == placed.to {
                    assert!(
                        !segment_enters_rect_interior(a, b, rect),
                        "belt {} segment {seg_idx} enters endpoint {node_idx}",
                        placed.caption
                    );
                } else {
                    assert!(
                        !segment_intersects_rect(a, b, rect, 0.0),
                        "belt {} segment {seg_idx} ({a:?} -> {b:?}) intersects obstacle {node_idx} {rect:?}",
                        placed.caption
                    );
                }
            }
        }
    }
}

#[test]
fn factory_power_bar_links_blueprint_and_graph_and_hides_zero_cooling() {
    let mut graph = Graph {
        power: Power {
            slots_in_use: 1,
            slots_capacity: 4,
            queued_runs: 0,
            satisfaction_pct: 100,
            local_endpoints: 1,
            cooling_accounts: 0,
        },
        machines: vec![machine("c-a", "Alpha", None)],
        belts: Vec::new(),
        signals: Vec::new(),
        services: Vec::new(),
    };
    let quiet = render_page(&graph, "");
    assert!(quiet.contains("<a href='/bots/factory.json'>factory.json</a>"));
    assert!(quiet.contains("<a href='/bots/factory/graph.json'>graph.json</a>"));
    assert!(!quiet.contains("Cooling"));
    assert!(!quiet.contains("Rate-limited"));

    graph.power.cooling_accounts = 2;
    let limited = render_page(&graph, "");
    assert!(limited.contains("<a href='/?view=models'>Rate-limited <strong>2</strong></a>"));
}

#[test]
fn factory_lists_live_services_with_the_services_page_stop_and_hides_the_section_when_none_run() {
    let mut graph = Graph {
        power: Power {
            slots_in_use: 0,
            slots_capacity: 4,
            queued_runs: 0,
            satisfaction_pct: 100,
            local_endpoints: 0,
            cooling_accounts: 0,
        },
        machines: vec![machine("c-a", "Alpha", None)],
        belts: Vec::new(),
        signals: Vec::new(),
        services: Vec::new(),
    };
    assert!(!render_page(&graph, "").contains("factory-services"));

    graph.services.push(Service {
        id: "svc-1".into(),
        label: "<b>game</b> --port 25565".into(),
        chat: "c-a".into(),
        owner: "Alpha".into(),
        phase: "running",
    });
    let page = render_page(&graph, "");
    assert!(
        page.contains("<code>&lt;b&gt;game&lt;/b&gt; --port 25565</code>"),
        "{page}"
    );
    assert!(page.contains(">Alpha</a>") && page.contains("<span class='muted'>running</span>"));
    assert!(
        page.contains("action='/tools/services'")
            && page.contains("name='id' value='svc-1'")
            && page.contains("name='return' value='factory'")
            && page.contains("data-confirm="),
        "stop posts to the services page's own route and asks first: {page}"
    );
    assert!(!page.contains("style="), "no inline styles");
}
