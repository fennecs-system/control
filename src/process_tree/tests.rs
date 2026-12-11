use super::*;
use crate::runtime::RunStatus;

fn tree(edges: &[(usize, usize)], n: usize) -> Vec<Vec<usize>> {
    let mut children = vec![Vec::new(); n];
    for &(parent, child) in edges {
        children[parent].push(child);
    }
    children
}
/// Tidy-drawing properties: parents centred, sibling order kept, and nodes on
/// a level at least one unit apart in left-to-right preorder.
fn assert_tidy(children: &[Vec<usize>]) {
    let placed = layout(children);
    let mut levels: Vec<Vec<f64>> = Vec::new();
    let mut stack = vec![0];
    let mut order = Vec::new();
    while let Some(v) = stack.pop() {
        order.push(v);
        stack.extend(children[v].iter().rev());
    }
    for &v in &order {
        let (x, depth) = placed[v];
        if levels.len() <= depth {
            levels.resize(depth + 1, Vec::new());
        }
        levels[depth].push(x);
        if let (Some(&first), Some(&last)) = (children[v].first(), children[v].last()) {
            assert!(
                (x - (placed[first].0 + placed[last].0) / 2.0).abs() < 1e-9,
                "node {v} centred over its children"
            );
        }
    }
    for level in levels {
        for pair in level.windows(2) {
            assert!(pair[1] - pair[0] >= 1.0 - 1e-9, "separation on a level: {pair:?}");
        }
    }
    assert!(
        placed.iter().any(|(x, _)| x.abs() < 1e-9),
        "normalised to start at zero"
    );
}

#[test]
fn layout_centres_parents_and_spaces_levels() {
    assert_eq!(layout(&[Vec::new()]), vec![(0.0, 0)]);
    let fan = tree(&[(0, 1), (0, 2), (0, 3)], 4);
    assert_eq!(layout(&fan), vec![(1.0, 0), (0.0, 1), (1.0, 1), (2.0, 1)]);
    assert_tidy(&fan);
}

#[test]
fn small_middle_subtrees_are_spread_evenly_between_wide_neighbours() {
    // Walker's improvement over Reingold–Tilford: the leaf between two wide
    // subtrees is centred in the gap rather than packed to the left.
    let children = tree(
        &[(0, 1), (0, 2), (0, 3), (1, 4), (1, 5), (1, 6), (3, 7), (3, 8), (3, 9)],
        10,
    );
    let placed = layout(&children);
    assert_tidy(&children);
    let (a, b, c) = (placed[1].0, placed[2].0, placed[3].0);
    assert!((b - a - (c - b)).abs() < 1e-9, "middle leaf centred: {a} {b} {c}");
}

#[test]
fn identical_subtrees_are_drawn_identically_and_deep_contours_do_not_collide() {
    // Two copies of the same shape under one root, then a deep left subtree
    // whose lowest level must clear a shallow right neighbour's descendants.
    let children = tree(&[(0, 1), (0, 2), (1, 3), (1, 4), (2, 5), (2, 6), (3, 7), (5, 8)], 9);
    let placed = layout(&children);
    assert_tidy(&children);
    let shape = |root: usize, kids: [usize; 3]| kids.map(|k| placed[k].0 - placed[root].0);
    assert_eq!(shape(1, [3, 4, 7]), shape(2, [5, 6, 8]));

    let deep = tree(
        &[
            (0, 1),
            (0, 2),
            (0, 3),
            (1, 4),
            (4, 5),
            (5, 6),
            (5, 7),
            (5, 8),
            (3, 9),
            (9, 10),
            (10, 11),
            (10, 12),
        ],
        13,
    );
    assert_tidy(&deep);
}

#[test]
fn many_generated_trees_stay_tidy() {
    let mut seed = 0x2545_f491_u64;
    for size in 2..120 {
        let mut children = vec![Vec::new(); size];
        for child in 1..size {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let parent = (seed >> 33) as usize % child;
            children[parent].push(child);
        }
        assert_tidy(&children);
    }
}

