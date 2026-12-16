//! Chat-owned, bounded offline services. Attempts only attach; a pure core
//! reducer decides effects, and one supervisor interprets durable intents.
pub(crate) mod accelerators;
mod commands;
mod compute;
mod copy;
pub(crate) mod operator;
mod page;
pub(crate) use page::command;
pub(crate) use page::http;
#[cfg(test)]
pub(crate) use page::stop;
mod tools;
mod workspace;
/// Return (eligible on dry run or removed on apply, failures).
pub(crate) fn prune_unused_workspaces(keep: &std::collections::HashSet<String>, dry_run: bool) -> (usize, usize) {
    let Ok(node) = crate::config::node_id() else {
        return (0, 1);
    };
    let (count, failures) = workspace::remove_unused(crate::engine::isolation(), &node, keep, None, dry_run);
    (count, failures.len())
}
pub(crate) use commands::activity as command_activity;
pub(crate) use commands::finished as finished_commands;
pub(crate) use commands::{ProbeOutput, probe_target};
pub use tools::{ServiceCall, ServiceOps, Tools};
/// [`commands::probe`] on the node's engine, for observations and scores.
pub(crate) fn probe(
    spawner: &Spawner,
    service: &Service,
    command: &str,
    owner: &str,
    timeout: Duration,
) -> io::Result<ProbeOutput> {
    commands::probe(spawner, crate::engine::isolation(), service, command, owner, timeout)
}
use crate::runtime::RunStatus;
use crate::storage::Saving;
use crate::store::{Staging, Store};
use crate::{
    State,
    chat::Lineage,
    identity::{self, Action, Actor},
    tool_registry::AttemptRef,
};
#[cfg(test)]
pub(crate) use commands::enqueue_test as enqueue_test_command;
use control_core::resources::*;
use control_effect::spawn::{Kind, Spawner, Task};
use control_isolation::{
    Access, Exec, ExecSpec, Isolation, Limits, Logs, Mount, Network, RunSpec, Select, Size, Source, States, Stream,
    Streams, Target, Tmpfs, User,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const MAX_RECORDS: usize = 128;
const OUTPUT: usize = 16000;
/// A caller's latest executions a status or attach result lists.
const OWN_EXECUTIONS: usize = 8;
fn fail(s: impl ToString) -> io::Error {
    io::Error::other(s.to_string())
}
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct CommandText(Arc<str>);
impl TryFrom<String> for CommandText {
    type Error = io::Error;
    fn try_from(s: String) -> io::Result<Self> {
        if s.trim().is_empty() || s.len() > 16000 || s.contains('\0') {
            Err(fail("Command must contain 1–16000 bytes without NUL"))
        } else {
            Ok(Self(s.into()))
        }
    }
}
impl<'de> Deserialize<'de> for CommandText {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.try_into().map_err(serde::de::Error::custom)
    }
}
/// Missing durable fields mean the original tmpfs layout. Never reinterpret a
/// running legacy container when the operator upgrades Control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Storage {
    #[default]
    Memory,
    /// Legacy disk layout: all writable files belong to the container layer.
    Disk { limit_mb: Option<NonZeroU32> },
    /// Disposable layer plus a retained, chat-owned /workspace mount.
    Workspace { limit_mb: Option<NonZeroU32> },
}
impl Storage {
    fn is_memory(&self) -> bool {
        *self == Self::Memory
    }
    fn limit_mb(self) -> Option<NonZeroU32> {
        match self {
            Self::Disk { limit_mb } | Self::Workspace { limit_mb } => limit_mb,
            Self::Memory => None,
        }
    }
    /// The engine's storage options, as it reports them back.
    fn options(self) -> HashMap<String, String> {
        self.limit_mb()
            .map(|limit| ("size".to_owned(), format!("{limit}M")))
            .into_iter()
            .collect()
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub resource: Resource,
    origin: Origin,
    actor: Actor,
    command: CommandText,
    uid: NonZeroU32,
    gid: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    workspace_exec: bool,
    #[serde(default, skip_serializing_if = "crate::worker_profile::Profile::is_lite")]
    profile: crate::worker_profile::Profile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shape: Option<compute::Shape>,
    /// Explicit raw memory cap in bytes when requested without a named shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_bytes_override: Option<u64>,
    /// Explicit raw CPU cap when requested without a named shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpus_override: Option<u64>,
    /// Explicit operator-approved non-privileged GPU device grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gpu: Option<control_isolation::GpuGrant>,
    #[serde(default, skip_serializing_if = "compute::Reservation::is_reserved")]
    reservation: compute::Reservation,
    /// Captured at admission; absent on records that predate shape-derived limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pids_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Storage::is_memory")]
    storage: Storage,
    #[serde(default)]
    diagnostic: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    executions: Vec<commands::Execution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    command_receipts: Vec<commands::Receipt>,
}

/// Captured at a trusted delegation transition, never accepted as tool input.
/// Grants bind one exact resource generation and preserve its original owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    id: ResourceId,
    owner: control_core::resources::Owner,
    generation: control_core::resources::Generation,
}
impl Grant {
    pub(crate) fn matches(&self, service: &Service) -> bool {
        self.id == service.resource.id
            && self.owner == service.resource.owner
            && self.generation == service.resource.generation
    }
}
/// What service authorization reads: the services, the runs that call them
/// and the chats' lineage, which decides team membership. Read-only, so a
/// decision made from it cannot change state.
#[derive(Clone, Copy)]
pub(crate) struct ServiceAuthority<'a> {
    services: &'a [Service],
    runs: &'a crate::runtime::Runs,
    lineage: Lineage<'a>,
}
impl<'a> ServiceAuthority<'a> {
    pub(crate) fn of(state: &'a State) -> Self {
        Self {
            services: &state.services,
            runs: &state.runtime.runs,
            lineage: Lineage::of(&state.chats),
        }
    }
}
/// Whether `run` may use `service`: its own or granted services, and every
/// service of its team. A service belongs to the work, not to the chat that
/// happened to start it, so a teammate needs no grant.
pub(crate) fn accessible(lineage: Lineage<'_>, service: &Service, node: &NodeId, run: &crate::runtime::Run) -> bool {
    direct(service, node, run) || teammate(lineage, service, node, run)
}
/// Owned by `run`'s chat or granted to it: what it may share onward.
pub(crate) fn direct(service: &Service, node: &NodeId, run: &crate::runtime::Run) -> bool {
    service.resource.owner.node == *node
        && service.actor == run.actor
        && !crate::delegation::is_judge(run)
        && (run.chat_id.as_deref() == Some(service.resource.owner.chat.as_str())
            || run.resource_grants.iter().any(|grant| grant.matches(service)))
}
/// A teammate in the same task tree (its top-level chat and every chat
/// spawned beneath it), with the same actor and node. Judges never qualify.
pub(crate) fn teammate(lineage: Lineage<'_>, service: &Service, node: &NodeId, run: &crate::runtime::Run) -> bool {
    service.resource.owner.node == *node
        && service.actor == run.actor
        && !crate::delegation::is_judge(run)
        && run
            .chat_id
            .as_deref()
            .is_some_and(|chat| lineage.team_root(chat) == lineage.team_root(service.resource.owner.chat.as_str()))
}
/// The index of service `id` that `run` may act on.
fn target(authority: ServiceAuthority<'_>, node: &NodeId, run: &crate::runtime::Run, id: &str) -> io::Result<usize> {
    authority
        .services
        .iter()
        .position(|service| service.resource.id.as_str() == id && accessible(authority.lineage, service, node, run))
        .ok_or_else(|| fail("Service is not owned by this chat or its team"))
}
pub(crate) fn grants(authority: ServiceAuthority<'_>, run: &crate::runtime::Run) -> Vec<Grant> {
    authority
        .services
        .iter()
        .filter(|service| accessible(authority.lineage, service, &service.resource.owner.node, run))
        .map(Service::grant)
        .collect()
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    run: RunId,
    attempt: AttemptId,
}
impl Service {
    pub(crate) fn grant(&self) -> Grant {
        Grant {
            id: self.resource.id.clone(),
            owner: self.resource.owner.clone(),
            generation: self.resource.generation,
        }
    }
    pub(crate) fn binding_snapshot(&self) -> Self {
        Self {
            resource: self.resource.clone(),
            origin: self.origin.clone(),
            actor: self.actor.clone(),
            command: self.command.clone(),
            uid: self.uid,
            gid: self.gid,
            workspace_exec: self.workspace_exec,
            profile: self.profile,
            shape: self.shape,
            memory_bytes_override: self.memory_bytes_override,
            cpus_override: self.cpus_override,
            gpu: self.gpu.clone(),
            reservation: self.reservation,
            pids_limit: self.pids_limit,
            storage: self.storage,
            diagnostic: String::new(),
            output: String::new(),
            exit_code: None,
            executions: Vec::new(),
            command_receipts: Vec::new(),
        }
    }
    pub(crate) fn owned_by(&self, node: &NodeId, chat: &str, actor: &Actor) -> bool {
        self.resource.owner.node == *node && self.resource.owner.chat.as_str() == chat && self.actor == *actor
    }
    fn name(&self) -> String {
        format!(
            "control-service-{}-{}",
            self.resource.id.as_str(),
            self.resource.generation.get()
        )
    }
    fn readonly_root(&self) -> bool {
        self.storage == Storage::Memory && self.profile.readonly_root()
    }
    fn limits(&self) -> compute::Limits {
        let base = compute::limits(self.shape, self.profile);
        compute::Limits {
            memory_bytes: self.memory_bytes_override.unwrap_or(base.memory_bytes),
            cpus: self.cpus_override.unwrap_or(base.cpus),
        }
    }
    fn reservation(&self) -> compute::Reservation {
        self.reservation
    }
    fn reservation_weight(&self) -> compute::Limits {
        self.reservation.weight(self.limits())
    }
    /// The one process limit used to create and to verify the container. Records
    /// without a captured value were created with the profile default; keeping it
    /// means a changed formula or setting never fences a live service.
    /// The numeric owner its processes run as.
    fn user(&self) -> User {
        User {
            uid: self.uid.get(),
            gid: self.gid,
        }
    }
    fn pids_limit(&self) -> u64 {
        self.pids_limit.unwrap_or_else(|| self.profile.service_pids())
    }
    /// Commands still running inside this service, for the process tree.
    pub(crate) fn running_commands(&self) -> Vec<String> {
        self.executions
            .iter()
            .filter_map(commands::Execution::running_label)
            .collect()
    }
    pub(crate) fn label(&self) -> String {
        self.command
            .0
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect()
    }
    pub(crate) fn live(&self) -> bool {
        self.resource.phase.reserves_capacity()
    }
    pub(crate) fn shape_name(&self) -> &'static str {
        self.shape.map_or("default", compute::Shape::name)
    }
    pub(crate) fn phase_name(&self) -> &'static str {
        page::phase(&self.resource.phase)
    }
    fn summary(&self) -> Value {
        let mut value = json!({"service_id":self.resource.id,"platform":format!("linux/{}", std::env::consts::ARCH),"shape":self.shape,"reservation":self.reservation,"limits":self.limits(),"pids_limit":self.pids_limit(),"phase":self.resource.phase,"scope":self.resource.scope,"storage":self.storage,"workspace":workspace::Workspace::of(self).map(|workspace|json!({"path":"/workspace","volume":workspace.name(),"retained_on_removal":true,"shared_with":"same_chat_services"})),"workspace_executable":self.workspace_exec,"expires_unix":(!self.resource.lease.is_until_stopped()).then(||self.resource.lease.expires()),"until_stopped":self.resource.lease.is_until_stopped(),"diagnostic":self.diagnostic,"output":self.output,"exit_code":self.exit_code,"executions":self.executions.iter().map(|e|e.brief()).collect::<Vec<_>>()});
        if let Some(gpu) = &self.gpu {
            value["gpu"] = json!(gpu);
        }
        value
    }
    /// What the calling run needs to act on this service: its state and
    /// limits, its ports and watches, and its chat's latest executions. `node`
    /// keeps the full record, every caller's executions included.
    fn view(&self, state: &State, run: &str, node: bool) -> Value {
        let mut value = self.summary();
        let ports = crate::ports::of_service(&state.ports, &self.resource.id);
        if !ports.is_empty() {
            value["ports"] = json!(ports);
        }
        let watches = state
            .watches
            .iter()
            .filter(|w| {
                !w.stopped && w.service == self.resource.id.as_str() && w.generation == self.resource.generation.get()
            })
            .map(|w| json!({"watch_id":w.id,"name":w.name,"active":w.active()}))
            .collect::<Vec<_>>();
        if !watches.is_empty() {
            value["watches"] = json!(watches);
        }
        if node {
            return value;
        }
        let Some(map) = value.as_object_mut() else { return value };
        // Fixed for every service (offline, no host mounts) or empty.
        map.remove("scope");
        // A live phase's container ID is for operators; stop reasons stay.
        if matches!(self.resource.phase, Phase::Starting(_) | Phase::Running(_)) {
            map.insert("phase".into(), json!(self.phase_name()));
        }
        map.retain(|key, v| !(v.is_null() || v == "" || (key == "until_stopped" && v == false)));
        if map.get("storage").is_some_and(|s| s["limit_mb"].is_null()) {
            map.remove("storage");
        }
        if map.contains_key("workspace") {
            map.insert("workspace".into(), json!("/workspace (retained volume)"));
        }
        // The caller's chat's executions, from this turn or earlier ones.
        let chat = state.runtime.runs.get(run).and_then(|r| r.chat_id.as_deref());
        let mine = |id: &str| {
            id == run
                || chat.is_some_and(|chat| {
                    state
                        .runtime
                        .runs
                        .get(id)
                        .is_some_and(|r| r.chat_id.as_deref() == Some(chat))
                })
        };
        let own = self.executions.iter().filter(|e| mine(e.run())).collect::<Vec<_>>();
        let skip = own.len().saturating_sub(OWN_EXECUTIONS);
        map.insert(
            "executions".into(),
            json!(own[skip..].iter().map(|e| e.brief()).collect::<Vec<_>>()),
        );
        if skip > 0 {
            map.insert("older_executions".into(), json!(skip));
        }
        let others = self.executions.len() - own.len();
        if others > 0 {
            map.insert("other_chats_executions".into(), json!(others));
        }
        value
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    command: CommandText,
    #[serde(default)]
    shape: Option<compute::Shape>,
    #[serde(default)]
    memory_mb: Option<u64>,
    #[serde(default)]
    cpus: Option<u64>,
    #[serde(default)]
    gpu: Option<control_isolation::GpuGrant>,
    #[serde(default)]
    reservation: Option<compute::Reservation>,
    #[serde(default = "default_lease")]
    lease_seconds: i64,
    #[serde(default)]
    storage_limit_mb: Option<NonZeroU32>,
}
fn default_lease() -> i64 {
    -1
}
fn caller<'a>(
    runs: &'a crate::runtime::Runs,
    run: &str,
    generation: &str,
) -> io::Result<(&'a crate::runtime::Run, &'a str)> {
    let run = runs
        .get(run)
        .filter(|r| r.status == RunStatus::Running)
        .ok_or_else(|| fail("Run is not active"))?;
    identity::authorize(&run.actor, run.action).map_err(fail)?;
    if crate::delegation::is_judge(run)
        || run.attempts.last().and_then(|a| a.workspace_id.as_deref()) != Some(generation)
    {
        return Err(fail("Service request belongs to an inactive or read-only attempt"));
    }
    Ok((
        run,
        run.chat_id.as_deref().ok_or_else(|| fail("Service requires a chat"))?,
    ))
}
/// The caller's active services and ten recent completed ones; node capacity
/// only with `detail`.
fn listing(s: &State, owned: impl Fn(&&Service) -> bool, run: &str, detail: bool) -> Value {
    let services = s
        .services
        .iter()
        .filter(&owned)
        .filter(|service| service.resource.phase.reserves_capacity())
        .chain(
            s.services
                .iter()
                .rev()
                .filter(&owned)
                .filter(|service| !service.resource.phase.reserves_capacity())
                .take(10),
        )
        .map(|service| service.view(s, run, detail))
        .collect::<Vec<_>>();
    if detail {
        json!({"compute":compute::status(&s.services),"services":services})
    } else {
        json!({"services":services})
    }
}
pub(crate) fn execute(
    shared: &Store,
    spawner: &Spawner,
    attempt: &AttemptRef<'_>,
    call: ServiceCall,
) -> io::Result<Value> {
    let (run, generation, nonce) = (attempt.run, attempt.generation, attempt.nonce);
    let node: NodeId = crate::config::node_id().map_err(fail)?.try_into().map_err(fail)?;
    let (stop, list, id, detail) = match call {
        ServiceCall::Start(input) => return start(shared, run, generation, nonce, node, input),
        ServiceCall::Exec(input) => return commands::exec(shared, run, generation, nonce, &node, input),
        ServiceCall::ExecStatus(handle) => return commands::status_wait(shared, run, generation, &node, handle),
        ServiceCall::Copy(input) => return copy::request(shared, attempt, &node, input),
        ServiceCall::Status(id, detail) => (false, true, id, detail),
        ServiceCall::Attach(id, detail) => (false, false, id, detail),
        ServiceCall::Stop(id) => (true, false, id, false),
    };
    // A stop is staged under the lock and answered once durable; a view's
    // engine reads run after the lock is released.
    let viewed = shared
        .staged(|s, stage| -> io::Result<Viewed> {
            let authority = ServiceAuthority::of(s);
            let (active, _) = caller(authority.runs, run, generation)?;
            let owned = |service: &&Service| accessible(authority.lineage, service, &node, active);
            let Some(id) = id else {
                return if list {
                    Ok(Viewed::Answered(listing(s, owned, run, detail)))
                } else {
                    Err(fail("service_id is required"))
                };
            };
            let index = target(authority, &node, active, &id)?;
            if stop {
                let own = direct(&s.services[index], &node, active);
                transition(
                    s,
                    index,
                    Event::Stop(StopReason::Requested),
                    now(),
                    |s| stage.save(s),
                )?;
                let service = &s.services[index];
                // A teammate's stop reveals no output or executions of the owner's chat.
                return Ok(Viewed::Answered(if own {
                    service.view(s, run, false)
                } else {
                    json!({"service_id":service.resource.id,"chat_id":service.resource.owner.chat,"phase":service.phase_name(),"workspace_retained":workspace::Workspace::of(service).is_some()})
                }));
            }
            Ok(Viewed::Live(
                Box::new(s.services[index].binding_snapshot()),
                s.services[index].view(s, run, detail),
            ))
        })?
        .wait()??;
    let (service, mut value) = match viewed {
        Viewed::Answered(mut value) => {
            // Host accelerator probe runs outside the Store lock.
            if list
                && detail
                && let Some(compute) = value.get_mut("compute").and_then(Value::as_object_mut)
            {
                compute.insert("accelerators".into(), json!(accelerators::inventory()));
            }
            return Ok(value);
        }
        Viewed::Live(service, value) => (service, value),
    };
    if let Some(id) = service.resource.phase.container() {
        // Verify identity before reading another process's output.
        let isolation = crate::engine::isolation();
        let inspected = inventory(isolation, service.resource.owner.node.as_str())?;
        if let Some(observation) = inspected.get(id.as_str()) {
            verify(&service, observation)?;
            let output = commands::logs(spawner, isolation, id)?;
            value["output"] = json!(output);
        }
    }
    Ok(value)
}
/// What a service call found under the lock: its answer, or a service whose
/// live output is read after the lock is released.
enum Viewed {
    Answered(Value),
    Live(Box<Service>, Value),
}
fn start(shared: &Store, run: &str, generation: &str, nonce: &str, node: NodeId, input: Input) -> io::Result<Value> {
    let image: ImageId = shared.read(|s| -> io::Result<ImageId> {
        let (active, _) = caller(&s.runtime.runs, run, generation)?;
        active
            .attempts
            .last()
            .and_then(|a| a.image.clone())
            .ok_or_else(|| fail("Missing captured image"))?
            .try_into()
            .map_err(fail)
    })??;
    let isolation = crate::engine::isolation();
    let marker = image_label(isolation, &image, "dev.control.service-runner")?;
    let version = marker.trim().parse::<u8>().unwrap_or(0);
    if !(1..=4).contains(&version) || (input.lease_seconds == -1 && version < 2) {
        return Err(fail(
            "Rebuild worker/Claude images with Nix setup before starting persistent services",
        ));
    }
    let profile = crate::worker_profile::Profile::inspect(isolation, image.as_str())?;
    quota_supported(&input, || isolation.disk_quota())?;
    // Read host accelerator inventory strictly outside the Store lock when admitting a GPU grant.
    let gpu_inventory = input.gpu.as_ref().map(|_| accelerators::inventory());
    shared
        .staged(|s, stage| -> io::Result<Value> {
            // Revalidate the captured image after the engine query outside the state lock.
            if caller(&s.runtime.runs, run, generation)?
                .0
                .attempts
                .last()
                .and_then(|a| a.image.as_deref())
                != Some(image.as_str())
            {
                return Err(fail("Captured service image changed"));
            }
            admit_profile_with_capacity(
                s,
                Request { run, generation, nonce },
                input,
                node,
                now(),
                profile,
                &compute::capacity(),
                gpu_inventory.as_ref(),
                |s| stage.save(s),
            )
        })?
        .wait()?
}
/// A writable-layer cap the engine cannot enforce is refused before admission,
/// so it never reserves capacity and is never silently dropped.
fn quota_supported(input: &Input, quota: impl FnOnce() -> io::Result<bool>) -> io::Result<()> {
    if input.storage_limit_mb.is_some() && !quota()? {
        return Err(fail(
            "storage_limit_mb is unsupported on this node: its container storage driver cannot cap a writable layer. Nothing was started or reserved; retry without storage_limit_mb",
        ));
    }
    Ok(())
}
#[derive(Clone, Copy)]
struct Request<'a> {
    run: &'a str,
    generation: &'a str,
    nonce: &'a str,
}
#[cfg(test)]
fn admit(
    s: &mut State,
    request: Request<'_>,
    input: Input,
    node: NodeId,
    time: u64,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<Value> {
    admit_profile(
        s,
        request,
        input,
        node,
        time,
        crate::worker_profile::Profile::Lite,
        save,
    )
}
#[cfg(test)]
fn admit_profile(
    s: &mut State,
    request: Request<'_>,
    input: Input,
    node: NodeId,
    time: u64,
    profile: crate::worker_profile::Profile,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<Value> {
    admit_profile_with_capacity(s, request, input, node, time, profile, &compute::capacity(), None, save)
}
#[allow(clippy::too_many_arguments)]
fn admit_profile_with_capacity(
    s: &mut State,
    request: Request<'_>,
    input: Input,
    node: NodeId,
    time: u64,
    profile: crate::worker_profile::Profile,
    capacity: &compute::Capacity,
    gpu_inventory: Option<&accelerators::AcceleratorInventory>,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<Value> {
    let Request { run, generation, nonce } = request;
    let (run, chat) = caller(&s.runtime.runs, run, generation)?;
    let lease = if input.lease_seconds == -1 {
        Lease::until_stopped(time)
    } else {
        u64::try_from(input.lease_seconds)
            .map_err(|_| control_core::resources::Invalid)
            .and_then(|seconds| Lease::new(time, seconds))
    }
    .map_err(fail)?;
    if nonce.is_empty() || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(fail("Invalid request identity"));
    }
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{}\0{chat}\0{}\0{generation}\0{nonce}", node.as_str(), run.id()).as_bytes(),
    );
    let id: ResourceId = format!(
        "svc-{}",
        digest.as_ref()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
    .try_into()
    .map_err(fail)?;
    let reservation = input
        .reservation
        .unwrap_or_else(|| compute::Reservation::default_for(input.shape));
    let limits = compute::resolve_limits(input.shape, input.memory_mb, input.cpus, profile, capacity)?;
    let memory_bytes_override = input.memory_mb.map(|mb| mb * compute::MIB);
    let cpus_override = input.cpus;
    if let Some(existing) = s.services.iter().find(|service| service.resource.id == id) {
        if existing.command.0 != input.command.0
            || existing.shape != input.shape
            || existing.memory_bytes_override != memory_bytes_override
            || existing.cpus_override != cpus_override
            || existing.gpu != input.gpu
            || existing.reservation != reservation
            || existing.resource.lease.seconds() != lease.seconds()
            || match existing.storage {
                Storage::Disk { limit_mb } | Storage::Workspace { limit_mb } => limit_mb != input.storage_limit_mb,
                Storage::Memory => input.storage_limit_mb.is_some(),
            }
        {
            return Err(fail(
                "Request identity already has a different command, shape, GPU or storage policy",
            ));
        }
        return Ok(existing.summary());
    }
    // The node compute budget below bounds live services. The record ceiling
    // only keeps state and engine inventory bounded; it is not a resource cap.
    if s.services
        .iter()
        .filter(|service| service.resource.phase.reserves_capacity())
        .count()
        >= MAX_RECORDS
    {
        return Err(fail(format!(
            "Service capacity reached: {MAX_RECORDS} live service records per node; stop an owned service before starting more"
        )));
    }
    if input.gpu.is_some() && reservation == compute::Reservation::Dynamic {
        return Err(fail("GPU services require reserved or spot reservation, not dynamic."));
    }
    compute::admit_reservation(&s.services, reservation, limits, capacity)?;
    if let Some(gpu) = &input.gpu {
        let requested_devices = compute::admit_gpu_within(&s.services, gpu, capacity, gpu_inventory)?;
        let chat_key = control_grants::Chat(chat.to_owned());
        let grants_before = s.grants.clone();
        let request_id = control_grants::RequestId(format!("g-{}", crate::ids::stamp()));
        match s.grants.ask(
            &chat_key,
            crate::grants::Access::Gpu {
                devices: requested_devices.clone(),
            },
            request_id,
            control_grants::UnixSeconds(time),
        ) {
            Ok(control_grants::Asked::Granted) => {}
            Ok(control_grants::Asked::Requested(req_id) | control_grants::Asked::AlreadyPending(req_id)) => {
                if let Err(error) = save(s) {
                    s.grants = grants_before;
                    return Err(error);
                }
                return Ok(json!({
                    "requested": true,
                    "request_id": req_id.0,
                    "gpu": requested_devices,
                    "message": format!(
                        "GPU device access ({}) requires explicit operator approval. Requested approval (request {}) in Control; retry once approved.",
                        requested_devices.join(", "),
                        req_id.0
                    ),
                }));
            }
            Err(refusal) => {
                s.grants = grants_before;
                return Err(fail(refusal));
            }
        }
    }
    let actor = run.actor.clone();
    let origin = Origin {
        run: run.id().as_str().to_owned().try_into().map_err(fail)?,
        attempt: generation.to_owned().try_into().map_err(fail)?,
    };
    let image = run
        .attempts
        .last()
        .and_then(|a| a.image.clone())
        .ok_or_else(|| fail("Missing captured image"))?
        .try_into()
        .map_err(fail)?;
    let resource = Resource {
        id,
        owner: Owner {
            node,
            chat: chat.to_owned().try_into().map_err(fail)?,
        },
        image,
        generation: Generation::INITIAL,
        scope: Scope::PRIVATE_OFFLINE,
        lease,
        phase: Phase::Requested,
    };
    let uid = NonZeroU32::new(unsafe { libc::getuid() }).ok_or_else(|| fail("Services require a non-root operator"))?;
    let service = Service {
        resource,
        origin,
        actor,
        command: input.command,
        uid,
        gid: unsafe { libc::getgid() },
        workspace_exec: true,
        profile,
        shape: input.shape,
        memory_bytes_override,
        cpus_override,
        gpu: input.gpu,
        reservation,
        pids_limit: Some(compute::pids_limit(limits.memory_bytes, profile, capacity)),
        storage: Storage::Workspace {
            limit_mb: input.storage_limit_mb,
        },
        diagnostic: String::new(),
        output: String::new(),
        exit_code: None,
        executions: Vec::new(),
        command_receipts: Vec::new(),
    };
    // Retain nonce receipts while their origin attempt can still submit retries.
    // Older stopped records may be evicted; they can no longer launch effects.
    let evict = if s.services.len() >= MAX_RECORDS {
        Some(
            s.services
                .iter()
                .position(|service| {
                    matches!(service.resource.phase, Phase::Stopped(_))
                        && !s.runtime.runs.get(service.origin.run.as_str()).is_some_and(|run| {
                            run.status == RunStatus::Running
                                && run.attempts.last().and_then(|a| a.workspace_id.as_deref())
                                    == Some(service.origin.attempt.as_str())
                        })
                })
                .ok_or_else(|| fail("Service history is full for active attempts; continue in a new turn"))?,
        )
    } else {
        None
    };
    let evicted = evict.map(|index| (index, s.services.remove(index)));
    let value = service.summary();
    s.services.push(service);
    if let Err(error) = save(s) {
        s.services.pop();
        if let Some((index, service)) = evicted {
            s.services.insert(index, service);
        }
        return Err(error);
    }
    Ok(value)
}
fn transition(
    s: &mut State,
    index: usize,
    event: Event,
    time: u64,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<Option<Effect>> {
    let observed = matches!(&event, Event::Observed { .. });
    let resource = &s.services[index].resource;
    let decision = decide(resource, resource.stamp(), event, time).map_err(fail)?;
    if resource.phase != decision.phase || (observed && !s.services[index].diagnostic.is_empty()) {
        // A refused creation keeps the engine's reason for status and the page.
        let failed = matches!(
            decision.phase,
            Phase::Stopping {
                reason: StopReason::Failed,
                ..
            } | Phase::Stopped(StopReason::Failed)
        );
        let previous = std::mem::replace(&mut s.services[index].resource.phase, decision.phase);
        let diagnostic = if failed {
            s.services[index].diagnostic.clone()
        } else {
            std::mem::take(&mut s.services[index].diagnostic)
        };
        if let Err(error) = save(s) {
            s.services[index].resource.phase = previous;
            s.services[index].diagnostic = diagnostic;
            return Err(error);
        }
    }
    Ok(decision.effect)
}

/// The facts `verify` checks, from an engine observation.
#[derive(Clone)]
struct Inspection {
    id: String,
    name: String,
    image: String,
    node: Option<String>,
    resource: Option<String>,
    chat: Option<String>,
    generation: Option<String>,
    status: String,
    exit_code: Option<i32>,
    network: String,
    readonly: bool,
    privileged: bool,
    user: String,
    pid_mode: String,
    restart: String,
    caps: Vec<String>,
    security: Vec<String>,
    memory: u64,
    cpu: u64,
    pids: u64,
    mounts: Vec<control_isolation::ObservedMount>,
    tmpfs: HashMap<String, String>,
    storage_opts: Option<HashMap<String, String>>,
    gpu_devices: Vec<String>,
    entrypoint: Vec<String>,
    command: Vec<String>,
}
/// An observation as `verify` reads it. Values the engine left empty where a
/// service always has one make the whole observation unusable.
fn inspection(observed: control_isolation::Observed) -> io::Result<Inspection> {
    let missing = || fail("Incomplete service container inspection");
    let label = |name: &str| observed.label(&format!("dev.control.{name}")).map(str::to_owned);
    Ok(Inspection {
        node: label("node"),
        resource: label("resource"),
        chat: label("chat"),
        generation: label("generation"),
        id: observed.id.as_str().to_owned(),
        exit_code: i32::try_from(observed.exit_code).ok(),
        pids: observed.pids_limit.ok_or_else(missing)?,
        caps: observed.cap_drop.ok_or_else(missing)?,
        security: observed.security_opt.ok_or_else(missing)?,
        entrypoint: observed.entrypoint.ok_or_else(missing)?,
        command: observed.command.ok_or_else(missing)?,
        name: observed.name,
        image: observed.image,
        status: observed.status,
        network: observed.network,
        readonly: observed.read_only_root,
        privileged: observed.privileged,
        user: observed.user,
        pid_mode: observed.pid_mode,
        restart: observed.restart,
        memory: observed.memory,
        cpu: observed.nano_cpus,
        mounts: observed.mounts,
        tmpfs: observed.tmpfs.into_iter().collect(),
        storage_opts: observed.storage_opt.map(|options| options.into_iter().collect()),
        gpu_devices: observed.gpu_devices,
    })
}
/// The container for `service`, with its workspace volume if any.
fn container(service: &Service, workspace: Option<&str>) -> RunSpec {
    let r = &service.resource;
    let limits = service.limits();
    let labels = [
        ("node", r.owner.node.as_str().to_owned()),
        ("purpose", "service".into()),
        ("resource", r.id.as_str().to_owned()),
        ("chat", r.owner.chat.as_str().to_owned()),
        ("generation", r.generation.get().to_string()),
    ]
    .map(|(key, value)| (format!("dev.control.{key}"), value));
    let owner = service.user();
    let spec = RunSpec {
        name: service.name(),
        image: r.image.as_str().into(),
        entrypoint: Some("control-service-runner".into()),
        argv: vec![
            r.lease.expires().to_string(),
            r.lease.seconds().to_string(),
            service.command.0.to_string(),
        ],
        user: Some(owner),
        workdir: Some("/workspace".into()),
        labels: labels.into(),
        tmpfs: tmpfs_sizes(service)
            .map(|(path, size, exec)| Tmpfs {
                nodev: true,
                exec,
                ..Tmpfs::new(path, Size::Mib(size)).owned(owner)
            })
            .collect(),
        root: if service.readonly_root() {
            Access::ReadOnly
        } else {
            Access::ReadWrite
        },
        limits: Limits {
            pids: Some(service.pids_limit()),
            memory: Some(Size::Bytes(limits.memory_bytes)),
            cpus: Some(limits.cpus),
            gpu: service.gpu.clone(),
            ..Limits::default()
        },
        network: Network::None,
        logs: Logs::Local {
            max_size: Size::Mib(1),
            max_files: 2,
        },
        disk: service
            .storage
            .limit_mb()
            .map(|limit| Size::Mib(u64::from(limit.get()))),
        ..RunSpec::default()
    }
    .env("HOME", "/home/agent")
    .ephemeral_tmp();
    match workspace {
        Some(volume) => RunSpec {
            mounts: vec![Mount {
                source: Source::Volume(volume.into()),
                target: "/workspace".into(),
                access: Access::ReadWrite,
            }],
            ..spec
        },
        None => spec,
    }
}
/// Each in-memory filesystem's path, size in MiB and exec policy.
fn tmpfs_sizes(service: &Service) -> impl Iterator<Item = (&'static str, u64, Exec)> {
    [
        ("/workspace", service.profile.service_workspace_mb()),
        ("/tmp", 128),
        ("/home/agent", 32),
    ]
    .into_iter()
    .filter(|(path, _)| service.storage == Storage::Memory || *path == "/tmp")
    .map(|(path, size)| {
        (
            path,
            size,
            if path == "/workspace" && service.workspace_exec {
                Exec::Allow
            } else {
                Exec::Engine
            },
        )
    })
}
/// The tmpfs options the engine reports for `service`, as it was given them.
fn tmpfs(service: &Service) -> HashMap<String, String> {
    tmpfs_sizes(service)
        .map(|(path, size, exec)| {
            let exec = if exec == Exec::Allow { "exec," } else { "" };
            (
                path.to_owned(),
                format!(
                    "rw,{exec}nosuid,nodev,uid={},gid={},size={size}m",
                    service.uid, service.gid
                ),
            )
        })
        .collect()
}
/// The verified, running container of `service` and the user to run as, for
/// commands Control runs in it on a chat's behalf. Queries the engine: call
/// without the state lock.
pub(crate) fn exec_target(
    isolation: &dyn Isolation,
    service: &Service,
) -> io::Result<(control_isolation::ContainerId, User)> {
    identity::authorize(&service.actor, Action::Task).map_err(fail)?;
    let id = service
        .resource
        .phase
        .container()
        .ok_or_else(|| fail("Service is not running"))?;
    let observed = inspect_one(isolation, id)?;
    verify(service, &observed)?;
    if observed.status != "running" || service.resource.lease.expired(now()) {
        return Err(fail("Service is no longer running"));
    }
    Ok((id.as_str().into(), service.user()))
}
/// The one container `id` names, as `verify` reads it.
fn inspect_one(isolation: &dyn Isolation, id: &ContainerId) -> io::Result<Inspection> {
    let [observed] = <[_; 1]>::try_from(isolation.inspect(&[Target::Id(&id.as_str().into())])?)
        .map_err(|_| fail("Invalid service container inspection"))?;
    inspection(observed)
}
/// A label of the service's image, empty when absent.
fn image_label(isolation: &dyn Isolation, image: &ImageId, name: &str) -> io::Result<String> {
    Ok(isolation
        .image_labels(&image.as_str().into())?
        .remove(name)
        .unwrap_or_default())
}
/// Whether the service's image runner supervises watches (label 3 or later).
pub(crate) fn supports_watches(isolation: &dyn Isolation, service: &Service) -> io::Result<bool> {
    let label = image_label(isolation, &service.resource.image, "dev.control.service-runner")?;
    Ok(label.trim().parse::<u8>().is_ok_and(|version| version >= 3))
}
struct Verified<'a> {
    id: ContainerId,
    service: &'a Service,
}
fn verify<'a>(service: &'a Service, inspection: &Inspection) -> io::Result<Verified<'a>> {
    let r = &service.resource;
    let deadline = r.lease.expires().to_string();
    let expected_tmpfs = tmpfs(service);
    let expected_storage = service.storage.options();
    let expected_gpu = service
        .gpu
        .as_ref()
        .map(control_isolation::GpuGrant::canonical_devices)
        .unwrap_or_default();
    // The initial remaining TTL is recorded in the container. Its monotonic PID-1
    // watchdog remains authoritative across Control restart; never extend it.
    if inspection.name != format!("/{}", service.name())
        || inspection.node.as_deref() != Some(r.owner.node.as_str())
        || inspection.resource.as_deref() != Some(r.id.as_str())
        || inspection.chat.as_deref() != Some(r.owner.chat.as_str())
        || inspection.generation.as_deref() != Some(r.generation.get().to_string().as_str())
        || inspection.image != r.image.as_str()
        || r.phase.container().is_some_and(|id| id.as_str() != inspection.id)
        || inspection.network != "none"
        || inspection.readonly != service.readonly_root()
        || inspection.privileged
        || !inspection.pid_mode.is_empty()
        || inspection.restart != "no"
        || inspection.user != format!("{}:{}", service.uid, service.gid)
        || inspection.caps != ["ALL"]
        || !inspection.security.iter().any(|s| s == "no-new-privileges")
        || inspection.memory != service.limits().memory_bytes
        || inspection.cpu != service.limits().cpus * 1_000_000_000
        || inspection.pids != service.pids_limit()
        || inspection.tmpfs != expected_tmpfs
        || match &inspection.storage_opts {
            Some(options) => *options != expected_storage,
            None => !expected_storage.is_empty(),
        }
        || !workspace::valid_mounts(service, &inspection.mounts, &expected_tmpfs)
        || inspection.gpu_devices != expected_gpu
        || inspection.entrypoint != ["control-service-runner"]
        || inspection.command.len() != 3
        || inspection.command.first().map(String::as_str) != Some(deadline.as_str())
        || inspection.command.get(1) != Some(&r.lease.seconds().to_string())
        || inspection.command.get(2).map(String::as_str) != Some(service.command.0.as_ref())
        || matches!(r.phase, Phase::Requested | Phase::Stopped(_) | Phase::Fenced { .. })
        || (matches!(r.phase, Phase::Creating | Phase::Stopping { container: None, .. })
            && inspection.status != "created")
    {
        return Err(fail(
            "Service container does not match its durable ownership and offline scope",
        ));
    }
    Ok(Verified {
        id: ContainerId::try_from(inspection.id.clone()).map_err(fail)?,
        service,
    })
}
/// A live verified offline service capability, never an arbitrary container ID.
pub(crate) struct PortBinding {
    id: ContainerId,
    user: User,
    expires: u64,
}
#[derive(Clone, Copy)]
pub(crate) enum RelayMode {
    Connect,
    Multiplex,
}
impl PortBinding {
    pub(crate) fn spawn(
        &self,
        isolation: &dyn Isolation,
        mode: RelayMode,
        port: std::num::NonZeroU16,
        expires: u64,
    ) -> io::Result<std::process::Child> {
        if expires <= now() || expires > self.expires {
            return Err(fail("Port lease exceeds its service"));
        }
        let relay = ExecSpec {
            container: self.id.as_str().into(),
            user: Some(self.user),
            input: control_isolation::Input::Attached,
            argv: [
                "/bin/control-tcp-relay",
                match mode {
                    RelayMode::Connect => "connect",
                    RelayMode::Multiplex => "listen-multi",
                },
                &port.to_string(),
                &expires.to_string(),
            ]
            .map(str::to_owned)
            .to_vec(),
            ..ExecSpec::default()
        };
        isolation.exec(&relay, Streams::new(Stream::Piped, Stream::Piped, Stream::Null))
    }
}
/// Relay version this host speaks; images built for another fail closed.
const RELAY: &str = "5";
pub(crate) fn relay_capable(isolation: &dyn Isolation, service: &Service) -> io::Result<()> {
    // Image IDs are immutable. Avoid an extra engine query on every connection.
    static CAPABLE: std::sync::OnceLock<Mutex<std::collections::HashSet<ImageId>>> = std::sync::OnceLock::new();
    let cache = CAPABLE.get_or_init(Mutex::default);
    if cache
        .lock()
        .map_err(|_| fail("Relay capability cache unavailable"))?
        .contains(&service.resource.image)
    {
        return Ok(());
    }
    let marker = image_label(isolation, &service.resource.image, "dev.control.tcp-relay")?;
    if marker.trim() != RELAY {
        return Err(fail(
            "Rebuild the immutable worker images with Nix setup, then start a new service to enable TCP relays",
        ));
    }
    let mut cached = cache.lock().map_err(|_| fail("Relay capability cache unavailable"))?;
    if cached.len() < MAX_RECORDS {
        cached.insert(service.resource.image.clone());
    }
    Ok(())
}
pub(crate) fn port_binding(
    isolation: &dyn Isolation,
    service: &Service,
    expected: &ContainerId,
) -> io::Result<PortBinding> {
    if !matches!(&service.resource.phase, Phase::Running(id) if id == expected) || service.resource.lease.expired(now())
    {
        return Err(fail("Service is not running under this lease and generation"));
    }
    relay_capable(isolation, service)?;
    let observation = inspect_one(isolation, expected)?;
    let binding = verify(service, &observation)?;
    if observation.status != "running" {
        return Err(fail("Service is not running"));
    }
    Ok(PortBinding {
        id: binding.id,
        user: service.user(),
        expires: service.resource.lease.expires(),
    })
}
/// Every service container of `node`, keyed by engine ID.
fn inventory(isolation: &dyn Isolation, node: &str) -> io::Result<HashMap<String, Inspection>> {
    let labels = [("dev.control.node", node), ("dev.control.purpose", "service")]
        .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let listed = isolation.list(States::All, &Select::Labels(labels.into()))?;
    if listed.is_empty() {
        return Ok(HashMap::new());
    }
    if listed.len() > MAX_RECORDS {
        return Err(fail("Too many service containers; inspect node resources"));
    }
    let ids = listed
        .iter()
        .map(|container| Target::Id(&container.id))
        .collect::<Vec<_>>();
    isolation
        .inspect(&ids)?
        .into_iter()
        .map(|observed| inspection(observed).map(|record| (record.id.clone(), record)))
        .collect()
}
/// Checks the recorded ID without label filters before declaring it absent.
fn exists(isolation: &dyn Isolation, id: &ContainerId) -> io::Result<bool> {
    Ok(!isolation.list(States::All, &Select::Id(id.as_str().into()))?.is_empty())
}
fn create_container(isolation: &dyn Isolation, service: &Service) -> io::Result<ContainerId> {
    let workspace = workspace::Workspace::of(service);
    if let Some(workspace) = &workspace {
        workspace.ensure(isolation)?;
    }
    isolation
        .create(&container(service, workspace.as_ref().map(workspace::Workspace::name)))
        .map_err(|error| if !service.storage.options().is_empty() && ["storage-opt", "quota", "StorageOpt"].iter().any(|word|error.to_string().contains(word)) {
            fail(format!("Could not create capped service: {error}. storage_limit_mb requires Docker storage-driver quota support; omit it for uncapped disk storage"))
        } else {
            error
        })?
        .as_str()
        .to_owned()
        .try_into()
        .map_err(fail)
}
fn start_container(isolation: &dyn Isolation, binding: &Verified<'_>) -> io::Result<()> {
    if !matches!(binding.service.resource.phase, Phase::Starting(_)) || binding.service.resource.lease.expired(now()) {
        return Err(fail("Service is no longer eligible to start"));
    }
    isolation.start(&binding.id.as_str().into())
}
fn remove_container(isolation: &dyn Isolation, binding: &Verified<'_>) -> io::Result<()> {
    if !matches!(binding.service.resource.phase, Phase::Stopping { .. }) {
        return Err(fail("Service stop intent is not recorded"));
    }
    isolation.remove(Target::Id(&binding.id.as_str().into()))
}

