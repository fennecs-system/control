//! Client-side repo/directory bundle loader and exporter for `control-factory/v1`.
//!
//! Resolves `factory.json` (or `control-factory.json`) inside a directory along
//! with relative `code_file` lambda sources and optional `policy_file` into the
//! canonical JSON blueprint sent to `control_factory_apply` /
//! `control_factory_destroy`. The server never reads host filesystem paths from
//! blueprints.

use serde_json::{Map, Value, json};
use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_POLICY_FILE_BYTES: u64 = 128 * 1024;
const MANIFEST_NAMES: [&str; 2] = ["factory.json", "control-factory.json"];

/// Load a `control-factory/v1` blueprint from either a manifest file or a
/// directory containing `factory.json` / `control-factory.json`, inlining any
/// relative `code_file` and `policy_file` references safely without following
/// symlinks or escaping the bundle root.
pub(crate) fn load_blueprint_from_path(path: &Path) -> io::Result<Value> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other("Refusing to load factory blueprint from a symlink."));
    }
    let (root, manifest) = if meta.is_dir() {
        let found = MANIFEST_NAMES
            .iter()
            .map(|name| path.join(name))
            .find(|candidate| candidate.exists())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "No factory.json or control-factory.json found in directory '{}'.",
                        path.display()
                    ),
                )
            })?;
        (path.to_path_buf(), found)
    } else if meta.is_file() {
        let root = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (root, path.to_path_buf())
    } else {
        return Err(io::Error::other(
            "Factory path must be a regular JSON file or a directory.",
        ));
    };

    let raw = control_config::read_regular(&manifest, MAX_MANIFEST_BYTES, false).map_err(|err| {
        io::Error::other(format!(
            "Could not read factory manifest '{}': {err}",
            manifest.display()
        ))
    })?;
    let text = String::from_utf8(raw).map_err(|_| io::Error::other("Factory manifest must be valid UTF-8."))?;
    let mut value: Value =
        serde_json::from_str(&text).map_err(|err| io::Error::other(format!("Invalid blueprint JSON: {err}")))?;
    let Some(obj) = value.as_object_mut() else {
        return Err(io::Error::other("Factory blueprint must be a JSON object."));
    };
    resolve_bundle_files(&root, obj)?;
    Ok(value)
}

fn resolve_bundle_files(root: &Path, blueprint: &mut Map<String, Value>) -> io::Result<()> {
    if let Some(policy_file) = blueprint.remove("policy_file") {
        if blueprint.contains_key("policy") {
            return Err(io::Error::other(
                "Factory blueprint must specify either policy or policy_file, not both.",
            ));
        }
        let rel = policy_file
            .as_str()
            .ok_or_else(|| io::Error::other("policy_file must be a relative path string."))?;
        let bytes = crate::artifacts::safe_read(root, rel, MAX_POLICY_FILE_BYTES)
            .map_err(|err| io::Error::other(format!("Could not read policy_file '{rel}': {err}")))?;
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::other(format!("Invalid JSON in policy_file '{rel}': {err}")))?;
        blueprint.insert("policy".into(), parsed);
    }

    if let Some(lambdas) = blueprint.get_mut("lambdas").and_then(Value::as_array_mut) {
        for (idx, item) in lambdas.iter_mut().enumerate() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let Some(code_file) = obj.remove("code_file") else {
                continue;
            };
            if obj.contains_key("code") {
                let label = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("#{idx}"));
                return Err(io::Error::other(format!(
                    "Lambda '{label}' must specify either code or code_file, not both."
                )));
            }
            let rel = code_file
                .as_str()
                .ok_or_else(|| io::Error::other("Lambda code_file must be a relative path string."))?;
            let bytes = crate::artifacts::safe_read(root, rel, crate::lambdas::MAX_CODE_BYTES as u64)
                .map_err(|err| io::Error::other(format!("Could not read lambda code_file '{rel}': {err}")))?;
            let code = String::from_utf8(bytes)
                .map_err(|_| io::Error::other(format!("Lambda code_file '{rel}' must be valid UTF-8.")))?;
            obj.insert("code".into(), Value::String(code));
        }
    }
    Ok(())
}

