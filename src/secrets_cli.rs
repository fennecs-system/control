//! `control secrets`: a thin adapter over `control_secrets::Store`. It parses
//! arguments, reads values from stdin or a no-echo prompt (never argv), and
//! prints names and metadata. No subcommand prints a value.
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::time::Duration;

use control_secrets::{
    Error, Expect, HardwareFactor, Keys, Paths, Secret, SecretName, Session, Store, Tier, UnixSeconds,
};

const USAGE: &str = "control secrets init --recovery-out PATH [--secure-enclave] | add NAME --tier TIER [--replace] | list [--json] | remove NAME | retier NAME --tier TIER | rekey [--secure-enclave] | recover --recovery-key PATH [--secure-enclave]\n\
TIER is how a secret may be used, chosen when it is added:\n\
  everyday: low-threat keys (dev API keys); the server holds them open while it runs\n\
  standard: OAuth refresh tokens, production keys; with a hardware factor each unlock is a touch, lasting until the auto-lock\n\
  guarded: payment cards; a touch for every single use; a node without a hardware factor cannot use them at all\n\
init: create the vault, its key file and an offline recovery key at PATH (move it off this machine); with --secure-enclave the standard and guarded tiers also need this Mac's Secure Enclave and a touch\n\
add: read the value from stdin, or a hidden prompt on a terminal; --replace writes a new generation at the same tier\n\
list: names, tiers and metadata only\n\
remove: forget a secret\n\
retier: move a secret to another tier; needs the unlocks of both tiers\n\
rekey: a new key file; every secret resealed; the old key opens nothing (a Secure Enclave factor is kept)\n\
recover: when the key file or its Mac is lost, move the vault to a new key file using the recovery key";

/// A command-line unlock lasts for the command; the process ends with it.
const COMMAND_LEASE: Duration = Duration::from_secs(60);

/// The vault in the node configuration, its key and anchor in node state:
/// a copy or restore of the configuration alone neither opens nor rolls it back.
pub(crate) fn node_paths() -> io::Result<Paths> {
    let vault = crate::config::directory().map_err(io::Error::other)?.join("secrets");
    let state = crate::config::state_directory().map_err(io::Error::other)?;
    Ok(Paths {
        vault,
        key: state.join("secrets.key"),
        anchor: state.join("secrets.anchor"),
    })
}

/// Runs `use_factor` with the hardware factor this machine can offer. Only
/// operator actions (this command, the Unlock control) call it: holding the
/// factor is what allows a prompt.
pub(crate) fn with_factor<T>(use_factor: impl FnOnce(Option<&dyn HardwareFactor>) -> T) -> T {
    #[cfg(target_os = "macos")]
    let enclave = control_secrets::enclave::SecureEnclave::new(Box::new(|job| {
        // Operator actions reach the factor from the command line and from a
        // page handler, where no spawner is passed in, so this edge builds the
        // thread runtime for the Touch ID wait.
        let spawner = control_effect::spawn::Spawner::new(std::sync::Arc::new(control_effect::threads::Threads));
        spawner.run(control_effect::spawn::Start::job(None, job))
    }));
    #[cfg(target_os = "macos")]
    let factor: Option<&dyn HardwareFactor> = Some(&enclave);
    #[cfg(not(target_os = "macos"))]
    let factor: Option<&dyn HardwareFactor> = None;
    use_factor(factor)
}

pub fn command(args: &[String]) -> io::Result<()> {
    disable_core_dumps();
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let paths = node_paths()?;
    with_factor(|factor| run(args, paths, factor, &mut stdin.lock(), terminal, &mut io::stdout()))
}

fn tier(flag: Option<&str>, value: Option<&str>) -> io::Result<Tier> {
    match flag {
        Some("--tier") => Tier::try_from(value.unwrap_or_default()).map_err(fail),
        _ => Err(io::Error::other(USAGE)),
    }
}

/// The unlocks an operation over `tiers` needs: a session if standard is
/// among them, a presence confirmation if guarded is.
fn keys<'s>(
    store: &Store,
    tiers: &[Tier],
    factor: Option<&dyn HardwareFactor>,
    session: &'s mut Option<Session>,
    now: UnixSeconds,
) -> io::Result<Keys<'s>> {
    if tiers.contains(&Tier::Standard) {
        *session = Some(store.unlock_standard(factor, now, COMMAND_LEASE).map_err(fail)?);
    }
    let session: &'s Option<Session> = session;
    let guarded = tiers
        .contains(&Tier::Guarded)
        .then(|| {
            factor
                .ok_or(Error::NoPresenceFactor)
                .and_then(|factor| store.presence(factor))
        })
        .transpose()
        .map_err(fail)?;
    Ok(Keys {
        standard: session.as_ref(),
        guarded,
    })
}

