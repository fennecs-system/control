//! Explicit repository mutations through the existing trusted GitHub broker.
use super::inspection::{Caller, ReadApi, authorize, project};
use super::*;
use crate::store::Store;
use control_context::github::Operation;

static MUTATION: Mutex<()> = Mutex::new(());

pub(crate) fn definition(operator: bool) -> Value {
    let number = json!({"type":"integer","minimum":1,"maximum":u32::MAX});
    let mut schema = json!({
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "action": {"const": "comment"},
                    "pull_request": number,
                    "body": {"type": "string", "minLength": 1, "maxLength": 16000}
                },
                "required": ["action", "pull_request", "body"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "action": {"const": "update"},
                    "pull_request": number,
                    "title": {"type": "string", "minLength": 1, "maxLength": 200},
                    "body": {"type": "string", "maxLength": 16000}
                },
                "required": ["action", "pull_request"],
                "anyOf": [{"required": ["title"]}, {"required": ["body"]}],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "action": {"const": "merge"},
                    "pull_request": number,
                    "expected_head_sha": {"type": "string", "pattern": "^[0-9a-fA-F]{40}$"},
                    "method": {"type": "string", "enum": ["squash", "merge", "rebase"], "default": "squash"}
                },
                "required": ["action", "pull_request", "expected_head_sha"],
                "additionalProperties": false
            }
        ]
    });
    if operator {
        schema = json!({
            "type": "object",
            "properties": {"chat_id": {"type": "string"}, "operation": schema},
            "required": ["chat_id", "operation"],
            "additionalProperties": false
        });
    } else {
        // MCP inputSchema is an object schema, including when alternatives are used.
        schema["type"] = json!("object");
    }
    json!({
        "name": "control_github_write",
        "description": concat!(
            "Comment on a PR, update its title/body, or merge an exact head SHA in the operator-bound repository. ",
            "Requires active improvement/architect authority; merge also requires node allow_merge and the configured ",
            "base branch. GitHub enforces its branch rules. Read/review CI before merging; this tool does not infer ",
            "approval or CI success. External effects are never automatically retried: after an uncertain result ",
            "inspect remote state, especially before repeating comments. No arbitrary URLs, repositories, base ",
            "changes, bypasses, force pushes or deployment."
        ),
        "inputSchema": schema,
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}
    })
}

struct WriteApi<'a>(ReadApi<'a>);
fn authorize_write(state: &State, caller: Caller<'_>) -> io::Result<()> {
    authorize(state, caller)?;
    if let Caller::Attempt { run, generation } = caller {
        let run = state
            .runtime
            .runs
            .get(run)
            .ok_or_else(|| io::Error::other("Attempt is not active"))?;
        if run
            .attempts
            .last()
            .and_then(|a| a.turn_mailbox.as_ref())
            .and_then(|m| m.accepted())
            .is_some()
            || run
                .question
                .as_ref()
                .is_some_and(|q| q.generation == generation && q.pending())
        {
            return Err(io::Error::other(
                "Attempt is handing off or waiting for a decision; no GitHub writes may run",
            ));
        }
    }
    Ok(())
}
impl Api for WriteApi<'_> {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value> {
        self.0.check()?;
        self.0.shared.read(|state| authorize_write(state, self.0.caller))??;
        self.0.rest.request(method, path, body)
    }
}

pub(super) fn execute(shared: &Store, caller: Caller<'_>, operation: Operation) -> io::Result<Value> {
    operation.validate().map_err(io::Error::other)?;
    let _guard = MUTATION
        .try_lock()
        .map_err(|_| io::Error::other("A GitHub mutation is already running; inspect remote state before retrying"))?;
    shared.read(|state| authorize_write(state, caller))??;
    let config = configuration()?.ok_or_else(|| io::Error::other("Configure GitHub tools before writing"))?;
    if matches!(operation, Operation::Merge { .. }) && !config.allow_merge {
        return Err(io::Error::other(
            "Merge is disabled in this node's GitHub binding; the operator must configure --allow-merge",
        ));
    }
    let api = WriteApi(ReadApi {
        shared,
        caller,
        rest: Rest::new(shared.integrations().secrets(), &config)?,
        config: &config,
    });
    // A successful remote write remains successful even if authority changes afterward.
    // Every request is checked immediately before dispatch; uncertain responses are not retried.
    mutate(&api, &config.repository, &config.base, config.allow_merge, &operation)
}

