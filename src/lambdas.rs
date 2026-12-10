//! Bounded, offline, credential-free ephemeral lambda runner.
//!
//! Runs a short deterministic snippet (`sh`, `python`, `node`, or `rust`) inside
//! a read-only-root, network-disabled, throwaway Nix container (`--rm`), passing
//! JSON `input` on stdin and capturing structured JSON/text output. Consumes zero
//! persistent service reservation pool budget; bounded by [`MAX_CONCURRENT_LAMBDAS`]
//! and per-runtime hard cgroup limits.

use crate::worker_profile::Profile;
use control_effect::spawn::Spawner;
use control_isolation::{
    Access, Exec, Input as ContainerInput, Isolation, Limits, Network, RunSpec, Size, Tmpfs, User,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOL_NAME: &str = "control.lambda.run";
pub const MAX_CONCURRENT_LAMBDAS: usize = 8;
pub const MAX_CODE_BYTES: usize = 32 * 1024;
pub const MAX_INPUT_BYTES: usize = 256 * 1024;
pub const MIN_TIMEOUT_SECONDS: u64 = 1;
pub const MAX_TIMEOUT_SECONDS: u64 = 60;
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 15;
pub const MIN_SCRIPT_MEMORY_MB: u64 = 32;
pub const MAX_SCRIPT_MEMORY_MB: u64 = 256;
pub const DEFAULT_SCRIPT_MEMORY_MB: u64 = 128;
pub const MIN_RUST_MEMORY_MB: u64 = 256;
pub const MAX_RUST_MEMORY_MB: u64 = 768;
pub const DEFAULT_RUST_MEMORY_MB: u64 = 512;
const STDOUT_LIMIT_BYTES: usize = 64 * 1024;
const STDERR_LIMIT_BYTES: usize = 16 * 1024;

/// Fixed in-container bootstrap for `Runtime::Rust`: writes source from `$1` to
/// `/tmp/main.rs`, compiles with `rustc`, and execs `/tmp/main` inheriting stdin.
const RUST_BOOTSTRAP: &str =
    "printf '%s' \"$1\" > /tmp/main.rs && rustc --edition=2024 -O /tmp/main.rs -o /tmp/main && exec /tmp/main";

static ACTIVE_LAMBDAS: AtomicUsize = AtomicUsize::new(0);
static LAMBDA_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    Sh,
    Python,
    Node,
    Rust,
}