/// The same vault command from an authenticated operator surface. Values are
/// private request bodies, never MCP arguments or results.
pub(crate) fn operator(args: &[String], mut input: &[u8]) -> io::Result<String> {
    disable_core_dumps();
    let mut out = Vec::new();
    with_factor(|factor| run(args, node_paths()?, factor, &mut input, false, &mut out))?;
    String::from_utf8(out).map_err(io::Error::other)
}

fn google_tier(name: &SecretName, tier: Tier) -> io::Result<()> {
    if matches!(
        name.as_str(),
        crate::google_connect::CLIENT_SECRET | crate::google_connect::REFRESH_TOKEN
    ) && tier != Tier::Standard
    {
        return Err(io::Error::other("Google credentials require the Standard access tier."));
    }
    Ok(())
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
    match (arg(0), arg(1), arg(2), arg(3), arg(4), arg(5)) {
        (Some("init"), Some("--recovery-out"), Some(recovery), flag, None, None) => {
            Store::init(paths.clone(), Path::new(recovery), enrol(flag)?, &mut rng).map_err(fail)?;
            writeln!(
                out,
                "Vault created in {}\nKey file: {}\nRecovery key: {recovery} (move it off this machine; it opens every secret)",
                paths.vault.display(),
                paths.key.display(),
            )
        }
        (Some("add"), Some(name), flag, value, replace, None) if replace.is_none() || replace == Some("--replace") => {
            let name = SecretName::try_from(name).map_err(fail)?;
            if name.as_str() == crate::google_connect::REFRESH_TOKEN {
                return Err(io::Error::other(
                    "Control writes google-refresh-token itself when you connect Google; it cannot be added by hand.",
                ));
            }
            let tier = tier(flag, value)?;
            google_tier(&name, tier)?;
            let store = Store::unlock(paths).map_err(fail)?;
            let value = read_value(input, terminal)?;
            let expect = if replace.is_some() { Expect::Any } else { Expect::Absent };
            let entry = store
                .put(name.clone(), tier, &value, expect, now, &mut rng)
                .map_err(fail)?;
            writeln!(out, "Sealed {name} ({tier}, generation {})", entry.generation.0)?;
            if tier == Tier::Guarded && !store.has_guarded().map_err(fail)? {
                writeln!(
                    out,
                    "This node has no hardware presence factor, so it cannot use guarded secrets: {name} opens only with the recovery key."
                )?;
            }
            Ok(())
        }
        (Some("list"), flag, None, None, None, None) if flag.is_none() || flag == Some("--json") => {
            let entries = Store::unlock(paths).and_then(|store| store.list()).map_err(fail)?;
            if flag == Some("--json") {
                let items: Vec<serde_json::Value> = entries
                    .iter()
                    .map(|(name, entry)| {
                        serde_json::json!({
                            "name": name.as_str(),
                            "tier": entry.tier.to_string(),
                            "generation": entry.generation.0,
                            "created": entry.created.0,
                            "updated": entry.updated.0,
                        })
                    })
                    .collect();
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&items).map_err(io::Error::other)?
                )
            } else {
                entries.iter().try_for_each(|(name, entry)| {
                    writeln!(
                        out,
                        "{name}\t{}\tgeneration {}\tcreated {}\tupdated {}",
                        entry.tier, entry.generation.0, entry.created.0, entry.updated.0
                    )
                })
            }
        }
        (Some("remove"), Some(name), None, None, None, None) => {
            let name = SecretName::try_from(name).map_err(fail)?;
            Store::unlock(paths)
                .and_then(|store| store.remove(&name))
                .map_err(fail)?;
            writeln!(out, "Removed {name}")
        }
        (Some("retier"), Some(name), flag, value, None, None) => {
            let name = SecretName::try_from(name).map_err(fail)?;
            let to = tier(flag, value)?;
            google_tier(&name, to)?;
            let store = Store::unlock(paths).map_err(fail)?;
            let from = store
                .list()
                .map_err(fail)?
                .into_iter()
                .find(|(listed, _)| *listed == name)
                .map(|(_, entry)| entry.tier)
                .ok_or_else(|| fail(Error::Missing(name.clone())))?;
            let mut session = None;
            let keys = keys(&store, &[from, to], factor, &mut session, now)?;
            store.retier(&name, to, keys, now, &mut rng).map_err(fail)?;
            writeln!(out, "Moved {name} from {from} to {to}")
        }
        (Some("rekey"), flag, None, None, None, None) => {
            let store = Store::unlock(paths).map_err(fail)?;
            let keep = store.has_factor().then_some(factor).flatten();
            let next = enrol(flag)?.or(keep);
            // Unlock only the tiers that hold something to reseal; guarded
            // secrets on a node without a guarded key need nothing.
            let stored: Vec<Tier> = store
                .list()
                .map_err(fail)?
                .into_iter()
                .map(|(_, entry)| entry.tier)
                .filter(|tier| *tier != Tier::Guarded || store.has_guarded().unwrap_or(false))
                .collect();
            let mut session = None;
            let keys = keys(&store, &stored, factor, &mut session, now)?;
            store.rekey(next, keys, now, &mut rng).map_err(fail)?;
            writeln!(
                out,
                "Rekeyed: every secret resealed; the previous key file opens nothing"
            )
        }
        (Some("recover"), Some("--recovery-key"), Some(recovery), flag, None, None) => {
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
        // A tier must be named; there is no default.
        let untiered = call(&paths, &["add", "visa"], CANARY).unwrap_err();
        assert!(untiered.contains("--tier TIER"), "{untiered}");
        transcript.push(untiered);
        transcript.push(call(&paths, &["add", "visa", "--tier", "secret"], CANARY).unwrap_err());
        transcript.push(call(&paths, &["add", "visa-cvv", "--tier", "guarded"], CANARY).unwrap_err());
        let guarded = call(&paths, &["add", "visa", "--tier", "guarded"], &format!("{CANARY}\n")).unwrap();
        assert!(guarded.contains("opens only with the recovery key"), "{guarded}");
        transcript.push(guarded);
        transcript.push(call(&paths, &["add", "visa", "--tier", "guarded"], CANARY).unwrap_err());
        let changed = call(&paths, &["add", "visa", "--tier", "everyday", "--replace"], CANARY).unwrap_err();
        assert!(changed.contains("retier"), "{changed}");
        transcript.push(changed);
        transcript.push(call(&paths, &["add", "visa", "--tier", "guarded", "--replace"], CANARY).unwrap());
        transcript.push(call(&paths, &["add", "token", "--tier", "standard"], CANARY).unwrap());
        let listing = call(&paths, &["list"], "").unwrap();
        assert!(listing.contains("visa\tguarded\tgeneration 2\t"), "{listing}");
        assert!(listing.contains("token\tstandard\tgeneration 1\t"), "{listing}");
        transcript.push(listing);
        let listing_json = call(&paths, &["list", "--json"], "").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&listing_json).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(
            arr.iter()
                .any(|e| e["name"] == "visa" && e["tier"] == "guarded" && e["generation"] == 2)
        );
        assert!(
            arr.iter()
                .any(|e| e["name"] == "token" && e["tier"] == "standard" && e["generation"] == 1)
        );
        transcript.push(listing_json);
        // Without a presence factor nothing can read a guarded secret, not even to retier it.
        transcript.push(call(&paths, &["retier", "visa", "--tier", "everyday"], "").unwrap_err());
        transcript.push(call(&paths, &["retier", "token", "--tier", "everyday"], "").unwrap());
        transcript.push(call(&paths, &["rekey"], "").unwrap());
        transcript.push(call(&paths, &["add", "x", CANARY], "").unwrap_err());
        transcript.push(call(&paths, &["show", "visa"], "").unwrap_err());
        transcript.push(call(&paths, &["rekey", "--secure-enclave"], "").unwrap_err());
        std::fs::remove_file(&paths.key).unwrap();
        transcript.push(call(&paths, &["list"], "").unwrap_err());
        transcript.push(call(&paths, &["recover", "--recovery-key", recovery], "").unwrap());
        let listing = call(&paths, &["list"], "").unwrap();
        assert!(listing.contains("visa\tguarded\tgeneration 3\t"), "{listing}");
        assert!(listing.contains("token\teveryday\tgeneration 4\t"), "{listing}");
        transcript.push(call(&paths, &["remove", "visa"], "").unwrap());
        transcript.push(call(&paths, &["remove", "token"], "").unwrap());
        assert_eq!(call(&paths, &["list"], "").unwrap(), "");
        assert!(transcript.iter().all(|line| !line.contains(CANARY)), "{transcript:?}");
        let mut next = paths.key.clone().into_os_string();
        next.push(".next");
        assert!(!PathBuf::from(next).exists());
    }
}
