//! Bounded, offline, credential-free ephemeral lambda runner.
//!
//! Runs a short deterministic snippet (`sh`, `python`, `node`, or `rust`) inside
//! a read-only-root, network-disabled, throwaway Nix container (`--rm`), passing
//! JSON `input` on stdin and capturing structured JSON/text output. Consumes zero
//! persistent service reservation pool budget; bounded by a configurable
//! aggregate in-flight RAM pool and concurrency ceiling ([`Budget`]) plus
//! per-container hard cgroup limits.

use crate::{State, runtime::Run, store::Store, worker_profile::Profile};
use control_effect::spawn::Spawner;
use control_isolation::{
    Access, Exec, Input as ContainerInput, Isolation, Limits, Mount, Network, RunSpec, Size, Source, Tmpfs, User,
};
pub use control_program::{
    DEFAULT_LAMBDA_TIMEOUT_SECONDS, DEFAULT_MAX_LAMBDA_MEMORY_MB, DEFAULT_MAX_LAMBDA_TIMEOUT_SECONDS,
    LambdaRuntime as Runtime, MIN_LAMBDA_TIMEOUT_SECONDS, MIN_SCRIPT_LAMBDA_MEMORY_MB,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) mod http_broker;
pub use http_broker::{
    CONTAINER_HTTP_DIR, CONTAINER_HTTP_REQ_FILE, CONTAINER_HTTP_RES_DIR, MAX_ALLOWED_ORIGINS, MAX_REQUEST_FILE_BYTES,
    MAX_SECRET_HEADERS, NetworkPolicy, SecretHeader, validate_origins,
};

pub const TOOL_NAME: &str = "control_lambda_run";
pub const MAX_CONCURRENT_LAMBDAS: usize = 8;
pub const DEFAULT_LAMBDA_POOL_MEMORY_GIB: u64 = 16;
pub const MAX_CODE_BYTES: usize = 32 * 1024;
pub const MAX_INPUT_BYTES: usize = 256 * 1024;
pub const MIN_TIMEOUT_SECONDS: u64 = MIN_LAMBDA_TIMEOUT_SECONDS as u64;
pub const DEFAULT_MAX_TIMEOUT_SECONDS: u64 = DEFAULT_MAX_LAMBDA_TIMEOUT_SECONDS as u64;
pub const DEFAULT_TIMEOUT_SECONDS: u64 = DEFAULT_LAMBDA_TIMEOUT_SECONDS as u64;
pub const MIN_SCRIPT_MEMORY_MB: u64 = MIN_SCRIPT_LAMBDA_MEMORY_MB as u64;
pub const DEFAULT_MAX_MEMORY_MB: u64 = DEFAULT_MAX_LAMBDA_MEMORY_MB as u64;
/// Exact `u64` byte-representation ceiling in MiB (`(2^64 - 1) / 2^20`), so
/// every accepted MiB limit converts losslessly to `u64` bytes in isolation.
const MAX_REPRESENTABLE_MEMORY_MB: u64 = u64::MAX / (1024 * 1024);
const STDOUT_LIMIT_BYTES: usize = 64 * 1024;
const STDERR_LIMIT_BYTES: usize = 16 * 1024;

/// Configurable node-wide admission budget for in-flight ephemeral lambdas.
///
/// Defaults keep lambdas lightweight (128 MiB script / 512 MiB rust, 15 s default
/// timeout) while allowing larger one-off calculations (up to 12 GiB and 60 s per
/// call within a 16 GiB aggregate in-flight pool). Operators can configure any
/// positive host-appropriate caps via `lambda-memory-gib`, `lambda-max-memory-mib`,
/// `lambda-max-timeout-seconds`, and `lambda-max-concurrent` in the node config
/// directory — no arbitrary compile-time memory or timeout ceiling is imposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub pool_memory_mb: u64,
    pub max_memory_mb: u64,
    pub max_timeout_seconds: u64,
    pub max_concurrent: usize,
}

impl Budget {
    pub const DEFAULT: Self = Self {
        pool_memory_mb: DEFAULT_LAMBDA_POOL_MEMORY_GIB * 1024,
        max_memory_mb: DEFAULT_MAX_MEMORY_MB,
        max_timeout_seconds: DEFAULT_MAX_TIMEOUT_SECONDS,
        max_concurrent: MAX_CONCURRENT_LAMBDAS,
    };

    pub fn from_settings(setting: impl Fn(&str) -> Option<String>) -> Self {
        let read_u64 = |name: &str| {
            setting(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|&v| v > 0)
        };
        let pool_memory_mb = read_u64("lambda-memory-gib")
            .and_then(|gib| gib.checked_mul(1024))
            .filter(|&mb| mb <= MAX_REPRESENTABLE_MEMORY_MB)
            .unwrap_or(Self::DEFAULT.pool_memory_mb);
        let max_memory_mb = read_u64("lambda-max-memory-mib")
            .filter(|&v| v >= u64::from(control_program::MIN_RUST_LAMBDA_MEMORY_MB) && v <= MAX_REPRESENTABLE_MEMORY_MB)
            .unwrap_or(Self::DEFAULT.max_memory_mb)
            .min(pool_memory_mb);
        let max_timeout_seconds = read_u64("lambda-max-timeout-seconds")
            .filter(|&v| v <= u64::from(u32::MAX))
            .unwrap_or(Self::DEFAULT.max_timeout_seconds);
        let max_concurrent = read_u64("lambda-max-concurrent")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(Self::DEFAULT.max_concurrent);
        Self {
            pool_memory_mb,
            max_memory_mb,
            max_timeout_seconds,
            max_concurrent,
        }
    }
}

#[cfg(not(test))]
pub(crate) fn budget() -> Budget {
    let directory = crate::config::directory().ok();
    Budget::from_settings(|name| std::fs::read_to_string(directory.as_ref()?.join(name)).ok())
}

/// Unit tests never read the operator's node configuration.
#[cfg(test)]
pub(crate) fn budget() -> Budget {
    Budget::DEFAULT
}

/// Fixed in-container bootstrap for `Runtime::Rust`: writes source from `$1` to
/// `/tmp/main.rs`, compiles with `rustc`, and execs `/tmp/main` inheriting stdin.
const RUST_BOOTSTRAP: &str =
    "printf '%s' \"$1\" > /tmp/main.rs && rustc --edition=2024 -O /tmp/main.rs -o /tmp/main && exec /tmp/main";

