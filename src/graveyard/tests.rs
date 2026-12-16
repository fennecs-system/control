use super::*;
use crate::attempt_control::Termination;
use crate::runtime::RunKind;
use crate::runtime::RunStatus;
use crate::usage::Attempt;

const SKULL_SYMBOL: &str = include_str!("../../assets/easter-eggs/fennec-skull.svg");

/// A chat with one finished run; `bot` marks the run as a bot turn.
pub(crate) fn grave(
    state: &mut State,
    title: &str,
    status: &str,
    bot: bool,
    stopped: u64,
    termination: Option<Termination>,
) -> String {
    let chat = crate::chat::create(state);
    state.chats.last_mut().unwrap().title = title.into();
    if !bot {
        state.chats.last_mut().unwrap().parent_chat = Some("c-root".into());
    }
    state
        .runtime
        .enqueue(format!("turn for {title}"), RunKind::Chat, "test");
    let run = state.runtime.runs.last_mut().unwrap();
    run.chat_id = Some(chat.clone());
    run.status = RunStatus::named(status);
    run.attempts.push(Attempt {
        started_unix: stopped,
        elapsed_ms: 0,
        termination,
        ..Default::default()
    });
    if bot {
        run.bot_turn = Some(Box::new(crate::bots::Turn {
            bot: chat.clone(),
            turn: 1,
            reasons: Vec::new(),
            occurrence: None,
            recovery: None,
        }));
    }
    chat
}

