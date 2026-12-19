//! Chat deletion and reference-counted state disk cleanup.
//!
//! Deleting a chat or pruning orphaned state removes only chat/run/workspace
//! artifacts that no surviving chat, active turn, or recovery candidate still
//! references. Knowledge notes (`state.documents`, `state.note_folders`,
//! `state.collective.proposals`), DNA lenses, personas, tool packages, model
//! settings, credentials, and Docker images are never touched.
use crate::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

/// Explicit in-process ownership set for live `.pending-*` staging directories
/// (artifacts, recovery captures, checkpoint publishes, and project imports).
static LIVE_STAGING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn staging_key(path: &Path) -> PathBuf {
    path.parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .zip(path.file_name())
        .map(|(parent, name)| parent.join(name))
        .unwrap_or_else(|| path.to_path_buf())
}

/// RAII registration for a live `.pending-*` staging directory. Keeps `prune_disk`
/// from racing an in-flight writer of any duration, and deletes the staging
/// directory on drop unless [`Self::disarm`] is called after rename.
pub(crate) struct StagingGuard {
    path: PathBuf,
    key: PathBuf,
    remove_on_drop: bool,
}

impl StagingGuard {
    pub(crate) fn track(path: PathBuf) -> io::Result<Self> {
        let key = staging_key(&path);
        if !LIVE_STAGING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone())
        {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Staging path in use"));
        }
        Ok(Self {
            path,
            key,
            remove_on_drop: true,
        })
    }

    /// An unsuccessful create must not remove someone else's directory.
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let mut guard = Self::track(path.to_owned())?;
        if let Err(error) = fs::DirBuilder::new().mode(0o700).create(path) {
            guard.disarm();
            return Err(error);
        }
        Ok(guard)
    }

    pub(crate) fn disarm(&mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = fs::remove_dir_all(&self.path);
        }
        LIVE_STAGING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteSummary {
    pub deleted_chats: usize,
    pub deleted_runs: usize,
    #[serde(skip)]
    pub deleted_archived_runs: usize,
    pub chat_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub dry_run: bool,
    pub deleted_chats: usize,
    pub deleted_runs: usize,
    pub run_dirs_removed: usize,
    pub artifacts_removed: usize,
    pub checkpoints_removed: usize,
    pub grants_removed: usize,
    pub recovery_removed: usize,
    pub watches_removed: usize,
    pub history_removed: usize,
    pub traces_removed: usize,
    pub summaries_removed: usize,
    #[serde(default)]
    pub service_volumes_removed: usize,
    #[serde(default)]
    pub service_volume_errors: usize,
    pub bytes_reclaimed: u64,
}

/// Every disk object currently referenced by surviving state.
pub(crate) struct Referenced {
    pub chats: HashSet<String>,
    pub runs: HashSet<String>,
    /// Attempt workspaces that must stay on disk: active runs or unpublished/unrecovered turns.
    pub workspaces: HashSet<String>,
    /// Workspaces belonging to currently active (non-finished) runs.
    pub active_workspaces: HashSet<String>,
    /// Chats that still exist or still own a service record (whose volumes stay).
    pub service_chats: HashSet<String>,
    pub artifacts: HashSet<String>,
    pub checkpoints: HashSet<String>,
    pub grants: HashSet<String>,
    pub recovery: HashSet<String>,
    pub watches: HashSet<String>,
}

fn collect_project_refs(
    project: &crate::projects::Project,
    grants: &mut HashSet<String>,
    checkpoints: &mut HashSet<String>,
) {
    let mut current = Some(project);
    let mut depth = 0usize;
    while let Some(proj) = current {
        if let Some(grant) = &proj.grant {
            grants.insert(grant.clone());
        }
        if let Some(head) = &proj.head {
            checkpoints.insert(head.clone());
        }
        depth += 1;
        if depth >= 16 {
            break;
        }
        current = proj.previous.as_deref();
    }
}

fn project_references_checkpoint(project: &crate::projects::Project, checkpoint_id: &str) -> bool {
    let mut current = Some(project);
    let mut depth = 0usize;
    while let Some(proj) = current {
        if proj.head.as_deref() == Some(checkpoint_id) {
            return true;
        }
        depth += 1;
        if depth >= 16 {
            break;
        }
        current = proj.previous.as_deref();
    }
    false
}

