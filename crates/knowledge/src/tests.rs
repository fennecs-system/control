use super::*;
use graph::{Node, draw, layout};
use note::{compose, links};
use search::search;

fn entry<'a>(title: &'a str, body: &'a str) -> Entry<'a> {
    Entry { title, body }
}
fn name(text: &str) -> Name {
    Name::of(text).unwrap()
}

#[test]
fn names_ignore_case_spacing_and_the_md_suffix() {
    assert_eq!(name(" Design-Philosophy.md "), name("design-philosophy"));
    assert_eq!(Name::of("  "), None);
    assert_eq!(Name::of(".md"), None);
}

#[test]
fn front_matter_gives_description_and_kind_at_any_indentation() {
    let body = "---\nname: design\ndescription: \"Small core, plugins\"\nmetadata:\n  node_type: memory\n  type: user\n---\n\nBody with [[Other]].";
    let note = Note::parse(body);
    assert_eq!(note.description, Some("Small core, plugins"));
    assert_eq!(note.kind, Some(Kind::User));
    assert!(note.front_matter);
    assert_eq!(note.content, "Body with [[Other]].");
    let plain = Note::parse("No properties\n---\n");
    assert_eq!((plain.description, plain.kind, plain.front_matter), (None, None, false));
    // An unknown type is no kind; an unterminated block is not front matter.
    assert_eq!(Note::parse("---\ntype: memory\n---\nx").kind, None);
    assert!(!Note::parse("---\ntype: user\n").front_matter);
}

#[test]
fn composed_front_matter_reads_back() {
    let body = compose(Some("One \"line\"\nonly"), Some(Kind::Feedback), "Text");
    let note = Note::parse(&body);
    assert_eq!(note.description, Some("One 'line' only"));
    assert_eq!(note.kind, Some(Kind::Feedback));
    assert_eq!(note.content, "Text");
    assert_eq!(compose(None, None, "Text"), "Text");
}

#[test]
fn links_are_typed_distinct_and_in_order() {
    let found = links("See [[B|bee]], [[a#top]], [[ b ]], [[]] and [[c.md]].");
    assert_eq!(
        found.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(),
        ["b", "a", "c"]
    );
}