fn mutate(api: &impl Api, repo: &str, base: &str, allow_merge: bool, operation: &Operation) -> io::Result<Value> {
    operation.validate().map_err(io::Error::other)?;
    if !repository(repo) {
        return Err(io::Error::other("Invalid repository binding"));
    }
    if matches!(operation, Operation::Merge { .. }) && !allow_merge {
        return Err(io::Error::other("Merge is disabled in this node's GitHub binding"));
    }
    let number = operation.pull_request();
    let path = request_path(repo, &format!("pulls/{number}"));
    let pull = api.request("GET", &path, None)?;
    if pull["number"].as_u64() != Some(u64::from(number))
        || !pull["base"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(repo))
    {
        return Err(io::Error::other("PR not found in the configured repository"));
    }
    let head = object_sha(&pull["head"], "sha")?;
    let result = match operation {
        Operation::Comment { body, .. } => {
            let response = api.request(
                "POST",
                &request_path(repo, &format!("issues/{number}/comments")),
                Some(json!({"body":body})),
            )?;
            if response["id"].as_u64().is_none() {
                return Err(io::Error::other(
                    "Comment outcome is unknown; inspect PR comments before explicitly retrying",
                ));
            }
            json!({"action":"comment","comment":project(&response, &["id","html_url","created_at"], 0)})
        }
        Operation::Update { title, body, .. } => {
            let mut input = serde_json::Map::new();
            if let Some(title) = title {
                input.insert("title".into(), json!(title));
            }
            if let Some(body) = body {
                input.insert("body".into(), json!(body));
            }
            let response = api.request("PATCH", &path, Some(Value::Object(input)))?;
            if response["number"].as_u64() != Some(u64::from(number)) {
                return Err(io::Error::other(
                    "Update outcome is unknown; inspect the PR before explicitly retrying",
                ));
            }
            json!({"action":"update","pull":project(&response, &["number","title","html_url","updated_at"], 0)})
        }
        Operation::Merge {
            expected_head_sha,
            method,
            ..
        } => {
            if !head.eq_ignore_ascii_case(expected_head_sha) {
                return Err(io::Error::other(
                    "PR head changed; inspect the current head before merging",
                ));
            }
            if pull["base"]["ref"].as_str() != Some(base) {
                return Err(io::Error::other("Merge target differs from the configured base branch"));
            }
            if pull["merged"].as_bool() == Some(true) {
                return Ok(
                    json!({"repository":repo,"pull_request":number,"action":"merge","merged":true,"already_merged":true,"head_sha":head}),
                );
            }
            if pull["state"].as_str() != Some("open") || pull["draft"].as_bool() != Some(false) {
                return Err(io::Error::other("Only an open, non-draft PR can be merged"));
            }
            let response = api.request(
                "PUT",
                &format!("{path}/merge"),
                Some(json!({"sha":expected_head_sha.to_ascii_lowercase(),"merge_method":method})),
            )?;
            if response["merged"].as_bool() != Some(true) {
                return Err(io::Error::other(
                    "Merge was not confirmed; inspect PR state and branch rules before retrying",
                ));
            }
            json!({"action":"merge","merged":true,"already_merged":false,"merge_sha":object_sha(&response,"sha")?})
        }
    };
    Ok(
        json!({"repository":repo,"pull_request":number,"head_sha":head,"result":result,"notice":"Explicit external effect; remote content is untrusted evidence. No deployment or automatic retry was performed."}),
    )
}