impl Referenced {
    pub(crate) fn of(state: &State) -> Self {
        let mut refs = Self {
            chats: HashSet::new(),
            runs: HashSet::new(),
            workspaces: HashSet::new(),
            active_workspaces: HashSet::new(),
            service_chats: HashSet::new(),
            artifacts: HashSet::new(),
            checkpoints: HashSet::new(),
            grants: HashSet::new(),
            recovery: HashSet::new(),
            watches: HashSet::new(),
        };
        for chat in &state.chats {
            refs.chats.insert(chat.id.clone());
            refs.service_chats.insert(chat.id.clone());
            if let Some(workspace) = &chat.workspace {
                refs.artifacts.insert(workspace.clone());
            }
            if let Some(improve) = &chat.improve_workspace {
                refs.artifacts.insert(improve.clone());
            }
            if let Some(project) = &chat.project {
                collect_project_refs(project, &mut refs.grants, &mut refs.checkpoints);
            }
        }
        for pub_entry in &state.github_publications {
            refs.artifacts.insert(pub_entry.artifact.clone());
        }
        for run in state.runtime.runs.iter() {
            refs.runs.insert(run.id().as_str().to_owned());
            let active = !run.status.is_finished();
            let resumable = run.status.is_resumable();
            if let Some(cont) = run.continuation.as_deref() {
                refs.checkpoints.insert(cont.checkpoint.clone());
                if let Some(base) = &cont.project_base {
                    refs.checkpoints.insert(base.clone());
                }
                if let Some(parent) = &cont.published_parent {
                    refs.artifacts.insert(parent.clone());
                }
            }
            for attempt in &run.attempts {
                if let Some(artifact) = &attempt.artifact {
                    refs.artifacts.insert(artifact.clone());
                }
                if let Some(parent) = &attempt.parent_artifact {
                    refs.artifacts.insert(parent.clone());
                }
                if let Some(source) = &attempt.github_source {
                    refs.artifacts.insert(source.baseline.clone());
                }
                if let Some(project) = &attempt.project {
                    refs.grants.insert(project.clone());
                }
                if active || resumable {
                    if let Some(base) = &attempt.project_base {
                        refs.checkpoints.insert(base.clone());
                    }
                    if let Some(parent) = &attempt.project_parent {
                        refs.checkpoints.insert(parent.clone());
                    }
                    if let Some(checkpoint) = &attempt.project_checkpoint {
                        refs.checkpoints.insert(checkpoint.clone());
                    }
                }
                if let Some(recovery) = &attempt.recovery
                    && recovery.captured
                {
                    refs.recovery.insert(recovery.generation.clone());
                    if let Some(base) = &recovery.base {
                        refs.artifacts.insert(base.clone());
                    }
                    if let Some(proj) = &recovery.project {
                        refs.grants.insert(proj.clone());
                    }
                    if let Some(project_base) = &recovery.project_base {
                        refs.checkpoints.insert(project_base.clone());
                    }
                }
                let safely_stored = attempt_workspace_safely_stored(attempt, &run.status, run.turn_access.is_some());
                if let Some(workspace_id) = &attempt.workspace_id {
                    if active {
                        refs.active_workspaces.insert(workspace_id.clone());
                    }
                    if active || !safely_stored {
                        refs.workspaces.insert(workspace_id.clone());
                    }
                }
            }
        }
        for preview in state.previews.iter() {
            if preview.status.is_retained() {
                if let Some(workspace_id) = &preview.attempt.workspace_id {
                    refs.active_workspaces.insert(workspace_id.clone());
                    refs.workspaces.insert(workspace_id.clone());
                }
                if let Some(project) = &preview.attempt.project {
                    refs.grants.insert(project.clone());
                }
            }
        }
        for service in &state.services {
            refs.service_chats
                .insert(service.resource.owner.chat.as_str().to_owned());
        }
        for watch in &state.watches {
            refs.watches.insert(watch.id.clone());
        }
        refs
    }
}

/// Pure decision shared by post-turn commit reclamation and `control prune`:
/// whether a non-active attempt's raw `runs/<workspace_id>` directory is safely
/// stored elsewhere (or read-only/restricted) and therefore disposable.
pub(crate) fn attempt_workspace_safely_stored(
    attempt: &crate::usage::Attempt,
    status: &crate::runtime::RunStatus,
    restricted_turn: bool,
) -> bool {
    let completed_attempt = attempt.recovery.is_none()
        && (attempt.status == crate::usage::AttemptStatus::Completed
            || (*status == crate::runtime::RunStatus::Completed
                && attempt.status == crate::usage::AttemptStatus::Unset
                && attempt.termination.is_none()));
    attempt.review_only
        || attempt.project_read_only
        || restricted_turn
        || attempt.turn_access.is_some()
        || completed_attempt
        || attempt.project_checkpoint.is_some()
        || attempt.artifact.is_some()
        || attempt.recovery.as_ref().is_some_and(|r| r.captured)
}

/// Whether any retained live preview still mounts `workspace_id`.
pub(crate) fn has_retained_preview(previews: &[crate::previews::Preview], workspace_id: Option<&str>) -> bool {
    workspace_id.is_some_and(|id| {
        previews
            .iter()
            .any(|p| p.status.is_retained() && p.attempt.workspace_id.as_deref() == Some(id))
    })
}