fn ids(graves: &[Grave<'_>]) -> Vec<String> {
    graves.iter().map(|grave| grave.chat.id.clone()).collect()
}

#[test]
fn dead_bots_are_listed_newest_first_with_why_they_stopped() {
    let mut state = State::default();
    let plain = crate::chat::create(&mut state);
    let stopped = grave(&mut state, "Watch the build", "completed", true, 1_000, None);
    let cancelled = grave(&mut state, "Map the caves", "cancelled", true, 4_000, None);
    let timeout = grave(
        &mut state,
        "Benchmark parser",
        "failed",
        true,
        3_000,
        Some(Termination::TimedOut),
    );
    let failed = grave(
        &mut state,
        "Deploy preview",
        "failed",
        true,
        2_000,
        Some(Termination::ProviderError),
    );
    let agent = grave(&mut state, "Spawned helper", "completed", false, 5_000, None);
    let running = grave(&mut state, "Still going", "running", true, 6_000, None);
    let live = grave(&mut state, "Persistent watcher", "completed", true, 7_000, None);
    crate::bots::command(&mut state, &live, "on every 10").unwrap();
    let graves = dead(&state, "");
    assert_eq!(
        ids(&graves),
        [
            agent.clone(),
            cancelled.clone(),
            timeout.clone(),
            failed.clone(),
            stopped.clone()
        ]
    );
    let reasons = graves.iter().map(|grave| grave.reason).collect::<Vec<_>>();
    assert_eq!(
        reasons,
        [
            Reason::Finished,
            Reason::Cancelled,
            Reason::Timeout,
            Reason::Failed,
            Reason::Stopped
        ]
    );
    assert!(!graves[0].bot && graves[1].bot);
    for excluded in [&plain, &running, &live] {
        assert!(
            !ids(&graves).contains(excluded),
            "plain chats, active turns and defined bots are not dead"
        );
    }
    let html = render(&state, &Query::default());
    assert!(
        !html.contains("<img") && !html.contains("cyan"),
        "no images or cyan accents"
    );
    let rows = html.split("<li class='grave'").skip(1).collect::<Vec<_>>();
    assert_eq!(rows.len(), 5);
    // Top-level suspended bots come first; persistent child subagents fold into
    // a closed `<details class='graveyard-subagents'>` disclosure below them.
    assert!(rows[0].starts_with(" data-reason='cancelled'><svg class='grave-marker' viewBox='0 0 64 64' aria-hidden='true'><use href='#grave-hexagon'/></svg>"));
    assert!(rows[0].contains("Map the caves") && rows[0].contains("<span class='grave-reason'>cancelled</span>"));
    assert!(
        rows[1].contains("<span class='grave-reason'>timeout</span>")
            && rows[2].contains("<span class='grave-reason'>failed</span>")
            && rows[3].contains("<span class='grave-reason'>stopped</span>")
    );
    assert!(
        rows[0].contains("1970-01-01 01:06 UTC"),
        "stop time is its last attempt's end"
    );
    assert!(rows[0].contains(&format!(
        "class='grave-revive' href='/dm/{cancelled}' title='Open its DM. Typing there resumes it"
    )));
    assert!(
        html.contains("<details class='graveyard-subagents'><summary>Subagents · 1 suspended subagent</summary>")
            && rows[4].contains("Spawned helper")
            && rows[4].contains("<span class='grave-reason'>finished</span>"),
        "Persistent child subagents fold into a closed disclosure: {html}"
    );
    assert!(
        !html.contains("Full history") && !html.contains("href='/bots/history'"),
        "Bots page already has the History tab; graveyard must not duplicate a Full history link"
    );
    assert!(html.contains("4 suspended bots · newest first"));
    assert!(html.contains("<h2 id='graveyard-title'>Suspended</h2>"));
    assert!(!html.to_lowercase().contains("dead bot") && !html.contains(">Graveyard<"));
    // Searching a folded subagent opens the disclosure so matches are immediately visible.
    let searched = render(
        &state,
        &Query {
            search: "Spawned helper".into(),
            older: None,
        },
    );
    assert!(searched.contains("<details class='graveyard-subagents' open>"));
    assert!(searched.contains("Spawned helper"));
    // Ephemeral one-shot subagents never appear in the suspended bots yard.
    let ephemeral = grave(&mut state, "One-shot worker", "cancelled", false, 8_000, None);
    state.chats.iter_mut().find(|c| c.id == ephemeral).unwrap().lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    assert!(!ids(&dead(&state, "")).contains(&ephemeral));
    // Persistent subagents inside the disclosure stay bounded to PAGE rows.
    let mut many = State::default();
    for i in 0..(PAGE + 5) {
        grave(
            &mut many,
            &format!("Subagent {i}"),
            "cancelled",
            false,
            20_000 + i as u64,
            None,
        );
    }
    let bounded = render(&many, &Query::default());
    assert_eq!(bounded.matches("<li class='grave'").count(), PAGE);
    assert!(bounded.contains(&format!("Subagents · {} suspended subagents", PAGE + 5)));
    assert!(bounded.contains("5 older in History ↗"));
    // Stopping a live bot moves it to the graveyard at once.
    crate::bots::stop_all(&mut state, std::slice::from_ref(&live));
    assert_eq!(dead(&state, "")[0].chat.id, live);
}

#[test]
fn pages_are_bounded_and_cursors_and_search_select_rows() {
    let mut state = State::default();
    let mut chats = Vec::new();
    for index in 0..(PAGE * 2 + 7) {
        let title = if index % 10 == 0 {
            format!("Tunnel survey {index}")
        } else {
            format!("Ordinary job {index}")
        };
        chats.push(grave(
            &mut state,
            &title,
            "completed",
            true,
            10_000 + index as u64,
            None,
        ));
    }
    chats.reverse();
    let graves = dead(&state, "");
    let first = rows(&graves, &Query::default());
    assert_eq!(first.matches("<li class='grave'").count(), PAGE);
    assert!(first.contains(&format!("data-more='/bots/graveyard?older={}'", chats[PAGE - 1])));
    assert!(first.contains(&format!(
        "href='/?view=agents&amp;older={}#graveyard' title='{} older'>Load {PAGE} more",
        chats[PAGE - 1],
        PAGE + 7
    )));
    let second = rows(
        &graves,
        &Query {
            older: Some(chats[PAGE - 1].clone()),
            ..Default::default()
        },
    );
    assert!(
        second.contains(&format!("/dm/{}'", chats[PAGE])) && !second.contains(&format!("/dm/{}'", chats[PAGE - 1]))
    );
    assert!(second.contains("Load 7 more"));
    let last = rows(
        &graves,
        &Query {
            older: Some(chats[2 * PAGE - 1].clone()),
            ..Default::default()
        },
    );
    assert_eq!(last.matches("<li class='grave'").count(), 7);
    assert!(!last.contains("data-more"), "the last page has no next slot");
    let unknown = rows(
        &graves,
        &Query {
            older: Some("c-missing".into()),
            ..Default::default()
        },
    );
    assert_eq!(unknown, first, "an unknown cursor starts at the newest row");

    let query = Query::from(&crate::fields("view=agents&q=TUNNEL+survey"));
    assert_eq!(query.search, "TUNNEL survey");
    let found = dead(&state, &query.search);
    assert_eq!(
        found.len(),
        (PAGE * 2 + 7).div_ceil(10),
        "search matches objectives case-insensitively"
    );
    let name = crate::callsigns::name(&state.chats, &chats[3]).unwrap().into_owned();
    let by_name = dead(&state, &name.to_uppercase());
    assert!(ids(&by_name).contains(&chats[3]), "and names");
    assert!(
        by_name
            .iter()
            .all(|grave| grave.name.to_lowercase().contains(&name.to_lowercase()))
    );
    let html = render(&state, &query);
    assert!(html.contains(&format!("{} suspended matches for “TUNNEL survey”", found.len())));
    let page = crate::bots::page(&state, &query);
    assert!(
        page.contains("value='TUNNEL survey'") && page.contains("href='/?view=agents'>Clear"),
        "the page search box keeps the query"
    );
    let long = Query::from(&crate::fields(&format!("q={}&older=bad/id", "x".repeat(500))));
    assert_eq!(long.search.chars().count(), QUERY_CHARS);
    assert_eq!(long.older, None, "cursors must be chat ids");
    let hostile = render(
        &state,
        &Query {
            search: "<script>'".into(),
            ..Default::default()
        },
    );
    assert!(!hostile.contains("<script>") && hostile.contains("No suspended bots match that search."));
    // A search keeps its query on the next-page links.
    let mut many = State::default();
    for index in 0..(PAGE + 1) {
        grave(
            &mut many,
            &format!("Tunnel {index}"),
            "completed",
            true,
            index as u64,
            None,
        );
    }
    let graves = dead(&many, "tunnel");
    assert!(
        rows(
            &graves,
            &Query {
                search: "tunnel".into(),
                ..Default::default()
            }
        )
        .contains("&amp;q=tunnel")
    );
}

#[test]
fn bots_page_routes_serve_the_graveyard_and_its_next_pages() {
    let mut state = State::default();
    let mut newest = String::new();
    for index in 0..(PAGE + 3) {
        newest = grave(
            &mut state,
            &format!("Job {index}"),
            "cancelled",
            true,
            index as u64 * 60,
            None,
        );
    }
    let page = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    assert!(page.contains("<section class='graveyard' id='graveyard'"));
    assert_eq!(
        page.matches("<li class='grave'").count(),
        PAGE,
        "only the first page renders server-side"
    );
    assert!(page.contains("<nav class='tabs' aria-label='Bots'><a href='/?view=agents' aria-current='page'>Live</a><a href='/bots/factory'>Factory</a><a href='/bots/history'>History</a>"));
    assert!(
        !page.contains("<span>History</span>"),
        "History is not a main navigation item"
    );
    assert!(
        page.find(&format!("/dm/{newest}'")) < page.find("Job 3'"),
        "newest first"
    );
    assert!(!page.contains("Job 2'"), "older rows wait for the next page");
    let searched = crate::pages::public_render(&state, &crate::fields("view=agents&q=job+5"), "none");
    assert!(searched.contains("value='job 5'"));
    assert_eq!(searched.matches("<li class='grave'").count(), 11, "Job 5 and Job 50–59");
    let cursor = dead(&state, "")[PAGE - 1].chat.id.clone();
    let response = crate::session_http::handle(
        &mut state,
        "GET",
        &format!("/bots/graveyard?older={cursor}"),
        "none",
        "",
        &[],
    )
    .unwrap()
    .into_bytes();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(response.matches("<li class='grave'").count(), 3);
    assert!(
        !response.contains("<html") && !response.contains("data-more"),
        "a fragment of rows, ending the list"
    );
}

fn get(state: &mut State, target: &str) -> String {
    let response = crate::session_http::handle(state, "GET", target, "none", "", &[])
        .unwrap()
        .into_bytes();
    String::from_utf8(response).unwrap()
}
/// The chats whose stones `html` lists, in order.
fn stone_ids(html: &str) -> Vec<String> {
    html.split("<a class='grave-name' href='/dm/")
        .skip(1)
        .map(|rest| rest.split('\'').next().unwrap().to_owned())
        .collect()
}
/// The fragment a Load more click on `html` fetches.
fn load_more(html: &str) -> Option<String> {
    html.split("data-more='")
        .nth(1)
        .map(|rest| rest.split('\'').next().unwrap().replace("&amp;", "&"))
}
/// Every stone from the Bots page at `fields` onwards, following Load more to
/// the end, and how many pages that took.
fn walk(state: &mut State, fields: &str) -> (Vec<String>, usize) {
    let first = crate::pages::public_render(state, &crate::fields(fields), "none");
    let mut stones = stone_ids(&first);
    let mut pages = 1;
    let mut next = load_more(&first);
    while let Some(target) = next {
        let fragment = get(state, &target);
        assert!(fragment.starts_with("HTTP/1.1 200 OK") && !fragment.contains("<html"));
        stones.extend(stone_ids(&fragment));
        pages += 1;
        next = load_more(&fragment);
    }
    (stones, pages)
}

#[test]
fn load_more_walks_the_whole_graveyard_and_search_covers_every_page() {
    let mut state = State::default();
    let mut chats = (0..(PAGE * 2 + 30))
        .map(|index| {
            let title = if index % 2 == 0 {
                format!("Deep tunnel {index}")
            } else {
                format!("Ordinary job {index}")
            };
            grave(&mut state, &title, "completed", true, 1_000 + index as u64, None)
        })
        .collect::<Vec<_>>();
    chats.reverse();

    // First page: the newest PAGE stones, with a slot for the rest.
    let first = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    assert_eq!(stone_ids(&first), chats[..PAGE]);
    assert!(first.contains(&format!("{} suspended bots · newest first", chats.len())));
    assert!(first.contains(&format!(">Load {PAGE} more ↓</a>")));

    // Load more continues exactly where the previous page stopped.
    let (all, pages) = walk(&mut state, "view=agents");
    assert_eq!(all, chats, "no stone repeats or goes missing across pages");
    assert_eq!(pages, 3);

    // A search covers stones far past the first page and pages the same way.
    let (found, pages) = walk(&mut state, "view=agents&q=DEEP+tunnel");
    let expected = ids(&dead(&state, "deep tunnel"));
    assert_eq!(found, expected);
    assert_eq!((found.len(), pages), (PAGE + 15, 2));
    assert_eq!(found.last(), chats.last(), "the oldest stone is found");
    assert!(
        load_more(&crate::pages::public_render(
            &state,
            &crate::fields("view=agents&q=deep+tunnel"),
            "none"
        ))
        .is_some_and(|more| more.contains("q=deep+tunnel")),
        "Load more keeps the search"
    );

    // An empty search result has no stones and no slot, on the page and the route.
    let none = crate::pages::public_render(&state, &crate::fields("view=agents&q=zzzz"), "none");
    assert!(none.contains("No suspended bots match that search.") && load_more(&none).is_none());
    let none = get(&mut state, "/bots/graveyard?q=zzzz");
    assert!(stone_ids(&none).is_empty() && load_more(&none).is_none());

    // A cursor past the end appends nothing; one that is no longer a grave
    // appends a reload link, never the newest stones again.
    let past = get(&mut state, &format!("/bots/graveyard?older={}", chats[chats.len() - 1]));
    assert!(stone_ids(&past).is_empty() && !past.contains("graveyard-more"));
    let gone = get(&mut state, "/bots/graveyard?older=c-missing-1&q=deep");
    assert!(stone_ids(&gone).is_empty() && load_more(&gone).is_none());
    assert!(gone.contains("<a href='/?view=agents&amp;q=deep#graveyard'>The suspended list changed · reload ↻</a>"));
    // The Bots page itself starts a stale cursor at the newest stone.
    let stale = crate::pages::public_render(&state, &crate::fields("view=agents&older=c-missing-1"), "none");
    assert_eq!(stone_ids(&stale), chats[..PAGE]);
}

#[test]
fn headstones_form_a_grid_sharing_one_hexagon() {
    let mut state = State::default();
    let mut newest = String::new();
    for index in 0..(PAGE + 5) {
        newest = grave(
            &mut state,
            &format!("Dig tunnel {index}"),
            "failed",
            true,
            86_400 * 365 + index as u64 * 60,
            Some(Termination::TimedOut),
        );
    }
    let page = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    let html = render(&state, &Query::default());
    assert!(
        html.contains("<ol class='graveyard-grid'><li class='grave' data-reason='timeout'>"),
        "one grid of stones, not table rows"
    );
    assert!(!html.contains("graveyard-rows") && !html.contains("grave-x") && !html.contains("tombstone"));
    // The hexagon is defined once and every stone reuses it.
    assert_eq!(page.matches("<symbol").count(), 1);
    assert_eq!(page.matches("id='grave-hexagon'").count(), 1);
    assert_eq!(page.matches("href='#grave-hexagon'").count(), PAGE, "one use per stone");
    assert!(
        !html.split("</symbol>").nth(1).unwrap().contains("<path d="),
        "stones carry no repeated marker paths"
    );
    // One stone: marker, name to its DM, why and when it stopped, revive.
    let stone = html
        .split("<li class='grave'")
        .nth(1)
        .unwrap()
        .split("</li>")
        .next()
        .unwrap();
    let name = crate::callsigns::name(&state.chats, &newest).unwrap().into_owned();
    assert!(stone.contains(&format!(
        "<a class='grave-name' href='/dm/{newest}' title='{name} (bot) · Dig tunnel {}'>{name}</a>",
        PAGE + 4
    )));
    assert!(stone.contains("<span class='grave-reason'>timeout</span>"));
    // The newest stone stopped PAGE + 4 minutes into 1971.
    let stopped = 86_400 * 365 + (PAGE as u64 + 4) * 60;
    assert!(
        stone.contains(&format!(
            "<time class='grave-when' datetime='{stopped}' title='1971-01-01 {:02}:{:02} UTC'>1971-01-01</time>",
            (PAGE + 4) / 60,
            (PAGE + 4) % 60
        )),
        "a short date; the time is a tooltip"
    );
    assert!(stone.ends_with(&format!(
        "<a class='grave-revive' href='/dm/{newest}' title='{REVIVE}'>resume ↗</a>"
    )));
    assert!(stone.len() < 600, "a stone stays light: {} bytes", stone.len());
    // Load more appends stones that reuse the page's symbol.
    let cursor = dead(&state, "")[PAGE - 1].chat.id.clone();
    let more = rows(
        &dead(&state, ""),
        &Query {
            older: Some(cursor),
            ..Default::default()
        },
    );
    assert_eq!(more.matches("<li class='grave'").count(), 5);
    assert_eq!(more.matches("href='#grave-hexagon'").count(), 5);
    assert!(
        !more.contains("<symbol") && !more.contains("<path"),
        "fragments never redefine the marker"
    );
    // Search results use the same stones.
    let found = render(
        &state,
        &Query {
            search: "tunnel 7".into(),
            ..Default::default()
        },
    );
    assert!(
        found.contains("<ol class='graveyard-grid'><li class='grave'")
            && found.matches("id='grave-hexagon'").count() == 1
    );
}

type Point = (f64, f64);
type Segment = (Point, Point);

/// The closed polygons of an absolute `M`/`L`/`H`/`V`/`Z` path, as points.
fn polygons(path: &str) -> Vec<Vec<Point>> {
    let mut shapes: Vec<Vec<Point>> = Vec::new();
    let mut rest = path;
    while let Some(command) = rest.chars().next() {
        let end = rest[1..]
            .find(|c: char| c.is_ascii_alphabetic())
            .map_or(rest.len(), |index| index + 1);
        let numbers = rest[1..end]
            .split_whitespace()
            .map(|n| n.parse::<f64>().unwrap())
            .collect::<Vec<_>>();
        let last = shapes
            .last()
            .and_then(|shape| shape.last())
            .copied()
            .unwrap_or_default();
        match command {
            'M' => shapes.push(vec![(numbers[0], numbers[1])]),
            'L' => shapes.last_mut().unwrap().push((numbers[0], numbers[1])),
            'H' => shapes.last_mut().unwrap().push((numbers[0], last.1)),
            'V' => shapes.last_mut().unwrap().push((last.0, numbers[0])),
            'Z' => {}
            other => panic!("straight segments only, not {other}"),
        }
        rest = &rest[end..];
    }
    shapes
}
fn segments(shape: &[Point]) -> Vec<Segment> {
    (0..shape.len())
        .map(|index| (shape[index], shape[(index + 1) % shape.len()]))
        .collect()
}
fn to_segment(p: Point, (a, b): Segment) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}
/// Smallest distance between the centre lines of two sets of segments that
/// do not cross: the nearest endpoint-to-segment distance.
fn clearance(one: &[Segment], other: &[Segment]) -> f64 {
    let mut best = f64::INFINITY;
    for &first in one {
        for &second in other {
            for (point, segment) in [
                (first.0, second),
                (first.1, second),
                (second.0, first),
                (second.1, first),
            ] {
                best = best.min(to_segment(point, segment));
            }
        }
    }
    best
}

