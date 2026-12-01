//! `control secrets`: a thin adapter over `control_secrets::Store`. It parses
//! arguments, reads values from stdin or a no-echo prompt (never argv), and
//! prints names and metadata. No subcommand prints a value.
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::Path;

use control_secrets::{Error, Expect, HardwareFactor, Paths, Secret, SecretName, Store, UnixSeconds};

const USAGE: &str = "control secrets init --recovery-out PATH [--secure-enclave] | add NAME [--replace] | list | remove NAME | rekey [--secure-enclave] | recover --recovery-key PATH [--secure-enclave]\n\
init: create the vault, its key file and an offline recovery key at PATH (move it off this machine); with --secure-enclave the key file also needs this Mac's Secure Enclave and a touch\n\
add: read the value from stdin, or a hidden prompt on a terminal; --replace writes a new generation\n\
list: names and metadata only\n\
remove: forget a secret\n\
rekey: a new key file; every secret resealed; the old key opens nothing (a Secure Enclave factor is kept)\n\
recover: when the key file or its Mac is lost, move the vault to a new key file using the recovery key";

/// The vault in the node configuration, its key and anchor in node state:
/// a copy or restore of the configuration alone neither opens nor rolls it back.
fn node_paths() -> io::Result<Paths> {
    let vault = crate::config::directory().map_err(io::Error::other)?.join("secrets");
    let state = crate::config::state_directory().map_err(io::Error::other)?;
    Ok(Paths {
        vault,
        key: state.join("secrets.key"),
        anchor: state.join("secrets.anchor"),
    })
}

/// Runs `use_factor` with the hardware factor this machine can offer.
fn with_factor<T>(use_factor: impl FnOnce(Option<&dyn HardwareFactor>) -> T) -> T {
    #[cfg(target_os = "macos")]
    let enclave = control_secrets::enclave::SecureEnclave::new(Box::new(|job| {
        // The vault is reached through `Vault::node` from integrations and
        // tools, where no spawner is passed in, so this edge builds the thread
        // runtime for the Touch ID wait until the vault is passed in instead.
        let spawner = control_effect::spawn::Spawner::new(std::sync::Arc::new(control_effect::threads::Threads));
        spawner.run(control_effect::spawn::Start::job(None, job))
    }));
    #[cfg(target_os = "macos")]
    let factor: Option<&dyn HardwareFactor> = Some(&enclave);
    #[cfg(not(target_os = "macos"))]
    let factor: Option<&dyn HardwareFactor> = None;
    use_factor(factor)
}

/// The node's vault, unlocked as this command unlocks it, for the server's
/// integrations.
pub(crate) fn node_store() -> io::Result<Store> {
    let paths = node_paths()?;
    with_factor(|factor| Store::unlock(paths, factor)).map_err(fail)
}

pub fn command(args: &[String]) -> io::Result<()> {
    disable_core_dumps();
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let paths = node_paths()?;
    with_factor(|factor| run(args, paths, factor, &mut stdin.lock(), terminal, &mut io::stdout()))
}

/// The same vault command from an authenticated operator surface. Values are
/// private request bodies, never MCP arguments or results.
pub(crate) fn operator(args: &[String], mut input: &[u8]) -> io::Result<String> {
    disable_core_dumps();
    let mut out = Vec::new();
    with_factor(|factor| run(args, node_paths()?, factor, &mut input, false, &mut out))?;
    String::from_utf8(out).map_err(io::Error::other)
}