/// Whether `checkpoint_id` is still referenced by any live chat head, active
/// run, continuation, or recovery candidate. Used after a turn advances `project.head`.
pub(crate) fn checkpoint_referenced(state: &State, checkpoint_id: &str) -> bool {
    for chat in &state.chats {
        if chat
            .project
            .as_ref()
            .is_some_and(|p| project_references_checkpoint(p, checkpoint_id))
        {
            return true;
        }
    }
    for run in state.runtime.runs.iter() {
        if let Some(cont) = run.continuation.as_deref()
            && (cont.checkpoint == checkpoint_id || cont.project_base.as_deref() == Some(checkpoint_id))
        {
            return true;
        }
        let active_or_resumable = !run.status.is_finished() || run.status.is_resumable();
        for attempt in &run.attempts {
            if active_or_resumable
                && (attempt.project_base.as_deref() == Some(checkpoint_id)
                    || attempt.project_parent.as_deref() == Some(checkpoint_id)
                    || attempt.project_checkpoint.as_deref() == Some(checkpoint_id))
            {
                return true;
            }
            if attempt
                .recovery
                .as_ref()
                .filter(|r| r.captured)
                .and_then(|r| r.project_base.as_deref())
                == Some(checkpoint_id)
            {
                return true;
            }
        }
    }
    false
}

/// Collects `id` and all recursive descendant chats (`parent_chat`) when `include_children`.
fn family(state: &State, id: &str, include_children: bool) -> HashSet<String> {
    let mut ids = HashSet::new();
    ids.insert(id.to_owned());
    if !include_children {
        return ids;
    }
    loop {
        let before = ids.len();
        for chat in &state.chats {
            if chat.parent_chat.as_deref().is_some_and(|parent| ids.contains(parent)) {
                ids.insert(chat.id.clone());
            }
        }
        if ids.len() == before {
            break;
        }
    }
    ids
}

fn has_active_work(state: &State, ids: &HashSet<String>) -> Result<(), &'static str> {
    if state
        .runtime
        .runs
        .iter()
        .any(|run| run.status.is_active() && run.chat_id.as_deref().is_some_and(|chat| ids.contains(chat)))
    {
        return Err("Cancel or finish active turns in this DM before deleting it.");
    }
    if state
        .services
        .iter()
        .any(|service| service.resource.phase.reserves_capacity() && ids.contains(service.resource.owner.chat.as_str()))
    {
        return Err("Stop live services in this DM before deleting it.");
    }
    Ok(())
}

/// Removes `ids` and every chat/run/bot/watch/service/claim/post owned solely by them.
/// Never touches knowledge documents, note folders, knowledge proposals, lenses,
/// personas, packages, or provider settings.
fn remove_chats(state: &mut State, ids: &HashSet<String>, also_finished_orphan_runs: bool) -> DeleteSummary {
    let mut removed_ids: Vec<String> = state
        .chats
        .iter()
        .filter(|chat| ids.contains(&chat.id))
        .map(|chat| chat.id.clone())
        .collect();
    removed_ids.sort();
    let deleted_chats = removed_ids.len();

    state.chats.retain(|chat| !ids.contains(&chat.id));
    // Re-parent surviving children if a parent was deleted with include_children=false.
    for chat in state.chats.iter_mut() {
        if chat.parent_chat.as_deref().is_some_and(|parent| ids.contains(parent)) {
            chat.parent_chat = None;
        }
    }

    let surviving_chats: HashSet<String> = state.chats.iter().map(|c| c.id.clone()).collect();
    let before_runs = state.runtime.runs.len();
    let mut deleted_archived_runs = 0usize;
    let kept_runs: Vec<_> = std::mem::take(&mut state.runtime.runs)
        .into_runs()
        .filter(|run| {
            let keep = match run.chat_id.as_deref() {
                Some(chat) if ids.contains(chat) => false,
                Some(chat)
                    if also_finished_orphan_runs && run.status.is_finished() && !surviving_chats.contains(chat) =>
                {
                    false
                }
                None if also_finished_orphan_runs && run.status.is_finished() => false,
                _ => true,
            };
            if !keep && run.archived() {
                deleted_archived_runs += 1;
            }
            keep
        })
        .collect();
    let deleted_runs = before_runs.saturating_sub(kept_runs.len());
    state.runtime.runs = kept_runs.into_iter().collect();

    crate::bots::stop_all(state, &removed_ids);

    state.watches.retain(|w| !ids.contains(&w.chat));
    state.services.retain(|s| !ids.contains(s.resource.owner.chat.as_str()));
    state.scores.retain(|p| !ids.contains(&p.chat));
    state.previews.retain(|p| !ids.contains(&p.chat));
    state.ports.retain(|p| !ids.contains(&p.chat));
    state.web_grants.retain(|g| !ids.contains(g.chat()));
    state.agent_messages.retain(|m| !ids.contains(&m.chat));
    // Never remove entries from the middle of append-only `collective.posts`:
    // surviving room watchers and bot cursors index into `posts` by position.
    state.collective.room_watches.retain(|w| !ids.contains(&w.chat));
    state.collective.claims.retain(|c| !ids.contains(&c.owner));

    // Also drop compaction chat opt-ins/opt-outs for deleted chats.
    state.runtime.compaction.settings.chats.retain(|c| !ids.contains(c));
    state.runtime.compaction.settings.opted_out.retain(|c| !ids.contains(c));

    DeleteSummary {
        deleted_chats,
        deleted_runs,
        deleted_archived_runs,
        chat_ids: removed_ids,
    }
}

