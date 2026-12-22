//! Operator view of persistent services: what runs, where, and how much it uses.
//! Engine queries run on a bounded snapshot outside the state lock, and only for
//! containers whose identity was verified first.
use super::*;
use crate::store::Store;
use control_effect::spawn::{Spawner, Start};
use control_web::factory::STOP_SERVICE_CONFIRM as STOP_CONFIRM;
use std::{collections::HashSet, time::Instant};

const RECENT_STOPPED: usize = 5;
const PROCESSES: usize = 20;
const BUDGET: Duration = Duration::from_secs(3);

/// `spawner` starts the engine reads the live view waits on within its budget.
pub(crate) fn http(
    shared: &Store,
    spawner: &Spawner,
    method: &str,
    path: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
) -> Option<crate::server::routes::Response> {
    use crate::server::routes::Response;
    if path == "/tools/services/live" {
        let body = if method == "GET" {
            live(shared, spawner)
        } else {
            Err(fail("Use GET"))
        };
        let response = match body {
            Ok(body) => Response::built(
                "200 OK",
                "application/json",
                body.as_bytes(),
                "",
                control_http::Policy::Page,
            ),
            Err(error) => Response::built(
                "400 Bad Request",
                "text/plain",
                error.to_string().as_bytes(),
                "",
                control_http::Policy::Page,
            ),
        };
        return Some(response);
    }
    if path != "/tools/services" {
        return None;
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let return_chat = fields.get("return_chat").filter(|id| crate::chat::valid_id(id));
    let from_factory = fields.get("return").is_some_and(|place| place == "factory");
    let back = match return_chat {
        Some(chat) => format!("/dm/{chat}"),
        None if from_factory => "/bots/factory".to_owned(),
        None => "/tools/services".to_owned(),
    };
    // Per-card actions return to their card, not the top of the page.
    let place = match (method, return_chat, fields.get("id")) {
        ("POST", None, Some(id)) if !from_factory => shared.read(|state| nearby(state, id)).unwrap_or_default(),
        _ => Vec::new(),
    };
    let result = match method {
        "GET" => render(shared, sidebar).map(Some),
        "POST" if matches!(fields.get("action").map(String::as_str), Some("delete" | "cleanup")) => {
            let id = fields
                .get("id")
                .filter(|_| fields.get("action").map(String::as_str) == Some("delete"));
            clean_up(shared, id.map(String::as_str)).map(|()| None)
        }
        "POST" => fields
            .get("id")
            .ok_or_else(|| fail("Missing service ID"))
            .and_then(|id| request_stop(shared, id, crate::storage::submit))
            .map(|()| None),
        _ => Err(fail("Use GET or POST")),
    };
    let response = match result {
        Ok(Some(page)) => Response::built(
            "200 OK",
            "text/html; charset=utf-8",
            page.as_bytes(),
            "",
            control_http::Policy::Client,
        ),
        Ok(None) => {
            let anchor = shared.read(|state| fragment(state, &place)).unwrap_or_default();
            Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: {back}{anchor}\r\n"),
                control_http::Policy::Page,
            )
        }
        Err(error) => Response::built(
            "400 Bad Request",
            "text/html; charset=utf-8",
            crate::error_page(&error.to_string(), &back).as_bytes(),
            "",
            control_http::Policy::Page,
        ),
    };
    Some(response)
}

