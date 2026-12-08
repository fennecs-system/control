use super::*;

fn assert_route_collision_free(nodes: &[Rect], edge: &EdgeSpec, routed: &RoutedEdge) {
    assert!(routed.points.len() >= 2, "route must have at least 2 points");
    for (seg_idx, win) in routed.points.windows(2).enumerate() {
        let (a, b) = (win[0], win[1]);
        let orthogonal = (a.x - b.x).abs() <= 1e-4 || (a.y - b.y).abs() <= 1e-4;
        assert!(
            orthogonal,
            "segment {seg_idx} ({a:?} -> {b:?}) must be strictly orthogonal"
        );
        for (node_idx, &rect) in nodes.iter().enumerate() {
            if node_idx == edge.from || node_idx == edge.to {
                assert!(
                    !segment_enters_rect_interior(a, b, rect),
                    "segment {seg_idx} ({a:?} -> {b:?}) enters endpoint node {node_idx} {rect:?}"
                );
                let is_first = seg_idx == 0;
                let is_last = seg_idx + 2 == routed.points.len();
                if !is_first && !is_last {
                    assert!(
                        !segment_intersects_rect(a, b, rect, 0.0),
                        "interior segment {seg_idx} ({a:?} -> {b:?}) intersects endpoint node {node_idx} {rect:?}"
                    );
                }
            } else {
                assert!(
                    !segment_intersects_rect(a, b, rect, 0.0),
                    "segment {seg_idx} ({a:?} -> {b:?}) intersects non-endpoint obstacle node {node_idx} {rect:?}"
                );
            }
        }
    }
    assert!(
        routed.svg_path.starts_with('M') && routed.svg_path.contains(" L"),
        "expected orthogonal SVG path, got {}",
        routed.svg_path
    );
}

#[test]
fn routes_around_intermediate_node_on_same_row() {
    let nodes = [
        Rect::new(0.0, 140.0, 172.0, 60.0),
        Rect::new(196.0, 140.0, 172.0, 60.0),
        Rect::new(392.0, 140.0, 172.0, 60.0),
    ];
    let edges = [EdgeSpec {
        from: 0,
        to: 2,
        from_side: None,
        to_side: None,
        label_width: 40.0,
    }];
    let routed = route_edges(&nodes, &edges, LayoutBias::Vertical, &[]);
    assert_eq!(routed.len(), 1);
    assert_route_collision_free(&nodes, &edges[0], &routed[0]);
    assert!(
        routed[0].points.len() >= 4,
        "must arch around middle node: {:?}",
        routed[0].points
    );
}

#[test]
fn multiple_bots_connecting_to_shared_room_and_each_other_avoid_every_node() {
    // Top tier: shared room (#general) and external host (api.github.com).
    // Middle tier: 4 sibling bots.
    // Bottom tier: 1 steering root.
    let nodes = [
        Rect::new(220.0, 0.0, 172.0, 60.0),   // 0: #general
        Rect::new(520.0, 0.0, 172.0, 60.0),   // 1: api.github.com
        Rect::new(0.0, 156.0, 172.0, 60.0),   // 2: bot A
        Rect::new(196.0, 156.0, 172.0, 60.0), // 3: bot B
        Rect::new(392.0, 156.0, 172.0, 60.0), // 4: bot C
        Rect::new(588.0, 156.0, 172.0, 60.0), // 5: bot D
        Rect::new(294.0, 300.0, 172.0, 60.0), // 6: steering root
    ];
    let edges = [
        EdgeSpec {
            from: 2,
            to: 0,
            from_side: None,
            to_side: None,
            label_width: 44.0,
        }, // A -> #general
        EdgeSpec {
            from: 0,
            to: 3,
            from_side: None,
            to_side: None,
            label_width: 40.0,
        }, // #general -> B
        EdgeSpec {
            from: 0,
            to: 4,
            from_side: None,
            to_side: None,
            label_width: 40.0,
        }, // #general -> C
        EdgeSpec {
            from: 5,
            to: 0,
            from_side: None,
            to_side: None,
            label_width: 44.0,
        }, // D -> #general
        EdgeSpec {
            from: 2,
            to: 1,
            from_side: None,
            to_side: None,
            label_width: 36.0,
        }, // A -> api.github.com (crosses across B & C horizontally)
        EdgeSpec {
            from: 2,
            to: 5,
            from_side: None,
            to_side: None,
            label_width: 44.0,
        }, // A -> D (skips B & C)
        EdgeSpec {
            from: 6,
            to: 0,
            from_side: None,
            to_side: None,
            label_width: 44.0,
        }, // root -> #general (must weave cleanly past middle bot row!)
    ];
    let reserved = [(6, Side::Top, 0.5), (3, Side::Bottom, 0.5), (4, Side::Bottom, 0.5)];
    let routed = route_edges(&nodes, &edges, LayoutBias::Vertical, &reserved);
    assert_eq!(routed.len(), edges.len());
    for (edge, route) in edges.iter().zip(&routed) {
        assert_route_collision_free(&nodes, edge, route);
    }
    // Verify parallel horizontal segments spread across distinct lanes rather than collapsing onto one Y.
    let mut horiz_ys: Vec<i32> = routed
        .iter()
        .flat_map(|r| r.points.windows(2))
        .filter(|w| (w[0].y - w[1].y).abs() <= 1e-4 && (w[0].x - w[1].x).abs() > 40.0)
        .map(|w| w[0].y.round() as i32)
        .collect();
    horiz_ys.sort_unstable();
    horiz_ys.dedup();
    assert!(
        horiz_ys.len() >= 2,
        "parallel horizontal runs should fan out across multiple gutter lanes: {horiz_ys:?}"
    );
}

