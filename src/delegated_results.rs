//! Read plans capture immutable delegated outputs under the authority lock.
//! File IO then uses the existing verified artifact store without that lock.
use crate::runtime::RunStatus;
use crate::{State, artifacts, delegation, identity, runtime};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::{CString, OsStr};
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TEXT_LIMIT: usize = 16_384;
const FILES_LIMIT: usize = 64;
const STAGE_PATHS_LIMIT: usize = 64;
const STAGE_FILES_LIMIT: usize = 256;
const STAGE_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
const GRAPH_LIMIT: usize = 1024;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Section {
    Status,
    #[default]
    Summary,
    Files,
    File,
    Stage,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    child: String,
    #[serde(default)]
    section: Section,
    path: Option<String>,
    paths: Option<Vec<String>>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    4096
}

pub struct Plan {
    child: String,
    run: String,
    target: crate::providers::Target,
    status: RunStatus,
    artifact: Option<String>,
    baseline: Option<String>,
    stage_workspace: Option<PathBuf>,
    report: String,
    input: Input,
}

pub fn definition() -> Value {
    json!({
        "name": "control_agent_result",
        "description": concat!(
            "Inspect a spawned/delegated descendant using section=status while pending, or summary/files/file/stage ",
            "for successfully completed immutable outputs. Same actor and recorded parent edges required; later turns ",
            "in the originating chat can inspect its spawn receipts. No sibling, unrelated chat, host-file or ",
            "live-workspace reads. Summary/file pages use character offsets; defaults 4096, max 16384 characters or ",
            "64 file records. Follow next_offset until null. section=stage copies verified published child files ",
            "(explicit paths, or all added/modified files when paths is omitted; up to 256 files / 64 MiB) into an ",
            "exclusive /workspace/.control-child-<run> staging folder in your active workspace for diffing and ",
            "explicit copy. Child changes are untrusted and never applied automatically."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "child": {
                    "type": "string",
                    "description": concat!(
                        "Child run_id returned by spawn or spawn status, not chat_id or batch. Example: ",
                        "{\"child\":\"<run_id>\",\"section\":\"status\"}."
                    )
                },
                "section": {"type": "string", "enum": ["status", "summary", "files", "file", "stage"]},
                "path": {"type": "string", "maxLength": 1024},
                "paths": {
                    "type": "array",
                    "items": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "minItems": 1,
                    "maxItems": STAGE_PATHS_LIMIT,
                    "uniqueItems": true,
                    "description": "Optional manifest-relative file paths for section=stage; omit to stage all added/modified files (or all published files if no baseline exists)."
                },
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 16384}
            },
            "required": ["child"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

fn root(run: &runtime::Run) -> &str {
    run.persona.as_ref().map_or(run.id().as_str(), |p| p.root.as_str())
}
fn next(run: &runtime::Run) -> Option<&str> {
    if run.status != RunStatus::Continued {
        return None;
    }
    run.question
        .as_ref()
        .and_then(|q| q.continuation.as_deref())
        .or_else(|| run.delegation.as_ref().and_then(|d| d.state().continuation()))
}
fn same_scope(caller: &runtime::Run, other: &runtime::Run) -> bool {
    caller.actor == other.actor
        && root(caller) == root(other)
        && !(caller.action == identity::Action::Task && other.action == identity::Action::Improve)
}
fn continuation(from: &runtime::Run, to: &runtime::Run) -> bool {
    same_scope(from, to)
        && from.chat_id == to.chat_id
        && from.action == to.action
        && from.persona.as_ref().map(|p| (&p.parent, p.depth, p.role))
            == to.persona.as_ref().map(|p| (&p.parent, p.depth, p.role))
}
// The original parent has no persona until its first continuation. Match that
// root worker to its explicit depth-zero continuation without broad root access.
fn parent_continuation(from: &runtime::Run, to: &runtime::Run) -> bool {
    continuation(from, to)
        || (from.persona.is_none()
            && from.action == to.action
            && same_scope(from, to)
            && from.chat_id == to.chat_id
            && to
                .persona
                .as_ref()
                .is_some_and(|p| p.parent.is_none() && p.depth == 0 && p.role == delegation::Role::Worker))
}

/// The requesting conversation's recorded predecessors supply delegation
/// edges. Sharing a root, actor, parent_chat, or a guessed ID is insufficient.
pub(crate) fn scope<'a>(
    state: &'a State,
    caller: &runtime::Run,
) -> Result<(HashSet<&'a str>, HashSet<&'a str>), &'static str> {
    // Configured teams plus bounded continuation receipts, retaining the
    // ordinary-chat floor and an explicit allocation ceiling.
    let graph_limit = GRAPH_LIMIT
        .max(state.runtime.execution.max_agents_per_root.saturating_mul(4))
        .min(262144);
    let mut family = HashSet::new();
    let actual = state.runtime.runs.get(caller.id()).ok_or("Run is not active.")?;
    family.insert(actual.id().as_str());
    // Later user turns in the same conversation may inspect its recorded spawn
    // receipts. Merely sharing a root/actor or guessing another chat is insufficient.
    for previous in state.runtime.runs.iter().take_while(|r| r.id() != actual.id()) {
        if !previous.spawns.is_empty()
            && previous.chat_id == actual.chat_id
            && previous.actor == actual.actor
            && !(actual.action == identity::Action::Task && previous.action == identity::Action::Improve)
        {
            family.insert(previous.id().as_str());
        }
    }
    loop {
        let before = family.len();
        for run in state.runtime.runs.iter() {
            if next(run).is_some_and(|id| family.contains(id)) {
                let target = state
                    .runtime
                    .runs
                    .iter()
                    .find(|r| Some(r.id().as_str()) == next(run))
                    .unwrap();
                if parent_continuation(run, target) && same_scope(caller, run) {
                    family.insert(run.id().as_str());
                }
            }
        }
        if family.len() > graph_limit {
            return Err("Delegation lineage exceeds the inspection limit.");
        }
        if family.len() == before {
            break;
        }
    }
    let mut queue: VecDeque<_> = family.iter().copied().collect();
    let mut visited = HashSet::new();
    let mut descendants = HashSet::new();
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        if visited.len() > graph_limit {
            return Err("Delegation lineage exceeds the inspection limit.");
        }
        let from = state.runtime.runs.get(id).ok_or("Delegation lineage is unavailable.")?;
        for child in crate::spawning::children(state, from)? {
            if !same_scope(from, child) {
                return Err("Spawned child scope mismatch.");
            }
            // A spawned advisor's receipt is verified above, but an observer is
            // read-only and may see beyond its lead: it is not a readable result.
            if delegation::is_judge(child) {
                continue;
            }
            descendants.insert(child.id().as_str());
            queue.push_back(child.id().as_str());
        }
        if let Some((delegated, child)) = from
            .delegation
            .as_ref()
            .and_then(|d| d.state().child().map(|child| (d, child)))
        {
            if !from.attempts.last().is_some_and(|a| {
                a.status == crate::usage::AttemptStatus::Waiting
                    && a.workspace_id.as_deref() == Some(delegated.generation.as_str())
            }) {
                return Err("Delegated source generation mismatch.");
            }
            let child = state
                .runtime
                .runs
                .get(child)
                .ok_or("Delegation lineage is unavailable.")?;
            if !same_scope(from, child)
                || !child.persona.as_ref().is_some_and(|p| {
                    p.parent.as_deref() == Some(from.id().as_str())
                        && p.root == root(from)
                        && p.role == delegated.input.role
                        && p.depth <= delegation::MAX_DEPTH
                        && p.depth == from.persona.as_ref().map_or(1, |p| p.depth.saturating_add(1))
                })
            {
                return Err("Delegated child provenance mismatch.");
            }
            descendants.insert(child.id().as_str());
            queue.push_back(child.id().as_str());
        }
        if descendants.contains(id)
            && let Some(to) = next(from)
        {
            let to = state
                .runtime
                .runs
                .get(to)
                .ok_or("Delegated continuation is unavailable.")?;
            if !continuation(from, to) || !same_scope(from, to) {
                return Err("Delegated continuation provenance mismatch.");
            }
            descendants.insert(to.id().as_str());
            queue.push_back(to.id().as_str());
        }
    }
    Ok((family, descendants))
}