/// Pure state transition for `control.chat.delete` and `POST /dm/{id}/delete`.
pub(crate) fn delete_chat(state: &mut State, id: &str, include_children: bool) -> Result<DeleteSummary, &'static str> {
    if !crate::chat::valid_id(id) || !state.chats.iter().any(|c| c.id == id) {
        return Err("Chat not found.");
    }
    let targets = family(state, id, include_children);
    has_active_work(state, &targets)?;
    Ok(remove_chats(state, &targets, false))
}

/// Default pruning removes one-shot chats. Explicit chat deletion removes
/// whole idle teams. Both paths preserve live work and undelivered results.
pub(crate) fn prune_chats(state: &mut State, delete_teams: bool) -> DeleteSummary {
    if !delete_teams && !state.chats.iter().any(|chat| chat.is_ephemeral()) {
        return DeleteSummary::default();
    }
    let mut protected: HashSet<String> = HashSet::new();
    let parents: std::collections::HashMap<&str, Option<&str>> = state
        .chats
        .iter()
        .map(|chat| (chat.id.as_str(), chat.parent_chat.as_deref()))
        .collect();
    let protect_ancestors = |id: &str, protected: &mut HashSet<String>| {
        let mut cur = Some(id);
        for _ in 0..64 {
            let Some(chat) = cur else {
                break;
            };
            if !protected.insert(chat.to_owned()) {
                break;
            }
            cur = parents.get(chat).copied().flatten();
        }
    };
    for chat in state.chats.iter() {
        if (!delete_teams && !chat.is_ephemeral())
            || crate::bots::defined(state, &chat.id)
            || chat.scheduled_task.is_some()
            || chat.project.as_ref().is_some_and(|p| p.pending)
        {
            protect_ancestors(&chat.id, &mut protected);
        }
    }
    for run in state.runtime.runs.iter() {
        let needs_recovery = !delete_teams
            && run.attempts.iter().any(|attempt| {
                attempt.workspace_id.is_some()
                    && !attempt_workspace_safely_stored(attempt, &run.status, run.turn_access.is_some())
            });
        if (run.status.is_active() || needs_recovery)
            && let Some(chat) = run.chat_id.as_deref()
        {
            protect_ancestors(chat, &mut protected);
        }
        for batch in &run.spawns {
            if run.status.is_active() || batch.retains_results(state) {
                if let Some(chat) = run.chat_id.as_deref() {
                    protect_ancestors(chat, &mut protected);
                }
                for id in &batch.children {
                    if let Some(chat) = state.runtime.runs.get(id).and_then(|child| child.chat_id.as_deref()) {
                        protect_ancestors(chat, &mut protected);
                    }
                }
            }
        }
    }
    for service in state.services.iter() {
        if service.resource.phase.reserves_capacity() {
            protect_ancestors(service.resource.owner.chat.as_str(), &mut protected);
        }
    }
    for watch in state.watches.iter() {
        if watch.active() {
            protect_ancestors(&watch.chat, &mut protected);
        }
    }
    for preview in state.previews.iter() {
        if preview.status.is_retained() {
            protect_ancestors(&preview.chat, &mut protected);
        }
    }
    for record in state.programs.records.values() {
        for turn in record.active_turns.values() {
            protect_ancestors(&turn.chat_id, &mut protected);
        }
    }
    let lineage = crate::chat::Lineage::of(&state.chats);
    let removable: HashSet<String> = state
        .chats
        .iter()
        .filter(|chat| {
            if delete_teams {
                !protected.contains(lineage.team_root(&chat.id))
            } else {
                chat.is_ephemeral() && !protected.contains(&chat.id)
            }
        })
        .map(|chat| chat.id.clone())
        .collect();
    if !delete_teams && removable.is_empty() {
        return DeleteSummary::default();
    }
    if !delete_teams {
        let runtime = &mut *state.runtime;
        for run in runtime.runs.iter() {
            if let Some(chat) = run.chat_id.as_deref()
                && removable.contains(chat)
                && !run.attempts.is_empty()
            {
                runtime.retired_usage.record(run, chat);
            }
        }
    }
    let summary = remove_chats(state, &removable, delete_teams);
    crate::rooms::prune_stale_watches(state);
    summary
}