#[test]
fn the_fennec_skull_is_proportioned_earless_toothed_and_clear_at_26px() {
    let symbol = SKULL_SYMBOL.split("<symbol").nth(1).unwrap();
    let paths = symbol
        .split(" d='")
        .skip(1)
        .map(|path| path.split('\'').next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        paths.len(),
        2,
        "one closed outline with the teeth, and the sockets: no facet lines or lower jaw"
    );
    assert!(SKULL_SYMBOL.contains("stroke-linejoin='miter'"), "angular joins");
    assert_eq!(SKULL_SYMBOL.matches("stroke-width").count(), 1, "one stroke width");
    assert!(
        SKULL_SYMBOL.contains("stroke-width='1.8'")
            && SKULL_SYMBOL.contains("fill='none'")
            && !SKULL_SYMBOL.contains("<polygon")
            && !SKULL_SYMBOL.contains("<rect")
    );
    let stroke = 1.8;
    let outline = paths[0];
    assert!(
        outline.ends_with('Z') && outline.matches('M').count() == 1,
        "one closed subpath"
    );
    // The approved outline and teeth (v5) are frozen: only the sockets move.
    assert_eq!(
        outline,
        "M24 10H40L51 18L51 28L47 36L43 40L41 45.5L39.5 50L38 46L36.5 48.5L35 46L33.5 48.5L32 46L30.5 48.5L29 46L27.5 48.5L26 46L24.5 50L23 45.5L21 40L17 36L13 28L13 18Z"
    );
    let head = polygons(outline).remove(0);
    let sockets = polygons(paths[1]);
    assert_eq!(sockets.len(), 3, "two eyes and a nose");
    let (left_eye, right_eye, nose) = (&sockets[0], &sockets[1], &sockets[2]);

    // A flat top whose corners are chamfered like / \ down to the shoulders,
    // nothing above it, and straight sides no more than 15% wider than the
    // shoulders, so the head is not a bulb.
    assert!(
        outline.starts_with("M24 10H40L51 18L"),
        "a flat top and chamfered corners: {outline}"
    );
    assert!(
        head.iter().all(|(_, y)| *y >= 10.0),
        "no ears or dome above the flat top"
    );
    let (top_left, top_right, right_shoulder, left_shoulder) = (head[0], head[1], head[2], head[head.len() - 1]);
    for (top, shoulder) in [(top_right, right_shoulder), (top_left, left_shoulder)] {
        let (dx, dy) = ((shoulder.0 - top.0).abs(), shoulder.1 - top.1);
        assert!(
            dx >= 6.0 && dy >= 6.0,
            "a slanted chamfer, not a square corner: {top:?} to {shoulder:?}"
        );
    }
    assert_eq!(left_shoulder.1, right_shoulder.1);
    let shoulders = right_shoulder.0 - left_shoulder.0;
    let widest = head.iter().map(|p| p.0).fold(f64::MIN, f64::max) - head.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    assert!(
        widest <= 1.15 * shoulders,
        "widest {widest} against shoulders of {shoulders}"
    );

    // Large, evil eyes: each socket is an angular pentagon whose top edge
    // scowls (slopes slightly down towards the nose), with a flat bottom, a
    // sharp inner point aimed at the nose, and a span close to a third of the
    // head's width.
    for eye in [left_eye, right_eye] {
        assert_eq!(eye.len(), 5);
        let (rise, run) = (eye[1].1 - eye[0].1, (eye[1].0 - eye[0].0).abs());
        assert!(
            rise > 0.0 && rise / run <= 15_f64.to_radians().tan(),
            "a slight scowl down towards the nose: {eye:?}"
        );
        assert!(eye[3].1 == eye[4].1, "flat bottom: {eye:?}");
        let span = eye.iter().map(|p| p.0).fold(f64::MIN, f64::max) - eye.iter().map(|p| p.0).fold(f64::MAX, f64::min);
        assert!(span >= 0.3 * widest, "eye span {span} of a {widest}-wide head");
    }
    assert!(
        left_eye[2].0 > left_eye[1].0 && right_eye[2].0 < right_eye[1].0,
        "inner points aim at the nose"
    );
    // The nose keeps its pentagon shape: a point on top, a flat bottom, and
    // the proportions of the original 7 × 8 cavity, scaled up.
    assert_eq!(nose.len(), 5);
    let (nose_width, nose_height) = (nose[1].0 - nose[4].0, nose[2].1 - nose[0].1);
    assert!(
        nose[2].1 == nose[3].1 && (nose_width / nose_height - 7.0 / 8.0).abs() < 0.01,
        "{nose:?}"
    );
    assert!(nose_height > 8.0, "a larger nose than before");

    // Proportions: the eyes and nose sit low in the head. Over 12 units of
    // cranium stand above the eyes, the eyes are tall (at least 7 units), and
    // under the nose only a short muzzle (at most 10 units) reaches the chin.
    let (eye_top, eye_bottom) = (left_eye[0].1, left_eye[3].1);
    let chin = head.iter().map(|p| p.1).fold(f64::MIN, f64::max);
    let (cranium, eye_band, below_nose) = (eye_top - 10.0, eye_bottom - eye_top, chin - nose[2].1);
    assert!(cranium >= 12.0, "cranium {cranium} above the eyes");
    assert!(eye_band >= 7.0, "eye band {eye_band}");
    assert!(below_nose <= 10.0, "muzzle {below_nose} below the nose");
    assert!(
        chin - eye_bottom >= 2.5 * eye_band,
        "the muzzle under the eyes is still the larger part"
    );

    // Teeth: six, in one zigzag in the outline's own stroke, below the jaw.
    // Each is three units wide; incisors are shallow so the row reads at 26px.
    assert!(
        outline.contains(
            "L41 45.5L39.5 50L38 46L36.5 48.5L35 46L33.5 48.5L32 46L30.5 48.5L29 46L27.5 48.5L26 46L24.5 50L23 45.5L"
        ),
        "{outline}"
    );
    let edges = segments(&head);
    let teeth = edges
        .iter()
        .copied()
        .filter(|(a, b)| a.1 >= 45.5 && b.1 >= 45.5)
        .collect::<Vec<_>>();
    assert_eq!(
        teeth.len(),
        12,
        "six teeth (two canines, four incisors), each two strokes"
    );

    // Clear gaps that survive 26px (0.4 px per unit): between eyes and the
    // outline, eyes and the nose, the two eyes, and the nose and the teeth.
    // Distances are between stroke centre lines, so a gap of g needs g + one
    // stroke width; miter joins reach further at the teeth, hence the margin.
    let eyes = [segments(left_eye), segments(right_eye)];
    for eye in &eyes {
        let gap = clearance(eye, &edges) - stroke;
        assert!(gap >= 1.2 * stroke, "eye to outline gap {gap}");
        let gap = clearance(eye, &segments(nose)) - stroke;
        assert!(gap >= 1.5 * stroke, "eye to nose gap {gap}");
    }
    assert!(
        clearance(&eyes[0], &eyes[1]) - stroke >= stroke,
        "the two eyes stay apart"
    );
    // A 45° valley's miter reaches half a stroke / sin(22.5°) past its corner.
    let miter = stroke / 2.0 / 22.5_f64.to_radians().sin();
    let gap = clearance(&segments(nose), &teeth) - stroke / 2.0 - miter;
    assert!(
        gap >= 1.5 * stroke,
        "nose to teeth gap {gap}, beyond the valleys' miter"
    );
    let gap = clearance(&segments(nose), &edges) - stroke;
    assert!(gap >= 1.5 * stroke, "nose to snout gap {gap}");
}