#[test]
fn index_resolves_links_backlinks_and_ghosts() {
    let entries = [
        entry("A.md", "[[B]] [[Missing]]"),
        entry(
            "B.md",
            "---\ndescription: \"[[A]] in properties is not a link\"\n---\nback to [[a]]",
        ),
        entry("C.md", "[[B]] [[C]] [[missing]]"),
    ];
    let index = Index::of(&entries);
    assert_eq!(index.links(0), [Target::Entry(1), Target::Unresolved(name("missing"))]);
    assert_eq!(index.backlinks(1).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(index.backlinks(2).count(), 0, "a self link is not a backlink");
    assert_eq!(index.linking_to(&name("missing")).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(index.edges().collect::<Vec<_>>(), [(0, 1), (1, 0), (2, 1)]);
    assert_eq!(index.find(&name("c")), Some(2));
}

#[test]
fn index_preserves_first_duplicate_resolution_and_backlink_order() {
    let index = Index::of(&[
        entry(" B.md ", "[[b]]"),
        entry("b", "[[B]] [[b.md]] [[missing]]"),
        entry("", "[[b]] [[missing]]"),
        entry("A", "[[missing]] [[b]]"),
    ]);
    assert_eq!(index.links(0), [Target::Entry(0)]);
    assert_eq!(index.links(1), [Target::Entry(0), Target::Unresolved(name("missing"))]);
    assert_eq!(index.backlinks(0).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(index.backlinks(1).count(), 0);
    assert_eq!(index.backlinks(usize::MAX).count(), 0);
    assert_eq!(index.linking_to(&name("missing")).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(index.find(&name("b")), Some(0));
    assert!(Index::of(&[]).is_empty());
}

#[test]
fn search_ranks_title_over_body_and_requires_every_word() {
    let entries = [
        entry("Notes.md", "the merge workflow is described elsewhere"),
        entry(
            "Merge workflow.md",
            "---\ndescription: how PRs land\n---\nlocal checks first",
        ),
        entry("Other.md", "merge only"),
    ];
    let query = Query::parse("Merge  WORKFLOW").unwrap();
    let hits = search(&entries, &query, 10);
    assert_eq!(hits.iter().map(|h| h.index).collect::<Vec<_>>(), [1, 0]);
    assert!(hits[0].score > hits[1].score);
    assert!(hits[1].snippet.contains("merge workflow"), "{:?}", hits[1]);
    assert_eq!(search(&entries, &query, 1).len(), 1);
    assert_eq!(
        search(&entries, &Query::parse("prs").unwrap(), 10)[0].snippet,
        "how PRs land"
    );
    assert_eq!(Query::parse("  "), Err(search::QueryError::Empty));
    assert_eq!(Query::parse("a b c d e f g h i"), Err(search::QueryError::TooLong));
}

#[test]
fn snippets_stay_on_one_line_near_the_match() {
    let body = format!("{}\nneedle here\n{}", "x ".repeat(200), "y ".repeat(200));
    let entries = [entry("Long.md", &body)];
    let hit = &search(&entries, &Query::parse("needle").unwrap(), 1)[0];
    assert!(hit.snippet.starts_with('…') && hit.snippet.ends_with('…'));
    assert!(hit.snippet.contains("needle here") && !hit.snippet.contains('\n'));
}

#[test]
fn layout_is_deterministic_and_inside_the_frame() {
    let edges = [(0, 1), (1, 2), (2, 0), (3, 4)];
    let first = layout(6, &edges);
    assert_eq!(first, layout(6, &edges));
    assert!(
        first
            .iter()
            .all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y))
    );
    // Linked nodes end closer than unlinked ones on average.
    let d = |a: usize, b: usize| ((first[a].x - first[b].x).powi(2) + (first[a].y - first[b].y).powi(2)).sqrt();
    assert!(d(3, 4) < d(3, 5) && d(0, 1) < d(0, 5));
    assert_eq!(layout(1, &[]).len(), 1);
    assert!(layout(0, &[]).is_empty());
}

#[test]
fn drawing_caps_nodes_by_links_and_adds_ghosts() {
    let entries = [
        entry("Hub.md", "[[A]] [[B]] [[Ghost]]"),
        entry("A.md", "[[Hub]]"),
        entry("B.md", ""),
        entry("Alone.md", ""),
    ];
    let index = Index::of(&entries);
    let all = draw(&index, 10);
    assert_eq!(all.hidden, 0);
    assert_eq!(all.nodes.len(), 5);
    assert_eq!(all.nodes[4].0, Node::Ghost(name("ghost")));
    assert!(all.edges.contains(&(0, 4)) && all.edges.contains(&(1, 0)));
    let capped = draw(&index, 3);
    assert_eq!(capped.hidden, 1);
    assert_eq!(
        capped.nodes.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        [Node::Entry(0), Node::Entry(1), Node::Entry(2)]
    );
    assert!(capped.edges.iter().all(|&(a, b)| a < 3 && b < 3));
}

#[test]
fn markdown_reads_a_safe_subset_into_typed_blocks() {
    use markdown::{Block, Inline, blocks};
    let parsed = blocks(
        "# Title\n\nSome **bold** and `code` with [[Other|label]] and [[]].\nSame paragraph.\n\n- item\n  - nested [[b]]\n1. first\n> quoted\n\n```\n<raw> & **not bold**\n```\n---\n<script>",
    );
    assert_eq!(parsed[0], Block::Heading(1, vec![Inline::Text("Title".into())]));
    assert_eq!(
        parsed[1],
        Block::Paragraph(vec![
            Inline::Text("Some ".into()),
            Inline::Strong("bold".into()),
            Inline::Text(" and ".into()),
            Inline::Code("code".into()),
            Inline::Text(" with ".into()),
            Inline::Link(name("other"), "label".into()),
            Inline::Text(" and ".into()),
            Inline::Text("[[]]".into()),
            Inline::Text(". Same paragraph.".into()),
        ])
    );
    assert_eq!(parsed[2], Block::Item(0, vec![Inline::Text("item".into())]));
    assert_eq!(
        parsed[3],
        Block::Item(
            1,
            vec![Inline::Text("nested ".into()), Inline::Link(name("b"), "b".into())]
        )
    );
    assert_eq!(parsed[4], Block::Item(0, vec![Inline::Text("first".into())]));
    assert_eq!(parsed[5], Block::Quote(vec![Inline::Text("quoted".into())]));
    assert_eq!(parsed[6], Block::Code("<raw> & **not bold**".into()));
    assert_eq!(parsed[7], Block::Rule);
    assert_eq!(parsed[8], Block::Paragraph(vec![Inline::Text("<script>".into())]));
    assert_eq!(blocks("```\nunclosed"), [Block::Code("unclosed".into())]);
    assert!(blocks("").is_empty());
}

#[test]
fn front_matter_parses_typed_relations_in_all_yaml_forms() {
    let body = "\
---
description: \"Deployment policy v2\"
type: project
supersedes: Policy-v1.md
depends_on: [\"Auth.md\", 'Vault', [[Logging|logs]], Auth]
contradicts:
  - Legacy-Auth
  - \"[[Direct-Secrets]]\"
metadata:
  verified_by:
    - Audit-2026
  applies_to: [prod, staging, ]
---

Body mentions [[Runtime]] and [[Auth]].";

    let note = Note::parse(body);
    assert_eq!(note.description, Some("Deployment policy v2"));
    assert_eq!(note.kind, Some(Kind::Project));
    assert!(note.front_matter);
    assert_eq!(note.content, "Body mentions [[Runtime]] and [[Auth]].");

    let rels = note::relations(body);
    assert_eq!(
        rels,
        vec![
            Relation {
                kind: EdgeKind::Supersedes,
                target: name("policy-v1"),
            },
            Relation {
                kind: EdgeKind::DependsOn,
                target: name("auth"),
            },
            Relation {
                kind: EdgeKind::DependsOn,
                target: name("vault"),
            },
            Relation {
                kind: EdgeKind::DependsOn,
                target: name("logging"),
            },
            Relation {
                kind: EdgeKind::Contradicts,
                target: name("legacy-auth"),
            },
            Relation {
                kind: EdgeKind::Contradicts,
                target: name("direct-secrets"),
            },
            Relation {
                kind: EdgeKind::VerifiedBy,
                target: name("audit-2026"),
            },
            Relation {
                kind: EdgeKind::AppliesTo,
                target: name("prod"),
            },
            Relation {
                kind: EdgeKind::AppliesTo,
                target: name("staging"),
            },
        ]
    );

    // Empty lists, null/tilde values, and notes without frontmatter produce no relations.
    let empty_fm = "---\ndepends_on: []\nsupersedes: null\ncontradicts: ~\nverified_by:\napplies_to:\n---\nBody";
    assert!(note::relations(empty_fm).is_empty());
    assert!(note::relations("Plain note [[Alpha]]").is_empty());

    // EdgeKind parse/as_str round-trips all 6 variants.
    for kind in EdgeKind::ALL {
        assert_eq!(EdgeKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(EdgeKind::parse("unknown"), None);
    assert_eq!(EdgeKind::from_frontmatter_key("link"), None);
    assert_eq!(EdgeKind::from_frontmatter_key("depends_on"), Some(EdgeKind::DependsOn));
}

#[test]
fn graph_neighbors_bounded_bfs_handles_direction_depth_clamping_and_kind_filters() {
    use graph::{Edge, Graph, NeighborNode};

    // Chain: N0 -> N1 (depends_on) -> N2 (verified_by) -> N3 (applies_to) -> N4 (link)
    // Incoming to N0: N5 -> N0 (supersedes)
    let entries = [
        entry("N0.md", "---\ndepends_on: N1\n---\nAlso [[N1]]"),
        entry("N1.md", "---\nverified_by: N2\n---\n"),
        entry("N2.md", "---\napplies_to: N3\n---\n"),
        entry("N3.md", "See [[N4]]"),
        entry("N4.md", "Leaf"),
        entry("N5.md", "---\nsupersedes: N0\n---\nReplacement"),
    ];
    let g = Graph::of(&entries);

    // Depth 0 clamps to 1: includes N0 (0), N1 (1, outgoing), N5 (1, incoming).
    let d0 = g.neighbors("n0", 0, None).unwrap();
    assert_eq!(d0.root, 0);
    assert_eq!(d0.depth, 1);
    assert_eq!(
        d0.nodes,
        vec![
            NeighborNode { index: 0, distance: 0 },
            NeighborNode { index: 1, distance: 1 },
            NeighborNode { index: 5, distance: 1 },
        ]
    );
    assert_eq!(
        d0.edges,
        vec![
            Edge {
                from: 0,
                to: 1,
                kind: EdgeKind::Link,
            },
            Edge {
                from: 0,
                to: 1,
                kind: EdgeKind::DependsOn,
            },
            Edge {
                from: 5,
                to: 0,
                kind: EdgeKind::Supersedes,
            },
        ]
    );

    // Depth 99 clamps to 3: reaches N3 (distance 3), stops before N4 (distance 4).
    let d99 = g.neighbors("N0.md", 99, None).unwrap();
    assert_eq!(d99.depth, 3);
    assert_eq!(
        d99.nodes.iter().map(|n| (n.index, n.distance)).collect::<Vec<_>>(),
        vec![(0, 0), (1, 1), (5, 1), (2, 2), (3, 3)]
    );

    // Kind filter restricts both traversal and returned edges.
    let only_supersedes = g.neighbors("n0", 3, Some(&[EdgeKind::Supersedes])).unwrap();
    assert_eq!(
        only_supersedes.nodes,
        vec![
            NeighborNode { index: 0, distance: 0 },
            NeighborNode { index: 5, distance: 1 },
        ]
    );
    assert_eq!(
        only_supersedes.edges,
        vec![Edge {
            from: 5,
            to: 0,
            kind: EdgeKind::Supersedes,
        }]
    );

    assert_eq!(g.neighbors("does-not-exist", 1, None), None);
}

#[test]
fn graph_subgraph_expands_from_seeds_clamps_max_nodes_and_induces_edges() {
    use graph::{Edge, Graph};

    let entries = [
        entry("A.md", "---\ndepends_on: [B, C]\n---\n"),
        entry("B.md", "---\nverified_by: C\n---\n[[D]]"),
        entry("C.md", "No out links"),
        entry("D.md", "Leaf"),
        entry("Island.md", "Alone"),
    ];
    let g = Graph::of(&entries);

    // Bounded to 3 nodes from seed A: picks A, B, C; induces A->B, A->C, and B->C; truncated because D is excluded.
    let sub = g.subgraph(&["A".into(), "Missing".into()], 3);
    assert_eq!(sub.seeds, vec![0]);
    assert_eq!(sub.missing_seeds, vec!["Missing".to_owned()]);
    assert_eq!(sub.max_nodes, 3);
    assert!(sub.truncated);
    assert_eq!(sub.nodes, vec![0, 1, 2]);
    assert_eq!(
        sub.edges,
        vec![
            Edge {
                from: 0,
                to: 1,
                kind: EdgeKind::DependsOn,
            },
            Edge {
                from: 0,
                to: 2,
                kind: EdgeKind::DependsOn,
            },
            Edge {
                from: 1,
                to: 2,
                kind: EdgeKind::VerifiedBy,
            },
        ]
    );

    // max_nodes 0 clamps to 1; max_nodes 999 clamps to 100.
    let clamped_low = g.subgraph(&["A".into(), "Island".into()], 0);
    assert_eq!(clamped_low.max_nodes, 1);
    assert_eq!(clamped_low.nodes, vec![0]);
    assert!(clamped_low.truncated);

    let full = g.subgraph(&["A".into(), "Island".into()], 999);
    assert_eq!(full.max_nodes, 100);
    assert!(!full.truncated);
    assert_eq!(full.nodes, vec![0, 4, 1, 2, 3]);
}

#[test]
fn graph_stale_reports_superseded_contradictions_and_unresolved_targets_deterministically() {
    use graph::{Graph, StaleNote, StaleReason};

    let entries = [
        entry("Old.md", "References [[GhostLink]]"),
        entry("New.md", "---\nsupersedes: Old\ndepends_on: MissingDep\n---\nCurrent"),
        entry("ClaimA.md", "---\ncontradicts: ClaimB\n---\n"),
        entry("ClaimB.md", "Healthy body"),
        entry("Clean.md", "---\nverified_by: New\n---\nAll good"),
    ];
    let g = Graph::of(&entries);
    let report = g.stale();
    assert_eq!(report, g.stale(), "staleness report must be deterministic");
    assert_eq!(
        report.notes,
        vec![
            StaleNote {
                index: 0,
                reasons: vec![
                    StaleReason::Superseded { by: 1 },
                    StaleReason::UnresolvedTarget {
                        edge_kind: EdgeKind::Link,
                        target: name("ghostlink"),
                    },
                ],
            },
            StaleNote {
                index: 1,
                reasons: vec![StaleReason::UnresolvedTarget {
                    edge_kind: EdgeKind::DependsOn,
                    target: name("missingdep"),
                }],
            },
            StaleNote {
                index: 2,
                reasons: vec![StaleReason::Contradiction {
                    other: 3,
                    outgoing: true,
                }],
            },
            StaleNote {
                index: 3,
                reasons: vec![StaleReason::Contradiction {
                    other: 2,
                    outgoing: false,
                }],
            },
        ]
    );
}
