//! Post-turn project checkpoint and preview publication planning.
//! Pure decision logic (`plan_publish`, `git_index_semantically_equal`) is kept
//! separate from filesystem inspection and checkpoint writes.

use std::{
    cmp::Ordering,
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

/// Maximum size of a Git index file read into memory for stat-cache comparison.
const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;
/// Pure cache/acceleration Git index extensions that carry zero semantic index
/// state. Any other extension (such as `link` split-index or `REUC`) triggers
/// a conservative fallback to raw byte comparison.
const CACHE_EXTENSIONS: &[[u8; 4]] = &[*b"TREE", *b"UNTR", *b"FSMN", *b"IEOT", *b"EOIE"];

/// Classification of `/workspace/outputs` observed before publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputsKind {
    /// `/workspace/outputs` does not exist.
    Absent,
    /// `/workspace/outputs` is a regular directory.
    Directory,
    /// `/workspace/outputs` exists as a regular file or special entry.
    NonDirectory,
    /// `/workspace/outputs` is a symlink (skipped by the checkpoint copier).
    Unsafe,
}

/// Pure facts gathered from an attempt and its workspace before deciding
/// whether to save a checkpoint and/or publish a preview artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PublishInput {
    /// True when every approved project mount is read-only.
    pub read_only: bool,
    /// True when any writable file, git metadata, or `/workspace/outputs`
    /// entry differs from the immutable baseline tree.
    pub workspace_changed: bool,
    /// Classification of `/workspace/outputs`.
    pub outputs: OutputsKind,
}

/// Pure preview decision after a checkpoint is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewPlan {
    /// No `/workspace/outputs` directory exists; never scan the whole project.
    Skip,
    /// Publish only `/workspace/outputs` from the checkpoint.
    Outputs,
    /// Reject an invalid `/workspace/outputs` entry without falling back to the
    /// whole project tree.
    Reject(&'static str),
}

/// Pure post-turn project publication decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublishPlan {
    /// No-op turn or read-only mount: skip checkpointing and preview cleanly.
    Skip,
    /// Save a new checkpoint, then execute `preview`.
    Checkpoint { preview: PreviewPlan },
}

/// Pure decision function mapping observed workspace facts to a publication plan.
pub(crate) fn plan_publish(input: PublishInput) -> PublishPlan {
    if input.read_only {
        return PublishPlan::Skip;
    }
    let preview = match input.outputs {
        OutputsKind::Absent => PreviewPlan::Skip,
        OutputsKind::Directory => PreviewPlan::Outputs,
        OutputsKind::NonDirectory => PreviewPlan::Reject("/workspace/outputs must be a directory"),
        OutputsKind::Unsafe => PreviewPlan::Reject("/workspace/outputs was not captured as a directory"),
    };
    if !input.workspace_changed && !matches!(preview, PreviewPlan::Reject(_)) {
        return PublishPlan::Skip;
    }
    PublishPlan::Checkpoint { preview }
}

/// Records a skipped project publication on `attempt`: reuses the existing
/// parent checkpoint (if any) and leaves `artifact` unset.
pub(crate) fn skip_publish(attempt: &mut crate::usage::Attempt) {
    attempt.project_checkpoint = attempt.project_parent.clone();
    attempt.artifact = None;
}

/// Inspect `workspace` against `attempt`'s immutable baseline under `root` and
/// return the pure [`PublishPlan`].
pub(crate) fn inspect_in(root: &Path, attempt: &crate::usage::Attempt, workspace: &Path) -> io::Result<PublishPlan> {
    if attempt.project_read_only {
        return Ok(plan_publish(PublishInput {
            read_only: true,
            workspace_changed: false,
            outputs: OutputsKind::Absent,
        }));
    }
    let outputs = classify_outputs(workspace)?;
    let baseline = super::source_dir_in(root, attempt)?;
    let workspace_changed = workspace_changed(&baseline, workspace, &attempt.project_read_only_mounts)?;
    Ok(plan_publish(PublishInput {
        read_only: false,
        workspace_changed,
        outputs,
    }))
}