fn apply(
    shared: &Store,
    snapshot: &Service,
    event: Event,
    time: u64,
    submit: &impl Fn(&mut State, Staging) -> io::Result<Saving>,
) -> io::Result<Option<(Service, Effect)>> {
    // The effect is returned, and so performed, only once the transition is durable.
    shared
        .staged_with(
            |s, stage| -> io::Result<_> {
                let Some(index) = s.services.iter().position(|s| {
                    s.resource.id == snapshot.resource.id && s.resource.generation == snapshot.resource.generation
                }) else {
                    return Ok(None);
                };
                if s.services[index].resource.phase != snapshot.resource.phase && !matches!(event, Event::Created(_)) {
                    return Ok(None);
                }
                let effect = transition(s, index, event, time, |s| stage.save(s))?;
                Ok(effect.map(|effect| (s.services[index].binding_snapshot(), effect)))
            },
            submit,
        )?
        .wait()?
}
fn retain_output(
    shared: &Store,
    snapshot: &Service,
    output: String,
    exit_code: Option<i32>,
    submit: &impl Fn(&mut State, Staging) -> io::Result<Saving>,
) -> io::Result<()> {
    // The container is removed only once its output is durable.
    shared
        .staged_with(
            |state, stage| -> io::Result<()> {
                let Some(index) = state.services.iter().position(|s| s.resource == snapshot.resource) else {
                    return Err(fail("Service changed before retaining output"));
                };
                let previous = std::mem::replace(&mut state.services[index].output, output);
                let previous_exit = std::mem::replace(&mut state.services[index].exit_code, exit_code);
                if let Err(error) = stage.save(state) {
                    state.services[index].output = previous;
                    state.services[index].exit_code = previous_exit;
                    return Err(error);
                }
                Ok(())
            },
            submit,
        )?
        .wait()?
}
fn drive(
    shared: &Store,
    spawner: &Spawner,
    isolation: &dyn Isolation,
    node: &str,
    time: u64,
    submit: impl Fn(&mut State, Staging) -> io::Result<Saving>,
) -> io::Result<()> {
    let services = shared.read(|s| {
        s.services
            .iter()
            .filter(|s| s.resource.phase.reserves_capacity() && !matches!(s.resource.phase, Phase::Fenced { .. }))
            .map(Service::binding_snapshot)
            .collect::<Vec<_>>()
    })?;
    if services.is_empty() {
        return Ok(());
    }
    let observations = inventory(isolation, node)?;
    let mut authorize = identity::authorizer();
    for service in services {
        let r = &service.resource;
        if r.owner.node.as_str() != node {
            apply(shared, &service, Event::Fence(Fault::IdentityMismatch), time, &submit)?;
            continue;
        }
        let event = if !matches!(r.phase, Phase::Stopping { .. }) && authorize(&service.actor, Action::Task).is_err() {
            Event::Stop(StopReason::Revoked)
        } else {
            Event::Tick
        };
        let Some((service, effect)) = apply(shared, &service, event, time, &submit)? else {
            continue;
        };
        let result = (|| -> io::Result<()> {
            match effect {
                Effect::Create => create(shared, isolation, &service, time, &submit)?,
                Effect::Inspect => {
                    let observation = service
                        .resource
                        .phase
                        .container()
                        .and_then(|id| observations.get(id.as_str()))
                        .or_else(|| observations.values().find(|o| o.name == format!("/{}", service.name())));
                    let event = if let Some(o) = observation {
                        if verify(&service, o).is_err() {
                            Event::Fence(Fault::IdentityMismatch)
                        } else {
                            let state = match o.status.as_str() {
                                "created" => EngineState::Dormant,
                                "running" => EngineState::Running,
                                "exited" | "dead" => EngineState::Exited,
                                _ => EngineState::Other,
                            };
                            Event::Observed {
                                container: o.id.clone().try_into().map_err(fail)?,
                                state,
                            }
                        }
                    } else {
                        match service.resource.phase.container() {
                            Some(id) if exists(isolation, id)? => Event::Fence(Fault::IdentityMismatch),
                            _ => Event::Missing,
                        }
                    };
                    if let Some((next, effect)) = apply(shared, &service, event, time, &submit)? {
                        match effect {
                            Effect::Create => create(shared, isolation, &next, time, &submit)?,
                            Effect::Start => {
                                if eligible(shared, &next, time)? {
                                    start_container(
                                        isolation,
                                        &verify(
                                            &next,
                                            observation.ok_or_else(|| fail("Missing service observation"))?,
                                        )?,
                                    )?;
                                }
                            }
                            Effect::Remove => {
                                let binding =
                                    verify(&next, observation.ok_or_else(|| fail("Missing service observation"))?)?;
                                let output = commands::logs(spawner, isolation, &binding.id)?;
                                retain_output(
                                    shared,
                                    &next,
                                    output,
                                    observation.and_then(|o| o.exit_code).filter(|_| {
                                        observation.is_some_and(|o| o.status == "exited" || o.status == "dead")
                                    }),
                                    &submit,
                                )?;
                                remove_container(isolation, &binding)?;
                            }
                            Effect::Inspect => {}
                        }
                    }
                }
                _ => return Err(fail("Unexpected service effect")),
            }
            Ok(())
        })();
        if let Err(error) = result {
            diagnose(shared, Some(&service.resource.id), &error, &submit)?;
        }
    }
    Ok(())
}
/// An engine refusal is final for this record: the agent sees the reason and
/// starts a corrected service instead of a retry loop holding its reservation.
/// The stop still inspects before releasing, so a container a refused request
/// left behind is verified and removed. The chat's workspace is never touched.
fn create(
    shared: &Store,
    isolation: &dyn Isolation,
    service: &Service,
    time: u64,
    submit: &impl Fn(&mut State, Staging) -> io::Result<Saving>,
) -> io::Result<()> {
    if !eligible(shared, service, time)? {
        return Ok(());
    }
    match create_container(isolation, service) {
        Ok(id) => apply(shared, service, Event::Created(id), time, submit).map(drop),
        Err(error) => {
            diagnose(shared, Some(&service.resource.id), &error, submit)?;
            apply(shared, service, Event::Stop(StopReason::Failed), time, submit).map(drop)
        }
    }
}
fn eligible(shared: &Store, expected: &Service, time: u64) -> io::Result<bool> {
    identity::authorize(&expected.actor, Action::Task).map_err(fail)?;
    shared.read(|s| -> io::Result<bool> {
        Ok(!expected.resource.lease.expired(time)
            && s.services.iter().any(|s| {
                s.resource.id == expected.resource.id
                    && s.resource.generation == expected.resource.generation
                    && s.resource.phase == expected.resource.phase
            }))
    })?
}
fn diagnose(
    shared: &Store,
    id: Option<&ResourceId>,
    error: &io::Error,
    submit: &impl Fn(&mut State, Staging) -> io::Result<Saving>,
) -> io::Result<()> {
    shared
        .staged_with(
            |s, stage| -> io::Result<()> {
                let diagnostic = error.to_string().chars().take(256).collect::<String>();
                let mut changed = false;
                for service in &mut s.services {
                    if service.resource.phase.reserves_capacity()
                        && id.is_none_or(|id| id == &service.resource.id)
                        && service.diagnostic != diagnostic
                    {
                        service.diagnostic.clone_from(&diagnostic);
                        changed = true;
                    }
                }
                if changed {
                    stage.save(s)?;
                }
                Ok(())
            },
            submit,
        )?
        .wait()?
}
pub fn supervise(shared: Store, spawner: &Spawner) -> Task<()> {
    let launcher = spawner.clone();
    spawner
        .spawn(Kind::Service, None, move || {
            let Ok(node) = crate::config::node_id() else {
                return;
            };
            while let Err(error) = commands::recover(&shared, crate::storage::submit) {
                let _ = diagnose(&shared, None, &error, &crate::storage::submit);
                if crate::shutdown::pause(Duration::from_secs(2)) {
                    return;
                }
            }
            let mut executions = Vec::new();
            serve(
                commands::changes(),
                TICK,
                &crate::shutdown::token(),
                || {
                    if let Err(error) = drive(
                        &shared,
                        &launcher,
                        crate::engine::isolation(),
                        &node,
                        now(),
                        crate::storage::submit,
                    ) {
                        let _ = diagnose(&shared, None, &error, &crate::storage::submit);
                    }
                },
                |executions: &mut Vec<_>| {
                    if let Err(error) = commands::dispatch(&launcher, &shared, executions) {
                        let _ = diagnose(&shared, None, &error, &crate::storage::submit);
                    }
                },
                &mut executions,
            );
            for execution in executions {
                let _ = execution.join();
            }
        })
        .expect("failed to spawn thread")
}
/// Engine reconciliation period; also the dispatch fallback if a wake is lost.
const TICK: Duration = Duration::from_secs(2);
/// Reconciles on every tick and dispatches commands both on the tick and as
/// soon as `signal` reports an admitted or finished request, so a command
/// launches without waiting for the next engine inventory. The generation is
/// read before each pass, so a request admitted during one is never missed;
/// the pass's own launches cost at most one extra, empty pass.
fn serve<T>(
    signal: &Arc<control_effect::sync::Changes>,
    tick: Duration,
    token: &control_effect::sync::CancelToken,
    mut reconcile: impl FnMut(),
    mut dispatch: impl FnMut(&mut T),
    work: &mut T,
) {
    let mut next = std::time::Instant::now();
    while !token.is_cancelled() {
        let seen = signal.generation();
        if std::time::Instant::now() >= next {
            reconcile();
            next = std::time::Instant::now() + tick;
        }
        dispatch(work);
        if signal.wait_newer(seen, Some(next), token) == control_effect::sync::Newer::Cancelled {
            break;
        }
    }
}
/// Other resource reconciliation may skip only fully verified registered service
/// identities, never every container bearing a service label.
pub fn verified_names(isolation: &dyn Isolation, services: &[Service], node: &str) -> io::Result<Vec<String>> {
    let observations = inventory(isolation, node)?;
    verified_discovery_names(services, &observations)
}
fn verified_discovery_names(
    services: &[Service],
    observations: &HashMap<String, Inspection>,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for o in observations.values() {
        let service = services
            .iter()
            .find(|s| o.name == format!("/{}", s.name()))
            .ok_or_else(|| fail("Unregistered service container"))?;
        if matches!(service.resource.phase, Phase::Requested) {
            // Dispatch can snapshot Requested just before the supervisor saves
            // Creating and creates a dormant container. Classify only; do not
            // relax the capability verifier or adopt an unknown execution.
            let mut creating = service.clone();
            creating.resource.phase = Phase::Creating;
            verify(&creating, o)?;
        } else {
            verify(service, o)?;
        }
        names.push(service.name());
    }
    Ok(names)
}

#[cfg(test)]
mod tests;
