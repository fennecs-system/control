//! Credential-free preview services with loopback-only ingress and no egress.
//! Each preview has a separate browser hostname; Control cookies are host-only.
use crate::runtime::RunStatus;
use crate::store::{Staged, Store};
use crate::{State, usage::Attempt};
use control_context::preview_view::{Address, Endpoint, State as View};
use control_effect::spawn::{Spawner, Start};
use control_isolation::{
    Access, Exec, ExecSpec, Isolation, Limits, Listed, Logs, MountKind, Network, Observed, Pid1, RunSpec, Select, Size,
    States, Stream, Streams, Target, Tmpfs, User,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    sync::{Arc, Mutex},
    time::Duration,
};
crate::application::status_text::status_enum! {
    /// A preview's lifecycle, saved as its lowercase name.
    pub enum PreviewStatus {
        Preparing = "preparing",
        Running = "running",
        Failed = "failed",
        Stopped = "stopped",
        Unavailable = "unavailable",
    }
}
impl PreviewStatus {
    /// Not confirmed stopped: the preview keeps its slot and stays listed.
    pub fn is_retained(&self) -> bool {
        match self {
            Self::Stopped => false,
            Self::Preparing | Self::Running | Self::Failed | Self::Unavailable | Self::Unrecognised(_) => true,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Preview {
    pub id: String,
    pub chat: String,
    pub attempt: Attempt,
    pub port: u16,
    pub command_hash: String,
    pub container_id: Option<String>,
    pub url: Option<String>,
    pub status: PreviewStatus,
    #[serde(skip)]
    stopped: Arc<AtomicBool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub command: String,
    pub port: u16,
}
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "control_preview_start",
            "description": concat!(
                "Start one local preview for this approved project attempt in a credential-free Nix container. Bind ",
                "your server to 0.0.0.0 at the given container port. The project is read-only; write build/cache ",
                "files under /tmp (CARGO_TARGET_DIR=/tmp/target). No external network. Returns a separate-origin ",
                "localhost URL. Service persists after the turn until stopped."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "minLength": 1, "maxLength": 16000},
                    "port": {"type": "integer", "minimum": 1, "maximum": 65535}
                },
                "required": ["command", "port"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_preview_stop",
            "description": "Stop this attempt's owned preview. Does not stop the agent or another chat's service.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
    ]
}
fn fail(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
fn name(attempt: &Attempt) -> io::Result<String> {
    Ok(format!(
        "control-{}-preview",
        attempt
            .workspace_id
            .as_deref()
            .filter(|s| crate::chat::valid_id(s))
            .ok_or_else(|| fail("Missing workspace identity"))?
    ))
}
fn launch(isolation: &dyn Isolation, preview: &Preview, command: &str, workspace: &Path) -> io::Result<String> {
    if unsafe { libc::getuid() } == 0 {
        return Err(fail("Run Control as a non-root operator to start previews"));
    }
    let source = workspace
        .to_str()
        .filter(|s| workspace.is_absolute() && !s.contains([',', '\r', '\n']))
        .ok_or_else(|| fail("Invalid preview workspace"))?;
    let node = preview.attempt.node_id.as_deref().ok_or_else(|| fail("Missing node"))?;
    let image = preview
        .attempt
        .image
        .as_deref()
        .ok_or_else(|| fail("Missing pinned image"))?;
    let result = (|| {
        let owner = User {
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
        };
        let id = isolation.run_detached(&container(&preview.id, node, image, owner, source, command))?;
        verify(isolation, &preview.id, &preview.attempt)?;
        Ok(id.as_str().to_owned())
    })();
    if result.is_err() {
        let _ = stop_resource(isolation, preview);
    }
    result
}
/// The detached preview container serving `command` from a read-only workspace.
fn container(name: &str, node: &str, image: &str, owner: User, source: &str, command: &str) -> RunSpec {
    let wrapper = format!(
        "set -eu\nexec 2>&1\ncat > /tmp/control-port-forward.rs <<'CONTROL_FORWARD_SOURCE'\n{}\nCONTROL_FORWARD_SOURCE\nrustc --edition=2024 /tmp/control-port-forward.rs -o /tmp/control-port-forward\nexec bash -c \"$1\"",
        include_str!("../tools/port-forward/main.rs")
    );
    RunSpec {
        name: name.into(),
        image: image.into(),
        argv: ["bash", "-c", &wrapper, "control-preview", command]
            .map(str::to_owned)
            .to_vec(),
        user: Some(owner),
        workdir: Some("/workspace".into()),
        limits: Limits {
            pids: Some(128),
            memory: Some(Size::Gib(1)),
            cpus: Some(2),
            ..Limits::default()
        },
        network: Network::None,
        logs: Logs::Local {
            max_size: Size::Mib(1),
            max_files: 2,
        },
        pid1: Pid1::Init,
        ..RunSpec::default()
    }
    .label("dev.control.node", node)
    .label("dev.control.attempt", name)
    .label("dev.control.purpose", "preview")
    .tmpfs(Tmpfs {
        exec: Exec::Allow,
        nodev: true,
        ..Tmpfs::new("/tmp", Size::Mib(512))
    })
    .tmpfs(Tmpfs::new("/home/agent", Size::Mib(64)).owned(owner))
    .env("HOME", "/home/agent")
    .ephemeral_tmp()
    .env("CARGO_TARGET_DIR", "/tmp/target")
    .bind(source, "/workspace", Access::ReadOnly)
}
pub fn verify(isolation: &dyn Isolation, name: &str, attempt: &Attempt) -> io::Result<()> {
    if attempt.project.is_none() || self::name(attempt)? != name {
        return Err(fail("Preview has no approved project attempt"));
    }
    let id = attempt.workspace_id.as_deref().unwrap();
    let workspace = crate::runtime::workspace(id).map_err(fail)?.canonicalize()?;
    let [observed] = <[Observed; 1]>::try_from(isolation.inspect(&[Target::Name(name)])?)
        .map_err(|_| fail("Invalid preview inspection"))?;
    let mounted = observed
        .mounts
        .iter()
        .any(|m| m.destination == "/workspace" && Some(m.source.as_str()) == workspace.to_str() && !m.writable);
    let no_extra_binds = observed.mounts.iter().filter(|m| m.kind == MountKind::Bind).count() == 1;
    let offline = observed.network == "none"
        && observed
            .ports
            .as_ref()
            .is_some_and(|ports| ports.values().all(|published| !published));
    if observed.name != format!("/{name}")
        || Some(observed.image_ref.as_str()) != attempt.image.as_deref()
        || observed.label("dev.control.node") != attempt.node_id.as_deref()
        || observed.label("dev.control.attempt") != Some(name)
        || !observed.read_only_root
    {
        return Err(fail("Preview ownership does not match its approved attempt"));
    }
    if !mounted || !no_extra_binds {
        return Err(fail("Preview mount policy does not match the approved workspace"));
    }
    if !offline {
        return Err(fail(
            "Preview runtime did not disable networking and native port publishing",
        ));
    }
    Ok(())
}
pub fn stop_resource(isolation: &dyn Isolation, preview: &Preview) -> io::Result<()> {
    let workspace = crate::runtime::workspace(
        preview
            .attempt
            .workspace_id
            .as_deref()
            .ok_or_else(|| fail("Missing workspace"))?,
    )
    .map_err(fail)?
    .canonicalize()?;
    crate::lifecycle::stop_resource_id(
        isolation,
        &preview.id,
        preview.attempt.node_id.as_deref().ok_or_else(|| fail("Missing node"))?,
        preview.attempt.image.as_deref().ok_or_else(|| fail("Missing image"))?,
        &workspace,
        preview.container_id.as_deref(),
    )
    .map_err(fail)
}
/// The reply names the preview's address; its proxy is returned to start
/// (`None` when the same preview is already running).
pub fn start(shared: &Store, run_id: &str, input: Input) -> io::Result<(Value, Option<Start>)> {
    start_with(shared, run_id, input, crate::storage::submit, |preview, command| {
        let workspace = crate::runtime::workspace(preview.attempt.workspace_id.as_deref().unwrap())
            .map_err(fail)?
            .canonicalize()?;
        launch(crate::engine::isolation(), preview, command, &workspace)
    })
}
/// `start` with the stage and the container launch passed in (tests script
/// the disk and see whether the launch happens).
fn start_with(
    shared: &Store,
    run_id: &str,
    input: Input,
    mut submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
    launch: impl FnOnce(&Preview, &str) -> io::Result<String>,
) -> io::Result<(Value, Option<Start>)> {
    if input.command.trim().is_empty() || input.command.len() > 16000 || input.port == 0 {
        return Err(fail("Expected a server command and container port 1–65535"));
    }
    let hash = ring::digest::digest(&ring::digest::SHA256, input.command.as_bytes());
    let hash = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>();
    // The intent is staged under the lock; the preview launches only once
    // it is durable.
    let staged = shared.staged_with(
        |state, stage| -> io::Result<Admitted> {
            if crate::shutdown::requested() {
                return Err(fail("Control is stopping; no preview was started"));
            }
            let run = state
                .runtime
                .runs
                .get(run_id)
                .filter(|r| r.status == RunStatus::Running)
                .ok_or_else(|| fail("Run is inactive"))?
                .clone();
            crate::identity::authorize(&run.actor, run.action).map_err(fail)?;
            let attempt = run
                .attempts
                .last()
                .filter(|a| a.project.is_some())
                .ok_or_else(|| fail("Open and trust a project before starting local previews"))?
                .clone();
            let id = name(&attempt)?;
            if let Some(existing) = state.previews.iter().find(|p| p.id == id) {
                if existing.command_hash == hash
                    && existing.port == input.port
                    && existing.status == PreviewStatus::Running
                {
                    return Ok(Admitted::Running(json!({"id":id,"url":existing.url})));
                }
                if existing.status.is_retained() {
                    return Err(fail("Stop this attempt's existing preview before changing its service"));
                }
            }
            if state.previews.iter().filter(|p| p.status.is_retained()).count() >= 16 {
                return Err(fail("Stop an existing preview before starting another (limit 16)"));
            }
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let host_port = listener.local_addr()?.port();
            let preview = Preview {
                id: id.clone(),
                chat: run.chat_id.clone().ok_or_else(|| fail("Missing chat"))?,
                attempt,
                port: input.port,
                command_hash: hash,
                container_id: None,
                url: Some(origin(&id, host_port)),
                status: PreviewStatus::Preparing,
                stopped: Arc::default(),
            };
            let previous = state
                .previews
                .iter()
                .position(|p| p.id == id)
                .map(|index| state.previews.remove(index));
            state.previews.push(preview.clone());
            if stage.save(state).is_err() {
                state.previews.pop();
                if let Some(previous) = previous {
                    state.previews.push(previous);
                }
                return Err(fail("Could not save preview intent"));
            }
            Ok(Admitted::Prepared(Box::new(preview), listener))
        },
        &mut submit,
    )?;
    let (mut preview, listener) = match staged.wait()?? {
        Admitted::Running(value) => return Ok((value, None)),
        Admitted::Prepared(preview, listener) => (*preview, listener),
    };
    let result = launch(&preview, &input.command);
    preview.container_id = result.as_ref().ok().cloned();
    // It serves only once its Running record is durable.
    let Ok(checkpoint) = shared
        .staged_with(
            |state, stage| {
                checkpoint_launch(
                    state,
                    run_id,
                    &preview,
                    result.is_ok(),
                    crate::shutdown::requested(),
                    |state| stage.save(state),
                )
            },
            &mut submit,
        )
        .map(|staged| staged.wait().map_err(io::Error::from).and_then(|checkpoint| checkpoint))
    else {
        fence_launch(shared, &preview);
        return Err(fail("State unavailable; inspect retained preview intent"));
    };
    if let Err(error) = checkpoint {
        fence_launch(shared, &preview);
        return Err(error);
    }
    result?;
    let serve = match proxy(
        preview.clone(),
        listener,
        crate::engine::isolation(),
        retiring(shared.clone()),
    ) {
        Ok(serve) => serve,
        Err(error) => {
            fence_launch(shared, &preview);
            return Err(error);
        }
    };
    let reply = json!({"id":preview.id,"url":preview.url});
    let unstarted = shared.clone();
    Ok((reply, Some(serve.or_else(move |_| fence_launch(&unstarted, &preview)))))
}

/// Preview `id`'s own browser origin: a host Control's operator pages never
/// use, on the loopback port its proxy listens on.
fn origin(id: &str, host_port: u16) -> String {
    format!("http://{id}.localhost:{host_port}/")
}

/// What a preview start found under the lock: the same preview already
/// running, or a new intent and the listener it will serve on.
enum Admitted {
    Running(Value),
    Prepared(Box<Preview>, TcpListener),
}
fn checkpoint_launch(
    state: &mut State,
    run_id: &str,
    preview: &Preview,
    launched: bool,
    stopping: bool,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> io::Result<()> {
    let active = state.runtime.runs.get(run_id).is_some_and(|r| {
        r.status == RunStatus::Running
            && r.attempts
                .last()
                .is_some_and(|a| a.workspace_id == preview.attempt.workspace_id)
    });
    let record = state
        .previews
        .iter_mut()
        .find(|p| p.id == preview.id)
        .ok_or_else(|| fail("Preview intent is missing"))?;
    if record.status != PreviewStatus::Preparing || !Arc::ptr_eq(&record.stopped, &preview.stopped) {
        return Err(fail("Preview was stopped or replaced while starting"));
    }
    record.container_id.clone_from(&preview.container_id);
    let running = launched && active && !stopping;
    record.status = if running {
        PreviewStatus::Running
    } else {
        PreviewStatus::Failed
    };
    if !running {
        record.stopped.store(true, Ordering::Relaxed);
    }
    for chat in state.chats.iter_mut().filter(|c| c.id == preview.chat) {
        chat.revision = chat.revision.saturating_add(1);
    }
    if save(state).is_err() || !running {
        let record = state.previews.iter_mut().find(|p| p.id == preview.id).unwrap();
        record.status = PreviewStatus::Failed;
        record.stopped.store(true, Ordering::Relaxed);
        return Err(fail(
            "Preview launch was fenced; inspect its retained intent before retrying",
        ));
    }
    Ok(())
}

fn fence_launch(shared: &Store, preview: &Preview) {
    preview.stopped.store(true, Ordering::Relaxed);
    // Only a verified stop frees the resource slot. Failed cleanup retains intent.
    let status = if preview.container_id.is_some() && stop_resource(crate::engine::isolation(), preview).is_ok() {
        PreviewStatus::Stopped
    } else {
        PreviewStatus::Failed
    };
    let fenced = shared.staged(|state, stage| {
        if let Some(record) = state
            .previews
            .iter_mut()
            .find(|p| p.id == preview.id && Arc::ptr_eq(&p.stopped, &preview.stopped))
        {
            record.status = status;
            record.stopped.store(true, Ordering::Relaxed);
            let _ = stage.save(state);
        }
    });
    let _ = fenced.map(Staged::wait);
}
/// The preview's container, as inspected after its upstream sent nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Backing {
    /// Its recorded container still runs: the server inside is not answering.
    Serving,
    /// Its recorded container no longer runs (removed, exited or replaced).
    Gone,
    /// The engine could not say.
    Unknown,
}
/// What a proxy does about a connection its upstream did not answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Effect {
    /// Answer 502 saying why, rather than dropping the connection.
    Reply(Backing),
    /// Mark the record unavailable and stop listening.
    Retire,
}
fn settle(backing: Backing) -> Vec<Effect> {
    match backing {
        Backing::Serving | Backing::Unknown => vec![Effect::Reply(backing)],
        Backing::Gone => vec![Effect::Reply(backing), Effect::Retire],
    }
}
/// Reads an inspection of `preview`'s name; `listed` is asked only when the
/// inspection failed, to tell an absent container from an unreachable engine.
fn backing(
    preview: &Preview,
    inspected: io::Result<Vec<Observed>>,
    listed: impl FnOnce() -> io::Result<Vec<Listed>>,
) -> Backing {
    match inspected.as_deref() {
        Ok([observed]) if observed.running && Some(observed.id.as_str()) == preview.container_id.as_deref() => {
            Backing::Serving
        }
        Ok([_]) => Backing::Gone,
        Ok(_) => Backing::Unknown,
        Err(_) => match listed() {
            Ok(listed) if listed.iter().all(|c| c.name != preview.id) => Backing::Gone,
            Ok(_) | Err(_) => Backing::Unknown,
        },
    }
}
fn gateway(backing: Backing) -> String {
    let body = match backing {
        Backing::Serving => "The preview's server is not answering on its port.",
        Backing::Gone => "This preview's container has stopped. Start the preview again from its chat.",
        Backing::Unknown => "The preview's container could not be reached.",
    };
    format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
/// Inspects the container behind a connection that got no answer, replies
/// 502 and returns what is left for the proxy to do.
fn unanswered(isolation: &dyn Isolation, stream: &mut TcpStream, preview: &Preview) -> Vec<Effect> {
    let found = backing(preview, isolation.inspect(&[Target::Name(&preview.id)]), || {
        isolation.list(States::All, &Select::Any)
    });
    settle(found)
        .into_iter()
        .filter(|effect| match effect {
            Effect::Reply(backing) => {
                let _ = stream.write_all(gateway(*backing).as_bytes());
                false
            }
            Effect::Retire => true,
        })
        .collect()
}
/// Marks `gone`'s record unavailable and stops its proxy, if the record still
/// names the same running container. Returns whether it changed.
fn retire(previews: &mut [Preview], gone: &Preview) -> bool {
    previews
        .iter_mut()
        .find(|p| p.id == gone.id && p.status == PreviewStatus::Running && p.container_id == gone.container_id)
        .map(|record| {
            record.status = PreviewStatus::Unavailable;
            record.stopped.store(true, Ordering::Relaxed);
        })
        .is_some()
}
/// [`retire`] applied to the saved state, telling the chat's pages.
fn retiring(shared: Store) -> impl Fn(&Preview) + Send + Sync + 'static {
    move |gone| {
        let saved = shared.staged(|state, stage| {
            if retire(&mut state.previews, gone) {
                for chat in state.chats.iter_mut().filter(|c| c.id == gone.chat) {
                    chat.revision = chat.revision.saturating_add(1);
                }
                let _ = stage.save(state);
            }
        });
        let _ = saved.map(Staged::wait);
    }
}
fn forward(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    mut stream: TcpStream,
    preview: &Preview,
) -> io::Result<Vec<Effect>> {
    // macOS inherits the listener's nonblocking flag on accepted sockets.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut header = Vec::new();
    let end = loop {
        if let Some(index) = header.windows(4).position(|w| w == b"\r\n\r\n") {
            break index + 4;
        }
        if header.len() >= 32768 {
            return Err(fail("Preview header limit exceeded"));
        }
        let mut bytes = [0; 4096];
        let length = stream.read(&mut bytes)?;
        if length == 0 {
            return Ok(Vec::new());
        }
        header.extend_from_slice(&bytes[..length]);
    };
    if !allowed_header(&header[..end], preview.url.as_deref().unwrap_or("")) {
        stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(Vec::new());
    }
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = stream.try_clone()?;
    let id = preview
        .container_id
        .as_deref()
        .ok_or_else(|| fail("Preview container is not captured"))?;
    let forwarder = ExecSpec {
        container: id.into(),
        input: control_isolation::Input::Attached,
        argv: vec!["/tmp/control-port-forward".into(), preview.port.to_string()],
        ..ExecSpec::default()
    };
    let Ok(mut child) = isolation.exec(&forwarder, Streams::new(Stream::Piped, Stream::Piped, Stream::Null)) else {
        return Ok(unanswered(isolation, &mut stream, preview));
    };
    let mut input = child.stdin.take().ok_or_else(|| fail("Missing proxy input"))?;
    let mut output = child.stdout.take().ok_or_else(|| fail("Missing proxy output"))?;
    let child = Arc::new(Mutex::new(child));
    let writing = child.clone();
    let (_, effects) = spawner.alongside(
        move || {
            let result = input
                .write_all(&header)
                .and_then(|()| io::copy(&mut reader, &mut input));
            drop(input);
            if result.is_err()
                && let Ok(mut child) = writing.lock()
            {
                let _ = child.kill();
            }
        },
        || {
            // Nothing came back: say why instead of dropping the connection.
            let effects = match io::copy(&mut output, &mut stream) {
                Ok(0) => unanswered(isolation, &mut stream, preview),
                Ok(_) | Err(_) => Vec::new(),
            };
            let _ = stream.shutdown(Shutdown::Both);
            effects
        },
    );
    let mut child = child.lock().map_err(|_| fail("Proxy process unavailable"))?;
    let _ = child.kill();
    let _ = child.wait();
    Ok(effects)
}
fn allowed_header(header: &[u8], url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let expected = format!("{}:{}", url.host_str().unwrap_or(""), url.port().unwrap_or(80));
    let Ok(header) = std::str::from_utf8(header) else {
        return false;
    };
    let mut hosts = 0;
    for line in header.split("\r\n").skip(1).filter(|s| !s.is_empty()) {
        if line.starts_with([' ', '\t']) {
            return false;
        }
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if name.eq_ignore_ascii_case("host") {
            hosts += 1;
            if !value.trim().eq_ignore_ascii_case(&expected) {
                return false;
            }
        }
        if name.eq_ignore_ascii_case("cookie")
            && value
                .split(';')
                .filter_map(|c| c.trim().split_once('='))
                .any(|(name, _)| name == "control_operator")
        {
            return false;
        }
    }
    hosts == 1
}
/// The preview's proxy, as a service to start: it accepts until shutdown or
/// the preview stops, each connection as its own job. A connection that finds
/// the container gone retires the preview, which closes the listener.
fn proxy(
    preview: Preview,
    listener: TcpListener,
    isolation: &'static dyn Isolation,
    retire: impl Fn(&Preview) + Send + Sync + 'static,
) -> io::Result<Start> {
    listener.set_nonblocking(true)?;
    let retire = Arc::new(retire);
    Ok(Start::service_spawning(
        Some("control-preview-proxy".into()),
        move |spawner| {
            let connections = Arc::new(AtomicUsize::new(0));
            while !crate::shutdown::requested() && !preview.stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if connections.fetch_add(1, Ordering::Relaxed) >= 16 {
                            connections.fetch_sub(1, Ordering::Relaxed);
                            continue;
                        }
                        let count = connections.clone();
                        let target = preview.clone();
                        let forwarding = spawner.clone();
                        let retire = retire.clone();
                        spawner
                            .run(Start::job(None, move || {
                                let effects = forward(&forwarding, isolation, stream, &target).unwrap_or_default();
                                if effects.contains(&Effect::Retire) {
                                    target.stopped.store(true, Ordering::Relaxed);
                                    retire(&target);
                                }
                                count.fetch_sub(1, Ordering::Relaxed);
                            }))
                            .expect("failed to spawn thread");
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    Err(_) => break,
                }
            }
        },
    ))
}
pub fn restore(shared: Store, spawner: &Spawner, isolation: &'static dyn Isolation) {
    let records = shared.read(|s| s.previews.clone()).unwrap_or_default();
    let unavailable = retiring(shared.clone());
    for preview in records.into_iter().filter(|p| p.status == PreviewStatus::Running) {
        if crate::shutdown::requested() {
            break;
        }
        let result = (|| {
            verify(isolation, &preview.id, &preview.attempt)?;
            let observed = isolation.inspect(&[Target::Name(&preview.id)])?;
            if observed.first().map(|o| o.id.as_str()) != preview.container_id.as_deref() {
                return Err(fail("Preview container identity changed"));
            }
            let url =
                reqwest::Url::parse(preview.url.as_deref().unwrap_or("")).map_err(|_| fail("Invalid preview URL"))?;
            if url.host_str() != Some(format!("{}.localhost", preview.id).as_str()) {
                return Err(fail("Invalid preview origin"));
            }
            let listener = TcpListener::bind(("127.0.0.1", url.port().ok_or_else(|| fail("Missing preview port"))?))?;
            proxy(preview.clone(), listener, isolation, retiring(shared.clone())).and_then(|serve| spawner.run(serve))
        })();
        if result.is_err() {
            unavailable(&preview);
        }
    }
}
pub fn stop(shared: &Store, chat: &str, id: &str) -> io::Result<()> {
    let preview = shared.read(|state| {
        state
            .previews
            .iter()
            .find(|p| p.chat == chat && p.id == id)
            .cloned()
            .ok_or_else(|| fail("Preview not found in this chat"))
    })??;
    stop_resource(crate::engine::isolation(), &preview)?;
    shared
        .staged(|state, stage| {
            let record = state
                .previews
                .iter_mut()
                .find(|p| p.id == id)
                .filter(|p| p.container_id == preview.container_id && p.url == preview.url)
                .ok_or_else(|| fail("Preview changed while stopping; review its current state"))?;
            record.status = PreviewStatus::Stopped;
            record.stopped.store(true, Ordering::Relaxed);
            for c in state.chats.iter_mut().filter(|c| c.id == chat) {
                c.revision = c.revision.saturating_add(1);
            }
            stage.save(state)
        })?
        .wait()?
}
/// Chat `chat`'s listed previews as plain data. A preview is framed only at
/// the origin its start produced, re-read as [`Address`]; a running record
/// whose saved URL is not exactly that origin is listed as unavailable.
pub(crate) fn endpoints(previews: &[Preview], chat: &str) -> Vec<Endpoint> {
    previews
        .iter()
        .filter(|p| p.chat == chat && p.status.is_retained())
        .map(|p| Endpoint {
            id: p.id.clone(),
            port: p.port,
            state: match &p.status {
                PreviewStatus::Running => p
                    .url
                    .as_deref()
                    .and_then(|url| Address::of(&p.id, url))
                    .map_or(View::Unavailable, |address| View::Running { address }),
                PreviewStatus::Preparing => View::Preparing,
                PreviewStatus::Failed => View::Failed,
                PreviewStatus::Unavailable | PreviewStatus::Stopped => View::Unavailable,
                PreviewStatus::Unrecognised(_) => View::Unknown,
            },
        })
        .collect()
}
/// The DM page's policy for chat `chat`: besides its own panes it may frame
/// exactly the origins of this chat's running previews as listed now. A
/// preview that starts later is framed once the page reloads.
pub(crate) fn dm_policy(previews: &[Preview], chat: &str) -> control_http::Policy {
    let listed = endpoints(previews, chat);
    control_http::Policy::Dm(control_http::Frames::new(listed.iter().filter_map(
        |endpoint| match &endpoint.state {
            View::Running { address } => Some(address.origin()),
            View::Preparing | View::Failed | View::Unavailable | View::Unknown => None,
        },
    )))
}
pub fn links(previews: &[Preview], chat: &str) -> String {
    let mut html = String::new();
    for preview in previews.iter().filter(|p| p.chat == chat && p.status.is_retained()) {
        let link = preview
            .url
            .as_ref()
            .filter(|_| preview.status == PreviewStatus::Running)
            .map(|url| {
                format!(
                    "<a target='_blank' rel='noopener noreferrer' href='{}'>Open preview ↗</a>",
                    crate::escape(url)
                )
            })
            .unwrap_or_else(|| format!("<span>Preview · {}</span>", crate::escape(preview.status.as_str())));
        html.push_str(&format!("<div class='preview-link'>{link}<form method='post' target='_top' action='/dm/{chat}/preview/stop'><input type='hidden' name='id' value='{}'><button>Stop</button></form></div>",crate::escape(&preview.id)));
    }
    html
}

pub(crate) mod pane;
#[cfg(test)]
mod tests;