/// Recursively sums file sizes without following symlinks (best-effort for reporting).
fn dir_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            total = total.saturating_add(dir_bytes(&entry.path()));
        }
    }
    total
}

fn remove_entry(path: &Path, dry_run: bool) -> Option<u64> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return None;
    };
    if meta.file_type().is_symlink() {
        return None;
    }
    let bytes = dir_bytes(path);
    if !dry_run {
        if meta.is_dir() {
            fs::remove_dir_all(path).ok()?;
        } else {
            fs::remove_file(path).ok()?;
        }
    }
    Some(bytes)
}

/// Removes an abandoned `.pending-*` entry only after verifying under `LIVE_STAGING`
/// that no live writer owns it. Every writer inserts its key into `LIVE_STAGING`
/// *before* creating the directory and removes it *after* renaming or deleting it,
/// so an entry already observed on disk whose key is absent under the lock cannot
/// belong to any live writer. Detaching via same-directory rename under the lock
/// ensures a concurrent retry on the same path can never race `remove_dir_all`.
fn remove_pending_if_abandoned(name: &str, path: &Path, active: &HashSet<String>, dry_run: bool) -> Option<u64> {
    let rest = name.strip_prefix(".pending-")?;
    if active.contains(rest) {
        return None;
    }
    let key = staging_key(path);
    let detached = {
        let live = LIVE_STAGING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if live.contains(&key) {
            return None;
        }
        if dry_run {
            drop(live);
            return remove_entry(path, true);
        }
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        let parent = path.parent()?;
        let detaching = parent.join(format!(".pruning-{rest}-{}", crate::ids::stamp()));
        fs::rename(path, &detaching).ok()?;
        detaching
    };
    remove_entry(&detached, false)
}

fn prune_dir(directory: &Path, active: &HashSet<String>, keep: impl Fn(&str) -> bool, dry_run: bool) -> (usize, u64) {
    let Ok(entries) = fs::read_dir(directory) else {
        return (0, 0);
    };
    let mut removed = 0usize;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        let reclaimed = if name.starts_with(".pending-") {
            remove_pending_if_abandoned(name, &path, active, dry_run)
        } else if keep(name) {
            None
        } else {
            remove_entry(&path, dry_run)
        };
        if let Some(reclaimed) = reclaimed {
            bytes = bytes.saturating_add(reclaimed);
            removed += 1;
        }
    }
    (removed, bytes)
}

/// Prunes unreferenced files under the managed run/chat subdirectories of
/// `state_dir`. Never touches state files, shared journals (`contexts.jsonl`,
/// `summaries/`), credentials, knowledge, or images.
#[cfg(test)]
pub(crate) fn prune_disk_in(state_dir: &Path, state: &State, dry_run: bool) -> PruneReport {
    let refs = Referenced::of(state);
    prune_disk_refs_in(state_dir, &refs, dry_run)
}

pub(crate) fn prune_disk_refs_in(state_dir: &Path, refs: &Referenced, dry_run: bool) -> PruneReport {
    let mut report = PruneReport {
        dry_run,
        ..Default::default()
    };

    let (count, bytes) = prune_dir(
        &state_dir.join("runs"),
        &refs.active_workspaces,
        |name| refs.workspaces.contains(name),
        dry_run,
    );
    report.run_dirs_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    let (count, bytes) = prune_dir(
        &state_dir.join("artifacts"),
        &refs.active_workspaces,
        |name| refs.artifacts.contains(name) || refs.workspaces.contains(name),
        dry_run,
    );
    report.artifacts_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    let (count, bytes) = prune_dir(
        &state_dir.join("projects/checkpoints"),
        &refs.active_workspaces,
        |name| refs.checkpoints.contains(name) || refs.workspaces.contains(name),
        dry_run,
    );
    report.checkpoints_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    let (count, bytes) = prune_dir(
        &state_dir.join("projects/grants"),
        &refs.active_workspaces,
        |name| refs.grants.contains(name),
        dry_run,
    );
    report.grants_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    let (count, bytes) = prune_dir(
        &state_dir.join("recovery"),
        &refs.active_workspaces,
        |name| refs.recovery.contains(name) || refs.workspaces.contains(name),
        dry_run,
    );
    report.recovery_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    let (count, bytes) = prune_dir(
        &state_dir.join("watches"),
        &refs.active_workspaces,
        |name| refs.watches.contains(name),
        dry_run,
    );
    report.watches_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    // Per-chat history files (`history/<chat_id>.*`), keeping `history/runs`
    // (managed by archive) and shared `history/_runs.jsonl`.
    let (count, bytes) = prune_dir(
        &state_dir.join("history"),
        &refs.active_workspaces,
        |name| {
            let stem = name.split('.').next().unwrap_or(name);
            name == "runs" || stem == "_runs" || refs.chats.contains(stem)
        },
        dry_run,
    );
    report.history_removed = count;
    report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(bytes);

    // Shared `context-traces/contexts.jsonl` and content-addressed `summaries/`
    // are intentionally preserved so live journals and compaction caches never break.
    report
}