#[test]
fn factory_columnar_routing_avoids_middle_column_and_same_column_nodes() {
    // Col 0: room; Col 1: 3 stacked machines; Col 2: external sink.
    let nodes = [
        Rect::new(44.0, 44.0, 204.0, 68.0),   // 0: room (col 0, row 0)
        Rect::new(396.0, 44.0, 204.0, 68.0),  // 1: machine 0 (col 1, row 0)
        Rect::new(396.0, 156.0, 204.0, 68.0), // 2: machine 1 (col 1, row 1)
        Rect::new(396.0, 268.0, 204.0, 68.0), // 3: machine 2 (col 1, row 2)
        Rect::new(748.0, 156.0, 204.0, 68.0), // 4: external (col 2, row 1)
    ];
    let edges = [
        EdgeSpec {
            from: 0,
            to: 3,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        },
        EdgeSpec {
            from: 1,
            to: 3,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        }, // same column skipping machine 1
        EdgeSpec {
            from: 0,
            to: 4,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        }, // col 0 to col 2 skipping col 1!
        EdgeSpec {
            from: 2,
            to: 4,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        },
        EdgeSpec {
            from: 3,
            to: 1,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        },
    ];
    let routed = route_edges(&nodes, &edges, LayoutBias::Horizontal, &[]);
    assert_eq!(routed.len(), edges.len());
    for (edge, route) in edges.iter().zip(&routed) {
        assert_route_collision_free(&nodes, edge, route);
    }
}

#[test]
fn reserved_center_port_is_never_occupied_when_two_targets_lie_to_its_right() {
    // Source node at bottom-left with a reserved Top center port (0.5),
    // and two target nodes strictly to its right in the top tier.
    let source = Rect::new(0.0, 180.0, 172.0, 60.0);
    let target_near_right = Rect::new(220.0, 0.0, 172.0, 60.0);
    let target_far_right = Rect::new(440.0, 0.0, 172.0, 60.0);
    let nodes = [source, target_near_right, target_far_right];
    let edges = [
        EdgeSpec {
            from: 0,
            to: 1,
            from_side: Some(Side::Top),
            to_side: Some(Side::Bottom),
            label_width: 36.0,
        },
        EdgeSpec {
            from: 0,
            to: 2,
            from_side: Some(Side::Top),
            to_side: Some(Side::Bottom),
            label_width: 36.0,
        },
    ];
    let reserved = [(0, Side::Top, 0.5)];
    let routed = route_edges(&nodes, &edges, LayoutBias::Vertical, &reserved);
    assert_eq!(routed.len(), 2);

    let reserved_x = source.x + source.w * 0.5;
    let min_gap_px = source.w * (RESERVED_MARGIN - 1e-6);
    for (edge, route) in edges.iter().zip(&routed) {
        assert_route_collision_free(&nodes, edge, route);
        let start = route.points[0];
        assert!(
            (start.x - reserved_x).abs() >= min_gap_px,
            "edge to {} started at x={} too close to reserved center port x={reserved_x}",
            edge.to,
            start.x
        );
        assert!(
            start.x > reserved_x,
            "targets to the right of center should attach right of reserved 0.5"
        );
    }
    assert!(
        routed[0].points[0].x < routed[1].points[0].x,
        "near-right target should attach left of far-right target to avoid crossings"
    );
}