/// Apply a non-skip [`PublishPlan`], persisting the checkpoint and optionally
/// publishing `/workspace/outputs` via `preview`.
pub(crate) fn apply_in(
    root: &Path,
    attempt: &mut crate::usage::Attempt,
    workspace: &Path,
    id: &str,
    plan: PublishPlan,
    preview: impl FnOnce(&Path, &Path) -> io::Result<String>,
) -> io::Result<Option<String>> {
    let preview_plan = match plan {
        PublishPlan::Skip => {
            skip_publish(attempt);
            return Ok(None);
        }
        PublishPlan::Checkpoint { preview } => preview,
    };
    if !crate::chat::valid_id(id) {
        return Err(io::Error::other("Invalid project checkpoint ID"));
    }
    let directory = root.join("checkpoints");
    fs::create_dir_all(&directory)?;
    let staging = directory.join(format!(".pending-{id}"));
    let checkpoint = directory.join(id);
    if checkpoint.exists() {
        return Err(io::Error::other("Project checkpoint already exists"));
    }
    let mut guard = crate::cleanup::StagingGuard::track(staging.clone())?;
    if attempt.project_read_only_mounts.is_empty() {
        super::copy_tree(workspace, &staging, true)?;
    } else {
        super::copy_tree_excluding(workspace, &staging, true, &attempt.project_read_only_mounts)?;
        let baseline = super::source_dir_in(root, attempt)?;
        for mount in &attempt.project_read_only_mounts {
            if !super::valid_name(mount) {
                return Err(io::Error::other("Invalid read-only mount name"));
            }
            let base_mount = baseline.join(mount);
            match fs::symlink_metadata(&base_mount) {
                Ok(meta) if meta.is_dir() => {
                    super::copy_tree(&base_mount, &staging.join(mount), true)?;
                }
                Ok(_) => return Err(io::Error::other("Read-only baseline mount must be a directory")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        fs::File::open(&staging)?.sync_all()?;
    }
    fs::rename(&staging, &checkpoint)?;
    guard.disarm();
    fs::File::open(&directory)?.sync_all()?;
    attempt.project_checkpoint = Some(id.into());
    let publication = match preview_plan {
        PreviewPlan::Skip => {
            attempt.artifact = None;
            return Ok(None);
        }
        PreviewPlan::Reject(message) => Err(io::Error::other(message)),
        PreviewPlan::Outputs => {
            let selected = checkpoint.join("outputs");
            match fs::symlink_metadata(&selected) {
                Ok(meta) if meta.is_dir() => preview(&checkpoint, &selected),
                Ok(_) => Err(io::Error::other("/workspace/outputs must be a directory")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    Err(io::Error::other("/workspace/outputs was not captured as a directory"))
                }
                Err(error) => Err(error),
            }
        }
    };
    match publication {
        Ok(artifact) => {
            attempt.artifact = Some(artifact);
            Ok(None)
        }
        Err(error) => {
            attempt.artifact = None;
            let reason = error
                .to_string()
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>();
            Ok(Some(format!(
                "Project checkpoint saved. Preview publication failed. {reason}. Put only the files to share in /workspace/outputs, then send a follow-up to publish them."
            )))
        }
    }
}

fn classify_outputs(workspace: &Path) -> io::Result<OutputsKind> {
    match fs::symlink_metadata(workspace.join("outputs")) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(OutputsKind::Unsafe),
        Ok(meta) if meta.is_dir() => Ok(OutputsKind::Directory),
        Ok(_) => Ok(OutputsKind::NonDirectory),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(OutputsKind::Absent),
        Err(error) => Err(error),
    }
}

/// Returns true when `workspace` differs from `baseline` in any file or
/// directory that `copy_tree(..., true)` would capture, ignoring top-level
/// `ignore_mounts` and Git index stat-cache-only refreshes.
///
/// If `baseline` does not exist on disk, conservatively returns `Ok(true)` so
/// callers without a seeded baseline still checkpoint cleanly.
fn workspace_changed(baseline: &Path, workspace: &Path, ignore_mounts: &[String]) -> io::Result<bool> {
    let base = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(baseline)
    {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let work = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(workspace)?;
    trees_differ(&base, &work, 0, false, ignore_mounts)
}

fn filtered_names(directory: &fs::File, git_metadata: bool, ignore_top_level: &[String]) -> io::Result<Vec<OsString>> {
    let mut names = crate::artifacts::directory_names(directory, None)?;
    names.retain(|name| {
        if name == "." || name == ".." {
            return false;
        }
        let Some(label) = name.to_str() else {
            // Keep non-UTF-8 entries so `copy_tree` rejects them consistently.
            return true;
        };
        if !git_metadata && super::skip(label, true) {
            return false;
        }
        if !ignore_top_level.is_empty() && ignore_top_level.iter().any(|ignored| ignored == label) {
            return false;
        }
        true
    });
    names.sort();
    Ok(names)
}

/// Returns true when `name` exists in `directory` as a non-symlink entry.
fn is_real_entry(directory: &fs::File, name: &std::ffi::OsStr) -> io::Result<bool> {
    match crate::artifacts::diff_open_child(directory, name) {
        Ok(_) => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => Ok(false),
        Err(error) => Err(error),
    }
}

/// FD-bounded recursive tree comparison using descriptor-relative `openat`
/// (`O_NOFOLLOW`). Peak open file descriptors stay `O(depth)`.
fn trees_differ(
    base: &fs::File,
    work: &fs::File,
    depth: usize,
    git_metadata: bool,
    ignore_top_level: &[String],
) -> io::Result<bool> {
    if depth > 64 {
        return Ok(true);
    }
    let base_names = filtered_names(base, git_metadata, ignore_top_level)?;
    let work_names = filtered_names(work, git_metadata, ignore_top_level)?;
    let mut subdirs: Vec<(OsString, bool)> = Vec::new();
    let (mut bi, mut wi) = (0, 0);
    while bi < base_names.len() || wi < work_names.len() {
        let ordering = match (base_names.get(bi), work_names.get(wi)) {
            (Some(b), Some(w)) => b.cmp(w),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match ordering {
            Ordering::Less => {
                let name = &base_names[bi];
                bi += 1;
                if is_real_entry(base, name)? {
                    return Ok(true);
                }
            }
            Ordering::Greater => {
                let name = &work_names[wi];
                wi += 1;
                if is_real_entry(work, name)? {
                    return Ok(true);
                }
            }
            Ordering::Equal => {
                let name = &base_names[bi];
                bi += 1;
                wi += 1;
                let base_child = crate::artifacts::diff_open_child(base, name);
                let work_child = crate::artifacts::diff_open_child(work, name);
                match (base_child, work_child) {
                    (Err(be), Err(we))
                        if be.raw_os_error() == Some(libc::ELOOP) && we.raw_os_error() == Some(libc::ELOOP) =>
                    {
                        continue;
                    }
                    (Err(be), Ok(_)) if be.raw_os_error() == Some(libc::ELOOP) => return Ok(true),
                    (Ok(_), Err(we)) if we.raw_os_error() == Some(libc::ELOOP) => return Ok(true),
                    (Err(error), _) | (_, Err(error)) => return Err(error),
                    (Ok(bf), Ok(wf)) => {
                        let bm = bf.metadata()?;
                        let wm = wf.metadata()?;
                        if bm.is_dir() && wm.is_dir() {
                            drop(bf);
                            drop(wf);
                            let child_git = git_metadata
                                || name
                                    .to_str()
                                    .is_some_and(|label| matches!(label, ".git" | ".control-git"));
                            subdirs.push((name.clone(), child_git));
                        } else if bm.is_file() && wm.is_file() {
                            let is_git_index = git_metadata && name == "index";
                            if files_differ(bf, &bm, wf, &wm, is_git_index)? {
                                return Ok(true);
                            }
                        } else {
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }
    for (name, child_git) in subdirs {
        let bf = crate::artifacts::diff_open_child(base, &name)?;
        let wf = crate::artifacts::diff_open_child(work, &name)?;
        if !bf.metadata()?.is_dir() || !wf.metadata()?.is_dir() {
            return Ok(true);
        }
        if trees_differ(&bf, &wf, depth + 1, child_git, &[])? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn files_differ(
    mut bf: fs::File,
    bm: &fs::Metadata,
    mut wf: fs::File,
    wm: &fs::Metadata,
    is_git_index: bool,
) -> io::Result<bool> {
    if (bm.permissions().mode() & 0o111) != (wm.permissions().mode() & 0o111) {
        return Ok(true);
    }
    if is_git_index {
        if bm.len() > MAX_INDEX_BYTES || wm.len() > MAX_INDEX_BYTES {
            return Ok(bm.len() != wm.len() || stream_differs(&mut bf, &mut wf)?);
        }
        let mut base_bytes = Vec::with_capacity(bm.len() as usize);
        let mut work_bytes = Vec::with_capacity(wm.len() as usize);
        bf.take(MAX_INDEX_BYTES + 1).read_to_end(&mut base_bytes)?;
        wf.take(MAX_INDEX_BYTES + 1).read_to_end(&mut work_bytes)?;
        if base_bytes == work_bytes {
            return Ok(false);
        }
        return Ok(!matches!(
            git_index_semantically_equal(&base_bytes, &work_bytes),
            Some(true)
        ));
    }
    if bm.len() != wm.len() {
        return Ok(true);
    }
    if bm.len() == 0 {
        return Ok(false);
    }
    stream_differs(&mut bf, &mut wf)
}

fn stream_differs(bf: &mut fs::File, wf: &mut fs::File) -> io::Result<bool> {
    let mut bbuf = [0u8; 16 * 1024];
    let mut wbuf = [0u8; 16 * 1024];
    loop {
        let bn = read_full_or_eof(bf, &mut bbuf)?;
        let wn = read_full_or_eof(wf, &mut wbuf)?;
        if bn != wn || bbuf[..bn] != wbuf[..wn] {
            return Ok(true);
        }
        if bn == 0 {
            return Ok(false);
        }
    }
}

fn read_full_or_eof(file: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

#[derive(PartialEq, Eq)]
struct IndexEntry<'a> {
    mode: u32,
    oid: &'a [u8],
    flags: u16,
    ext_flags: u16,
    path: &'a [u8],
}

/// Pure semantic comparison of two Git index files (v2/v3, SHA-1).
/// Ignores per-inode stat cache fields (`ctime`, `mtime`, `dev`, `ino`, `uid`,
/// `gid`, `file_size`) and trailing cache extensions (such as `TREE`) that
/// read-only commands like `git status` refresh after an APFS/CoW clone.
/// Returns `None` if either buffer is not a valid v2/v3 SHA-1 Git index so
/// callers conservatively fall back to treating raw differences as changed.
pub(crate) fn git_index_semantically_equal(a: &[u8], b: &[u8]) -> Option<bool> {
    let entries_a = parse_git_index(a)?;
    let entries_b = parse_git_index(b)?;
    Some(entries_a == entries_b)
}

fn parse_git_index(bytes: &[u8]) -> Option<Vec<IndexEntry<'_>>> {
    if bytes.len() < 12 + 20 || &bytes[0..4] != b"DIRC" {
        return None;
    }
    let version = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
    if !matches!(version, 2 | 3) {
        return None;
    }
    let count = u32::from_be_bytes(bytes[8..12].try_into().ok()?) as usize;
    if count > 1_000_000 {
        return None;
    }
    let mut entries = Vec::with_capacity(count.min(1024));
    let mut pos = 12usize;
    let body_end = bytes.len() - 20;
    for _ in 0..count {
        let start = pos;
        let fixed = bytes.get(start..start.checked_add(62)?)?;
        let mode = u32::from_be_bytes(fixed[24..28].try_into().ok()?);
        let oid = &fixed[40..60];
        let raw_flags = u16::from_be_bytes(fixed[60..62].try_into().ok()?);
        let extended = (raw_flags & 0x4000) != 0;
        let (ext_flags, path_start) = if extended {
            if version != 3 {
                return None;
            }
            let ext = bytes.get(start + 62..start + 64)?;
            (u16::from_be_bytes(ext.try_into().ok()?), start + 64)
        } else {
            (0u16, start + 62)
        };
        let rest = bytes.get(path_start..body_end)?;
        let nul = rest.iter().position(|&b| b == 0)?;
        let path = &rest[..nul];
        let unpadded = (path_start - start) + nul;
        let padded = (unpadded + 8) & !7;
        pos = start.checked_add(padded)?;
        if pos > body_end {
            return None;
        }
        entries.push(IndexEntry {
            mode,
            oid,
            flags: raw_flags & !0x4000,
            ext_flags,
            path,
        });
    }
    // Whitelist ONLY pure cache/acceleration extension blocks; semantic
    // extensions (`link`, `REUC`, etc.) and SHA-256/corrupt indexes return
    // `None` so callers conservatively fall back to exact byte comparison.
    while pos < body_end {
        let header = bytes.get(pos..pos.checked_add(8)?)?;
        let signature: [u8; 4] = header[..4].try_into().ok()?;
        if !CACHE_EXTENSIONS.contains(&signature) {
            return None;
        }
        let ext_len = u32::from_be_bytes(header[4..8].try_into().ok()?) as usize;
        pos = pos.checked_add(8)?.checked_add(ext_len)?;
        if pos > body_end {
            return None;
        }
    }
    (pos == body_end).then_some(entries)
}

#[cfg(test)]
mod tests;
