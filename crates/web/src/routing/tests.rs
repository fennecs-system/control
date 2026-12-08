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