#[test]
fn one_search_filters_live_trees_and_graves() {
    let mut state = State::default();
    let tunnel_dead = grave(&mut state, "Dig the north tunnel", "completed", true, 1_000, None);
    let other_dead = grave(&mut state, "Count sheep", "cancelled", true, 2_000, None);
    let tunnel_live = grave(&mut state, "Guard the tunnel mouth", "completed", true, 3_000, None);
    crate::bots::command(&mut state, &tunnel_live, "on every 10").unwrap();
    let other_live = grave(&mut state, "Water the garden", "completed", true, 4_000, None);
    crate::bots::command(&mut state, &other_live, "on every 10").unwrap();

    let page = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    assert_eq!(
        page.matches("role='search'").count(),
        1,
        "one search box for the whole page"
    );
    assert!(
        !page.contains("graveyard-search"),
        "the graveyard has no search of its own"
    );
    let scene = page.split("<div class='bots-scene'>").nth(1).expect("one scene");
    assert!(
        scene.find("class='process-tree'") < scene.find("class='graveyard'"),
        "the trees stand above the graveyard"
    );
    for chat in [&tunnel_dead, &other_dead, &tunnel_live, &other_live] {
        assert!(page.contains(&format!("/dm/{chat}'")), "unfiltered, every bot shows");
    }

    let searched = crate::pages::public_render(&state, &crate::fields("view=agents&q=TUNNEL"), "none");
    let searched_scene = searched
        .split("<div class='bots-scene'>")
        .nth(1)
        .and_then(|rest| rest.split("</main>").next())
        .expect("one scene");
    assert!(searched.contains("value='TUNNEL'"));
    assert!(
        searched_scene.contains(&format!("href='/dm/{tunnel_live}'"))
            && searched_scene.contains(&format!("href='/dm/{tunnel_dead}'")),
        "hits live and dead"
    );
    assert!(
        !searched_scene.contains(&format!("/dm/{other_live}'"))
            && !searched_scene.contains(&format!("/dm/{other_dead}'"))
    );
    assert!(
        searched.contains("<svg class='searching' preserveAspectRatio") && searched.contains(" pt-match'"),
        "the live hit is marked"
    );
    assert!(searched.contains("1 suspended match for “TUNNEL”"));
    // A name search reaches live bots too.
    let name = crate::callsigns::name(&state.chats, &other_live).unwrap().into_owned();
    let by_name = crate::bots::page(
        &state,
        &Query {
            search: name.to_uppercase(),
            ..Default::default()
        },
    );
    assert!(by_name.contains(&format!("href='/dm/{other_live}'")));

    // Empty states, per half of the scene.
    let miss = crate::pages::public_render(&state, &crate::fields("view=agents&q=zebra"), "none");
    assert!(miss.contains("No live bots match that search.") && miss.contains("No suspended bots match that search."));
    assert!(miss.contains("href='/?view=agents'>Clear"));
    let only_live = crate::bots::page(
        &state,
        &Query {
            search: "garden".into(),
            ..Default::default()
        },
    );
    assert!(only_live.contains("No suspended bots match that search.") && !only_live.contains("No live bots match"));
    let empty = crate::bots::page(&State::default(), &Query::default());
    assert!(
        empty.contains("No bots, services or active agents")
            && empty.contains("No suspended bots. Stopped bots and finished agents appear here.")
    );
    assert_eq!(empty.matches("id='grave-hexagon'").count(), 1);
    assert!(!empty.contains("Clear"));
    for html in [&page, &searched, &miss, &empty] {
        assert!(
            !html.contains("cyan") && !html.contains("8cdacb"),
            "greys and purples only"
        );
    }
}