#[derive(Default)]
struct InFlightState {
    active: usize,
    memory_mb: u64,
}

struct InFlightPool(Mutex<InFlightState>);

impl InFlightPool {
    const fn new() -> Self {
        Self(Mutex::new(InFlightState {
            active: 0,
            memory_mb: 0,
        }))
    }
}

static IN_FLIGHT: InFlightPool = InFlightPool::new();
static LAMBDA_SEQ: AtomicU64 = AtomicU64::new(0);

fn pids_limit(runtime: Runtime) -> u64 {
    match runtime {
        Runtime::Sh | Runtime::Python | Runtime::Node => 32,
        Runtime::Rust => 64,
    }
}

fn tmpfs_mb(runtime: Runtime) -> u64 {
    match runtime {
        Runtime::Sh | Runtime::Python | Runtime::Node => 32,
        Runtime::Rust => 96,
    }
}

fn supported_by(runtime: Runtime, profile: Profile) -> bool {
    match (runtime, profile) {
        (Runtime::Sh | Runtime::Rust, _) | (Runtime::Python | Runtime::Node, Profile::Full) => true,
        (Runtime::Python | Runtime::Node, Profile::Lite) => false,
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LambdaRequest {
    pub runtime: Runtime,
    pub code: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub memory_mb: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedLambda {
    pub runtime: Runtime,
    pub code: String,
    pub input_bytes: Vec<u8>,
    pub timeout_seconds: u64,
    pub memory_mb: u64,
}

impl LambdaRequest {
    pub fn validate(self) -> io::Result<ValidatedLambda> {
        self.validate_with_budget(budget())
    }

    pub fn validate_with_budget(self, budget: Budget) -> io::Result<ValidatedLambda> {
        if self.code.trim().is_empty() || self.code.len() > MAX_CODE_BYTES || self.code.contains('\0') {
            return Err(io::Error::other(format!(
                "Lambda code must contain 1..={MAX_CODE_BYTES} bytes without NUL"
            )));
        }
        let input_bytes = serde_json::to_vec(&self.input).map_err(io::Error::other)?;
        if input_bytes.len() > MAX_INPUT_BYTES {
            return Err(io::Error::other(format!(
                "Lambda input JSON exceeds {MAX_INPUT_BYTES} byte limit"
            )));
        }
        let timeout_seconds = self.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS);
        if !(MIN_TIMEOUT_SECONDS..=budget.max_timeout_seconds).contains(&timeout_seconds) {
            return Err(io::Error::other(format!(
                "Lambda timeout_seconds must be within {MIN_TIMEOUT_SECONDS}..={} (configure lambda-max-timeout-seconds to raise)",
                budget.max_timeout_seconds
            )));
        }
        let memory_mb = self
            .memory_mb
            .unwrap_or_else(|| u64::from(self.runtime.default_memory_mb()));
        let min_mb = u64::from(self.runtime.min_memory_mb());
        let max_mb = budget
            .max_memory_mb
            .min(budget.pool_memory_mb)
            .min(MAX_REPRESENTABLE_MEMORY_MB);
        if !(min_mb..=max_mb).contains(&memory_mb) {
            return Err(io::Error::other(format!(
                "Lambda memory_mb for runtime '{}' must be within {min_mb}..={max_mb} (configure lambda-max-memory-mib / lambda-memory-gib to raise)",
                self.runtime.as_str()
            )));
        }
        Ok(ValidatedLambda {
            runtime: self.runtime,
            code: self.code,
            input_bytes,
            timeout_seconds,
            memory_mb,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LambdaResult {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub runtime: Runtime,
    pub stdout: String,
    pub stdout_truncated: bool,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
}

/// RAII admission guard reserving one concurrency slot and `memory_mb` from
/// the aggregate in-flight lambda pool. Always releases on early return or panic.
struct LambdaGuard<'a> {
    pool: &'a InFlightPool,
    memory_mb: u64,
}

impl<'a> LambdaGuard<'a> {
    fn try_acquire(pool: &'a InFlightPool, memory_mb: u64, budget: Budget) -> io::Result<Self> {
        if memory_mb > budget.max_memory_mb {
            return Err(io::Error::other(format!(
                "Lambda memory_mb ({memory_mb} MiB) exceeds node per-lambda cap ({} MiB; configure lambda-max-memory-mib / lambda-memory-gib)",
                budget.max_memory_mb
            )));
        }
        let mut state = pool
            .0
            .lock()
            .map_err(|_| io::Error::other("Lambda admission pool state unavailable"))?;
        if state.active >= budget.max_concurrent {
            return Err(io::Error::other(format!(
                "Lambda concurrency limit reached ({} concurrent lambdas; configure lambda-max-concurrent or retry shortly)",
                budget.max_concurrent
            )));
        }
        if state.memory_mb.saturating_add(memory_mb) > budget.pool_memory_mb {
            return Err(io::Error::other(format!(
                "Lambda memory pool busy ({memory_mb} MiB requested, {} MiB in flight of {} MiB pool; configure lambda-memory-gib or retry shortly)",
                state.memory_mb, budget.pool_memory_mb
            )));
        }
        state.active += 1;
        state.memory_mb = state.memory_mb.saturating_add(memory_mb);
        Ok(Self { pool, memory_mb })
    }
}

impl Drop for LambdaGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active = state.active.saturating_sub(1);
        state.memory_mb = state.memory_mb.saturating_sub(self.memory_mb);
    }
}

pub fn definition() -> Value {
    definition_for(false)
}

pub fn operator_definition() -> Value {
    definition_for(true)
}

fn definition_for(operator: bool) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "list_named".into(),
        json!({
            "type": "boolean",
            "description": "When true, return operator-registered named lambdas (name, runtime, description, allowed_origins) without running a container."
        }),
    );
    properties.insert(
        "named".into(),
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 64,
            "description": "Invoke an operator-registered named lambda (inherits its operator-defined code, allowed_origins, and host-injected auth headers)."
        }),
    );
    properties.insert(
        "runtime".into(),
        json!({
            "type": "string",
            "enum": ["sh", "python", "node", "rust"],
            "description": "Execution runtime inside the container (required for inline code)."
        }),
    );
    properties.insert(
        "code".into(),
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_CODE_BYTES,
            "description": "Inline source code to execute. Reads JSON input from stdin; write JSON or text to stdout."
        }),
    );
    properties.insert(
        "input".into(),
        json!({
            "description": "Optional JSON payload passed to the lambda on stdin (defaults to null; max 256 KiB)."
        }),
    );
    properties.insert(
        "timeout_seconds".into(),
        json!({
            "type": "integer",
            "minimum": MIN_TIMEOUT_SECONDS,
            "default": DEFAULT_TIMEOUT_SECONDS,
            "description": "Wall-clock timeout in seconds (default 15; default node cap 60 s, configurable via lambda-max-timeout-seconds)."
        }),
    );
    properties.insert(
        "memory_mb".into(),
        json!({
            "type": "integer",
            "minimum": MIN_SCRIPT_MEMORY_MB,
            "description": "Hard container RAM cap in MiB (defaults to 128 for sh/python/node, 512 for rust; min 32 script / 256 rust; default node cap 12288 MiB within a 16 GiB in-flight pool, configurable via lambda-memory-gib and lambda-max-memory-mib)."
        }),
    );
    properties.insert(
        "origins".into(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 256},
            "maxItems": MAX_ALLOWED_ORIGINS,
            "description": "Optional allowlist of public HTTP(S) origins reachable through the host HTTP mailbox ($CONTROL_HTTP_DIR=/run/control-http) while the container remains --network none. Workers may only name origins already approved for this chat."
        }),
    );
    if operator {
        properties.insert(
            "secret_headers".into(),
            json!({
                "type": "array",
                "maxItems": MAX_SECRET_HEADERS,
                "items": {
                    "type": "object",
                    "properties": {
                        "origin": {"type": "string", "maxLength": 256},
                        "header": {"type": "string", "minLength": 1, "maxLength": 64},
                        "secret": {"type": "string", "minLength": 1, "maxLength": 128},
                        "prefix": {"type": "string", "maxLength": 64}
                    },
                    "required": ["origin", "header", "secret"],
                    "additionalProperties": false
                },
                "description": "Operator-only host-injected vault secret headers bound to exact allowed origins (never exposed to containers or models)."
            }),
        );
    }
    json!({
        "name": TOOL_NAME,
        "description": concat!(
            "Run a bounded ephemeral snippet (sh, python, node, or rust) or an operator-registered named lambda in a ",
            "read-only-root, --network none throwaway Nix container. JSON input is delivered on stdin; stdout is returned ",
            "as text and parsed as json when valid JSON. When allowed origins are configured, outbound HTTP(S) runs ",
            "through the host broker at $CONTROL_HTTP_DIR (/run/control-http) with public-IP checks and host-only auth ",
            "header injection. Pass list_named=true to list registered named lambdas."
        ),
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(properties),
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

#[cfg(test)]
pub fn container_spec(name: &str, image: &str, lambda: &ValidatedLambda) -> RunSpec {
    container_spec_with_http(name, image, lambda, None)
}

pub(crate) fn container_spec_with_http(
    name: &str,
    image: &str,
    lambda: &ValidatedLambda,
    http: Option<(&Path, &Path, &NetworkPolicy)>,
) -> RunSpec {
    let tmpfs_exec = match lambda.runtime {
        Runtime::Rust => Exec::Allow,
        Runtime::Sh | Runtime::Python | Runtime::Node => Exec::Deny,
    };
    let mut spec = RunSpec {
        name: name.into(),
        image: image.into(),
        user: Some(User { uid: 65532, gid: 65532 }),
        root: Access::ReadOnly,
        workdir: Some("/tmp".into()),
        limits: Limits {
            pids: Some(pids_limit(lambda.runtime)),
            memory: Some(Size::Mib(lambda.memory_mb)),
            cpus: Some(1),
            ..Limits::default()
        },
        network: Network::None,
        input: ContainerInput::Attached,
        ..RunSpec::default()
    }
    .label("dev.control.tool", "lambda")
    .label("dev.control.lambda-runtime", lambda.runtime.as_str())
    .tmpfs(Tmpfs {
        exec: tmpfs_exec,
        mode: Some(0o1777),
        ..Tmpfs::new("/tmp", Size::Mib(tmpfs_mb(lambda.runtime)))
    })
    .env("HOME", "/tmp");

    if let Some((req_file, res_dir, policy)) = http {
        // Kernel-enforced RLIMIT_FSIZE bounds the single writable host-mounted
        // req.json file even while an HTTP request is in flight. Rust needs room
        // for compiled binary output in /tmp; host broker still enforces
        // MAX_REQUEST_FILE_BYTES on req.json and aborts if exceeded.
        spec.limits.file_size = Some(match lambda.runtime {
            Runtime::Rust => Size::Mib(32),
            Runtime::Sh | Runtime::Python | Runtime::Node => Size::Bytes(MAX_REQUEST_FILE_BYTES as u64),
        });
        spec.mounts.push(Mount {
            source: Source::Bind(req_file.to_path_buf()),
            target: CONTAINER_HTTP_REQ_FILE.into(),
            access: Access::ReadWrite,
        });
        spec.mounts.push(Mount {
            source: Source::Bind(res_dir.to_path_buf()),
            target: CONTAINER_HTTP_RES_DIR.into(),
            access: Access::ReadOnly,
        });
        spec = spec
            .env("CONTROL_HTTP_DIR", CONTAINER_HTTP_DIR)
            .env("CONTROL_HTTP_REQ_FILE", CONTAINER_HTTP_REQ_FILE)
            .env("CONTROL_HTTP_RES_DIR", CONTAINER_HTTP_RES_DIR)
            .env("CONTROL_HTTP_ORIGINS", &policy.origins_csv());
    }

    spec = match lambda.runtime {
        Runtime::Sh => spec.args(["bash", "-e", "-u", "-o", "pipefail", "-c", lambda.code.as_str()]),
        Runtime::Python => spec.args(["python3", "-I", "-c", lambda.code.as_str()]),
        Runtime::Node => spec.args(["node", "-e", lambda.code.as_str()]),
        Runtime::Rust => spec.args(["sh", "-c", RUST_BOOTSTRAP, "lambda", lambda.code.as_str()]),
    };
    spec
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerLambdaCall {
    #[serde(default)]
    list_named: bool,
    #[serde(default)]
    named: Option<String>,
    #[serde(default)]
    runtime: Option<Runtime>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    memory_mb: Option<u64>,
    #[serde(default)]
    origins: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorLambdaCall {
    #[serde(default)]
    list_named: bool,
    #[serde(default)]
    named: Option<String>,
    #[serde(default)]
    runtime: Option<Runtime>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    memory_mb: Option<u64>,
    #[serde(default)]
    origins: Vec<String>,
    #[serde(default)]
    secret_headers: Vec<SecretHeader>,
}

pub(crate) enum PreparedLambda {
    ListNamed(Vec<Value>),
    Run {
        lambda: ValidatedLambda,
        policy: NetworkPolicy,
    },
}

pub(crate) fn prepare_worker(state: &State, run: &Run, args: &Value) -> Result<PreparedLambda, String> {
    let call: WorkerLambdaCall = serde_json::from_value(args.clone())
        .map_err(|err| format!("Invalid lambda request (expected list_named, named, or runtime+code): {err}"))?;
    if call.list_named {
        if call.named.is_some() || call.runtime.is_some() || call.code.is_some() || !call.origins.is_empty() {
            return Err("list_named cannot be combined with named, runtime, code, or origins.".into());
        }
        let entries = state
            .hooks
            .lambdas
            .values()
            .map(crate::hooks::NamedLambda::worker_summary)
            .collect();
        return Ok(PreparedLambda::ListNamed(entries));
    }
    if let Some(name) = call.named.as_deref() {
        if call.runtime.is_some() || call.code.is_some() || !call.origins.is_empty() {
            return Err("Invoking a named lambda cannot override runtime, code, or origins.".into());
        }
        let stored =
            state.hooks.lambdas.get(name).ok_or_else(|| {
                format!("Unknown named lambda '{name}'; pass list_named=true to see available lambdas.")
            })?;
        let timeout = call
            .timeout_seconds
            .map(|t| t.min(stored.timeout_seconds))
            .unwrap_or(stored.timeout_seconds);
        let max_mem = stored
            .memory_mb
            .unwrap_or_else(|| u64::from(stored.runtime.default_memory_mb()));
        let memory_mb = call.memory_mb.map(|m| m.min(max_mem)).or(stored.memory_mb);
        let validated = LambdaRequest {
            runtime: stored.runtime,
            code: stored.code.clone(),
            input: call.input,
            timeout_seconds: Some(timeout),
            memory_mb,
        }
        .validate()
        .map_err(|e| e.to_string())?;
        let policy = NetworkPolicy {
            allowed_origins: stored.allowed_origins.clone(),
            secret_headers: stored.secret_headers.clone(),
            grant_scope: None,
        };
        return Ok(PreparedLambda::Run {
            lambda: validated,
            policy,
        });
    }
    let (Some(runtime), Some(code)) = (call.runtime, call.code) else {
        return Err("Specify list_named=true, named, or both runtime and code.".into());
    };
    let origins = validate_origins(&call.origins).map_err(|e| e.to_string())?;
    let grant_scope = if origins.is_empty() {
        None
    } else {
        let chat = run
            .chat_id
            .as_deref()
            .ok_or("A chat is required for networked lambdas.")?;
        let now = crate::config::unix_seconds();
        for origin in &origins {
            if !crate::web_access::permits_origin(state, chat, &run.actor, origin, now) {
                return Err(format!(
                    "Origin {} is not approved for this chat; request approval via control_web_fetch or ask the operator to register a named lambda.",
                    origin.as_str()
                ));
            }
        }
        Some((chat.to_owned(), run.actor.clone()))
    };
    let validated = LambdaRequest {
        runtime,
        code,
        input: call.input,
        timeout_seconds: call.timeout_seconds,
        memory_mb: call.memory_mb,
    }
    .validate()
    .map_err(|e| e.to_string())?;
    Ok(PreparedLambda::Run {
        lambda: validated,
        policy: NetworkPolicy {
            allowed_origins: origins,
            secret_headers: Vec::new(),
            grant_scope,
        },
    })
}

pub(crate) fn execute_prepared(spawner: &Spawner, shared: &Store, prepared: PreparedLambda) -> io::Result<Value> {
    match prepared {
        PreparedLambda::ListNamed(lambdas) => Ok(json!({"named_lambdas": lambdas})),
        PreparedLambda::Run { lambda, policy } => {
            if crate::shutdown::requested() {
                return Err(io::Error::other("Control is stopping; lambda was not started."));
            }
            let image = crate::runtime::worker_image()
                .ok_or_else(|| io::Error::other("No pinned Nix development image configured"))?;
            let network = (!policy.is_empty()).then(|| (Some(shared.clone()), policy));
            let result = run_with_isolation_network(spawner, crate::engine::isolation(), &image, lambda, network)?;
            serde_json::to_value(result).map_err(io::Error::other)
        }
    }
}

pub(crate) fn call_operator(shared: &Store, spawner: &Spawner, args: &Value) -> io::Result<Value> {
    let call: OperatorLambdaCall = serde_json::from_value(args.clone()).map_err(|err| {
        io::Error::other(format!(
            "Invalid lambda request (expected list_named, named, or runtime+code): {err}"
        ))
    })?;
    if call.list_named {
        if call.named.is_some()
            || call.runtime.is_some()
            || call.code.is_some()
            || !call.origins.is_empty()
            || !call.secret_headers.is_empty()
        {
            return Err(io::Error::other(
                "list_named cannot be combined with named, runtime, code, origins, or secret_headers.",
            ));
        }
        let entries = shared
            .read(|state| {
                state
                    .hooks
                    .lambdas
                    .values()
                    .map(crate::hooks::NamedLambda::summary)
                    .collect::<Vec<_>>()
            })
            .map_err(|_| io::Error::other("Control state is unavailable."))?;
        return Ok(json!({"named_lambdas": entries}));
    }
    let prepared = if let Some(name) = call.named.as_deref() {
        if call.runtime.is_some() || call.code.is_some() || !call.origins.is_empty() || !call.secret_headers.is_empty()
        {
            return Err(io::Error::other(
                "Invoking a named lambda cannot override runtime, code, origins, or secret_headers.",
            ));
        }
        let stored = shared
            .read(|state| state.hooks.lambdas.get(name).cloned())
            .map_err(|_| io::Error::other("Control state is unavailable."))?
            .ok_or_else(|| io::Error::other(format!("Unknown named lambda '{name}'.")))?;
        let validated = LambdaRequest {
            runtime: stored.runtime,
            code: stored.code,
            input: call.input,
            timeout_seconds: call.timeout_seconds.or(Some(stored.timeout_seconds)),
            memory_mb: call.memory_mb.or(stored.memory_mb),
        }
        .validate()?;
        PreparedLambda::Run {
            lambda: validated,
            policy: NetworkPolicy {
                allowed_origins: stored.allowed_origins,
                secret_headers: stored.secret_headers,
                grant_scope: None,
            },
        }
    } else {
        let (Some(runtime), Some(code)) = (call.runtime, call.code) else {
            return Err(io::Error::other(
                "Specify list_named=true, named, or both runtime and code.",
            ));
        };
        let policy = NetworkPolicy::validate(&call.origins, call.secret_headers)?;
        let validated = LambdaRequest {
            runtime,
            code,
            input: call.input,
            timeout_seconds: call.timeout_seconds,
            memory_mb: call.memory_mb,
        }
        .validate()?;
        PreparedLambda::Run {
            lambda: validated,
            policy,
        }
    };
    execute_prepared(spawner, shared, prepared)
}

pub fn call(spawner: &Spawner, args: &Value) -> io::Result<Value> {
    let request: LambdaRequest = serde_json::from_value(args.clone()).map_err(|err| {
        io::Error::other(format!(
            "Invalid lambda request (expected runtime, code, optional input/timeout_seconds/memory_mb): {err}"
        ))
    })?;
    let result = run_local(spawner, request)?;
    serde_json::to_value(result).map_err(io::Error::other)
}

pub fn run_local(spawner: &Spawner, request: LambdaRequest) -> io::Result<LambdaResult> {
    if crate::shutdown::requested() {
        return Err(io::Error::other("Control is stopping; lambda was not started."));
    }
    let validated = request.validate()?;
    let image =
        crate::runtime::worker_image().ok_or_else(|| io::Error::other("No pinned Nix development image configured"))?;
    run_with_isolation(spawner, crate::engine::isolation(), &image, validated)
}

pub(crate) fn run_with_isolation(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    image: &str,
    lambda: ValidatedLambda,
) -> io::Result<LambdaResult> {
    run_with_isolation_network(spawner, isolation, image, lambda, None)
}

pub(crate) fn run_with_isolation_network(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    image: &str,
    lambda: ValidatedLambda,
    network: Option<(Option<Store>, NetworkPolicy)>,
) -> io::Result<LambdaResult> {
    run_with_isolation_network_abort(spawner, isolation, image, lambda, network, None)
}

pub(crate) fn run_with_isolation_network_abort(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    image: &str,
    lambda: ValidatedLambda,
    network: Option<(Option<Store>, NetworkPolicy)>,
    external_abort: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> io::Result<LambdaResult> {
    if external_abort.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(io::Error::other("Lambda cancelled before start."));
    }
    let profile = Profile::inspect(isolation, image)?;
    if !supported_by(lambda.runtime, profile) {
        return Err(io::Error::other(format!(
            "Runtime '{}' requires a Full worker image profile (current image is {}).",
            lambda.runtime.as_str(),
            profile.label()
        )));
    }
    let _slot = LambdaGuard::try_acquire(&IN_FLIGHT, lambda.memory_mb, budget())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = LAMBDA_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("control-lambda-{stamp}-{seq}");
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(lambda.timeout_seconds))
        .ok_or_else(|| io::Error::other("Lambda timeout_seconds overflows system clock."))?;
    let shared_abort = external_abort.unwrap_or_else(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let broker = match network {
        Some((shared, policy)) if !policy.is_empty() => {
            let tag = format!("{stamp}-{seq}");
            let broker = http_broker::HttpBroker::start(
                spawner,
                shared,
                policy.clone(),
                deadline,
                &tag,
                std::sync::Arc::clone(&shared_abort),
            )?;
            Some((broker, policy))
        }
        _ => None,
    };
    let abort = Some(shared_abort);
    let run = container_spec_with_http(
        &name,
        image,
        &lambda,
        broker.as_ref().map(|(b, p)| (b.host_req_file(), b.host_res_dir(), p)),
    );
    let finished = crate::engine::ephemeral::run(
        spawner,
        isolation,
        crate::engine::ephemeral::Spec {
            run,
            input: lambda.input_bytes,
            deadline: Duration::from_secs(lambda.timeout_seconds),
            stdout_bytes: STDOUT_LIMIT_BYTES,
            stderr_bytes: Some(STDERR_LIMIT_BYTES),
            unavailable: "Could not start the ephemeral lambda container",
            abort,
        },
    )?;
    drop(broker);
    Ok(decode_finished(lambda.runtime, finished))
}

fn decode_finished(runtime: Runtime, finished: crate::engine::ephemeral::Finished) -> LambdaResult {
    let timed_out = finished.status.is_none();
    let exit_code = finished.status.and_then(|s| s.code());
    let ok = !timed_out && exit_code == Some(0);
    let stdout = String::from_utf8_lossy(&finished.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&finished.stderr).into_owned();
    let json = if ok && !finished.stdout_truncated {
        let trimmed = stdout.trim();
        (!trimmed.is_empty())
            .then(|| serde_json::from_str::<Value>(trimmed).ok())
            .flatten()
    } else {
        None
    };
    let elapsed_ms = u64::try_from(finished.elapsed.as_millis()).unwrap_or(u64::MAX);
    LambdaResult {
        ok,
        exit_code,
        timed_out,
        elapsed_ms,
        runtime,
        stdout,
        stdout_truncated: finished.stdout_truncated,
        stderr,
        json,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_isolation::scripted::{Answer, Scripted};

    #[test]
    fn validates_code_input_timeout_and_memory_bounds() {
        let valid = LambdaRequest {
            runtime: Runtime::Sh,
            code: "cat".into(),
            input: json!({"x": 1}),
            timeout_seconds: None,
            memory_mb: None,
        }
        .validate()
        .unwrap();
        assert_eq!(valid.timeout_seconds, DEFAULT_TIMEOUT_SECONDS);
        assert_eq!(valid.memory_mb, u64::from(Runtime::Sh.default_memory_mb()));
        assert_eq!(valid.input_bytes, br#"{"x":1}"#);

        // Rust defaults to 512 MiB; larger one-off calcs (e.g. 1 GiB Python, 2 GiB Rust) pass within default 4 GiB cap.
        let rust = LambdaRequest {
            runtime: Runtime::Rust,
            code: "fn main() {}".into(),
            input: Value::Null,
            timeout_seconds: Some(30),
            memory_mb: None,
        }
        .validate()
        .unwrap();
        assert_eq!(rust.memory_mb, u64::from(Runtime::Rust.default_memory_mb()));

        let one_gib_py = LambdaRequest {
            runtime: Runtime::Python,
            code: "print(1)".into(),
            input: Value::Null,
            timeout_seconds: None,
            memory_mb: Some(1024),
        }
        .validate()
        .unwrap();
        assert_eq!(one_gib_py.memory_mb, 1024);

        let two_gib_rust = LambdaRequest {
            runtime: Runtime::Rust,
            code: "fn main() {}".into(),
            input: Value::Null,
            timeout_seconds: None,
            memory_mb: Some(2048),
        }
        .validate()
        .unwrap();
        assert_eq!(two_gib_rust.memory_mb, 2048);

        // Empty or NUL code rejected.
        for bad_code in ["", "   \n", "echo hi\0bad", &"a".repeat(MAX_CODE_BYTES + 1)] {
            assert!(
                LambdaRequest {
                    runtime: Runtime::Sh,
                    code: bad_code.into(),
                    input: Value::Null,
                    timeout_seconds: None,
                    memory_mb: None,
                }
                .validate()
                .is_err()
            );
        }

        // Timeout bounds rejected against default node cap (60 s).
        for bad_timeout in [0, DEFAULT_MAX_TIMEOUT_SECONDS + 1] {
            assert!(
                LambdaRequest {
                    runtime: Runtime::Sh,
                    code: "true".into(),
                    input: Value::Null,
                    timeout_seconds: Some(bad_timeout),
                    memory_mb: None,
                }
                .validate()
                .is_err()
            );
        }

        // Memory bounds enforced per runtime and default node cap (12288 MiB).
        for (rt, bad_mem) in [
            (Runtime::Sh, 16),
            (Runtime::Sh, DEFAULT_MAX_MEMORY_MB + 1),
            (Runtime::Python, DEFAULT_MAX_MEMORY_MB + 1),
            (Runtime::Rust, 128),
            (Runtime::Rust, DEFAULT_MAX_MEMORY_MB + 1),
        ] {
            assert!(
                LambdaRequest {
                    runtime: rt,
                    code: "x".into(),
                    input: Value::Null,
                    timeout_seconds: None,
                    memory_mb: Some(bad_mem),
                }
                .validate()
                .is_err(),
                "{rt:?} memory {bad_mem} should fail"
            );
        }

        // Oversized input JSON rejected.
        let huge = "x".repeat(MAX_INPUT_BYTES + 16);
        assert!(
            LambdaRequest {
                runtime: Runtime::Sh,
                code: "cat".into(),
                input: Value::String(huge),
                timeout_seconds: None,
                memory_mb: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn container_spec_enforces_offline_readonly_unprivileged_isolation() {
        let image = format!("sha256:{}", "a".repeat(64));
        for (rt, expected_exec, expected_first_arg) in [
            (Runtime::Sh, Exec::Deny, "bash"),
            (Runtime::Python, Exec::Deny, "python3"),
            (Runtime::Node, Exec::Deny, "node"),
            (Runtime::Rust, Exec::Allow, "sh"),
        ] {
            let validated = LambdaRequest {
                runtime: rt,
                code: "hello".into(),
                input: json!({"ok": true}),
                timeout_seconds: Some(10),
                memory_mb: None,
            }
            .validate()
            .unwrap();
            let spec = container_spec("control-lambda-test", &image, &validated);
            assert_eq!(spec.network, Network::None);
            assert_eq!(spec.root, Access::ReadOnly);
            assert_eq!(spec.user, Some(User { uid: 65532, gid: 65532 }));
            assert!(spec.mounts.is_empty(), "lambdas mount zero host paths");
            assert!(spec.secrets.is_empty(), "lambdas mount zero secrets");
            assert_eq!(spec.limits.memory, Some(Size::Mib(u64::from(rt.default_memory_mb()))));
            assert_eq!(spec.limits.pids, Some(pids_limit(rt)));
            assert_eq!(spec.limits.cpus, Some(1));
            assert_eq!(spec.tmpfs.len(), 1);
            assert_eq!(spec.tmpfs[0].exec, expected_exec);
            assert_eq!(spec.argv.first().map(String::as_str), Some(expected_first_arg));
        }
    }

    #[test]
    fn lite_profile_rejects_python_and_node_fail_closed() {
        let image = format!("sha256:{}", "b".repeat(64));
        let lite = Scripted::new(|_| Answer::Model).image(&image, &[]);
        let spawner = crate::test_support::threads();
        for rt in [Runtime::Python, Runtime::Node] {
            let validated = LambdaRequest {
                runtime: rt,
                code: "print(1)".into(),
                input: Value::Null,
                timeout_seconds: Some(5),
                memory_mb: Some(64),
            }
            .validate()
            .unwrap();
            let err = run_with_isolation(&spawner, &lite, &image, validated)
                .unwrap_err()
                .to_string();
            assert!(err.contains("Full worker image profile"), "{rt:?}: {err}");
        }
        assert!(supported_by(Runtime::Sh, Profile::Lite));
        assert!(supported_by(Runtime::Rust, Profile::Lite));
        assert!(supported_by(Runtime::Python, Profile::Full));
        assert!(supported_by(Runtime::Node, Profile::Full));
    }

    #[test]
    fn budget_reads_configurable_settings_and_clamps_per_lambda_to_pool() {
        assert_eq!(Budget::from_settings(|_| None), Budget::DEFAULT);

        // High-RAM host: 256 GiB pool, 128 GiB per lambda, 1 hour timeout, 32 concurrent (no artificial 64 GiB / 60s ceiling).
        let big = Budget::from_settings(|key| match key {
            "lambda-memory-gib" => Some("256\n".into()),
            "lambda-max-memory-mib" => Some("131072".into()),
            "lambda-max-timeout-seconds" => Some("3600".into()),
            "lambda-max-concurrent" => Some("32".into()),
            _ => None,
        });
        assert_eq!(big.pool_memory_mb, 256 * 1024);
        assert_eq!(big.max_memory_mb, 131_072);
        assert_eq!(big.max_timeout_seconds, 3_600);
        assert_eq!(big.max_concurrent, 32);

        // 128 GiB / 30-minute calc validates cleanly against the raised host budget.
        let large_job = LambdaRequest {
            runtime: Runtime::Python,
            code: "print(1)".into(),
            input: Value::Null,
            timeout_seconds: Some(1_800),
            memory_mb: Some(128 * 1024),
        }
        .validate_with_budget(big)
        .unwrap();
        assert_eq!(large_job.memory_mb, 128 * 1024);
        assert_eq!(large_job.timeout_seconds, 1_800);

        // Per-lambda cap never exceeds aggregate pool.
        let clamped = Budget::from_settings(|key| match key {
            "lambda-memory-gib" => Some("2".into()),
            "lambda-max-memory-mib" => Some("8192".into()),
            _ => None,
        });
        assert_eq!(clamped.pool_memory_mb, 2048);
        assert_eq!(clamped.max_memory_mb, 2048);

        // Invalid or non-positive settings keep defaults.
        let invalid = Budget::from_settings(|key| match key {
            "lambda-memory-gib" => Some("0".into()),
            "lambda-max-memory-mib" => Some("64".into()),
            "lambda-max-timeout-seconds" => Some("0".into()),
            "lambda-max-concurrent" => Some("nope".into()),
            _ => None,
        });
        assert_eq!(invalid, Budget::DEFAULT);

        // Values whose byte conversion would overflow `u64` (`>= 2^64` bytes) are
        // rejected instead of wrapping to zero in downstream container limits.
        let unrepresentable = Budget::from_settings(|key| match key {
            "lambda-memory-gib" => Some("17179869184".into()),
            "lambda-max-memory-mib" => Some("17592186044416".into()),
            _ => None,
        });
        assert_eq!(unrepresentable, Budget::DEFAULT);

        let max_representable_gib = MAX_REPRESENTABLE_MEMORY_MB / 1024;
        let max_representable = Budget::from_settings(|key| match key {
            "lambda-memory-gib" => Some(max_representable_gib.to_string()),
            "lambda-max-memory-mib" => Some(MAX_REPRESENTABLE_MEMORY_MB.to_string()),
            _ => None,
        });
        assert_eq!(max_representable.pool_memory_mb, max_representable_gib * 1024);
        assert_eq!(max_representable.max_memory_mb, max_representable_gib * 1024);
        assert_eq!(
            Size::Mib(max_representable.max_memory_mb).bytes(),
            max_representable.max_memory_mb * 1024 * 1024
        );

        // Even a directly constructed `Budget` cannot validate an unrepresentable MiB request.
        let direct_overflow_budget = Budget {
            pool_memory_mb: u64::MAX,
            max_memory_mb: u64::MAX,
            max_timeout_seconds: DEFAULT_MAX_TIMEOUT_SECONDS,
            max_concurrent: 1,
        };
        assert!(
            LambdaRequest {
                runtime: Runtime::Sh,
                code: "echo ok".into(),
                input: Value::Null,
                timeout_seconds: None,
                memory_mb: Some(MAX_REPRESENTABLE_MEMORY_MB + 1),
            }
            .validate_with_budget(direct_overflow_budget)
            .is_err()
        );
        let validated_boundary = LambdaRequest {
            runtime: Runtime::Sh,
            code: "echo ok".into(),
            input: Value::Null,
            timeout_seconds: None,
            memory_mb: Some(MAX_REPRESENTABLE_MEMORY_MB),
        }
        .validate_with_budget(direct_overflow_budget)
        .unwrap();
        assert_eq!(
            Size::Mib(validated_boundary.memory_mb).bytes(),
            MAX_REPRESENTABLE_MEMORY_MB * 1024 * 1024
        );
    }

    #[test]
    fn pool_guard_enforces_concurrency_and_aggregate_memory_and_releases_on_drop() {
        let pool = InFlightPool::new();
        let budget = Budget {
            pool_memory_mb: 2048,
            max_memory_mb: 1536,
            max_timeout_seconds: DEFAULT_MAX_TIMEOUT_SECONDS,
            max_concurrent: 2,
        };

        // Per-lambda cap enforced even if pool is empty.
        assert!(LambdaGuard::try_acquire(&pool, 2048, budget).is_err());

        // One 1024 MiB calc succeeds; a second 1536 MiB calc exceeds 2048 MiB pool.
        let g1 = LambdaGuard::try_acquire(&pool, 1024, budget).unwrap();
        assert!(LambdaGuard::try_acquire(&pool, 1536, budget).is_err());

        // A second 1024 MiB calc fits exact pool (2048 MiB), then concurrency cap (2) blocks a 3rd.
        let g2 = LambdaGuard::try_acquire(&pool, 1024, budget).unwrap();
        assert!(LambdaGuard::try_acquire(&pool, 32, budget).is_err());

        // Dropping g1 frees 1 slot and 1024 MiB immediately.
        drop(g1);
        let g3 = LambdaGuard::try_acquire(&pool, 1024, budget).unwrap();
        drop(g2);
        drop(g3);

        let state = pool.0.lock().unwrap();
        assert_eq!(state.active, 0);
        assert_eq!(state.memory_mb, 0);
        drop(state);

        // Even if the mutex is poisoned, Drop still releases reservations while new admission fails closed.
        let poisoned = InFlightPool::new();
        let guard = LambdaGuard::try_acquire(&poisoned, 128, budget).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = poisoned.0.lock().unwrap();
            panic!("poison pool mutex");
        }));
        drop(guard);
        assert!(LambdaGuard::try_acquire(&poisoned, 128, budget).is_err());
        let recovered = poisoned.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(recovered.active, 0);
        assert_eq!(recovered.memory_mb, 0);
    }

    #[test]
    fn decode_finished_parses_valid_json_stdout_and_marks_timeouts() {
        use std::os::unix::process::ExitStatusExt;
        let ok_res = decode_finished(
            Runtime::Sh,
            crate::engine::ephemeral::Finished {
                status: Some(std::process::ExitStatus::from_raw(0)),
                delivered: true,
                stdout: br#"{"score": 42, "pass": true}"#.to_vec(),
                stdout_truncated: false,
                stderr: Vec::new(),
                elapsed: Duration::from_millis(12),
            },
        );
        assert!(ok_res.ok);
        assert!(!ok_res.timed_out);
        assert_eq!(ok_res.exit_code, Some(0));
        assert_eq!(ok_res.json, Some(json!({"score": 42, "pass": true})));

        // Non-JSON stdout leaves json as None while preserving ok=true.
        let text_res = decode_finished(
            Runtime::Sh,
            crate::engine::ephemeral::Finished {
                status: Some(std::process::ExitStatus::from_raw(0)),
                delivered: true,
                stdout: b"plain text\n".to_vec(),
                stdout_truncated: false,
                stderr: Vec::new(),
                elapsed: Duration::from_millis(5),
            },
        );
        assert!(text_res.ok);
        assert_eq!(text_res.json, None);

        // Timed out run sets timed_out=true and ok=false.
        let timeout_res = decode_finished(
            Runtime::Sh,
            crate::engine::ephemeral::Finished {
                status: None,
                delivered: true,
                stdout: br#"{"partial":true}"#.to_vec(),
                stdout_truncated: false,
                stderr: Vec::new(),
                elapsed: Duration::from_secs(15),
            },
        );
        assert!(!timeout_res.ok);
        assert!(timeout_res.timed_out);
        assert_eq!(timeout_res.json, None);
    }

    #[test]
    fn worker_prepare_hides_vault_refs_enforces_origin_grants_and_keeps_network_none() {
        let mut state = State::default();
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Ingest news", "test").unwrap();
        let run = state.runtime.runs[0].clone();

        // Operator registers a networked OCR lambda with a vault secret header.
        let (_, _) = crate::hooks::lambda_set(
            &mut state,
            &json!({
                "name": "ocr-ingest",
                "runtime": "python",
                "code": "print('{}')",
                "description": "OCR via Mistral",
                "allowed_origins": ["https://api.example.com"],
                "secret_headers": [{
                    "origin": "https://api.example.com",
                    "header": "Authorization",
                    "secret": "mistral-ocr-key",
                    "prefix": "Bearer "
                }]
            }),
        )
        .unwrap();

        // Worker list_named never exposes source code or secret_headers / vault secret names.
        let listed = prepare_worker(&state, &run, &json!({"list_named": true})).unwrap();
        let PreparedLambda::ListNamed(items) = listed else {
            panic!("expected ListNamed");
        };
        assert_eq!(items.len(), 1);
        let serialized = serde_json::to_string(&items[0]).unwrap();
        assert!(serialized.contains("ocr-ingest"));
        assert!(serialized.contains("https://api.example.com"));
        assert!(!serialized.contains("mistral-ocr-key"));
        assert!(!serialized.contains("secret_headers"));
        assert!(!serialized.contains("print"));

        // Worker schema rejects secret_headers outright.
        assert!(
            prepare_worker(
                &state,
                &run,
                &json!({
                    "runtime": "sh",
                    "code": "true",
                    "origins": ["https://api.example.com"],
                    "secret_headers": [{
                        "origin": "https://api.example.com",
                        "header": "Authorization",
                        "secret": "mistral-ocr-key"
                    }]
                })
            )
            .is_err()
        );

        // Worker invoking a named lambda inherits its operator-defined policy and cannot override code/origins.
        assert!(
            prepare_worker(
                &state,
                &run,
                &json!({"named": "ocr-ingest", "origins": ["https://evil.example.net"]})
            )
            .is_err()
        );
        let named = prepare_worker(&state, &run, &json!({"named": "ocr-ingest", "input": {"url": "x"}})).unwrap();
        let PreparedLambda::Run { lambda, policy } = named else {
            panic!("expected Run");
        };
        assert_eq!(policy.allowed_origins.len(), 1);
        assert_eq!(policy.secret_headers.len(), 1);

        // Container spec with HTTP broker still strictly enforces Network::None,
        // mounts single pre-created req.json read-write with kernel RLIMIT_FSIZE,
        // and mounts res/ read-only.
        let spec = container_spec_with_http(
            "test-net-lambda",
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            &lambda,
            Some((Path::new("/tmp/fake-req.json"), Path::new("/tmp/fake-res"), &policy)),
        );
        assert_eq!(spec.network, Network::None);
        assert_eq!(spec.limits.file_size, Some(Size::Bytes(MAX_REQUEST_FILE_BYTES as u64)));
        let args = control_isolation::Docker::run_arguments(&spec).unwrap();
        assert!(args.iter().any(|a| a == "--ulimit"));
        assert!(
            args.iter()
                .any(|a| a == &format!("fsize={MAX_REQUEST_FILE_BYTES}:{MAX_REQUEST_FILE_BYTES}"))
        );
        assert!(
            spec.mounts
                .iter()
                .any(|m| m.target == CONTAINER_HTTP_REQ_FILE && m.access == Access::ReadWrite)
        );
        assert!(
            spec.mounts
                .iter()
                .any(|m| m.target == CONTAINER_HTTP_RES_DIR && m.access == Access::ReadOnly)
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| k == "CONTROL_HTTP_DIR" && v == CONTAINER_HTTP_DIR)
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| k == "CONTROL_HTTP_REQ_FILE" && v == CONTAINER_HTTP_REQ_FILE)
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| k == "CONTROL_HTTP_RES_DIR" && v == CONTAINER_HTTP_RES_DIR)
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| k == "CONTROL_HTTP_ORIGINS" && v == "https://api.example.com")
        );

        // Inline worker lambda requesting an unapproved origin fails closed.
        assert!(
            prepare_worker(
                &state,
                &run,
                &json!({"runtime": "sh", "code": "true", "origins": ["https://news.ycombinator.com"]})
            )
            .is_err()
        );

        // Worker definition never advertises secret_headers; operator definition does.
        assert!(
            definition()["inputSchema"]["properties"]
                .get("secret_headers")
                .is_none()
        );
        assert!(
            operator_definition()["inputSchema"]["properties"]
                .get("secret_headers")
                .is_some()
        );
    }
}