#[test]
fn the_tree_shows_bots_services_and_processes_of_active_task_trees() {
    let mut state = State::default();
    assert!(render(&state, "").is_none());
    let lead = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &lead, "Run a <civilisation>", "test").unwrap();
    state.chats[0].name = Some("Run a <civilisation>".into());
    let worker = crate::chat::create(&mut state);
    state
        .chats
        .iter_mut()
        .find(|chat| chat.id == worker)
        .unwrap()
        .parent_chat = Some(lead.clone());
    let html = render(&state, "").unwrap();
    assert!(html.contains("<svg") && html.contains("pt-steering") && html.contains("pt-agent"));
    assert!(html.contains("Run a &lt;civilisation&gt;") && !html.contains("<civilisation>"));
    assert!(html.contains(&format!("href='/dm/{worker}'")));
    // A canvas the client pans and zooms: the viewBox is the drawing's bounds
    // (a parent over one child, plus generous outer padding) and nothing fixes its size.
    assert!(html.contains("<div class='process-tree' id='process-tree' role='region' aria-label='Bots and connections graph' tabindex='0' data-canvas='center' data-levels='2'><svg"));
    let svg = &html[html.find("<svg").unwrap()..];
    let svg = &svg[..svg.find('>').unwrap()];
    assert!(
        svg.contains(&format!(
            "viewBox='{:.0} {:.0} {:.0} {:.0}'",
            -PAD_X,
            -PAD_Y,
            WIDTH + 2.0 * PAD_X,
            2.0 * HEIGHT + V_GAP + 2.0 * PAD_Y
        )),
        "{svg}"
    );
    assert!(
        !svg.contains("width=") && !svg.contains("height="),
        "the canvas, not the drawing, sets the size"
    );
    assert!(
        svg.contains("preserveAspectRatio='xMidYMid meet'"),
        "without the client the graph stays centred in its generous vertical canvas"
    );
    assert!(
        !html.contains("canvas-controls") && !html.contains("data-zoom"),
        "the zoom buttons live in the page toolbar's slot"
    );
    assert!(
        ZOOM_SLOT.contains("data-canvas-controls='process-tree'") && ZOOM_SLOT.ends_with(" hidden></div>"),
        "an empty slot naming this canvas, hidden until the client fills it"
    );
    // Trees grow up: the lead stands at the bottom, its agent a level above,
    // and the edge runs from the lead's top to the agent's bottom.
    let low = 1.0 * (HEIGHT + V_GAP);
    assert!(
        html.contains(&format!("pt-steering' transform='translate(0.0 {low:.1})'")),
        "{html}"
    );
    assert!(html.contains("pt-agent' transform='translate(0.0 0.0)'"), "{html}");
    let middle = (low + HEIGHT) / 2.0;
    assert!(
        html.contains(&format!(
            "d='M{x:.1} {low:.1}C{x:.1} {middle:.1} {x:.1} {middle:.1} {x:.1} {HEIGHT:.1}'",
            x = WIDTH / 2.0
        )),
        "{html}"
    );
    // A shallower tree beside it stands on the same baseline.
    let other = crate::chat::create(&mut state);
    state
        .runtime
        .enqueue("Work".into(), crate::runtime::RunKind::Chat, "test");
    let run = state.runtime.runs.last_mut().unwrap();
    run.chat_id = Some(other);
    run.status = RunStatus::Running;
    let both = render(&state, "").unwrap();
    assert_eq!(
        both.matches(&format!(" {low:.1})'")).count(),
        2,
        "both roots on the bottom level: {both}"
    );
    state
        .runtime
        .runs
        .iter_mut()
        .for_each(|run| run.status = RunStatus::Completed);
    assert!(
        render(&state, "").is_none(),
        "trees without bots, services or active turns are omitted"
    );
}
#[test]
fn nodes_show_callsigns_and_renames() {
    let mut state = State::default();
    let lead = crate::chat::create(&mut state);
    let worker = crate::chat::create(&mut state);
    state.chats[1].parent_chat = Some(lead.clone());
    state.chats[1].name = Some("player1".into());
    state
        .runtime
        .enqueue("Work".into(), crate::runtime::RunKind::Chat, "test");
    state.runtime.runs[0].chat_id = Some(worker.clone());
    state.runtime.runs[0].status = RunStatus::Running;
    let svg = render(&state, "").unwrap();
    let lead_name = crate::callsigns::name(&state.chats, &lead).unwrap().into_owned();
    assert!(svg.contains(&format!(">{lead_name}</text>")), "{svg}");
    assert!(svg.contains(">player1</text>"), "{svg}");
}