/// Write an exported canonical `control-factory/v1` blueprint as a repo-ready
/// directory bundle (`factory.json`, `lambdas/<name>.<ext>`, optional `policy.json`).
///
/// Traverses every path component via `openat`/`mkdirat` with `O_NOFOLLOW` so
/// neither ancestor symlinks nor leaf symlinks can redirect writes outside the
/// destination directory.
pub(crate) fn write_bundle_to_dir(dir: &Path, blueprint: &Value) -> io::Result<Vec<String>> {
    let mut bundle = blueprint
        .as_object()
        .cloned()
        .ok_or_else(|| io::Error::other("Exported blueprint must be a JSON object."))?;

    let root_fd = open_or_create_dir_nofollow(dir)?;
    let mut written = Vec::new();

    if let Some(policy) = bundle.remove("policy")
        && !policy.is_null()
    {
        let mut policy_text = serde_json::to_string_pretty(&policy)
            .map_err(|err| io::Error::other(format!("Could not encode policy.json: {err}")))?;
        policy_text.push('\n');
        write_regular_file_at(&root_fd, "policy.json", policy_text.as_bytes())?;
        bundle.insert("policy_file".into(), json!("policy.json"));
        written.push("policy.json".into());
    }

    if let Some(lambdas) = bundle.get_mut("lambdas").and_then(Value::as_array_mut)
        && !lambdas.is_empty()
    {
        let lambdas_fd = open_or_create_child_dir_nofollow(&root_fd, OsStr::new("lambdas"))?;
        for item in lambdas.iter_mut() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::other("Exported lambda is missing a name."))?
                .to_owned();
            if !crate::hooks::valid_name(&name) {
                return Err(io::Error::other(format!("Invalid exported lambda name '{name}'.")));
            }
            let runtime = obj.get("runtime").and_then(Value::as_str).unwrap_or("sh");
            let ext = runtime_extension(runtime);
            let Some(code) = obj.remove("code").and_then(|v| v.as_str().map(str::to_owned)) else {
                continue;
            };
            let filename = format!("{name}.{ext}");
            write_regular_file_at(&lambdas_fd, &filename, code.as_bytes())?;
            let rel = format!("lambdas/{filename}");
            obj.insert("code_file".into(), Value::String(rel.clone()));
            written.push(rel);
        }
    }

    let mut manifest_text = serde_json::to_string_pretty(&Value::Object(bundle))
        .map_err(|err| io::Error::other(format!("Could not encode factory.json: {err}")))?;
    manifest_text.push('\n');
    write_regular_file_at(&root_fd, "factory.json", manifest_text.as_bytes())?;
    written.push("factory.json".into());
    written.sort();
    Ok(written)
}

/// Write a single JSON blueprint file safely via descriptor-relative `openat`
/// without following ancestor or leaf symlinks.
pub(crate) fn write_manifest_file(path: &Path, blueprint: &Value) -> io::Result<()> {
    let filename = path
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .ok_or_else(|| io::Error::other("Output path must name a regular file."))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_fd = open_or_create_dir_nofollow(parent)?;
    let mut text = serde_json::to_string_pretty(blueprint)
        .map_err(|err| io::Error::other(format!("Could not encode blueprint JSON: {err}")))?;
    text.push('\n');
    write_regular_file_at(&parent_fd, filename, text.as_bytes())
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::other("Path component contains NUL byte."))
}

fn open_dir_fd_at(parent: &OwnedFd, name: &OsStr, follow: bool) -> io::Result<OwnedFd> {
    let c = c_name(name)?;
    let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if !follow {
        flags |= libc::O_NOFOLLOW;
    }
    // SAFETY: `parent` is a valid directory descriptor and `c` is a NUL-terminated path component.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), c.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_or_create_child_dir_nofollow(parent: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
    match open_dir_fd_at(parent, name, false) {
        Ok(fd) => Ok(fd),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let c = c_name(name)?;
            // SAFETY: `parent` is a valid directory descriptor and `c` is a NUL-terminated component.
            let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), c.as_ptr(), 0o755) };
            if rc < 0 {
                let mk_err = io::Error::last_os_error();
                if mk_err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(mk_err);
                }
            }
            open_dir_fd_at(parent, name, false)
        }
        Err(err) => Err(err),
    }
}

/// Walk every component of `dir` using descriptor-relative `openat` + `mkdirat`
/// with `O_NOFOLLOW`, rejecting symlinks at any ancestor or leaf component.
fn open_or_create_dir_nofollow(dir: &Path) -> io::Result<OwnedFd> {
    let is_abs = dir.is_absolute();
    let start_path = if is_abs { c"/" } else { c"." };
    // SAFETY: static NUL-terminated directory path.
    let start_raw = unsafe {
        libc::open(
            start_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if start_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `open` returned a fresh owned file descriptor.
    let mut cur = unsafe { OwnedFd::from_raw_fd(start_raw) };
    #[cfg(target_os = "macos")]
    let mut depth = 0usize;

    for comp in dir.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                cur = open_dir_fd_at(&cur, OsStr::new(".."), false)?;
                #[cfg(target_os = "macos")]
                {
                    depth += 1;
                }
            }
            Component::Prefix(_) => {
                return Err(io::Error::other("Unsupported path prefix."));
            }
            Component::Normal(name) => {
                // On macOS, `/var`, `/tmp`, and `/etc` are top-level OS symlinks to `/private/*`.
                // Allow following only those three OS root symlinks at depth 0 of an absolute path;
                // enforce strict `O_NOFOLLOW` on every other component.
                #[cfg(target_os = "macos")]
                let allow_os_root_symlink =
                    is_abs && depth == 0 && matches!(name.to_str(), Some("var" | "tmp" | "etc"));
                #[cfg(not(target_os = "macos"))]
                let allow_os_root_symlink = false;

                cur = if allow_os_root_symlink {
                    open_dir_fd_at(&cur, name, true)?
                } else {
                    open_or_create_child_dir_nofollow(&cur, name).map_err(|err| {
                        io::Error::other(format!(
                            "Refusing to write through symlink or invalid directory '{}': {err}",
                            dir.display()
                        ))
                    })?
                };
                #[cfg(target_os = "macos")]
                {
                    depth += 1;
                }
            }
        }
    }
    Ok(cur)
}