#[test]
fn one_toolbar_row_holds_the_tabs_search_and_zoom_slot() {
    let mut state = State::default();
    let live = grave(&mut state, "Guard the tunnel mouth", "completed", true, 3_000, None);
    crate::bots::command(&mut state, &live, "on every 10").unwrap();
    let page = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    assert_eq!(page.matches("<div class='bots-toolbar'>").count(), 1);
    let toolbar = page.split("<div class='bots-toolbar'>").nth(1).unwrap();
    let toolbar = &toolbar[..toolbar
        .find("<div class='bots-scene'>")
        .expect("the toolbar sits directly above the scene")];
    let (tabs, search, zoom) = (
        toolbar.find("<nav class='tabs' aria-label='Bots'>").unwrap(),
        toolbar.find("<form class='bots-search'").unwrap(),
        toolbar.find(crate::process_tree::ZOOM_SLOT).unwrap(),
    );
    assert!(
        tabs == 0 && tabs < search && search < zoom,
        "tabs left, search middle, zoom right: {toolbar}"
    );
    assert!(
        toolbar.ends_with(&format!("{}</div>", crate::process_tree::ZOOM_SLOT)),
        "nothing else in the row"
    );
    assert_eq!(
        page.matches("data-zoom").count(),
        0,
        "the client mounts the buttons; without it the slot stays hidden and empty"
    );
    assert!(page.contains("id='process-tree'"), "the canvas the slot names");
    // No tree, no slot.
    let empty = crate::bots::page(&State::default(), &Query::default());
    assert!(empty.contains("<div class='bots-toolbar'><nav class='tabs'") && !empty.contains("data-canvas-controls"));
    // History shares the row: its tabs and filters, but no canvas to zoom.
    let response = crate::session_http::handle(&mut state, "GET", "/bots/history", "none", "", &[])
        .unwrap()
        .into_bytes();
    let history = String::from_utf8(response).unwrap();
    let toolbar = history
        .split("<div class='bots-toolbar'>")
        .nth(1)
        .expect("History has the toolbar");
    assert!(toolbar.starts_with("<nav class='tabs' aria-label='Bots'><a href='/?view=agents'>Live</a><a href='/bots/factory'>Factory</a><a href='/bots/history' aria-current='page'>History</a></nav><form class='history-filters'"));
    assert!(!history.contains("data-canvas-controls"));
}

