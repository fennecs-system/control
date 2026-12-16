//! Containers as data and one interface. A [`RunSpec`] says what runs and
//! under which limits; an [`Isolation`] backend carries it out. Callers never
//! build engine argument vectors, so another backend can replace [`Docker`]
//! and a test can stand in for both.
//!
//! This layer reports what the host observes (a child's exit status); what the
//! program inside claims (its output stream, result files) is the caller's.
//! Every container drops all capabilities and gains no new privileges: those
//! are not options.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    process::{Child, Stdio},
};

mod docker;
/// Pinned engine argument vectors for launch-site tests.
#[cfg(any(test, feature = "testing"))]
pub mod golden;
mod observed;
#[cfg(any(test, feature = "testing"))]
pub mod scripted;
pub use docker::{Docker, bounded_output};
pub use observed::*;

/// A pinned image reference, as the engine names it (`sha256:…`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageId(String);
impl ImageId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Whether this names one immutable image by content digest
    /// (`sha256:…` or `name@sha256:…`) and cannot be read as an option.
    pub fn pinned(&self) -> bool {
        let s = self.0.as_str();
        if s.starts_with('-') || s.chars().any(char::is_whitespace) {
            return false;
        }
        let digest = s
            .strip_prefix("sha256:")
            .or_else(|| s.split_once("@sha256:").map(|(_, hash)| hash));
        digest.is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}
impl From<&str> for ImageId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}
impl From<String> for ImageId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

/// A container as the engine identifies it. Opaque here; a backend checks the
/// form of the IDs it reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContainerId(String);
impl ContainerId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl From<String> for ContainerId {
    fn from(id: String) -> Self {
        Self(id)
    }
}
impl From<&str> for ContainerId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}
/// A container named by its engine ID or by the name Control gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Id(&'a ContainerId),
    Name(&'a str),
}
/// Which containers a listing includes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum States {
    Running,
    All,
}
/// Which containers a listing selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Select {
    Id(ContainerId),
    /// Exactly this name.
    Name(String),
    /// Every one of these labels.
    Labels(Vec<(String, String)>),
    Any,
}

/// Numeric owner of the container's processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub uid: u32,
    pub gid: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Access {
    #[default]
    ReadOnly,
    ReadWrite,
}
/// A memory or filesystem size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Size {
    Bytes(u64),
    Mib(u64),
    Gib(u64),
}
impl Size {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Bytes(n) => n,
            Self::Mib(n) => n.saturating_mul(1024 * 1024),
            Self::Gib(n) => n.saturating_mul(1024 * 1024 * 1024),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// A host path: absolute UTF-8 without commas or newlines.
    Bind(PathBuf),
    /// A named engine volume.
    Volume(String),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub source: Source,
    pub target: String,
    pub access: Access,
}
/// Credential material handed to the program, kept apart from ordinary mounts
/// so every place a secret enters a container is visible here. Today the
/// material is a host file; `name` says which secret it is, independent of
/// where it is stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMount {
    pub name: String,
    pub source: PathBuf,
    pub target: String,
    /// `ReadWrite` lets the program write it back (a CLI refreshing its token).
    pub access: Access,
}
/// Whether a tmpfs may hold executables; `Engine` keeps the engine's default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exec {
    #[default]
    Engine,
    Allow,
    Deny,
}
/// An in-memory filesystem; always `rw,nosuid`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tmpfs {
    pub target: String,
    pub size: Size,
    pub owner: Option<User>,
    pub exec: Exec,
    pub nodev: bool,
    /// Permission bits of the mount point.
    pub mode: Option<u32>,
}
impl Tmpfs {
    pub fn new(target: &str, size: Size) -> Self {
        Self {
            target: target.into(),
            size,
            owner: None,
            exec: Exec::Engine,
            nodev: false,
            mode: None,
        }
    }
    pub fn owned(self, owner: User) -> Self {
        Self {
            owner: Some(owner),
            ..self
        }
    }
    /// Owned by `owner` and closed to every other uid (mode 0700), whatever
    /// the engine reports as the owner of files mounted beneath it.
    pub fn private(self, owner: User) -> Self {
        Self {
            owner: Some(owner),
            mode: Some(0o700),
            ..self
        }
    }
}
/// Maximum GPU devices attachable to a single container via an explicit grant.
pub const MAX_GPU_DEVICES: usize = 8;