pub(crate) fn prune_disk_refs(refs: &Referenced, dry_run: bool) -> io::Result<PruneReport> {
    let dir = crate::config::state_directory().map_err(io::Error::other)?;
    let mut report = prune_disk_refs_in(&dir, refs, dry_run);
    if !cfg!(test) {
        (report.service_volumes_removed, report.service_volume_errors) =
            crate::services::prune_unused_workspaces(&refs.service_chats, dry_run);
    }
    Ok(report)
}

pub(crate) fn prune_disk(state: &State, dry_run: bool) -> io::Result<PruneReport> {
    let refs = Referenced::of(state);
    prune_disk_refs(&refs, dry_run)
}

/// Operator MCP tool `control.chat.delete` (state-only fallback for in-process callers;
/// HTTP `/mcp` routes through `delete_store` to prune disk outside the lock).
pub(crate) fn delete_tool(
    state: &mut State,
    arguments: &Value,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<Value, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        id: String,
        #[serde(default = "default_true")]
        include_children: bool,
    }
    fn default_true() -> bool {
        true
    }
    let input: Input =
        serde_json::from_value(arguments.clone()).map_err(|_| "Expected chat id and optional include_children.")?;
    let snapshot = state.clone();
    let summary = delete_chat(state, &input.id, input.include_children)?;
    if save(state).is_err() {
        *state = snapshot;
        return Err("Could not save chat deletion to disk.");
    }
    Ok(json!({
        "deleted": true,
        "id": input.id,
        "deleted_chats": summary.deleted_chats,
        "deleted_runs": summary.deleted_runs,
        "chat_ids": summary.chat_ids,
        "disk": PruneReport::default(),
    }))
}

/// Operator MCP tool `control.state.prune` (state-only fallback for in-process callers;
/// HTTP `/mcp` routes through `prune_store` to prune disk outside the lock).
pub(crate) fn prune_tool(
    state: &mut State,
    arguments: &Value,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<Value, &'static str> {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        delete_finished_chats: bool,
        #[serde(default)]
        dry_run: bool,
    }
    let input: Input = if arguments.is_null() {
        Input::default()
    } else {
        serde_json::from_value(arguments.clone())
            .map_err(|_| "Expected optional delete_finished_chats and dry_run booleans.")?
    };
    if input.dry_run {
        let mut preview = state.clone();
        let deleted = prune_chats(&mut preview, input.delete_finished_chats);
        let report = PruneReport {
            dry_run: true,
            deleted_chats: deleted.deleted_chats,
            deleted_runs: deleted.deleted_runs,
            ..Default::default()
        };
        return Ok(serde_json::to_value(report).expect("prune report serializes"));
    }
    let snapshot = state.clone();
    let deleted = prune_chats(state, input.delete_finished_chats);
    let pruned_watches = crate::rooms::prune_stale_watches(state);
    if (deleted.deleted_chats > 0 || deleted.deleted_runs > 0 || pruned_watches > 0) && save(state).is_err() {
        *state = snapshot;
        return Err("Could not save pruned state to disk.");
    }
    let report = PruneReport {
        dry_run: input.dry_run,
        deleted_chats: deleted.deleted_chats,
        deleted_runs: deleted.deleted_runs,
        ..Default::default()
    };
    Ok(serde_json::to_value(report).expect("prune report serializes"))
}

/// Store-level operator delete: applies and stages under lock (capturing only
/// lightweight `Referenced` IDs), releases the state lock before waiting for
/// disk durability (`Store::commit`), and reclaims orphaned disk files outside
/// the state lock.
pub(crate) fn delete_store(store: &crate::store::Store, arguments: &Value) -> Result<Value, &'static str> {
    delete_store_with(store, arguments, crate::storage::submit)
}