fn assert_scene_flows_never_cross_nodes(scene: &Scene) {
    use control_web::routing::{segment_enters_rect_interior, segment_intersects_rect};
    assert!(
        !scene.flows.is_empty(),
        "expected at least one routed connection flow in scene"
    );
    for flow in &scene.flows {
        let pts = &flow.routed.points;
        assert!(pts.len() >= 2, "flow '{}' must have at least 2 points", flow.label);
        for (seg_idx, win) in pts.windows(2).enumerate() {
            let (a, b) = (win[0], win[1]);
            assert!(
                (a.x - b.x).abs() <= 1e-4 || (a.y - b.y).abs() <= 1e-4,
                "flow '{}' segment {seg_idx} ({a:?} -> {b:?}) must be orthogonal",
                flow.label
            );
            for (node_idx, node) in scene.nodes.iter().enumerate() {
                if node_idx == flow.from || node_idx == flow.to {
                    assert!(
                        !segment_enters_rect_interior(a, b, node.rect),
                        "flow '{}' segment {seg_idx} ({a:?} -> {b:?}) enters endpoint node {node_idx} '{}' {:?}",
                        flow.label,
                        node.title,
                        node.rect
                    );
                    let is_first = seg_idx == 0;
                    let is_last = seg_idx + 2 == pts.len();
                    if !is_first && !is_last {
                        assert!(
                            !segment_intersects_rect(a, b, node.rect, 0.0),
                            "flow '{}' interior segment {seg_idx} ({a:?} -> {b:?}) intersects endpoint node {node_idx} '{}' {:?}",
                            flow.label,
                            node.title,
                            node.rect
                        );
                    }
                } else {
                    assert!(
                        !segment_intersects_rect(a, b, node.rect, 0.0),
                        "flow '{}' segment {seg_idx} ({a:?} -> {b:?}) intersects non-endpoint node {node_idx} '{}' {:?}",
                        flow.label,
                        node.title,
                        node.rect
                    );
                }
            }
        }
    }
}

#[test]
fn connections_appear_in_the_bots_graph_with_obstacle_avoiding_arrows() {
    let mut state = State::default();
    let lead = crate::chat::create(&mut state);
    state.chats[0].name = Some("Lead".into());

    let mut bots = Vec::new();
    for (idx, name) in ["Alpha", "Beta", "Gamma", "Delta"].iter().enumerate() {
        let id = crate::chat::create(&mut state);
        let chat = state.chats.last_mut().unwrap();
        chat.name = Some((*name).into());
        chat.parent_chat = Some(lead.clone());
        state
            .runtime
            .enqueue(format!("Turn {idx}"), crate::runtime::RunKind::Chat, "test");
        let run = state.runtime.runs.last_mut().unwrap();
        run.chat_id = Some(id.clone());
        run.status = RunStatus::Completed;
        let run_id = run.id().as_str().to_owned();
        crate::bots::command(&mut state, &id, "on every 10").unwrap();
        bots.push((id, run_id));
    }

    // Multiple bots share room #general, Alpha posts and Beta/Gamma/Delta hear,
    // Alpha messages Delta (skipping Beta & Gamma in the middle!), and Gamma has a web grant.
    for (bot_id, _) in &bots[1..] {
        crate::bots::link_room(&mut state, bot_id, "general").unwrap();
    }
    state.collective.posts.push(
        crate::rooms::Post {
            room: "general".into(),
            text: "Status update".into(),
            chat: Some(bots[0].0.clone()),
            run: Some(bots[0].1.clone()),
            key: "post-status".into(),
            delivery: crate::rooms::Delivery::Record,
        }
        .into(),
    );
    state.agent_messages.push(crate::application::messages::Sent {
        key: "msg-skip".into(),
        origin: bots[0].1.clone(),
        chat: bots[3].0.clone(),
        run: bots[3].1.clone(),
        services: Vec::new(),
        peer_cursor: None,
        note: false,
        urgent: false,
        digest: false,
        at_ms: 0,
        recipient_waiting_on: None,
        recipient_idle: false,
    });
    crate::web_access::grant_origin(
        &mut state,
        &bots[2].0,
        "https://api.example.com".to_owned().try_into().unwrap(),
        1_700_000_000,
        crate::web_access::Lease::DEFAULT,
    )
    .unwrap();

    let forest = Forest::of(&state, "");
    let scene = layout_scene(&forest.trees, &forest.flows, &forest.chat_names).expect("scene");
    // Shared room #general and external host api.example.com are promoted into first-class graph nodes.
    assert!(
        scene
            .nodes
            .iter()
            .any(|n| n.kind == Kind::Room && n.title == "#general"),
        "expected #general connection node in graph"
    );
    assert!(
        scene
            .nodes
            .iter()
            .any(|n| n.kind == Kind::External && n.title == "api.example.com"),
        "expected api.example.com external node in graph"
    );
    // All 4 bots + lead + 2 connection nodes = 7 nodes, with 6 directed flows
    // (Alpha->#general, #general->Beta/Gamma/Delta, Alpha->Delta, Gamma->api.example.com).
    assert_eq!(scene.nodes.len(), 7);
    assert_eq!(scene.flows.len(), 6);
    assert_scene_flows_never_cross_nodes(&scene);

    let html = render_scene(&scene, false);
    assert!(html.contains("pt-room") && html.contains("#general"), "{html}");
    assert!(
        html.contains("pt-external") && html.contains("api.example.com"),
        "{html}"
    );
    assert!(html.contains("marker-end='url(#pt-arrow)'"), "{html}");
    assert!(html.contains("href='/?view=rooms&amp;channel=general'"), "{html}");
    assert!(!html.contains("cyan") && !html.contains("8cdacb"), "{html}");
}