/// Explicit, non-privileged GPU device grant for a container.
///
/// Never grants `--privileged` or arbitrary `/dev` passthrough:
/// - `Nvidia`: attaches only exact validated device indices or UUIDs via `--gpus device=<ids>`.
/// - `DrmRender`: attaches only exact Linux DRM render nodes `/dev/dri/renderD<128..=255>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "vendor", rename_all = "snake_case")]
pub enum GpuGrant {
    Nvidia { device_ids: Vec<String> },
    DrmRender { render_nodes: Vec<u16> },
}

impl GpuGrant {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Nvidia { device_ids } => {
                if device_ids.is_empty() || device_ids.len() > MAX_GPU_DEVICES {
                    return Err("Nvidia GPU grant requires 1–8 explicit device IDs.");
                }
                let mut seen = std::collections::BTreeSet::new();
                for id in device_ids {
                    if !valid_nvidia_device_id(id) {
                        return Err("Nvidia GPU device ID must be a numeric index (0..9999) or GPU-<hex-uuid>.");
                    }
                    if !seen.insert(id.as_str()) {
                        return Err("Nvidia GPU grant contains duplicate device IDs.");
                    }
                }
                Ok(())
            }
            Self::DrmRender { render_nodes } => {
                if render_nodes.is_empty() || render_nodes.len() > MAX_GPU_DEVICES {
                    return Err("DRM render GPU grant requires 1–8 explicit renderD nodes.");
                }
                let mut seen = std::collections::BTreeSet::new();
                for &node in render_nodes {
                    if !(128..=255).contains(&node) {
                        return Err("DRM render node number must be between 128 and 255 (/dev/dri/renderD128..255).");
                    }
                    if !seen.insert(node) {
                        return Err("DRM render GPU grant contains duplicate render nodes.");
                    }
                }
                Ok(())
            }
        }
    }

    pub fn count(&self) -> usize {
        match self {
            Self::Nvidia { device_ids } => device_ids.len(),
            Self::DrmRender { render_nodes } => render_nodes.len(),
        }
    }

    /// Canonical sorted device identifiers (`"nvidia:<id>"` or `"drm:renderD<N>"`)
    /// used for capacity accounting, approval grants, and `Observed` drift verification.
    pub fn canonical_devices(&self) -> Vec<String> {
        let mut out: Vec<String> = match self {
            Self::Nvidia { device_ids } => device_ids.iter().map(|id| format!("nvidia:{id}")).collect(),
            Self::DrmRender { render_nodes } => render_nodes.iter().map(|n| format!("drm:renderD{n}")).collect(),
        };
        out.sort();
        out.dedup();
        out
    }

    /// Parse a validated canonical device list (`"nvidia:<id>"` or `"drm:renderD<N>"`)
    /// into a homogeneous [`GpuGrant`].
    pub fn parse_canonical_devices(devices: &[String]) -> Result<Self, &'static str> {
        if devices.is_empty() || devices.len() > MAX_GPU_DEVICES {
            return Err("GPU grant requires 1–8 canonical device IDs (e.g. nvidia:0 or drm:renderD128).");
        }
        let mut nvidia = Vec::new();
        let mut drm = Vec::new();
        for raw in devices {
            let trimmed = raw.trim();
            if let Some(id) = trimmed.strip_prefix("nvidia:") {
                nvidia.push(id.to_owned());
            } else if let Some(rest) = trimmed.strip_prefix("drm:renderD") {
                let node: u16 = rest
                    .parse()
                    .map_err(|_| "DRM device ID must be drm:renderD<128..=255>.")?;
                drm.push(node);
            } else {
                return Err("GPU device ID must start with 'nvidia:' or 'drm:renderD'.");
            }
        }
        if !nvidia.is_empty() && !drm.is_empty() {
            return Err("A single GPU grant cannot mix nvidia and drm devices.");
        }
        let grant = if !nvidia.is_empty() {
            nvidia.sort();
            Self::Nvidia { device_ids: nvidia }
        } else {
            drm.sort_unstable();
            Self::DrmRender { render_nodes: drm }
        };
        grant.validate()?;
        Ok(grant)
    }
}