/// With `CONTROL_PREVIEW_DIR`, writes self-contained Bots pages for
/// screenshots: `bots.html` as served (no client, so no zoom buttons) and
/// `bots-client.html` with the zoom buttons mounted as the client mounts them.
#[test]
fn preview_pages() {
    let Ok(directory) = std::env::var("CONTROL_PREVIEW_DIR") else {
        return;
    };
    let mut state = State::default();
    let bot = |state: &mut State, title: &str, parent: Option<&str>| {
        let chat = grave(state, title, "completed", true, 9_000, None);
        crate::bots::command(state, &chat, "on every 10").unwrap();
        state
            .chats
            .iter_mut()
            .find(|session| session.id == chat)
            .unwrap()
            .parent_chat = parent.map(str::to_owned);
        chat
    };
    bot(&mut state, "Patrol the outer farms", None);
    let lead = bot(&mut state, "Run the mining colony", None);
    let mut first = String::new();
    for title in [
        "Dig the north tunnel",
        "Smelt the iron",
        "Count the sheep",
        "Guard the gate",
    ] {
        let child = bot(&mut state, title, Some(&lead));
        if first.is_empty() {
            first = child;
        }
    }
    let worker = grave(&mut state, "Survey tunnel 9", "running", false, 9_500, None);
    state
        .chats
        .iter_mut()
        .find(|session| session.id == worker)
        .unwrap()
        .parent_chat = Some(first);
    let reasons = ["failed", "cancelled", "completed", "interrupted", "blocked"];
    for index in 0..34 {
        let termination = [None, Some(Termination::TimedOut), Some(Termination::StepLimit)][index % 3];
        grave(
            &mut state,
            &format!("Old job {index}"),
            reasons[index % reasons.len()],
            index % 4 != 0,
            1_000 + index as u64 * 60,
            termination,
        );
    }
    let mut page = crate::pages::public_render(&state, &crate::fields("view=agents"), "none");
    for (link, css) in [
        (
            "<link rel=\"stylesheet\" href=\"/style.css\">",
            include_str!("../../assets/style.css"),
        ),
        (
            "<link rel='stylesheet' href='/collective.css'>",
            include_str!("../../assets/collective.css"),
        ),
        (
            "<link rel='stylesheet' href='/runtime.css'>",
            include_str!("../../assets/runtime.css"),
        ),
        (
            "<link rel='stylesheet' href='/workspace.css'>",
            include_str!("../../assets/workspace.css"),
        ),
        (
            "<link rel='stylesheet' href='/navigation.css'>",
            include_str!("../../assets/navigation.css"),
        ),
    ] {
        page = page.replace(link, &format!("<style>{css}</style>"));
    }
    let page = page.split("<script").next().unwrap().to_owned() + "</body></html>";
    let mounted = crate::process_tree::ZOOM_SLOT.replace(" hidden></div>", "><button type='button' data-zoom='in' aria-label='Zoom in'>+</button><button type='button' data-zoom='out' aria-label='Zoom out'>−</button><button type='button' data-zoom='fit' aria-label='Fit to view'>Fit</button></div>");
    let directory = std::path::Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    // The client also sizes the live canvas to the drawing's proportions.
    let view_box = page
        .split("viewBox='")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap()
        .to_owned();
    let vb_parts: Vec<&str> = view_box.split_whitespace().collect();
    let fit_height = vb_parts[3].parse::<f64>().unwrap() * 1.25;
    let aspect = format!("{} / {}", vb_parts[2], vb_parts[3]);
    let client = page
        .replace(crate::process_tree::ZOOM_SLOT, &mounted)
        .replace(
            "<div class='process-tree' id='process-tree'",
            "<div class='process-tree live' id='process-tree'",
        )
        .replace(
            " preserveAspectRatio='xMidYMid meet'",
            &format!(
                " style='aspect-ratio:{aspect};--fit-height:{fit_height:.0}px' preserveAspectRatio='xMidYMid meet'"
            ),
        );
    std::fs::write(directory.join("bots-client.html"), client).unwrap();
    std::fs::write(directory.join("bots.html"), page).unwrap();
}