pub fn prepare(state: &State, run_id: &str, args: Value) -> Result<Plan, &'static str> {
    let input: Input = serde_json::from_value(args).map_err(|_| "Invalid delegated result arguments.")?;
    if input.limit == 0
        || input.limit > TEXT_LIMIT
        || input.offset > 4 * 1024 * 1024
        || input.path.as_ref().is_some_and(|p| p.len() > 1024)
        || matches!(input.section, Section::File) != input.path.is_some()
        || (input.paths.is_some() && !matches!(input.section, Section::Stage))
    {
        return Err(
            "Expected a result section, path only for file reads, paths only for stage, and bounded pagination.",
        );
    }
    if let Some(paths) = &input.paths
        && (paths.is_empty()
            || paths.len() > STAGE_PATHS_LIMIT
            || paths.iter().any(|p| p.len() > 1024 || !artifacts::valid_path(p)))
    {
        return Err("Stage paths must be 1..=64 valid relative manifest paths.");
    }
    let caller = state
        .runtime
        .runs
        .get(run_id)
        .filter(|r| r.status == RunStatus::Running)
        .ok_or("Run is not active.")?;
    identity::authorize(&caller.actor, caller.action)?;
    if !state
        .chats
        .iter()
        .any(|c| Some(&c.id) == caller.chat_id.as_ref() && c.actor == caller.actor)
    {
        return Err("Conversation actor mismatch.");
    }
    let (family, descendants) = scope(state, caller)?;
    if !descendants.contains(input.child.as_str()) {
        return Err("Result is not from this parent's delegated descendants.");
    }
    let mut child = state.runtime.runs.get(&input.child).unwrap();
    let mut seen = HashSet::new();
    while let Some(id) = next(child) {
        if !seen.insert(child.id().as_str()) || !descendants.contains(id) {
            return Err("Invalid delegated continuation chain.");
        }
        child = state
            .runtime
            .runs
            .get(id)
            .ok_or("Delegated continuation is unavailable.")?;
    }
    if matches!(input.section, Section::Status) {
        return Ok(Plan {
            child: input.child.clone(),
            run: child.id().as_str().to_owned(),
            target: child.target.clone(),
            status: child.status.clone(),
            artifact: None,
            baseline: None,
            stage_workspace: None,
            report: String::new(),
            input,
        });
    }
    let stage_workspace = if matches!(input.section, Section::Stage) {
        if delegation::is_judge(caller) {
            return Err("Judges cannot stage child files into a workspace.");
        }
        let active = caller
            .attempts
            .last()
            .filter(|a| !a.review_only && a.turn_mailbox.as_ref().is_none_or(|m| m.accepted().is_none()))
            .ok_or("Staging requires a writable active attempt without an accepted handoff.")?;
        let generation = active
            .workspace_id
            .as_deref()
            .ok_or("Active attempt has no workspace for staging.")?;
        if !crate::chat::valid_id(child.id().as_str()) {
            return Err("Child run ID is not valid for staging.");
        }
        Some(runtime::workspace(generation)?)
    } else {
        None
    };
    if child.status != RunStatus::Completed {
        return Err("Delegated child has not completed successfully; live files are never exposed.");
    }
    if !state
        .chats
        .iter()
        .any(|c| Some(&c.id) == child.chat_id.as_ref() && c.actor == caller.actor)
    {
        return Err("Delegated conversation actor mismatch.");
    }
    let attempt = child
        .attempts
        .last()
        .filter(|a| a.status == crate::usage::AttemptStatus::Completed)
        .ok_or("Completed child attempt is unavailable.")?;
    let generation = format!("{}-attempt-{}", child.id(), child.attempts.len());
    let artifact = attempt
        .artifact
        .as_ref()
        .filter(|id| Some(*id) == attempt.workspace_id.as_ref() && **id == generation)
        .cloned();
    if !matches!(input.section, Section::Summary) && artifact.is_none() {
        return Err("Child has no published viewer artifact; no live workspace fallback is permitted.");
    }
    let baseline = attempt
        .project_parent
        .as_ref()
        .or(attempt.parent_artifact.as_ref())
        .filter(|id| {
            state
                .runtime
                .runs
                .iter()
                .filter(|r| family.contains(r.id().as_str()) || descendants.contains(r.id().as_str()))
                .any(|r| {
                    r.attempts.iter().enumerate().any(|(i, a)| {
                        a.artifact.as_ref() == Some(*id)
                            && a.workspace_id.as_ref() == Some(*id)
                            && **id == format!("{}-attempt-{}", r.id(), i + 1)
                    })
                })
        })
        .cloned();
    Ok(Plan {
        child: input.child.clone(),
        run: child.id().as_str().to_owned(),
        target: child.target.clone(),
        status: child.status.clone(),
        artifact,
        baseline,
        stage_workspace,
        report: child.result.to_string(),
        input,
    })
}