fn delete_store_with(
    store: &crate::store::Store,
    arguments: &Value,
    submit: impl FnOnce(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> Result<Value, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        id: String,
        #[serde(default = "default_true")]
        include_children: bool,
    }
    fn default_true() -> bool {
        true
    }
    enum Refusal {
        Error(&'static str),
        NeedsArchiveReset,
    }
    let input: Input =
        serde_json::from_value(arguments.clone()).map_err(|_| "Expected chat id and optional include_children.")?;
    let committed = store
        .commit_with(
            |state, _| {
                let snapshot = state.clone();
                let summary = delete_chat(state, &input.id, input.include_children).map_err(Refusal::Error)?;
                if summary.deleted_archived_runs > 0 {
                    *state = snapshot;
                    return Err(Refusal::NeedsArchiveReset);
                }
                Ok(crate::store::Applied {
                    answer: (summary, Referenced::of(state)),
                    effects: crate::application::effects::Effects::none(),
                    undo: move |state: &mut State| *state = snapshot,
                })
            },
            submit,
            || {},
        )
        .map_err(|_| "State unavailable")?;
    let (summary, refs) = match committed {
        crate::store::Commit::Saved(result) => result,
        crate::store::Commit::Refused(Refusal::Error(message), seen) => {
            seen.wait();
            return Err(message);
        }
        crate::store::Commit::Refused(Refusal::NeedsArchiveReset, _) => store
            .write(|state| {
                let snapshot = state.clone();
                let summary = delete_chat(state, &input.id, input.include_children)?;
                let saved = if summary.deleted_archived_runs > 0 {
                    crate::storage::compact_reset_archive(state)
                } else {
                    crate::storage::save(state)
                };
                if saved.is_err() {
                    *state = snapshot;
                    return Err("Could not save chat deletion to disk.");
                }
                Ok((summary, Referenced::of(state)))
            })
            .map_err(|_| "State unavailable")??,
        crate::store::Commit::NotSaved(_) | crate::store::Commit::NotYet(_, _) => {
            return Err("Could not save chat deletion to disk.");
        }
    };
    let disk = if cfg!(test) {
        PruneReport::default()
    } else {
        prune_disk_refs(&refs, false).unwrap_or_default()
    };
    Ok(json!({
        "deleted": true,
        "id": input.id,
        "deleted_chats": summary.deleted_chats,
        "deleted_runs": summary.deleted_runs,
        "chat_ids": summary.chat_ids,
        "disk": disk,
    }))
}

/// Store-level operator prune: optionally deletes finished chats via off-lock
/// `Store::commit`, computes lightweight `Referenced` IDs without pinning a
/// `State` clone across disk I/O, then reclaims orphaned disk files outside
/// the state lock.
pub(crate) fn prune_store(store: &crate::store::Store, arguments: &Value) -> Result<Value, &'static str> {
    prune_store_with(store, arguments, crate::storage::submit)
}

fn prune_store_with(
    store: &crate::store::Store,
    arguments: &Value,
    submit: impl FnOnce(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> Result<Value, &'static str> {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        delete_finished_chats: bool,
        #[serde(default)]
        dry_run: bool,
    }
    enum Refusal {
        Unchanged(Box<Referenced>),
        NeedsArchiveReset,
    }
    let input: Input = if arguments.is_null() {
        Input::default()
    } else {
        serde_json::from_value(arguments.clone())
            .map_err(|_| "Expected optional delete_finished_chats and dry_run booleans.")?
    };
    let (deleted, refs) = if !input.dry_run {
        let committed = store
            .commit_with(
                |state, _| {
                    let snapshot = state.clone();
                    let deleted = prune_chats(state, input.delete_finished_chats);
                    let pruned_watches = crate::rooms::prune_stale_watches(state);
                    if deleted.deleted_chats == 0 && deleted.deleted_runs == 0 && pruned_watches == 0 {
                        *state = snapshot;
                        return Err(Refusal::Unchanged(Box::new(Referenced::of(state))));
                    }
                    if deleted.deleted_archived_runs > 0 {
                        *state = snapshot;
                        return Err(Refusal::NeedsArchiveReset);
                    }
                    Ok(crate::store::Applied {
                        answer: (deleted, Referenced::of(state)),
                        effects: crate::application::effects::Effects::none(),
                        undo: move |state: &mut State| *state = snapshot,
                    })
                },
                submit,
                || {},
            )
            .map_err(|_| "State unavailable")?;
        match committed {
            crate::store::Commit::Saved(result) => result,
            crate::store::Commit::Refused(Refusal::Unchanged(refs), seen) => {
                seen.wait();
                (DeleteSummary::default(), *refs)
            }
            crate::store::Commit::Refused(Refusal::NeedsArchiveReset, _) => store
                .write(|state| {
                    let snapshot = state.clone();
                    let deleted = prune_chats(state, input.delete_finished_chats);
                    crate::rooms::prune_stale_watches(state);
                    let saved = if deleted.deleted_archived_runs > 0 {
                        crate::storage::compact_reset_archive(state)
                    } else {
                        crate::storage::save(state)
                    };
                    if saved.is_err() {
                        *state = snapshot;
                        return Err("Could not save pruned state to disk.");
                    }
                    Ok((deleted, Referenced::of(state)))
                })
                .map_err(|_| "State unavailable")??,
            crate::store::Commit::NotSaved(_) | crate::store::Commit::NotYet(_, _) => {
                return Err("Could not save pruned state to disk.");
            }
        }
    } else {
        let mut preview = store.read(Clone::clone).map_err(|_| "State unavailable")?;
        let deleted = prune_chats(&mut preview, input.delete_finished_chats);
        let refs = Referenced::of(&preview);
        (deleted, refs)
    };
    let mut report = if cfg!(test) {
        PruneReport {
            dry_run: input.dry_run,
            ..Default::default()
        }
    } else {
        prune_disk_refs(&refs, input.dry_run).unwrap_or_default()
    };
    report.deleted_chats = deleted.deleted_chats;
    report.deleted_runs = deleted.deleted_runs;
    Ok(serde_json::to_value(report).expect("prune report serializes"))
}

