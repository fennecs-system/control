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