#[test]
fn every_toolbar_control_shares_one_height() {
    let navigation = include_str!("../../assets/navigation.css");
    let runtime = include_str!("../../assets/runtime.css");
    let toolbar = navigation
        .lines()
        .find(|line| line.starts_with(".bots-toolbar{"))
        .unwrap();
    assert!(
        toolbar.starts_with(".bots-toolbar{--toolbar-h:36px;display:flex;align-items:flex-start;"),
        "one height token; wrapped lines keep the tabs on top"
    );
    // Tabs, search input, Search and History filter buttons, selects and the
    // mounted zoom buttons: one rule sizes them all, borders included.
    assert!(toolbar.contains(".bots-toolbar :is(.tabs a,input[type=search],select,button){box-sizing:border-box;height:var(--toolbar-h);margin:0;padding-top:0;padding-bottom:0;border-radius:0;vertical-align:middle}"));
    assert_eq!(
        toolbar.matches(";height:").count() + toolbar.matches("{height:").count(),
        1,
        "nothing in the row sets another height"
    );
    // Matching one-pixel borders: tabs, input (the page default), Search and zoom buttons.
    assert!(
        include_str!("../../assets/collective.css").contains(".tabs a{padding:8px 12px;border:1px solid var(--line);")
    );
    assert!(include_str!("../../assets/style.css").contains("input,select{display:block;width:100%;margin-top:8px;padding:12px;background:#15151c;color:var(--text);border:1px solid var(--line)}"));
    assert!(runtime.contains(".bots-search button{flex:none;padding:0 12px;border:1px solid var(--line);"));
    assert!(
        runtime.contains(
            ".canvas-controls button{min-width:var(--toolbar-h);padding:0 10px;border:1px solid var(--line);"
        )
    );
    // The Bots graph canvas gets generous vertical room (scaling by levels)
    // and keeps its full vertical space even after `.live` attaches.
    assert!(
        runtime.contains(".process-tree{--tree-min:clamp(460px,62dvh,760px);--tree-max:min(1400px,86dvh);")
            && runtime.contains(
                "min-height:var(--tree-min);height:var(--tree-min);max-height:var(--tree-max);overflow:hidden"
            )
            && runtime.contains(".process-tree svg{display:block;flex:1 1 auto;width:100%;height:100%;min-height:0;")
    );
    assert!(
        runtime.contains(".process-tree[data-levels=\"1\"]{--tree-min:clamp(460px,58dvh,640px)}")
            && runtime.contains(".process-tree[data-levels=\"3\"]{--tree-min:clamp(540px,68dvh,760px)}")
    );
    assert!(
        !runtime.contains(".process-tree.live{min-height:0}")
            && !runtime.contains("--fit-height")
            && !runtime.contains("136px"),
        "live canvas must not collapse or crush the graph height"
    );
    assert!(include_str!("../../assets/style.css").contains("max-width:none;width:100%;margin:auto"));
    for (css, rule) in [
        (runtime, ".canvas-controls button{"),
        (runtime, ".bots-search input{"),
        (runtime, ".bots-search button{"),
    ] {
        let selector = rule.trim_end_matches('{');
        let body = css
            .split('}')
            .filter_map(|block| block.rsplit_once('{'))
            .find_map(|(head, body)| (head.trim() == selector).then_some(body))
            .unwrap();
        assert!(
            !format!(";{body}").contains(";height") && !body.contains("padding:8px"),
            "{rule}{body}"
        );
    }
    // Tabs and zoom share one line on a phone; the search takes the next.
    assert!(toolbar.contains(
        "@media(max-width:600px){.bots-toolbar{flex-wrap:wrap;row-gap:8px}.bots-toolbar>form{order:1;flex-basis:100%}}"
    ));
    assert!(!toolbar.contains("cyan") && !toolbar.contains("8cdacb"));
}