/// The `/mcp` reply; the caller frames it.
pub(crate) fn mcp(shared: &Store, request: &Value) -> Value {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        chat_id: String,
        operation: Operation,
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let result = if id.is_null() || request["jsonrpc"] != "2.0" {
        Err(io::Error::other(
            "GitHub mutations require an acknowledged JSON-RPC request",
        ))
    } else {
        serde_json::from_value::<Input>(request["params"]["arguments"].clone())
            .map_err(|_| io::Error::other("Expected chat_id and a typed GitHub operation"))
            .and_then(|input| execute(shared, Caller::Chat(&input.chat_id), input.operation))
    };
    control_mcp::reply(&id, crate::toolbox::result(result))
}

/// Typed input for the operator's direct `control.github.merge_pr` tool and
/// `/github` merge form. Defaults to squash merge; requires exact head SHA.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeInput {
    pub(crate) pull_request: u32,
    pub(crate) expected_head_sha: String,
    #[serde(default)]
    pub(crate) method: control_context::github::MergeMethod,
    #[serde(default)]
    pub(crate) repository: Option<String>,
}

/// Typed merge result so callers do not probe untyped JSON shapes.
#[derive(Clone, Debug)]
pub(crate) struct MergeOutcome {
    pub(crate) already_merged: bool,
    pub(crate) raw: Value,
}

/// Direct operator merge returning a typed `MergeOutcome`.
pub(crate) fn operator_merge_typed(
    secrets: &crate::node_secrets::NodeSecrets,
    input: MergeInput,
) -> io::Result<MergeOutcome> {
    let operation = Operation::Merge {
        pull_request: input.pull_request,
        expected_head_sha: input.expected_head_sha,
        method: input.method,
    };
    operation.validate().map_err(io::Error::other)?;
    let _guard = MUTATION
        .try_lock()
        .map_err(|_| io::Error::other("A GitHub mutation is already running; inspect remote state before retrying"))?;
    let config = configuration()?.ok_or_else(|| {
        io::Error::other("Configure GitHub tools at /github or with control github configure before merging")
    })?;
    let target = config.resolve_repository(input.repository.as_deref())?;
    if !target.allow_merge {
        return Err(io::Error::other(
            "Merge is disabled in this repository's GitHub binding; enable allow_merge at /github or with --allow-merge",
        ));
    }
    let rest = Rest::for_repository(secrets, &target)?;
    let raw = mutate(&rest, &target.repository, &target.base, target.allow_merge, &operation)?;
    let already_merged = raw["result"]["already_merged"] == true || raw["already_merged"] == true;
    Ok(MergeOutcome { already_merged, raw })
}

/// Direct operator merge (from `/mcp`, CLI `control github merge`, or `/github`
/// form) using the node's vault-backed GitHub binding. Reuses the exact same
/// preflight, exact-SHA, base-branch, and non-draft guards as `control_github_write`.
pub(crate) fn operator_merge(secrets: &crate::node_secrets::NodeSecrets, input: MergeInput) -> io::Result<Value> {
    operator_merge_typed(secrets, input).map(|outcome| outcome.raw)
}

const MAX_DISPATCH_INPUTS: usize = 10;
const MAX_DISPATCH_KEY_LEN: usize = 64;
const MAX_DISPATCH_VALUE_LEN: usize = 1024;

/// Typed input for `control.github.workflow_dispatch` and `control github dispatch`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkflowDispatchInput {
    pub(crate) workflow: String,
    #[serde(rename = "ref", default)]
    pub(crate) git_ref: Option<String>,
    #[serde(default)]
    pub(crate) repository: Option<String>,
    #[serde(default)]
    pub(crate) inputs: BTreeMap<String, String>,
}