fn write_regular_file_at(dir: &OwnedFd, filename: &str, bytes: &[u8]) -> io::Result<()> {
    let c = c_name(OsStr::new(filename))?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is a pinned directory FD and `c` is a single-component NUL-terminated filename.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), c.as_ptr(), flags, 0o644) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned file descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!(
            "Refusing to write non-regular file '{filename}'."
        )));
    }
    file.write_all(bytes)?;
    file.sync_data()
}

fn runtime_extension(runtime: &str) -> &'static str {
    match runtime {
        "python" => "py",
        "node" => "js",
        "rust" => "rs",
        _ => "sh",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "control-factory-bundle-{name}-{}-{}",
            std::process::id(),
            crate::bots::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_directory_bundle_inlining_code_file_and_policy_file() {
        let dir = temp_dir("load");
        fs::create_dir_all(dir.join("lambdas")).unwrap();
        fs::write(dir.join("lambdas/router.py"), "import json\nprint(json.dumps({}))\n").unwrap();
        fs::write(
            dir.join("policy.json"),
            r#"{"choose_provider":{"kind":"const","value":0}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("factory.json"),
            r#"{
              "policy_file": "policy.json",
              "lambdas": [
                {"name": "router", "runtime": "python", "code_file": "lambdas/router.py"}
              ]
            }"#,
        )
        .unwrap();

        let loaded = load_blueprint_from_path(&dir).unwrap();
        assert!(loaded.get("policy_file").is_none());
        assert_eq!(loaded["policy"]["choose_provider"]["kind"], "const");
        assert!(loaded["lambdas"][0].get("code_file").is_none());
        assert_eq!(loaded["lambdas"][0]["code"], "import json\nprint(json.dumps({}))\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_code_and_code_file_conflict_and_path_traversal_and_symlinks() {
        let dir = temp_dir("reject");
        fs::create_dir_all(dir.join("lambdas")).unwrap();
        fs::write(dir.join("lambdas/a.sh"), "echo ok").unwrap();

        // Both code and code_file.
        fs::write(
            dir.join("factory.json"),
            r#"{"lambdas":[{"name":"a","runtime":"sh","code":"echo 1","code_file":"lambdas/a.sh"}]}"#,
        )
        .unwrap();
        assert!(load_blueprint_from_path(&dir).is_err());

        // Path traversal.
        fs::write(
            dir.join("factory.json"),
            r#"{"lambdas":[{"name":"a","runtime":"sh","code_file":"../etc/passwd"}]}"#,
        )
        .unwrap();
        assert!(load_blueprint_from_path(&dir).is_err());

        // Symlinked lambda source.
        symlink(dir.join("lambdas/a.sh"), dir.join("lambdas/link.sh")).unwrap();
        fs::write(
            dir.join("factory.json"),
            r#"{"lambdas":[{"name":"a","runtime":"sh","code_file":"lambdas/link.sh"}]}"#,
        )
        .unwrap();
        assert!(load_blueprint_from_path(&dir).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bundle_and_load_round_trip() {
        let dir = temp_dir("roundtrip");
        let canonical = json!({
            "lambdas": [
                {"name": "route_quota", "runtime": "python", "code": "print('{}')\n", "timeout_seconds": 15},
                {"name": "score_rust", "runtime": "rust", "code": "fn main() {}\n", "timeout_seconds": 30}
            ],
            "policy": {"choose_provider": {"kind": "const", "value": 0}},
            "rooms": [{"name": "news"}]
        });

        let written = write_bundle_to_dir(&dir, &canonical).unwrap();
        assert_eq!(
            written,
            vec![
                "factory.json",
                "lambdas/route_quota.py",
                "lambdas/score_rust.rs",
                "policy.json",
            ]
        );
        let reloaded = load_blueprint_from_path(&dir).unwrap();
        assert_eq!(reloaded, canonical);

        // Exporting through an ancestor symlink (`link/subdir`) must be refused.
        let outside = temp_dir("outside");
        let link = dir.join("escape_link");
        symlink(&outside, &link).unwrap();
        assert!(write_bundle_to_dir(&link.join("nested"), &canonical).is_err());
        assert!(write_manifest_file(&link.join("nested/factory.json"), &canonical).is_err());
        assert!(!outside.join("nested").exists());

        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&dir);
    }
}