pub fn valid_nvidia_device_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    // Canonical numeric index without leading zeros (`0`, `1`, ..., `9999`).
    if id == "0" || (!id.starts_with('0') && id.len() <= 4 && id.bytes().all(|b| b.is_ascii_digit())) {
        return true;
    }
    // Exact full lowercase canonical NVIDIA UUID (`GPU-8-4-4-4-12`); shortened
    // prefixes and mixed-case variants are rejected so aliases cannot bypass
    // exclusive per-device accounting.
    if let Some(rest) = id.strip_prefix("GPU-") {
        let mut parts = rest.split('-');
        let expected = [8usize, 4, 4, 4, 12];
        for len in expected {
            let Some(part) = parts.next() else {
                return false;
            };
            if part.len() != len || !part.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return false;
            }
        }
        return parts.next().is_none();
    }
    false
}

/// Resource bounds; `None` leaves the engine default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub pids: Option<u64>,
    pub memory: Option<Size>,
    /// Memory plus swap; equal to `memory` forbids swapping.
    pub memory_swap: Option<Size>,
    pub cpus: Option<u64>,
    /// Per-file write size limit (`RLIMIT_FSIZE`, `--ulimit fsize=N:N`).
    pub file_size: Option<Size>,
    /// Optional explicit non-privileged GPU device grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<GpuGrant>,
}
/// Whether `/proc` keeps the engine's masked paths. `Unmasked` lets an inner
/// sandbox mount its own proc; no capability is granted with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Proc {
    #[default]
    Masked,
    Unmasked,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Network {
    #[default]
    Engine,
    None,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Logs {
    #[default]
    Engine,
    None,
    /// Kept by the engine, rotated at `max_size` across `max_files` files.
    Local {
        max_size: Size,
        max_files: u32,
    },
}
/// What the program's standard input is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    #[default]
    Closed,
    /// The caller's standard input.
    Attached,
    /// The caller's terminal, for an interactive sign-in.
    Terminal,
}

/// What runs as the container's first process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pid1 {
    #[default]
    Program,
    /// A minimal init that reaps orphans and forwards signals to the program.
    Init,
}

/// One container: what runs, as whom, with what, under which limits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    pub name: String,
    pub image: ImageId,
    /// Replaces the image's entrypoint; `argv` follows it.
    pub entrypoint: Option<String>,
    pub argv: Vec<String>,
    pub user: Option<User>,
    pub workdir: Option<String>,
    pub env: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
    pub secrets: Vec<SecretMount>,
    pub tmpfs: Vec<Tmpfs>,
    /// `ReadOnly` makes the image's root filesystem immutable.
    pub root: Access,
    pub limits: Limits,
    pub seccomp: Option<PathBuf>,
    pub proc: Proc,
    pub network: Network,
    pub logs: Logs,
    pub input: Input,
    pub pid1: Pid1,
    /// A cap on the container's writable layer, where the engine supports one.
    pub disk: Option<Size>,
}
impl RunSpec {
    pub fn env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }
    /// Directs disposable temp, cache, state, and data files onto `/tmp`
    /// (RAM-backed tmpfs) without moving `HOME` or `XDG_CONFIG_HOME`, so
    /// provider logins and config mounts stay intact.
    pub fn ephemeral_tmp(self) -> Self {
        self.env("TMPDIR", "/tmp")
            .env("XDG_CACHE_HOME", "/tmp/cache")
            .env("XDG_STATE_HOME", "/tmp/state")
            .env("XDG_DATA_HOME", "/tmp/data")
    }
    pub fn label(mut self, name: &str, value: &str) -> Self {
        self.labels.push((name.into(), value.into()));
        self
    }
    pub fn bind(mut self, source: impl Into<PathBuf>, target: &str, access: Access) -> Self {
        self.mounts.push(Mount {
            source: Source::Bind(source.into()),
            target: target.into(),
            access,
        });
        self
    }
    pub fn secret(mut self, name: &str, source: impl Into<PathBuf>, target: &str, access: Access) -> Self {
        self.secrets.push(SecretMount {
            name: name.into(),
            source: source.into(),
            target: target.into(),
            access,
        });
        self
    }
    pub fn tmpfs(mut self, tmpfs: Tmpfs) -> Self {
        self.tmpfs.push(tmpfs);
        self
    }
    pub fn args<S: AsRef<str>>(mut self, words: impl IntoIterator<Item = S>) -> Self {
        self.argv.extend(words.into_iter().map(|word| word.as_ref().to_owned()));
        self
    }
}

