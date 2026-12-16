//! Concrete host-brokered tools. Models never supply Docker options or credentials.
use control_isolation::{Exec, Input, Limits, Network, RunSpec, Size, Tmpfs, User};
use serde_json::{Value, json};
use std::{
    io,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static PLAYGROUND: Mutex<()> = Mutex::new(());
pub fn operator_definitions() -> Vec<Value> {
    vec![
        crate::rust_bench::definition(),
        crate::solver::definition(),
        crate::model_calls::tool::definition(),
        crate::graph_search::definition(),
        crate::lambdas::operator_definition(),
        search::definition(),
        json!({
            "name": "control_rust_run",
            "description": concat!(
                "Compile and run a small standalone Rust 2024 program with the standard library in a fresh offline ",
                "Nix container. No crates, network, credentials or host files. Compiler deadline 12s, program ",
                "deadline 3s; bounded output."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {"code": {"type": "string", "minLength": 1, "maxLength": 16384}},
                "required": ["code"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
    ]
}
pub fn known(name: &str) -> bool {
    crate::tool_registry::lookup(name).is_some_and(|tool| tool.route == crate::tool_registry::Route::Toolbox)
}
/// `spawner` runs the scoped pipe readers of tools that run a child.
pub fn call(
    integrations: &crate::integrations::Integrations,
    spawner: &control_effect::spawn::Spawner,
    name: &str,
    args: &Value,
) -> io::Result<Value> {
    match name {
        "control_rust_bench" => crate::rust_bench::call(spawner, args),
        "control_solve" => crate::solver::call(spawner, args),
        // Workers dispatch this themselves to also observe attempt cancellation.
        crate::model_calls::tool::NAME => crate::model_calls::tool::call(spawner, args, &crate::shutdown::requested),
        "control_search_path" => crate::graph_search::call(args),
        crate::lambdas::TOOL_NAME => crate::lambdas::call(spawner, args),
        search::NAME => search::call(integrations.search(), args),
        "control_rust_run" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                code: String,
            }
            let input: Input =
                serde_json::from_value(args.clone()).map_err(|_| io::Error::other("Expected Rust source code"))?;
            playground(spawner, &input.code)
        }
        _ => Err(io::Error::other("Unknown tool")),
    }
}
pub fn result(value: io::Result<Value>) -> Value {
    match value {
        Ok(value) => control_mcp::data(&value),
        Err(error) => control_mcp::failure(&error.to_string()),
    }
}
/// The message of a failed tool result; None for successes and protocol errors.
#[cfg(test)]
pub fn failure_text(response: &Value) -> Option<&str> {
    (response.get("error").is_none() && response["result"]["isError"] == true)
        .then(|| response["result"]["content"][0]["text"].as_str())
        .flatten()
}
fn playground_container(name: &str, image: &str, optimized: bool) -> RunSpec {
    RunSpec {
        name: name.into(),
        image: image.into(),
        entrypoint: Some("/bin/control-playground".into()),
        user: Some(User { uid: 65532, gid: 65532 }),
        workdir: Some("/tmp".into()),
        limits: Limits {
            pids: Some(64),
            memory: Some(Size::Mib(768)),
            cpus: Some(1),
            ..Limits::default()
        },
        network: Network::None,
        input: Input::Attached,
        ..RunSpec::default()
    }
    .label("dev.control.tool", "playground")
    .tmpfs(Tmpfs {
        exec: Exec::Allow,
        mode: Some(0o1777),
        ..Tmpfs::new("/tmp", Size::Mib(96))
    })
    .env("HOME", "/tmp")
    .ephemeral_tmp()
    .args(optimized.then_some("--bench"))
}
fn playground(spawner: &control_effect::spawn::Spawner, code: &str) -> io::Result<Value> {
    playground_mode(spawner, code, false)
}
pub(crate) fn playground_mode(
    spawner: &control_effect::spawn::Spawner,
    code: &str,
    optimized: bool,
) -> io::Result<Value> {
    if code.trim().is_empty() || code.len() > 16384 {
        return Err(io::Error::other("Expected Rust source of at most 16 KiB"));
    }
    let _guard = PLAYGROUND
        .try_lock()
        .map_err(|_| io::Error::other("Rust playground is busy"))?;
    let image =
        crate::runtime::worker_image().ok_or_else(|| io::Error::other("No pinned Nix development image configured"))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("control-playground-{stamp}");
    let finished = crate::engine::ephemeral::run(
        spawner,
        crate::engine::isolation(),
        crate::engine::ephemeral::Spec {
            run: playground_container(&name, &image, optimized),
            input: code.as_bytes().to_vec(),
            deadline: Duration::from_secs(20),
            stdout_bytes: 65536,
            stderr_bytes: None,
            unavailable: "Could not start the Nix playground",
            abort: None,
            cancel: None,
        },
    )?;
    let (bytes, truncated, status) = (finished.stdout, finished.stdout_truncated, finished.status);
    if !finished.delivered || !status.is_some_and(|s| s.success()) {
        return Err(io::Error::other(
            "Playground stopped or exceeded its limits. Check the configured Nix image.",
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    let (status, output) = text
        .split_once('\n')
        .ok_or_else(|| io::Error::other("Invalid playground response"))?;
    if !["compile ", "run "].iter().any(|prefix| status.starts_with(prefix)) {
        return Err(io::Error::other("Invalid playground response"));
    }
    let output = output
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>();
    Ok(json!({"status":status,"success":status=="run 0","output":output,"truncated":truncated,"image":image}))
}

pub(crate) mod search;
#[cfg(test)]
mod tests;
