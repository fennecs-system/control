//! Per-origin client operator credentials, kept separate from the local
//! server's `state/operator-session`.
//!
//! Remote sign-in (`control auth connect ORIGIN`) writes credentials keyed by
//! canonical server origin into a private `0600` file under the configuration
//! directory (`client-sessions.json`). It never modifies `state/operator-session`,
//! and clients connecting to a remote LAN/TLS origin never fall back to the
//! local server's `state/operator-session`.
use crate::ServerAddress;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

/// Filename inside `control_config::directory()` storing per-origin client tokens.
pub const FILE: &str = "client-sessions.json";
const MAX_BYTES: usize = 64 * 1024;
const TOKEN_LEN: usize = 64;

fn failure(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// Whether `token` has the exact 64-character hexadecimal operator session format.
pub fn valid_token(token: &str) -> bool {
    token.len() == TOKEN_LEN && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ensure_private_dir(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    let meta = fs::symlink_metadata(directory)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(failure(
            "Configuration directory must be private (mode 0700) and not a symlink.",
        ));
    }
    Ok(())
}

fn read_map(path: &Path) -> io::Result<Option<BTreeMap<String, String>>> {
    let bytes = match control_config::read_regular(path, MAX_BYTES, true) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(failure(
                "Client credential store must be a private (0600) regular file.",
            ));
        }
    };
    let map: BTreeMap<String, String> =
        serde_json::from_slice(&bytes).map_err(|_| failure("Client credential store is malformed."))?;
    Ok(Some(map))
}

fn read_token_file(path: &Path) -> io::Result<String> {
    let bytes = match control_config::read_regular(path, 256, true) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(failure("Start the server first: control serve, then control open."));
        }
        Err(_) => {
            return Err(failure("Operator credential must be a private regular file."));
        }
    };
    let token = String::from_utf8(bytes).map_err(|_| failure("Invalid operator credential."))?;
    let token = token.trim();
    if !valid_token(token) {
        return Err(failure("Invalid operator credential."));
    }
    Ok(token.to_owned())
}

/// Saves a client operator credential for `address` in the user's private
/// configuration directory without touching `state/operator-session`.
pub fn save(address: &ServerAddress, token: &str) -> io::Result<()> {
    let dir = control_config::directory().map_err(failure)?;
    save_in(&dir, address, token)
}

/// Saves a client operator credential for `address` inside `config_dir`.
pub fn save_in(config_dir: &Path, address: &ServerAddress, token: &str) -> io::Result<()> {
    let token = token.trim();
    if !valid_token(token) {
        return Err(failure("Expected a 64-character hex operator session token."));
    }
    ensure_private_dir(config_dir)?;
    let path = config_dir.join(FILE);
    let mut map = read_map(&path)?.unwrap_or_default();
    map.insert(address.to_string(), token.to_owned());
    let bytes = serde_json::to_vec_pretty(&map).map_err(|_| failure("Cannot encode client credential store."))?;
    control_config::write_in(config_dir, FILE, &bytes)
}

/// Loads the operator session token for `address`.
///
/// Resolution order:
/// 1. Explicit `CONTROL_OPERATOR_FILE` override (if set).
/// 2. Per-origin entry in `client-sessions.json` for `address.to_string()`.
/// 3. For `ServerAddress::Loopback` only: the local node's `state/operator-session`.
///
/// Remote (`Lan`/`Tls`) origins never fall back to the local node's `state/operator-session`.
pub fn load_for(address: &ServerAddress) -> io::Result<String> {
    let config_dir = control_config::directory().map_err(failure)?;
    let local_session = control_config::state("operator-session").ok();
    load_for_in(
        std::env::var_os("CONTROL_OPERATOR_FILE"),
        &config_dir,
        local_session.as_deref(),
        address,
    )
}

/// Loads the operator session token for `address` from explicit directories.
pub fn load_for_in(
    explicit_file: Option<OsString>,
    config_dir: &Path,
    local_state_session: Option<&Path>,
    address: &ServerAddress,
) -> io::Result<String> {
    if let Some(explicit) = explicit_file {
        return read_token_file(&PathBuf::from(explicit));
    }
    let store_path = config_dir.join(FILE);
    if let Some(map) = read_map(&store_path)?
        && let Some(token) = map.get(&address.to_string())
    {
        let token = token.trim();
        if !valid_token(token) {
            return Err(failure("Invalid stored operator credential for this server."));
        }
        return Ok(token.to_owned());
    }
    match address {
        ServerAddress::Loopback(_) => {
            let path = local_state_session
                .ok_or_else(|| failure("Start the server first: control serve, then control open."))?;
            read_token_file(path)
        }
        ServerAddress::Lan { .. } => Err(failure(format!(
            "No saved session for {address}. Run: control auth connect {address} --allow-lan < operator-session"
        ))),
        ServerAddress::Tls { .. } => Err(failure(format!(
            "No saved session for {address}. Run: control auth connect {address} < operator-session"
        ))),
    }
}

#[cfg(test)]
mod tests;