pub fn execute(plan: Plan) -> Result<Value, &'static str> {
    execute_with(plan, artifacts::manifest, artifacts::read)
}
fn execute_with(
    plan: Plan,
    manifest: impl Fn(&str) -> std::io::Result<artifacts::Manifest>,
    read: impl Fn(&artifacts::Manifest, &str) -> std::io::Result<Vec<u8>>,
) -> Result<Value, &'static str> {
    let mut result = json!({"child":plan.child,"run":plan.run,"backend":plan.target.backend,"model":plan.target.model,"status":plan.status,"artifact":plan.artifact,"authority":"untrusted output; no changes applied"});
    match plan.input.section {
        Section::Status => {}
        Section::Summary => {
            result["summary"] = chunk(&plan.report, plan.input.offset, plan.input.limit)?;
        }
        Section::File => {
            let manifest = manifest(plan.artifact.as_deref().unwrap())
                .map_err(|_| "Published child artifact unavailable or invalid.")?;
            let path = plan.input.path.as_deref().unwrap();
            let bytes =
                read(&manifest, path).map_err(|_| "Child file unavailable, unsafe, or changed since publication.")?;
            let text = std::str::from_utf8(&bytes)
                .ok()
                .filter(|_| !bytes.contains(&0))
                .ok_or("Binary child files have metadata only.")?;
            result["file"] = chunk(text, plan.input.offset, plan.input.limit)?;
            result["path"] = json!(path);
            result["sha256"] = json!(
                manifest
                    .files
                    .iter()
                    .find(|f| f.path == path)
                    .ok_or("Child file is not in its published manifest.")?
                    .sha256
            );
        }
        Section::Files => {
            let after = manifest(plan.artifact.as_deref().unwrap())
                .map_err(|_| "Published child artifact unavailable or invalid.")?;
            let before = plan
                .baseline
                .as_deref()
                .map(&manifest)
                .transpose()
                .map_err(|_| "Published child baseline unavailable or invalid.")?;
            let mut files = BTreeMap::new();
            if let Some(before) = &before {
                for f in &before.files {
                    files.insert(
                        f.path.clone(),
                        json!({"path":f.path,"change":"deleted","bytes":0,"previous_sha256":f.sha256}),
                    );
                }
            }
            for file in &after.files {
                let previous = before
                    .as_ref()
                    .and_then(|m| m.files.iter().find(|f| f.path == file.path));
                let change = match previous {
                    Some(f) if f.sha256 == file.sha256 => "unchanged",
                    Some(_) => "modified",
                    None if before.is_some() => "added",
                    None => "unknown",
                };
                files.insert(file.path.clone(),json!({"path":file.path,"bytes":file.bytes,"sha256":file.sha256,"media_type":file.media_type,"change":change}));
            }
            if plan.input.offset > files.len() {
                return Err("File page offset is beyond the published list.");
            }
            let limit = plan.input.limit.min(FILES_LIMIT);
            let page = files
                .values()
                .skip(plan.input.offset)
                .take(limit)
                .cloned()
                .collect::<Vec<_>>();
            let end = plan.input.offset + page.len();
            result["files"] = json!(page);
            result["offset"] = json!(plan.input.offset);
            result["total"] = json!(files.len());
            result["next_offset"] = json!((end < files.len()).then_some(end));
            result["changes_available"] = json!(before.is_some());
        }
        Section::Stage => {
            let after = manifest(plan.artifact.as_deref().unwrap())
                .map_err(|_| "Published child artifact unavailable or invalid.")?;
            let before = plan
                .baseline
                .as_deref()
                .map(&manifest)
                .transpose()
                .map_err(|_| "Published child baseline unavailable or invalid.")?;
            let selected = select_stage_files(&after, before.as_ref(), plan.input.paths.as_deref())?;
            if selected.len() > STAGE_FILES_LIMIT {
                return Err("Selected child files exceed the 256-file staging limit; pass explicit paths.");
            }
            let total_bytes: u64 = selected.iter().try_fold(0u64, |acc, f| {
                acc.checked_add(f.bytes)
                    .filter(|&sum| sum <= STAGE_BYTES_LIMIT)
                    .ok_or("Selected child files exceed the 64 MiB staging limit; pass explicit paths.")
            })?;
            if selected.is_empty() {
                result["authority"] = json!("untrusted output; no files changed to stage");
                result["directory"] = Value::Null;
                result["staged"] = json!([]);
                result["total_files"] = json!(0);
                result["total_bytes"] = json!(0);
                return Ok(result);
            }
            let mut payloads = Vec::with_capacity(selected.len());
            for file in &selected {
                if !artifacts::valid_path(&file.path) {
                    return Err("Published child file path is invalid for staging.");
                }
                let bytes = read(&after, &file.path)
                    .map_err(|_| "Child file unavailable, unsafe, or changed since publication.")?;
                payloads.push((file.path.as_str(), file.sha256.as_str(), bytes));
            }
            let workspace = plan
                .stage_workspace
                .as_deref()
                .ok_or("Active attempt has no workspace for staging.")?;
            let stage_name = format!(".control-child-{}", plan.run);
            stage_into_workspace(workspace, &stage_name, &payloads)?;
            let staged: Vec<Value> = payloads
                .iter()
                .map(|(path, sha256, bytes)| json!({"path": path, "bytes": bytes.len(), "sha256": sha256}))
                .collect();
            result["authority"] = json!("untrusted output; staged for review, not applied to your working tree");
            result["directory"] = json!(format!("/workspace/{stage_name}"));
            result["staged"] = json!(staged);
            result["total_files"] = json!(payloads.len());
            result["total_bytes"] = json!(total_bytes);
            result["guidance"] = json!(format!(
                "Inspect and diff files under /workspace/{stage_name} before copying accepted changes into your working tree."
            ));
        }
    }
    Ok(result)
}
fn select_stage_files<'a>(
    after: &'a artifacts::Manifest,
    before: Option<&artifacts::Manifest>,
    requested: Option<&[String]>,
) -> Result<Vec<&'a artifacts::Entry>, &'static str> {
    if let Some(paths) = requested {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            if !seen.insert(path.as_str()) {
                continue;
            }
            let entry = after
                .files
                .iter()
                .find(|f| f.path == *path)
                .ok_or("Requested child file is not in its published manifest.")?;
            out.push(entry);
        }
        return Ok(out);
    }
    Ok(after
        .files
        .iter()
        .filter(|file| {
            before
                .and_then(|m| m.files.iter().find(|prev| prev.path == file.path))
                .is_none_or(|prev| prev.sha256 != file.sha256)
        })
        .collect())
}
fn c_name(part: &str) -> Result<CString, &'static str> {
    CString::new(Path::new(part).as_os_str().as_bytes()).map_err(|_| "Invalid path component.")
}
fn mkdir_at(parent: &fs::File, name: &str, allow_existing: bool) -> io::Result<()> {
    let part = c_name(name).map_err(io::Error::other)?;
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o755) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if !(allow_existing && err.kind() == io::ErrorKind::AlreadyExists) {
            return Err(err);
        }
    }
    Ok(())
}
fn entry_exists_at(parent: &fs::File, name: &str) -> io::Result<bool> {
    let part = c_name(name).map_err(io::Error::other)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let rc = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            part.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(err)
    }
}
fn rename_exclusive_at(parent: &fs::File, from: &str, to: &str) -> io::Result<()> {
    let from = c_name(from).map_err(io::Error::other)?;
    let to = c_name(to).map_err(io::Error::other)?;
    #[cfg(target_os = "macos")]
    let rc = unsafe {
        libc::renameatx_np(
            parent.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            parent.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        ) as libc::c_int
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let rc = unsafe { libc::renameat(parent.as_raw_fd(), from.as_ptr(), parent.as_raw_fd(), to.as_ptr()) };
    if rc != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn create_file_excl(parent: &fs::File, name: &str) -> io::Result<fs::File> {
    let part = c_name(name).map_err(io::Error::other)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            part.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}
struct PendingCleanup(Option<PathBuf>);
impl PendingCleanup {
    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for PendingCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}
fn stage_into_workspace(
    workspace: &Path,
    stage_name: &str,
    payloads: &[(&str, &str, Vec<u8>)],
) -> Result<(), &'static str> {
    stage_into_workspace_with(workspace, stage_name, payloads, |file, bytes| file.write_all(bytes))
}
fn stage_into_workspace_with(
    workspace: &Path,
    stage_name: &str,
    payloads: &[(&str, &str, Vec<u8>)],
    mut write_file: impl FnMut(&mut fs::File, &[u8]) -> io::Result<()>,
) -> Result<(), &'static str> {
    static NEXT_PENDING: AtomicU64 = AtomicU64::new(0);
    let root = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(workspace)
        .map_err(|_| "Caller workspace is unavailable for staging.")?;
    if entry_exists_at(&root, stage_name).map_err(|_| "Could not inspect caller workspace for staging.")? {
        return Err(
            "Child output is already staged in this workspace; inspect or remove the existing .control-child-* folder before re-staging.",
        );
    }
    let nonce = NEXT_PENDING.fetch_add(1, Ordering::Relaxed);
    let pending_name = format!(".control-child-pending-{}-{nonce}", std::process::id());
    mkdir_at(&root, &pending_name, false).map_err(|_| "Could not create temporary staging directory.")?;
    let mut cleanup = PendingCleanup(Some(workspace.join(&pending_name)));
    let stage_root = artifacts::open_directory(&root, OsStr::new(&pending_name))
        .map_err(|_| "Could not open temporary staging directory safely.")?;
    for (path, _, bytes) in payloads {
        let parts: Vec<&str> = path.split('/').collect();
        let (leaf, parents) = parts.split_last().ok_or("Invalid staging file path.")?;
        let mut dir = stage_root
            .try_clone()
            .map_err(|_| "Could not access staging directory.")?;
        for part in parents {
            mkdir_at(&dir, part, true).map_err(|_| "Could not create staged parent directory.")?;
            dir = artifacts::open_directory(&dir, OsStr::new(part))
                .map_err(|_| "Could not traverse staged parent directory.")?;
        }
        let mut file = create_file_excl(&dir, leaf).map_err(|_| "Could not create staged child file.")?;
        write_file(&mut file, bytes).map_err(|_| "Could not write staged child file.")?;
    }
    match rename_exclusive_at(&root, &pending_name, stage_name) {
        Ok(()) => {
            cleanup.disarm();
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(
            "Child output is already staged in this workspace; inspect or remove the existing .control-child-* folder before re-staging.",
        ),
        Err(_) => Err("Could not publish staged child directory."),
    }
}
fn chunk(text: &str, offset: usize, limit: usize) -> Result<Value, &'static str> {
    let total = text.chars().count();
    if offset > total {
        return Err("Text offset is beyond the published output.");
    }
    let text = text.chars().skip(offset).take(limit).collect::<String>();
    let end = offset + text.chars().count();
    Ok(json!({"text":text,"offset":offset,"total":total,"next_offset":(end<total).then_some(end)}))
}

#[cfg(test)]
pub(crate) mod tests;