#[test]
fn precomputed_base_grid_matches_bruteforce_obstacle_checks() {
    let nodes = [
        Rect::new(0.0, 0.0, 172.0, 60.0),
        Rect::new(208.0, 0.0, 172.0, 60.0),
        Rect::new(104.0, 144.0, 172.0, 60.0),
        Rect::new(416.0, 144.0, 172.0, 60.0),
    ];
    let (xs, ys) = build_gutters(&nodes);
    let grid = BaseGrid::new(&nodes, &xs, &ys, CLEARANCE);

    for (iy, &y) in ys.iter().enumerate() {
        for ix in 0..xs.len().saturating_sub(1) {
            let expected = !nodes
                .iter()
                .any(|&r| segment_intersects_rect(Point::new(xs[ix], y), Point::new(xs[ix + 1], y), r, CLEARANCE));
            assert_eq!(
                grid.h_open[grid.h_idx(iy, ix)],
                expected,
                "h_open mismatch at (ix={ix}, iy={iy})"
            );
        }
    }
    for (ix, &x) in xs.iter().enumerate() {
        for iy in 0..ys.len().saturating_sub(1) {
            let expected = !nodes
                .iter()
                .any(|&r| segment_intersects_rect(Point::new(x, ys[iy]), Point::new(x, ys[iy + 1]), r, CLEARANCE));
            assert_eq!(
                grid.v_open[grid.v_idx(ix, iy)],
                expected,
                "v_open mismatch at (ix={ix}, iy={iy})"
            );
        }
    }
}

fn synthetic_large_graph() -> (Vec<Rect>, Vec<EdgeSpec>, Vec<ReservedPort>) {
    // 40 nodes: 8 top connection terminals + 4 tiers x 8 nodes (bots/agents/roots).
    let mut nodes = Vec::with_capacity(40);
    for col in 0..8 {
        nodes.push(Rect::new(col as f64 * 208.0, 0.0, 172.0, 60.0));
    }
    for tier in 0..4 {
        let y = 156.0 + tier as f64 * 144.0;
        for col in 0..8 {
            nodes.push(Rect::new(col as f64 * 208.0, y, 172.0, 60.0));
        }
    }
    let mut reserved = Vec::new();
    for idx in 8..32 {
        reserved.push((idx, Side::Bottom, 0.5));
    }
    for idx in 16..40 {
        reserved.push((idx, Side::Top, 0.5));
    }
    // 80 edges: bot-to-room posts, room-to-bot hears, cross-tier messages, and same-row skips.
    let mut edges = Vec::with_capacity(80);
    for i in 0..32 {
        let bot = 8 + i;
        let conn = i % 8;
        let conn2 = (i * 3 + 1) % 8;
        edges.push(EdgeSpec {
            from: bot,
            to: conn,
            from_side: None,
            to_side: None,
            label_width: 44.0,
        });
        edges.push(EdgeSpec {
            from: conn2,
            to: bot,
            from_side: None,
            to_side: None,
            label_width: 48.0,
        });
    }
    for i in 0..16 {
        let from = 8 + i;
        let to = 8 + ((i + 5) % 32);
        edges.push(EdgeSpec {
            from,
            to,
            from_side: None,
            to_side: None,
            label_width: 38.0,
        });
    }
    assert_eq!(nodes.len(), 40);
    assert_eq!(edges.len(), 80);
    (nodes, edges, reserved)
}

#[test]
fn large_forty_node_eighty_edge_graph_routes_cleanly_without_collisions() {
    let (nodes, edges, reserved) = synthetic_large_graph();
    let routed = route_edges(&nodes, &edges, LayoutBias::Vertical, &reserved);
    assert_eq!(routed.len(), edges.len());
    for (edge, route) in edges.iter().zip(&routed) {
        assert_route_collision_free(&nodes, edge, route);
    }
}

#[test]
#[ignore = "explicit release timing benchmark for larger routing graphs"]
fn route_edges_large_graph_latency_benchmark() {
    let (nodes, edges, reserved) = synthetic_large_graph();
    // Warmup
    let _ = std::hint::black_box(route_edges(&nodes, &edges, LayoutBias::Vertical, &reserved));
    let rounds = 40;
    let mut micros = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let start = std::time::Instant::now();
        let out = route_edges(
            std::hint::black_box(&nodes),
            std::hint::black_box(&edges),
            LayoutBias::Vertical,
            std::hint::black_box(&reserved),
        );
        std::hint::black_box(out);
        micros.push(start.elapsed().as_micros());
    }
    micros.sort_unstable();
    let p50 = micros[rounds / 2];
    let p99 = micros[(rounds * 99) / 100];
    let min = micros[0];
    println!("route_edges(40 nodes, 80 edges): min={min}us p50={p50}us p99={p99}us (rounds={rounds})");
}