/// Where one of a child's standard streams goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Null,
    Piped,
    Inherit,
}
impl Stream {
    pub fn stdio(self) -> Stdio {
        match self {
            Self::Null => Stdio::null(),
            Self::Piped => Stdio::piped(),
            Self::Inherit => Stdio::inherit(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Streams {
    pub stdin: Stream,
    pub stdout: Stream,
    pub stderr: Stream,
}
impl Streams {
    pub const fn new(stdin: Stream, stdout: Stream, stderr: Stream) -> Self {
        Self { stdin, stdout, stderr }
    }
    /// The terminal's own streams, for an interactive sign-in.
    pub const INHERIT: Self = Self::new(Stream::Inherit, Stream::Inherit, Stream::Inherit);
    pub fn apply(self, command: &mut std::process::Command) -> &mut std::process::Command {
        command
            .stdin(self.stdin.stdio())
            .stdout(self.stdout.stdio())
            .stderr(self.stderr.stdio())
    }
}

/// A program run inside a running container.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecSpec {
    pub container: ContainerId,
    pub user: Option<User>,
    pub workdir: Option<String>,
    pub env: Vec<(String, String)>,
    /// `Attached` gives the program the caller's standard input.
    pub input: Input,
    pub argv: Vec<String>,
}

/// The container operations Control performs. Implementations carry out a
/// [`RunSpec`] faithfully or fail; they never weaken it. Operations that run a
/// program (`spawn`, `exec`, `wait`, `logs`) return its process; the rest
/// return what the engine reports, as data.
pub trait Isolation: Sync {
    /// Whether the engine answers and runs Linux containers.
    fn ready(&self) -> bool;
    /// A readiness probe that can stop during shutdown. Blocking backends
    /// override this to cancel the in-flight request, not only its next start.
    fn ready_cancellable(&self, cancelled: &dyn Fn() -> bool) -> bool {
        !cancelled() && self.ready()
    }
    /// Whether the engine can enforce [`RunSpec::disk`].
    fn disk_quota(&self) -> io::Result<bool>;
    /// The labels of a local image; fails when the image is not present.
    fn image_labels(&self, image: &ImageId) -> io::Result<HashMap<String, String>>;
    /// Starts `spec` attached to this process; the container is removed when
    /// it exits. The child is the engine client, whose exit status is the
    /// program's.
    fn spawn(&self, spec: &RunSpec, streams: Streams) -> io::Result<Child>;
    /// Starts `spec` in the background and returns its ID.
    fn run_detached(&self, spec: &RunSpec) -> io::Result<ContainerId>;
    /// Creates `spec` without starting it; failures keep the engine's reason.
    fn create(&self, spec: &RunSpec) -> io::Result<ContainerId>;
    fn start(&self, id: &ContainerId) -> io::Result<()>;
    fn kill(&self, id: &ContainerId) -> io::Result<()>;
    /// Removes a container, stopping it first if it runs.
    fn remove(&self, target: Target<'_>) -> io::Result<()>;
    /// Inspects each target; fails if any is absent.
    fn inspect(&self, targets: &[Target<'_>]) -> io::Result<Vec<Observed>>;
    fn list(&self, states: States, select: &Select) -> io::Result<Vec<Listed>>;
    fn exec(&self, spec: &ExecSpec, streams: Streams) -> io::Result<Child>;
    /// A process that exits when the container does.
    fn wait(&self, id: &ContainerId) -> io::Result<Child>;
    /// A process printing the last `tail` lines of the container's output on
    /// its standard output.
    fn logs(&self, id: &ContainerId, tail: u32) -> io::Result<Child>;
    /// One sample per container, keyed by ID; the engine measures for about a second.
    fn stats(&self, ids: &[&ContainerId]) -> io::Result<HashMap<String, Stats>>;
    fn top(&self, id: &ContainerId) -> io::Result<Vec<Process>>;
    /// Creates a local volume with `labels`; an existing one is left unchanged.
    fn volume_create(&self, name: &str, labels: &[(&str, &str)]) -> io::Result<()>;
    fn volume_inspect(&self, name: &str) -> io::Result<Vec<ObservedVolume>>;
    fn volumes(&self, labels: &[(&str, &str)]) -> io::Result<Vec<ListedVolume>>;
    /// Removes a volume; the engine refuses one still mounted.
    fn volume_remove(&self, name: &str) -> io::Result<()>;
}

#[cfg(test)]
mod tests;
