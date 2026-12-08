//! The container engine binary, shared by Control's engine module and
//! standalone tools so the CLI is named in exactly one place.
//!
//! Std-only: standalone tools such as `tools/browser/main.rs` compile this
//! module directly with `rustc` without external crates.
use std::{ffi::OsStr, fs, io::Read, path::Path, process::Command};

const DOCKER_CONFIG_LIMIT: u64 = 1024 * 1024;
const JSON_DEPTH_LIMIT: usize = 64;

pub fn command() -> Command {
    let mut cmd = Command::new("docker");
    apply_fallback(&mut cmd);
    cmd
}

#[allow(dead_code)]
pub fn scrubbed(keep: &[&str]) -> Command {
    let mut cmd = Command::new("docker");
    cmd.env_clear()
        .envs(keep.iter().filter_map(|name| Some((name, std::env::var_os(name)?))));
    apply_fallback(&mut cmd);
    cmd
}

pub fn apply_fallback(cmd: &mut Command) {
    if let Some(host) = fallback_docker_host() {
        cmd.env("DOCKER_HOST", host);
    }
}

/// Resolves a fallback `DOCKER_HOST` from the current process environment on
/// macOS when Docker Desktop's `desktop-linux` context is still active after
/// switching to OrbStack. Never overrides an explicit `DOCKER_HOST` or
/// `DOCKER_CONTEXT`.
pub fn fallback_docker_host() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let docker_host = std::env::var_os("DOCKER_HOST");
        let docker_context = std::env::var_os("DOCKER_CONTEXT");
        let docker_config = std::env::var_os("DOCKER_CONFIG")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from);
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from);
        resolve_fallback_docker_host(
            docker_host.as_deref(),
            docker_context.as_deref(),
            docker_config.as_deref(),
            home.as_deref(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Pure, filesystem-parameterized OrbStack socket fallback resolution.
///
/// Returns `Some("unix://<home>/.orbstack/run/docker.sock")` only when:
/// 1. Neither `DOCKER_HOST` nor `DOCKER_CONTEXT` is explicitly set (non-empty),
/// 2. `<config_dir>/config.json` (defaulting to `<home>/.docker/config.json`)
///    has top-level `"currentContext": "desktop-linux"`,
/// 3. `<home>/.docker/run/docker.sock` does NOT exist, and
/// 4. `<home>/.orbstack/run/docker.sock` DOES exist.
#[allow(dead_code)]
pub fn resolve_fallback_docker_host(
    docker_host: Option<&OsStr>,
    docker_context: Option<&OsStr>,
    docker_config_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Option<String> {
    if docker_host.is_some_and(|v| !v.is_empty()) || docker_context.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let home = home_dir?;
    let config_path = docker_config_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".docker"))
        .join("config.json");
    let config = read_bounded_utf8(&config_path)?;
    if json_top_level_string(&config, "currentContext").as_deref() != Some("desktop-linux") {
        return None;
    }
    if home.join(".docker").join("run").join("docker.sock").exists() {
        return None;
    }
    let orbstack_sock = home.join(".orbstack").join("run").join("docker.sock");
    if !orbstack_sock.exists() {
        return None;
    }
    let sock_path = orbstack_sock.to_str()?;
    Some(format!("unix://{sock_path}"))
}

#[allow(dead_code)]
fn read_bounded_utf8(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(DOCKER_CONFIG_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > DOCKER_CONFIG_LIMIT {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Extracts a top-level JSON string field from a JSON object without external
/// crate dependencies. Returns `None` on malformed JSON, nested-only keys, or
/// non-string values.
#[allow(dead_code)]
fn json_top_level_string(input: &str, target_key: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut pos = 0;
    skip_ws(bytes, &mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;
    skip_ws(bytes, &mut pos);
    if bytes.get(pos) == Some(&b'}') {
        return None;
    }
    let mut found = None;
    loop {
        let key = parse_json_string(bytes, &mut pos)?;
        skip_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        skip_ws(bytes, &mut pos);
        if key == target_key {
            if bytes.get(pos) == Some(&b'"') {
                found = Some(parse_json_string(bytes, &mut pos)?);
            } else {
                found = None;
                skip_json_value(bytes, &mut pos, 0)?;
            }
        } else {
            skip_json_value(bytes, &mut pos, 0)?;
        }
        skip_ws(bytes, &mut pos);
        match bytes.get(pos) {
            Some(&b',') => {
                pos += 1;
                skip_ws(bytes, &mut pos);
            }
            Some(&b'}') => {
                pos += 1;
                skip_ws(bytes, &mut pos);
                return (pos == bytes.len()).then_some(found).flatten();
            }
            _ => return None,
        }
    }
}

#[allow(dead_code)]
fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while matches!(bytes.get(*pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        *pos += 1;
    }
}

#[allow(dead_code)]
fn parse_json_string(bytes: &[u8], pos: &mut usize) -> Option<String> {
    if bytes.get(*pos) != Some(&b'"') {
        return None;
    }
    *pos += 1;
    let mut out = String::new();
    while let Some(&byte) = bytes.get(*pos) {
        match byte {
            b'"' => {
                *pos += 1;
                return Some(out);
            }
            b'\\' => {
                *pos += 1;
                let escaped = *bytes.get(*pos)?;
                *pos += 1;
                match escaped {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = parse_hex4(bytes, pos)?;
                        if let Some(ch) = char::from_u32(u32::from(code)) {
                            out.push(ch);
                        } else if (0xD800..=0xDBFF).contains(&code) && bytes.get(*pos..*pos + 2) == Some(b"\\u") {
                            *pos += 2;
                            let low = parse_hex4(bytes, pos)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return None;
                            }
                            let scalar = 0x10000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                            out.push(char::from_u32(scalar)?);
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
            0x00..=0x1f => return None,
            _ => {
                let rest = std::str::from_utf8(&bytes[*pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                *pos += ch.len_utf8();
            }
        }
    }
    None
}

#[allow(dead_code)]
fn parse_hex4(bytes: &[u8], pos: &mut usize) -> Option<u16> {
    let slice = bytes.get(*pos..*pos + 4)?;
    let text = std::str::from_utf8(slice).ok()?;
    let value = u16::from_str_radix(text, 16).ok()?;
    *pos += 4;
    Some(value)
}

#[allow(dead_code)]
fn skip_json_value(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<()> {
    if depth >= JSON_DEPTH_LIMIT {
        return None;
    }
    skip_ws(bytes, pos);
    match *bytes.get(*pos)? {
        b'"' => {
            let _ = parse_json_string(bytes, pos)?;
            Some(())
        }
        b'{' => {
            *pos += 1;
            skip_ws(bytes, pos);
            if bytes.get(*pos) == Some(&b'}') {
                *pos += 1;
                return Some(());
            }
            loop {
                let _ = parse_json_string(bytes, pos)?;
                skip_ws(bytes, pos);
                if bytes.get(*pos) != Some(&b':') {
                    return None;
                }
                *pos += 1;
                skip_json_value(bytes, pos, depth + 1)?;
                skip_ws(bytes, pos);
                match bytes.get(*pos) {
                    Some(&b',') => {
                        *pos += 1;
                        skip_ws(bytes, pos);
                    }
                    Some(&b'}') => {
                        *pos += 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }
        b'[' => {
            *pos += 1;
            skip_ws(bytes, pos);
            if bytes.get(*pos) == Some(&b']') {
                *pos += 1;
                return Some(());
            }
            loop {
                skip_json_value(bytes, pos, depth + 1)?;
                skip_ws(bytes, pos);
                match bytes.get(*pos) {
                    Some(&b',') => {
                        *pos += 1;
                        skip_ws(bytes, pos);
                    }
                    Some(&b']') => {
                        *pos += 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }
        _ => {
            let start = *pos;
            while let Some(&b) = bytes.get(*pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']') {
                    break;
                }
                *pos += 1;
            }
            (*pos > start).then_some(())
        }
    }
}