/// The operator's stop: the same transition an owning agent's stop makes. Ports
/// bound to the service lose authorization with it.
/// The page's stop: the supervisor stops the container once the request is
/// durable (tests script the disk).
fn request_stop(
    shared: &Store,
    id: &str,
    submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> io::Result<()> {
    shared
        .staged_with(|state, stage| stop(state, id, now(), |state| stage.save(state)), submit)?
        .wait()?
}
pub(crate) fn stop(
    state: &mut State,
    id: &str,
    time: u64,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<()> {
    let index = state
        .services
        .iter()
        .position(|service| service.resource.id.as_str() == id && service.resource.phase.reserves_capacity())
        .ok_or_else(|| fail("No active service with that ID"))?;
    if matches!(state.services[index].resource.phase, Phase::Stopping { .. }) {
        return Ok(());
    }
    transition(state, index, Event::Stop(StopReason::Requested), time, save).map(|_| ())
}

/// `/services [stop ID|all]` in a chat: lists or stops the live services of the
/// chat's task tree (its top-level chat and every chat spawned beneath it), as
/// the services page would. Only services of the chat's actor; the operator
/// sees all of the tree's. IDs match exactly or by a unique prefix, with or
/// without `svc-`. Workspaces are always kept.
pub(crate) fn command(
    state: &mut State,
    chat: &str,
    option: &str,
    time: u64,
    save: impl Fn(&mut State) -> io::Result<()>,
) -> Result<String, &'static str> {
    let session = state
        .chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Chat not found.")?;
    identity::authorize(&session.actor, Action::Task)?;
    let actor = session.actor.clone();
    let team = crate::chat::Lineage::of(&state.chats).team(chat);
    let live = state
        .services
        .iter()
        .filter(|service| service.live() && team.contains(service.resource.owner.chat.as_str()))
        .filter(|service| actor == Actor::LocalOperator || service.actor == actor)
        .collect::<Vec<_>>();
    let mut words = option.split_whitespace();
    let ids = match (words.next(), words.next(), words.next()) {
        (None | Some("list"), None, _) => return Ok(team_list(state, chat, &live)),
        (Some("stop"), Some("all"), None) => live
            .iter()
            .filter(|service| !matches!(service.resource.phase, Phase::Stopping { .. }))
            .map(|service| service.resource.id.as_str().to_owned())
            .collect::<Vec<_>>(),
        (Some("stop"), Some(wanted), None) => {
            let wanted = wanted.strip_prefix("svc-").unwrap_or(wanted);
            let found = live
                .iter()
                .filter(|service| {
                    service
                        .resource
                        .id
                        .as_str()
                        .trim_start_matches("svc-")
                        .starts_with(wanted)
                })
                .collect::<Vec<_>>();
            match found.as_slice() {
                [service] => vec![service.resource.id.as_str().to_owned()],
                [] => return Err("No running service of this DM's team has that ID. Use /services to list them."),
                _ => return Err("That ID prefix matches several services. Use more of the ID shown by /services."),
            }
        }
        _ => return Err("Use /services, /services stop ID or /services stop all."),
    };
    if ids.is_empty() {
        return Ok("No running services to stop in this DM's team.".into());
    }
    for id in &ids {
        stop(state, id, time, &save).map_err(|_| "Could not save the stop. Try again.")?;
    }
    Ok(format!(
        "Stopping {}. Containers are removed; each DM's /workspace is kept. /services shows progress.",
        ids.join(", ")
    ))
}
fn team_list(state: &State, chat: &str, live: &[&Service]) -> String {
    if live.is_empty() {
        return "No running services in this DM's team. Stopped services free their capacity automatically; /tools/services lists recent ones.".into();
    }
    let rows = live
        .iter()
        .map(|service| {
            let owner = service.resource.owner.chat.as_str();
            let owner = if owner == chat {
                "this DM".to_owned()
            } else {
                crate::callsigns::name_or_id(&state.chats, owner).into_owned()
            };
            format!(
                "- {} · {} · {} ({}) · {owner} · {}",
                service.resource.id.as_str(),
                service.phase_name(),
                service.shape_name(),
                service.reservation().name(),
                service.label()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Services of this DM's team ({}):\n{rows}\nStop one with /services stop ID (a unique prefix is enough) or all with /services stop all. /workspace volumes are kept.",
        live.len()
    )
}

/// Removes stopped service records before their workspaces are deleted: every
/// stopped record of the named stopped service's DM, or all stopped records.
/// Live services are never touched, and a DM with a live service keeps its
/// workspace in use, so naming one of its services is refused. Returns the
/// chats that still have services, whose workspaces stay, and the named DM.
/// Stopped records need no other clean-up: they hold no capacity and the
/// oldest are dropped automatically when records run out.
pub(crate) fn forget(
    state: &mut State,
    id: Option<&str>,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<(HashSet<String>, Option<String>)> {
    let chat = match id {
        Some(id) => {
            let chat = state
                .services
                .iter()
                .find(|s| !s.live() && s.resource.id.as_str() == id)
                .ok_or_else(|| fail("Only a stopped service's workspace can be deleted"))?
                .resource
                .owner
                .chat
                .as_str()
                .to_owned();
            if state
                .services
                .iter()
                .any(|s| s.live() && s.resource.owner.chat.as_str() == chat)
            {
                return Err(fail(
                    "This DM still has a running service using its /workspace; stop it first",
                ));
            }
            Some(chat)
        }
        None => None,
    };
    let removable = |service: &Service| {
        !service.live()
            && chat
                .as_deref()
                .is_none_or(|chat| service.resource.owner.chat.as_str() == chat)
    };
    let previous = state.services.clone();
    state.services.retain(|service| !removable(service));
    if let Err(error) = save(state) {
        state.services = previous;
        return Err(error);
    }
    let keep = state
        .services
        .iter()
        .map(|service| service.resource.owner.chat.as_str().to_owned())
        .collect();
    Ok((keep, chat))
}
/// Records change under the lock; engine volume removal runs after it is
/// released, once the change is durable.
fn clean_up(shared: &Store, id: Option<&str>) -> io::Result<()> {
    clean_up_with(shared, id, crate::storage::submit, |keep, chat| {
        let node = crate::config::node_id().map_err(fail)?;
        Ok(workspace::remove_unused(crate::engine::isolation(), &node, keep, chat, false).1)
    })
}
/// `clean_up` with the stage and the volume removal passed in (tests script
/// the disk and see whether volumes go). `remove` answers its failures.
fn clean_up_with(
    shared: &Store,
    id: Option<&str>,
    submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
    remove: impl FnOnce(&HashSet<String>, Option<&str>) -> io::Result<Vec<String>>,
) -> io::Result<()> {
    // The volumes go only once their records are durably forgotten.
    let (keep, chat) = shared
        .staged_with(|state, stage| forget(state, id, |state| stage.save(state)), submit)?
        .wait()??;
    let failures = remove(&keep, chat.as_deref())?;
    if failures.is_empty() {
        Ok(())
    } else {
        Err(fail(format!(
            "Stopped records were removed, but some workspaces remain: {}",
            failures.join("; ")
        )))
    }
}
const DELETE_CONFIRM: &str = "Delete this DM's retained /workspace? Its files are lost and cannot be recovered.";
const CLEANUP_CONFIRM: &str =
    "Delete the retained /workspace of every DM with no running service? Their files are lost and cannot be recovered.";

struct Live {
    stats: Option<control_isolation::Stats>,
    processes: Vec<control_isolation::Process>,
}

/// The page renders from state at once; engine reads arrive through `live`,
/// which the web client fetches after the page is shown. Everything derived
/// from state sits inside the `data-live-refresh` region, which the client
/// re-reads from this page on each state-change hint (a stop that finishes,
/// a new service), so a finished stop moves its card to the stopped list
/// without a reload. Stopped services need no clean-up step: they leave the
/// cards, hold no capacity, and old records are dropped automatically.
fn render(shared: &Store, sidebar: crate::Sidebar) -> io::Result<String> {
    shared.read(|state| -> io::Result<String> {
        let services = listed(state);
        let budget = budget_bar(&state.services);
        let cards = services.iter().filter(|s| s.live()).map(card).collect::<String>();
        let empty = if cards.is_empty() {
            "<p class='muted'>No running services. Agents start them from a DM.</p>"
        } else {
            ""
        };
        let busy = state
            .services
            .iter()
            .filter(|s| s.live())
            .map(|s| s.resource.owner.chat.as_str())
            .collect::<HashSet<_>>();
        let stopped = stopped_list(&services, &busy);
        let shapes = shapes_details();
        let dms = crate::navigation::SidebarDms::of(state, "");
        let page = crate::shell_with_dms(
            "tool-page",
            &format!(
                "<h2>Persistent services</h2><div data-live-src='/tools/services/live' data-live-refresh>{budget}{empty}{cards}{stopped}{shapes}</div>"
            ),
            sidebar,
            &dms,
        );
        Ok(crate::web_assets::with_client(&page))
    })?
}
/// Recent stopped services as compact rows. A DM's retained /workspace can be
/// deleted from its newest stopped row once none of its services runs.
fn stopped_list(services: &[Service], busy: &HashSet<&str>) -> String {
    let mut offered = HashSet::new();
    let rows = services.iter().filter(|s| !s.live()).map(|service| {
        let resource = &service.resource;
        let chat = resource.owner.chat.as_str();
        let link = if crate::chat::valid_id(chat) { format!(" · <a href='/dm/{chat}'>Conversation</a>") } else { String::new() };
        let diagnostic = if service.diagnostic.is_empty() { String::new() } else { format!(" · {}", crate::escape(&service.diagnostic)) };
        let delete = if workspace::Workspace::of(service).is_some() && !busy.contains(chat) && offered.insert(chat) {
            format!("<form class='decision-form' method='post' action='/tools/services' data-confirm=\"{DELETE_CONFIRM}\"><input type='hidden' name='action' value='delete'><input type='hidden' name='id' value='{}'><button>Delete /workspace</button></form>", crate::escape(resource.id.as_str()))
        } else { String::new() };
        format!("<li id='{}'><code>{}</code> <span class='muted'>· {} · {}{link}{diagnostic}</span>{delete}</li>",
            crate::escape(resource.id.as_str()), crate::escape(&service.label()), phase(&resource.phase), crate::escape(resource.id.as_str()))
    }).collect::<String>();
    if rows.is_empty() {
        return String::new();
    }
    format!(
        "<section class='record service-record service-stopped'><h3>Recently stopped</h3><p class='muted'>Stopped services hold no capacity and need no clean-up. Each DM's /workspace is kept until deleted.</p><ul>{rows}</ul><form class='decision-form' method='post' action='/tools/services' data-confirm=\"{CLEANUP_CONFIRM}\"><input type='hidden' name='action' value='cleanup'><button>Delete unused workspaces</button></form></section>"
    )
}
fn listed(state: &State) -> Vec<Service> {
    shown(state).map(snapshot).collect()
}
/// The services the page shows as cards, in page order.
fn shown(state: &State) -> impl Iterator<Item = &Service> {
    let active = state
        .services
        .iter()
        .rev()
        .filter(|s| s.resource.phase.reserves_capacity());
    let stopped = state
        .services
        .iter()
        .rev()
        .filter(|s| !s.resource.phase.reserves_capacity())
        .take(RECENT_STOPPED);
    active.chain(stopped)
}
/// Card IDs nearest the acted-on one: itself, then later cards, then earlier
/// ones. Taken before an action so its redirect can find the same place even
/// when the card is removed or leaves the page. IDs come from state only.
fn nearby(state: &State, id: &str) -> Vec<String> {
    let ids = shown(state)
        .map(|service| service.resource.id.as_str())
        .collect::<Vec<_>>();
    let Some(index) = ids.iter().position(|shown| *shown == id) else {
        return Vec::new();
    };
    ids[index..]
        .iter()
        .chain(ids[..index].iter().rev())
        .map(|id| (*id).to_owned())
        .collect()
}
/// The URL fragment of the first of `nearby` still shown, or none (page top).
fn fragment(state: &State, nearby: &[String]) -> String {
    let ids = shown(state)
        .map(|service| service.resource.id.as_str())
        .collect::<HashSet<_>>();
    nearby
        .iter()
        .find(|id| ids.contains(id.as_str()))
        .map(|id| format!("#{id}"))
        .unwrap_or_default()
}
/// Live usage per service ID as HTML fragments, read outside the state lock.
fn live(shared: &Store, spawner: &Spawner) -> io::Result<String> {
    let services = shared.read(listed)?;
    let fragments = observe(spawner, &services)
        .iter()
        .map(|(id, live)| (id.clone(), Value::String(usage(live))))
        .collect::<serde_json::Map<_, _>>();
    Ok(Value::Object(fragments).to_string())
}

/// The binding snapshot plus the diagnostic the page shows.
fn snapshot(service: &Service) -> Service {
    let mut snapshot = service.binding_snapshot();
    snapshot.diagnostic.clone_from(&service.diagnostic);
    snapshot
}

/// Verified running containers only. Inventory, then stats and process listings
/// in parallel, share one budget; failed or late engine reads leave a card
/// without live data.
fn observe(spawner: &Spawner, services: &[Service]) -> HashMap<String, Live> {
    let Ok(node) = crate::config::node_id() else {
        return HashMap::new();
    };
    let running = services
        .iter()
        .filter(|s| matches!(s.resource.phase, Phase::Running(_)))
        .collect::<Vec<_>>();
    if running.is_empty() {
        return HashMap::new();
    }
    let deadline = Instant::now() + BUDGET;
    let isolation = crate::engine::isolation();
    let job: Job<io::Result<HashMap<String, Inspection>>> = Box::new(move || inventory(isolation, &node));
    let Some(Ok(inventory)) = gather(spawner, vec![(String::new(), job)], deadline).remove("") else {
        return HashMap::new();
    };
    let verified = running
        .into_iter()
        .filter_map(|service| {
            let id = service.resource.phase.container()?;
            verify(service, inventory.get(id.as_str())?).ok()?;
            Some((service.resource.id.as_str().to_owned(), id.as_str().to_owned()))
        })
        .collect::<Vec<_>>();
    enum Read {
        Stats(HashMap<String, control_isolation::Stats>),
        Processes(Vec<control_isolation::Process>),
    }
    let ids = verified
        .iter()
        .map(|(_, container)| container.clone())
        .collect::<Vec<_>>();
    let mut jobs: Vec<(String, Job<Read>)> = vec![(
        String::new(),
        Box::new(move || {
            let ids = ids
                .iter()
                .map(|id| control_isolation::ContainerId::from(id.as_str()))
                .collect::<Vec<_>>();
            Read::Stats(isolation.stats(&ids.iter().collect::<Vec<_>>()).unwrap_or_default())
        }),
    )];
    for (service, container) in &verified {
        let container = container.clone();
        jobs.push((
            service.clone(),
            Box::new(move || {
                Read::Processes(
                    isolation
                        .top(&container.as_str().into())
                        .map(|top| top.into_iter().take(PROCESSES).collect())
                        .unwrap_or_default(),
                )
            }),
        ));
    }
    let mut reads = gather(spawner, jobs, deadline);
    let mut stats = match reads.remove("") {
        Some(Read::Stats(stats)) => stats,
        _ => HashMap::new(),
    };
    verified
        .into_iter()
        .map(|(service, container)| {
            let processes = match reads.remove(&service) {
                Some(Read::Processes(processes)) => processes,
                _ => Vec::new(),
            };
            (
                service,
                Live {
                    stats: stats.remove(&container),
                    processes,
                },
            )
        })
        .collect()
}

type Job<T> = Box<dyn FnOnce() -> T + Send>;
/// Starts every job and keeps the results that arrive before the deadline.
/// Late jobs finish in the background within their own engine timeout; a job
/// the spawner refuses is dropped and its key stays missing.
fn gather<T: Send + 'static>(spawner: &Spawner, jobs: Vec<(String, Job<T>)>, deadline: Instant) -> HashMap<String, T> {
    let (sender, results) = std::sync::mpsc::channel();
    spawner.run_all(jobs.into_iter().map(|(key, job)| {
        let sender = sender.clone();
        Start::job(None, move || {
            let _ = sender.send((key, job()));
        })
    }));
    drop(sender);
    let mut collected = HashMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match results.recv_timeout(left) {
            Ok((key, value)) => {
                collected.insert(key, value);
            }
            Err(_) => break,
        }
    }
    collected
}

pub(super) fn phase(phase: &Phase) -> &'static str {
    match phase {
        Phase::Requested => "Requested",
        Phase::Creating => "Creating",
        Phase::Starting(_) => "Starting",
        Phase::Running(_) => "Running",
        Phase::Stopping { .. } => "Stopping",
        Phase::Stopped(StopReason::Failed) => "Failed",
        Phase::Stopped(_) => "Stopped",
        Phase::Fenced { .. } => "Fenced",
    }
}

fn usage(live: &Live) -> String {
    let stats = live
        .stats
        .as_ref()
        .map(|stats| {
            format!(
                "<p><span class='muted'>Live usage</span> · CPU {} · Memory {} · {} processes</p>",
                crate::escape(&stats.cpu),
                crate::escape(&stats.memory),
                crate::escape(&stats.pids)
            )
        })
        .unwrap_or_default();
    if live.processes.is_empty() {
        return stats;
    }
    let rows = live
        .processes
        .iter()
        .map(|process| {
            format!(
                "<tr><td>{}</td><td>{}</td><td><code>{}</code></td></tr>",
                crate::escape(&process.pid),
                crate::escape(&process.user),
                crate::escape(&process.command.chars().take(200).collect::<String>())
            )
        })
        .collect::<String>();
    format!(
        "{stats}<table><thead><tr><th>PID</th><th>User</th><th>Command</th></tr></thead><tbody>{rows}</tbody></table>"
    )
}

fn memory_label(bytes: u64) -> String {
    if bytes.is_multiple_of(compute::GIB) {
        format!("{} GiB", bytes / compute::GIB)
    } else {
        format!("{} MiB", bytes / (1024 * 1024))
    }
}

/// RAM, CPU and process limits without the size name.
fn limits_label(limits: compute::Limits, pids: u64) -> String {
    format!(
        "{} RAM · {} CPU{} · {pids} processes",
        memory_label(limits.memory_bytes),
        limits.cpus,
        if limits.cpus == 1 { "" } else { "s" }
    )
}

fn budget_bar(services: &[Service]) -> String {
    let used = compute::reserved(services);
    let capacity = compute::capacity();
    let running = services.iter().filter(|s| s.live()).count();
    format!(
        "<div class='service-budget'><span><strong>Reserved:</strong> {} / {} · {} / {} CPUs</span><span class='muted'>{running} running</span></div>",
        memory_label(used.memory_bytes),
        memory_label(capacity.memory_bytes),
        used.cpus,
        capacity.admitted_cpus(),
    )
}

fn shapes_details() -> String {
    let rows = compute::SHAPES
        .map(|shape| {
            let limits = shape.limits();
            format!(
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
                shape.name(),
                memory_label(limits.memory_bytes),
                limits.cpus,
                shape.default_reservation().name(),
            )
        })
        .join("");
    format!(
        "<details class='record vault-details'><summary>Resource shapes</summary><table><thead><tr><th>Shape</th><th>RAM cap</th><th>CPU cap</th><th>Default tier</th></tr></thead><tbody>{rows}</tbody></table></details>"
    )
}

fn card(service: &Service) -> String {
    let resource = &service.resource;
    let command = service
        .command
        .0
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect::<String>();
    let lease = if resource.lease.is_until_stopped() {
        "until stopped".to_owned()
    } else {
        format!(
            "lease ends in {} min",
            resource.lease.expires().saturating_sub(now()) / 60
        )
    };
    let mut storage = match service.storage {
        Storage::Memory => "memory storage".to_owned(),
        Storage::Disk { limit_mb: Some(limit) } | Storage::Workspace { limit_mb: Some(limit) } => {
            format!("disk layer, {limit} MB")
        }
        Storage::Disk { limit_mb: None } | Storage::Workspace { limit_mb: None } => "disk storage".to_owned(),
    };
    if matches!(service.storage, Storage::Workspace { .. }) {
        storage.push_str(" · /workspace retained for this chat");
    }
    let chat = resource.owner.chat.as_str();
    let links = [
        crate::chat::valid_id(chat).then(|| format!("<a href='/dm/{chat}'>Conversation</a>")),
        resource.phase.container().map(|id| {
            format!(
                "container {}",
                crate::escape(&id.as_str().chars().take(12).collect::<String>())
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let links = if links.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", links.join(" · "))
    };
    let image = resource
        .image
        .as_str()
        .trim_start_matches("sha256:")
        .chars()
        .take(12)
        .collect::<String>();
    let live = if matches!(resource.phase, Phase::Running(_)) {
        format!(
            "<div class='service-live' data-live='{}'><p class='muted'>Live usage loading…</p></div>",
            crate::escape(resource.id.as_str())
        )
    } else {
        String::new()
    };
    let diagnostic = if service.diagnostic.is_empty() {
        String::new()
    } else {
        format!("<p class='muted'>{}</p>", crate::escape(&service.diagnostic))
    };
    // Stopped services are listed by `stopped_list`, not as cards.
    let action = if resource.phase.reserves_capacity() && !matches!(resource.phase, Phase::Stopping { .. }) {
        format!(
            "<form class='decision-form' method='post' action='/tools/services' data-confirm=\"{STOP_CONFIRM}\"><input type='hidden' name='id' value='{}'><button>Stop service</button></form>",
            crate::escape(resource.id.as_str())
        )
    } else {
        String::new()
    };
    let size = service.shape.map_or("default", compute::Shape::name);
    let tier = service.reservation().name();
    let limits = limits_label(service.limits(), service.pids_limit());
    format!(
        "<article class='record service-record' id='{}'><div class='service-head'><h3><code>{}</code></h3><span class='tag'>{size} · {tier}</span></div><p class='service-meta'><strong>{}</strong> · {limits} · <span title='{}'>{}</span> (<code>{}</code>) · {storage} · {lease}</p>{links}{live}{diagnostic}{action}</article>",
        crate::escape(resource.id.as_str()),
        crate::escape(&command),
        phase(&resource.phase),
        service.profile.toolset(),
        service.profile.label(),
        crate::escape(&image),
    )
}

#[cfg(test)]
mod tests;