#[test]
fn headstones_are_small_low_poly_stones_in_staggered_rows() {
    // Odd rows hold one stone fewer and start half a stone in, so the first
    // stone of each odd row repeats every 2c-1 stones for c columns. The rule
    // depends only on a stone's position in the list, so stones a Load more
    // click appends continue the pattern.
    let css = include_str!("../../assets/runtime.css");
    let graveyard = css.lines().find(|line| line.starts_with(".bots-search{")).unwrap();
    let bands = graveyard.split("@container graveyard (").skip(1).collect::<Vec<_>>();
    assert_eq!(bands.len(), 9);
    for (band, columns) in bands.iter().zip(3..) {
        assert!(band.contains(&format!("{{.graveyard-grid{{grid-template-columns:repeat({},minmax(0,1fr))}}.grave:nth-child({}n+{}){{grid-column:2/span 2}}}}", 2 * columns, 2 * columns - 1, columns + 1)), "{columns} columns: {band}");
    }
    // Many stones per row: eleven on a wide screen, four on a phone.
    assert!(bands[8].starts_with("width>=1020px)") && bands[1].starts_with("320px<=width<420px)"));
    assert!(graveyard.contains(".graveyard-grid{list-style:none;padding:0 4px;margin:0;display:grid;grid-template-columns:repeat(4,minmax(0,1fr));"));
    assert!(
        graveyard.contains(".grave{grid-column:span 2;") && graveyard.contains(".graveyard-more{grid-column:1/-1;")
    );
    // A low-poly silhouette in one unbroken outline: the body's straight
    // sides rise into chamfered shoulders and a flat top, with no overhang,
    // step or seam. One six-point polygon; the inner layer repeats it.
    let shape = "clip-path:polygon(calc(8% + 17.32px) 0,calc(92% - 17.32px) 0,92% 10px,92% 100%,8% 100%,8% 10px)";
    assert!(graveyard.contains(&format!(
        ".grave:before,.grave:after{{content:'';position:absolute;z-index:-1;{shape};"
    )));
    assert_eq!(graveyard.matches("clip-path").count(), 1, "one shape for both layers");
    let (_, after) = MARKER_SYMBOL.split_once("<path d='").unwrap();
    let path = after.split_once('\'').unwrap().0;
    let points = polygons(path);
    let marker = &points[0];
    let marker_slope = (marker[1].1 - marker[0].1) / (marker[1].0 - marker[0].0);
    let shoulder_slope = 10.0 / 17.32;
    assert!((marker_slope - shoulder_slope).abs() < 0.001, "matching chamfer angles");
    // Quiet at rest: a dim outline and fill, muted marker, name and date; the
    // status stays readable. Hover or keyboard focus inside a stone brings it
    // back up within about 120ms, without motion when reduced motion is asked.
    assert!(graveyard.contains(".grave:before{inset:0;background:#8f81ac4d;transition:background-color .12s}"));
    assert!(
        graveyard.contains(".grave-name,.grave-when{opacity:.6;") && graveyard.contains(".grave-reason{opacity:.9;")
    );
    for rule in [
        ".grave:hover:before,.grave:focus-within:before{background:#8f81ac8c}",
        ".grave:hover .grave-marker,.grave:focus-within .grave-marker{opacity:1;color:var(--purple)}",
        ".grave:hover :is(.grave-name,.grave-when,.grave-reason),.grave:focus-within :is(.grave-name,.grave-when,.grave-reason){opacity:1}",
        ".grave:hover .grave-revive,.grave:focus-within .grave-revive{opacity:1}",
        "@media(prefers-reduced-motion:reduce){.grave:before,.grave:after,.grave-marker,.grave-name,.grave-when,.grave-reason,.grave-revive{transition:none}}",
    ] {
        assert!(graveyard.contains(rule), "{rule}");
    }
    let stone = graveyard.split(".grave{").nth(1).unwrap().split('}').next().unwrap();
    assert!(!stone.contains("border-radius") && !graveyard.contains("50% 50%"));
    assert!(
        graveyard.contains(".grave-marker{width:26px;height:26px;"),
        "smaller than the 48px skulls before"
    );
    assert!(
        !graveyard.contains("cyan") && !graveyard.contains("8cdacb"),
        "greys and purples only"
    );
    // One scene: no dot grid behind the trees, no card borders between halves,
    // and a plain flat line (no gradient or glow) with room above it.
    assert!(graveyard.contains(".graveyard{margin-top:36px;padding:20px 0 18px;border-top:1px solid var(--line);"));
    assert!(!graveyard.contains("gradient"), "no gradients in the scene");
    let tree = css.lines().find(|line| line.starts_with(".process-tree{")).unwrap();
    assert!(!tree.contains("radial-gradient") && !tree.contains("cyan") && !tree.contains("8cdacb"));
    assert!(!graveyard.contains(".graveyard{margin-top:44px;padding-top:26px;border-top"));
}