impl Runtime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sh => "sh",
            Self::Python => "python",
            Self::Node => "node",
            Self::Rust => "rust",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sh" => Some(Self::Sh),
            "python" => Some(Self::Python),
            "node" => Some(Self::Node),
            "rust" => Some(Self::Rust),
            _ => None,
        }
    }

    pub fn default_memory_mb(self) -> u64 {
        match self {
            Self::Sh | Self::Python | Self::Node => DEFAULT_SCRIPT_MEMORY_MB,
            Self::Rust => DEFAULT_RUST_MEMORY_MB,
        }
    }

    pub fn memory_range_mb(self) -> (u64, u64) {
        match self {
            Self::Sh | Self::Python | Self::Node => (MIN_SCRIPT_MEMORY_MB, MAX_SCRIPT_MEMORY_MB),
            Self::Rust => (MIN_RUST_MEMORY_MB, MAX_RUST_MEMORY_MB),
        }
    }

    pub fn pids_limit(self) -> u64 {
        match self {
            Self::Sh | Self::Python | Self::Node => 32,
            Self::Rust => 64,
        }
    }

    pub fn tmpfs_mb(self) -> u64 {
        match self {
            Self::Sh | Self::Python | Self::Node => 32,
            Self::Rust => 96,
        }
    }

    pub fn supported_by(self, profile: Profile) -> bool {
        match (self, profile) {
            (Self::Sh | Self::Rust, _) | (Self::Python | Self::Node, Profile::Full) => true,
            (Self::Python | Self::Node, Profile::Lite) => false,
        }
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
        if !(MIN_TIMEOUT_SECONDS..=MAX_TIMEOUT_SECONDS).contains(&timeout_seconds) {
            return Err(io::Error::other(format!(
                "Lambda timeout_seconds must be within {MIN_TIMEOUT_SECONDS}..={MAX_TIMEOUT_SECONDS}"
            )));
        }
        let memory_mb = self.memory_mb.unwrap_or_else(|| self.runtime.default_memory_mb());
        let (min_mb, max_mb) = self.runtime.memory_range_mb();
        if !(min_mb..=max_mb).contains(&memory_mb) {
            return Err(io::Error::other(format!(
                "Lambda memory_mb for runtime '{}' must be within {min_mb}..={max_mb}",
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

/// RAII concurrency guard backed by an atomic counter so slots always release
/// on early return or panic.
struct SlotGuard {
    counter: &'static AtomicUsize,
}

impl SlotGuard {
    fn try_acquire(counter: &'static AtomicUsize, limit: usize) -> io::Result<Self> {
        counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < limit).then_some(current + 1)
            })
            .map(|_| Self { counter })
            .map_err(|_| {
                io::Error::other(format!(
                    "Lambda concurrency limit reached ({limit} concurrent lambdas); retry shortly"
                ))
            })
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn definition() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": concat!(
            "Run a bounded, offline, credential-free ephemeral snippet (sh, python, node, or rust) in a ",
            "read-only-root throwaway Nix container. JSON input is delivered on stdin; stdout is returned as text ",
            "and parsed as json when valid JSON. Consumes zero persistent service memory reservations. ",
            "python and node require the Full worker image; sh and rust run on Lite and Full."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "runtime": {
                    "type": "string",
                    "enum": ["sh", "python", "node", "rust"],
                    "description": "Execution runtime inside the offline container."
                },
                "code": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_CODE_BYTES,
                    "description": "Source code to execute. Reads JSON input from stdin; write JSON or text to stdout."
                },
                "input": {
                    "description": "Optional JSON payload passed to the lambda on stdin (defaults to null; max 256 KiB)."
                },
                "timeout_seconds": {
                    "type": "integer",
                    "minimum": MIN_TIMEOUT_SECONDS,
                    "maximum": MAX_TIMEOUT_SECONDS,
                    "default": DEFAULT_TIMEOUT_SECONDS
                },
                "memory_mb": {
                    "type": "integer",
                    "minimum": MIN_SCRIPT_MEMORY_MB,
                    "maximum": MAX_RUST_MEMORY_MB,
                    "description": "Hard container RAM cap in MiB (32..=256 default 128 for sh/python/node; 256..=768 default 512 for rust)."
                }
            },
            "required": ["runtime", "code"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

pub fn container_spec(name: &str, image: &str, lambda: &ValidatedLambda) -> RunSpec {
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
            pids: Some(lambda.runtime.pids_limit()),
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
        ..Tmpfs::new("/tmp", Size::Mib(lambda.runtime.tmpfs_mb()))
    })
    .env("HOME", "/tmp");

    spec = match lambda.runtime {
        Runtime::Sh => spec.args(["bash", "-e", "-u", "-o", "pipefail", "-c", lambda.code.as_str()]),
        Runtime::Python => spec.args(["python3", "-I", "-c", lambda.code.as_str()]),
        Runtime::Node => spec.args(["node", "-e", lambda.code.as_str()]),
        Runtime::Rust => spec.args(["sh", "-c", RUST_BOOTSTRAP, "lambda", lambda.code.as_str()]),
    };
    spec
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
    let profile = Profile::inspect(isolation, image)?;
    if !lambda.runtime.supported_by(profile) {
        return Err(io::Error::other(format!(
            "Runtime '{}' requires a Full worker image profile (current image is {}).",
            lambda.runtime.as_str(),
            profile.label()
        )));
    }
    let _slot = SlotGuard::try_acquire(&ACTIVE_LAMBDAS, MAX_CONCURRENT_LAMBDAS)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = LAMBDA_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("control-lambda-{stamp}-{seq}");
    let run = container_spec(&name, image, &lambda);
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
        },
    )?;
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
        assert_eq!(valid.memory_mb, DEFAULT_SCRIPT_MEMORY_MB);
        assert_eq!(valid.input_bytes, br#"{"x":1}"#);

        // Rust defaults to 512 MiB and allows 256..=768.
        let rust = LambdaRequest {
            runtime: Runtime::Rust,
            code: "fn main() {}".into(),
            input: Value::Null,
            timeout_seconds: Some(30),
            memory_mb: None,
        }
        .validate()
        .unwrap();
        assert_eq!(rust.memory_mb, DEFAULT_RUST_MEMORY_MB);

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

        // Timeout bounds rejected.
        for bad_timeout in [0, MAX_TIMEOUT_SECONDS + 1] {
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

        // Memory bounds enforced per runtime.
        for (rt, bad_mem) in [
            (Runtime::Sh, 16),
            (Runtime::Sh, 512),
            (Runtime::Python, 257),
            (Runtime::Rust, 128),
            (Runtime::Rust, 1024),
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
            assert_eq!(spec.limits.memory, Some(Size::Mib(rt.default_memory_mb())));
            assert_eq!(spec.limits.pids, Some(rt.pids_limit()));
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
        assert!(Runtime::Sh.supported_by(Profile::Lite));
        assert!(Runtime::Rust.supported_by(Profile::Lite));
        assert!(Runtime::Python.supported_by(Profile::Full));
        assert!(Runtime::Node.supported_by(Profile::Full));
    }

    #[test]
    fn concurrency_slot_guard_enforces_ceiling_and_releases_on_drop() {
        static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let g1 = SlotGuard::try_acquire(&TEST_COUNTER, 2).unwrap();
        let g2 = SlotGuard::try_acquire(&TEST_COUNTER, 2).unwrap();
        assert!(SlotGuard::try_acquire(&TEST_COUNTER, 2).is_err());
        drop(g1);
        let g3 = SlotGuard::try_acquire(&TEST_COUNTER, 2).unwrap();
        drop(g2);
        drop(g3);
        assert_eq!(TEST_COUNTER.load(Ordering::Acquire), 0);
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
}