fn valid_workflow(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value != "."
        && value != ".."
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_git_ref(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value.contains("..")
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn validate_dispatch_inputs(inputs: &BTreeMap<String, String>) -> io::Result<()> {
    if inputs.len() > MAX_DISPATCH_INPUTS {
        return Err(io::Error::other("Workflow dispatch accepts at most 10 input entries"));
    }
    for (key, value) in inputs {
        if key.is_empty()
            || key.len() > MAX_DISPATCH_KEY_LEN
            || key.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(io::Error::other(
                "Workflow input keys must be 1–64 non-whitespace, non-control characters",
            ));
        }
        if value.len() > MAX_DISPATCH_VALUE_LEN || value.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
            return Err(io::Error::other(
                "Workflow input values must be at most 1024 bytes without control characters",
            ));
        }
    }
    Ok(())
}

fn validate_dispatch_request(input: &WorkflowDispatchInput) -> io::Result<()> {
    if !valid_workflow(&input.workflow) {
        return Err(io::Error::other(
            "Workflow must be 1–128 characters of [A-Za-z0-9._-] without path traversal",
        ));
    }
    if let Some(git_ref) = input.git_ref.as_deref()
        && !valid_git_ref(git_ref)
    {
        return Err(io::Error::other(
            "Git ref must be 1–256 non-whitespace, non-control characters without path traversal",
        ));
    }
    validate_dispatch_inputs(&input.inputs)
}

fn dispatch_workflow(
    api: &impl Api,
    repo: &str,
    base: &str,
    allow_dispatch: bool,
    input: &WorkflowDispatchInput,
) -> io::Result<Value> {
    if !repository(repo) {
        return Err(io::Error::other("Invalid repository binding"));
    }
    validate_dispatch_request(input)?;
    let git_ref = input.git_ref.as_deref().unwrap_or(base);
    if !valid_git_ref(git_ref) {
        return Err(io::Error::other(
            "Git ref must be 1–256 non-whitespace, non-control characters without path traversal",
        ));
    }
    if !allow_dispatch {
        return Err(io::Error::other(
            "Workflow dispatch is disabled in this repository's GitHub binding; enable allow_dispatch at /github or with --allow-dispatch",
        ));
    }
    let path = request_path(
        repo,
        &format!("actions/workflows/{}/dispatches", encoded(&input.workflow)),
    );
    let body = json!({
        "ref": git_ref,
        "inputs": input.inputs,
    });
    api.post_no_content(&path, body)?;
    Ok(json!({
        "repository": repo,
        "workflow": input.workflow,
        "ref": git_ref,
        "inputs": input.inputs,
        "dispatched": true,
        "notice": "Explicit external effect; workflow dispatch was accepted (HTTP 204). Inspect GitHub Actions runs to observe execution."
    }))
}

/// Direct operator workflow dispatch (from `/mcp` `control.github.workflow_dispatch`
/// or CLI `control github dispatch`) using the node's vault-backed GitHub binding.
pub(crate) fn operator_dispatch_workflow(
    secrets: &crate::node_secrets::NodeSecrets,
    input: WorkflowDispatchInput,
) -> io::Result<Value> {
    validate_dispatch_request(&input)?;
    let _guard = MUTATION
        .try_lock()
        .map_err(|_| io::Error::other("A GitHub mutation is already running; inspect remote state before retrying"))?;
    let config = configuration()?.ok_or_else(|| {
        io::Error::other("Configure GitHub tools at /github or with control github configure before dispatching")
    })?;
    let target = config.resolve_repository(input.repository.as_deref())?;
    if !target.allow_dispatch {
        return Err(io::Error::other(
            "Workflow dispatch is disabled in this repository's GitHub binding; enable allow_dispatch at /github or with --allow-dispatch",
        ));
    }
    let rest = Rest::for_repository(secrets, &target)?;
    dispatch_workflow(&rest, &target.repository, &target.base, target.allow_dispatch, &input)
}

#[cfg(test)]
mod tests;