/// Runs one subcommand with its paths, the hardware factor this machine can
/// offer, input and output passed in, so tests drive it.
pub fn run(
    args: &[String],
    paths: Paths,
    factor: Option<&dyn HardwareFactor>,
    input: &mut dyn BufRead,
    terminal: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let now = UnixSeconds(crate::config::unix_seconds());
    let mut rng = control_secrets::system_rng();
    let arg = |index: usize| args.get(index).map(String::as_str);
    // Enrol the factor only when asked; offering it to unlock is harmless.
    let enrol = |flag: Option<&str>| match flag {
        None => Ok(None),
        Some("--secure-enclave") => factor
            .map(Some)
            .ok_or_else(|| io::Error::other("this machine has no Secure Enclave")),
        Some(_) => Err(io::Error::other(USAGE)),
    };
    match (arg(0), arg(1), arg(2), arg(3), arg(4)) {
        (Some("init"), Some("--recovery-out"), Some(recovery), flag, None) => {
            Store::init(paths.clone(), Path::new(recovery), enrol(flag)?, &mut rng).map_err(fail)?;
            writeln!(
                out,
                "Vault created in {}\nKey file: {}\nRecovery key: {recovery} (move it off this machine; it opens every secret)",
                paths.vault.display(),
                paths.key.display(),
            )
        }
        (Some("add"), Some(name), replace, None, None) if replace.is_none() || replace == Some("--replace") => {
            let name = SecretName::try_from(name).map_err(fail)?;
            if name.as_str() == crate::google_connect::REFRESH_TOKEN {
                return Err(io::Error::other(
                    "Control writes google-refresh-token itself when you connect Google; it cannot be added by hand.",
                ));
            }
            let store = Store::unlock(paths, factor).map_err(fail)?;
            let value = read_value(input, terminal)?;
            let expect = if replace.is_some() { Expect::Any } else { Expect::Absent };
            let entry = store.put(name.clone(), &value, expect, now, &mut rng).map_err(fail)?;
            writeln!(out, "Sealed {name} (generation {})", entry.generation.0)
        }
        (Some("list"), None, None, None, None) => Store::unlock(paths, factor)
            .and_then(|store| store.list())
            .map_err(fail)?
            .iter()
            .try_for_each(|(name, entry)| {
                writeln!(
                    out,
                    "{name}\tgeneration {}\tcreated {}\tupdated {}",
                    entry.generation.0, entry.created.0, entry.updated.0
                )
            }),
        (Some("remove"), Some(name), None, None, None) => {
            let name = SecretName::try_from(name).map_err(fail)?;
            Store::unlock(paths, factor)
                .and_then(|store| store.remove(&name))
                .map_err(fail)?;
            writeln!(out, "Removed {name}")
        }
        (Some("rekey"), flag, None, None, None) => {
            let store = Store::unlock(paths, factor).map_err(fail)?;
            let keep = store.factor().is_some().then_some(factor).flatten();
            let next = enrol(flag)?.or(keep);
            store.rekey(next, now, &mut rng).map_err(fail)?;
            writeln!(
                out,
                "Rekeyed: every secret resealed; the previous key file opens nothing"
            )
        }
        (Some("recover"), Some("--recovery-key"), Some(recovery), flag, None) => {
            Store::recover(paths, Path::new(recovery), enrol(flag)?, now, &mut rng).map_err(fail)?;
            writeln!(
                out,
                "Recovered: a new key file opens the vault; the lost one opens nothing"
            )
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn fail(error: Error) -> io::Error {
    io::Error::other(error.to_string())
}

/// On a terminal: a prompt on stderr, echo off, one line. Otherwise all of stdin.
fn read_value(input: &mut dyn BufRead, terminal: bool) -> io::Result<Secret> {
    if !terminal {
        return Secret::read_from(input).map_err(fail);
    }
    eprint!("Value (hidden): ");
    let _echo = EchoOff::new();
    let secret = Secret::read_from(OneLine { input, done: false }).map_err(fail);
    eprintln!();
    secret
}

/// Ends the input after the first newline, so a terminal entry needs no Ctrl-D.
struct OneLine<'a> {
    input: &'a mut dyn BufRead,
    done: bool,
}

impl Read for OneLine<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        let available = self.input.fill_buf()?;
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |newline| {
                self.done = true;
                newline + 1
            })
            .min(buffer.len());
        buffer[..take].copy_from_slice(&available[..take]);
        self.input.consume(take);
        Ok(take)
    }
}

/// Terminal echo off for its lifetime; restored on drop, including on error.
struct EchoOff(Option<libc::termios>);

impl EchoOff {
    fn new() -> Self {
        // SAFETY: tcgetattr/tcsetattr on stdin with a zeroed, then filled, termios.
        unsafe {
            let mut original: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut original) != 0 {
                return Self(None);
            }
            let mut hidden = original;
            hidden.c_lflag &= !libc::ECHO;
            hidden.c_lflag |= libc::ECHONL;
            (libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &hidden) == 0)
                .then_some(original)
                .map_or(Self(None), |o| Self(Some(o)))
        }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some(original) = &self.0 {
            // SAFETY: restores the attributes read in `new`.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original) };
        }
    }
}

/// A crash while a value is in memory must not write it into a core file.
pub(crate) fn disable_core_dumps() {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit with a valid struct; failure leaves the default.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const CANARY: &str = "CANARY-5500-0000-0000-0004";

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn call(paths: &Paths, args: &[&str], input: &str) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut out = Vec::new();
        run(&args, paths.clone(), None, &mut input.as_bytes(), false, &mut out)
            .map(|()| String::from_utf8(out).unwrap())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn the_command_line_never_shows_a_value() {
        let root = std::env::temp_dir().join(format!("control-secrets-cli-{}", std::process::id()));
        let scratch = Scratch(root.clone());
        let paths = Paths {
            vault: root.join("config/secrets"),
            key: root.join("state/secrets.key"),
            anchor: root.join("state/secrets.anchor"),
        };
        std::fs::create_dir_all(&scratch.0).unwrap();
        let recovery = root.join("recovery.key");
        let recovery = recovery.to_str().unwrap();
        let mut transcript = vec![call(&paths, &["init", "--recovery-out", recovery], "").unwrap()];
        transcript.push(call(&paths, &["init", "--recovery-out", recovery], "").unwrap_err());
        transcript.push(call(&paths, &["add", "visa"], &format!("{CANARY}\n")).unwrap());
        transcript.push(call(&paths, &["add", "visa"], CANARY).unwrap_err());
        transcript.push(call(&paths, &["add", "visa", "--replace"], CANARY).unwrap());
        let listing = call(&paths, &["list"], "").unwrap();
        assert!(listing.starts_with("visa\tgeneration 2\t"), "{listing}");
        transcript.push(listing);
        transcript.push(call(&paths, &["rekey"], "").unwrap());
        transcript.push(call(&paths, &["add", "x", CANARY], "").unwrap_err());
        transcript.push(call(&paths, &["show", "visa"], "").unwrap_err());
        transcript.push(call(&paths, &["rekey", "--secure-enclave"], "").unwrap_err());
        std::fs::remove_file(&paths.key).unwrap();
        transcript.push(call(&paths, &["list"], "").unwrap_err());
        transcript.push(call(&paths, &["recover", "--recovery-key", recovery], "").unwrap());
        assert!(call(&paths, &["list"], "").unwrap().starts_with("visa\tgeneration 4\t"));
        transcript.push(call(&paths, &["remove", "visa"], "").unwrap());
        assert_eq!(call(&paths, &["list"], "").unwrap(), "");
        assert!(transcript.iter().all(|line| !line.contains(CANARY)), "{transcript:?}");
        let mut next = paths.key.clone().into_os_string();
        next.push(".next");
        assert!(!PathBuf::from(next).exists());
    }
}