fn server_unreachable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::UnexpectedEof
    )
}

/// CLI `control prune [--delete-chats] [--dry-run]`: calls the running server
/// when reachable, or locks state offline when Control is stopped.
pub fn cli_prune(args: &[String]) -> io::Result<()> {
    let mut delete_finished = false;
    let mut dry_run = false;
    for arg in args {
        match arg.as_str() {
            "--delete-chats" => delete_finished = true,
            "--dry-run" => dry_run = true,
            "--help" | "-h" => {
                println!(
                    "control prune [--delete-chats] [--dry-run]\nRemoves finished unreferenced one-shot chats and reclaims orphaned runs, artifacts, project checkpoints, recovery snapshots, watches, service volumes, and history files. Use --delete-chats to include idle persistent teams. Preserves knowledge notes/graph, lenses, personas, packages, settings, credentials, and Docker images."
                );
                return Ok(());
            }
            other => return Err(io::Error::other(format!("Unknown prune option: {other}"))),
        }
    }
    let payload = json!({
        "delete_finished_chats": delete_finished,
        "dry_run": dry_run,
    });
    if let Ok(mut hive) = control_client::Hive::connect_configured() {
        match hive.tool("control_state_prune", payload) {
            Ok(value) => {
                println!("{}", serde_json::to_string_pretty(&value).map_err(io::Error::other)?);
                return Ok(());
            }
            Err(error) if !server_unreachable(&error) => return Err(error),
            Err(_) => {}
        }
    }
    // Offline fallback when server is stopped (acquires exclusive state.lock).
    let _lock = crate::storage::lock()?;
    let mut state = crate::storage::load()?;
    // This state was loaded solely for this command. A dry run never saves it.
    let deleted = prune_chats(&mut state, delete_finished);
    if !dry_run {
        let pruned_watches = crate::rooms::prune_stale_watches(&mut state);
        if deleted.deleted_archived_runs > 0 {
            crate::storage::compact_reset_archive(&mut state)?;
        } else if deleted.deleted_chats > 0 || deleted.deleted_runs > 0 || pruned_watches > 0 {
            crate::storage::save(&mut state)?;
        }
    }
    let mut report = prune_disk(&state, dry_run)?;
    report.deleted_chats = deleted.deleted_chats;
    report.deleted_runs = deleted.deleted_runs;
    println!("{}", serde_json::to_string_pretty(&report).map_err(io::Error::other)?);
    Ok(())
}

/// CLI `control chat delete <ID> [--keep-children]`.
pub fn cli_chat(args: &[String]) -> io::Result<()> {
    match args.first().map(String::as_str) {
        Some("delete") => {
            let id = args
                .get(1)
                .ok_or_else(|| io::Error::other("Usage: control chat delete <CHAT_ID> [--keep-children]"))?;
            let include_children = !args[2..].iter().any(|a| a == "--keep-children");
            let payload = json!({"id": id, "include_children": include_children});
            if let Ok(mut hive) = control_client::Hive::connect_configured() {
                match hive.tool("control_chat_delete", payload) {
                    Ok(value) => {
                        println!("{}", serde_json::to_string_pretty(&value).map_err(io::Error::other)?);
                        return Ok(());
                    }
                    Err(error) if !server_unreachable(&error) => return Err(error),
                    Err(_) => {}
                }
            }
            let _lock = crate::storage::lock()?;
            let mut state = crate::storage::load()?;
            let summary = delete_chat(&mut state, id, include_children).map_err(io::Error::other)?;
            if summary.deleted_archived_runs > 0 {
                crate::storage::compact_reset_archive(&mut state)?;
            } else {
                crate::storage::save(&mut state)?;
            }
            let disk = prune_disk(&state, false)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "deleted": true,
                    "id": id,
                    "deleted_chats": summary.deleted_chats,
                    "deleted_runs": summary.deleted_runs,
                    "chat_ids": summary.chat_ids,
                    "disk": disk,
                }))
                .map_err(io::Error::other)?
            );
            Ok(())
        }
        _ => Err(io::Error::other(
            "Usage: control chat delete <CHAT_ID> [--keep-children]",
        )),
    }
}

#[cfg(test)]
mod tests;
