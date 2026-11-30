//! `control secrets`: a thin adapter over `control-secrets`. It parses
//! arguments, reads values from stdin or a no-echo prompt (never argv), and
//! prints names and metadata. No subcommand prints a value.
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::PathBuf;

use control_secrets::{Error, FsDir, KeyFile, KeySource, RootKey, Secret, SecretName, UnixSeconds, xwing};

const USAGE: &str = "control secrets init --recovery-out PATH | add NAME [--replace] | list | remove NAME | rekey\n\
init: create the vault, its root key and an offline recovery key at PATH (move it off this machine)\n\
add: read the value from stdin, or a hidden prompt on a terminal; --replace writes a new generation\n\
list: names and metadata only\n\
remove: forget a secret\n\
rekey: new root key; every secret resealed; the old key opens nothing";

/// Where the vault and its key live.
pub struct Paths {
    pub vault: PathBuf,
    pub key: PathBuf,
}

impl Paths {
    /// The vault in the node configuration, the key in node state: two
    /// places, so a copy of the configuration alone opens nothing.
    pub fn node() -> io::Result<Self> {
        let vault = crate::config::directory().map_err(io::Error::other)?.join("secrets");
        let key = crate::config::state_directory()
            .map_err(io::Error::other)?
            .join("secrets.key");
        Ok(Self { vault, key })
    }
}

pub fn command(args: &[String]) -> io::Result<()> {
    disable_core_dumps();
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    run(args, &Paths::node()?, &mut stdin.lock(), terminal, &mut io::stdout())
}

/// Runs one subcommand with its input and output passed in, so tests drive it.
pub fn run(
    args: &[String],
    paths: &Paths,
    input: &mut dyn BufRead,
    terminal: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let now = UnixSeconds(crate::config::unix_seconds());
    let mut rng = control_secrets::system_rng();
    let key = KeyFile::new(paths.key.clone());
    let arg = |index: usize| args.get(index).map(String::as_str);
    match (arg(0), arg(1), arg(2), arg(3)) {
        (Some("init"), Some("--recovery-out"), Some(recovery_path), None) => {
            let recovery_file = KeyFile::new(PathBuf::from(recovery_path));
            let (root, recovery) = (RootKey::generate(&mut rng), RootKey::generate(&mut rng));
            recovery_file.create(&recovery).map_err(fail)?;
            key.create(&root).map_err(fail)?;
            let dir = FsDir::private(&paths.vault).map_err(fail)?;
            xwing::create_vault(dir, &root, xwing::Identity::derive(&recovery).recipient()).map_err(fail)?;
            writeln!(
                out,
                "Vault created in {}\nRoot key: {}\nRecovery key: {} (move it off this machine; it opens every secret)",
                paths.vault.display(),
                paths.key.display(),
                recovery_path
            )
        }
        (Some("add"), Some(name), replace, None) if replace.is_none() || replace == Some("--replace") => {
            let name = SecretName::try_from(name).map_err(fail)?;
            if name.as_str() == crate::google_connect::REFRESH_TOKEN {
                return Err(io::Error::other(
                    "Control writes google-refresh-token itself when you connect Google; it cannot be added by hand.",
                ));
            }
            let mut vault = open(paths, &key)?;
            let value = read_value(input, terminal)?;
            let entry = vault
                .add(name.clone(), &value, replace.is_some(), now, &mut rng)
                .map_err(fail)?;
            writeln!(out, "Sealed {name} (generation {})", entry.generation.0)
        }
        (Some("list"), None, None, None) => open(paths, &key)?.list().try_for_each(|(name, entry)| {
            writeln!(
                out,
                "{name}\tgeneration {}\tcreated {}\tupdated {}",
                entry.generation.0, entry.created.0, entry.updated.0
            )
        }),
        (Some("remove"), Some(name), None, None) => {
            let name = SecretName::try_from(name).map_err(fail)?;
            open(paths, &key)?.remove(&name).map_err(fail)?;
            writeln!(out, "Removed {name}")
        }
        (Some("rekey"), None, None, None) => {
            let vault = open(paths, &key)?;
            let next = RootKey::generate(&mut rng);
            let staged = key.stage(&next).map_err(|error| match error {
                Error::AlreadyInitialized => io::Error::other(format!(
                    "{}.next exists: an earlier rekey was interrupted. If the vault opens with it, move it over the key file; otherwise remove it.",
                    paths.key.display()
                )),
                other => fail(other),
            })?;
            // The new key replaces the old exactly when the new index commits;
            // a failure before that leaves the old key and vault as they were.
            let mut staged = Some(staged);
            let result = xwing::rekey_vault(vault, &next, now, &mut rng, || {
                staged.take().map_or(Ok(()), control_secrets::Staged::commit)
            });
            if let Err(error) = result {
                if let Some(staged) = staged {
                    staged.abandon().map_err(fail)?;
                }
                return Err(fail(error));
            }
            writeln!(
                out,
                "Rekeyed: every secret resealed; the previous root key opens nothing"
            )
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

/// The node's vault, as the server opens it for an integration.
pub(crate) type NodeVault = control_secrets::Vault<xwing::XWing, FsDir>;
pub(crate) fn open_node(paths: &Paths) -> io::Result<NodeVault> {
    open(paths, &KeyFile::new(paths.key.clone()))
}

fn open(paths: &Paths, key: &KeyFile) -> io::Result<control_secrets::Vault<xwing::XWing, FsDir>> {
    let dir = FsDir::existing(&paths.vault).map_err(fail)?;
    xwing::open_vault(dir, &key.unlock().map_err(fail)?).map_err(fail)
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
fn disable_core_dumps() {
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
        run(&args, paths, &mut input.as_bytes(), false, &mut out)
            .map(|()| String::from_utf8(out).unwrap())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn the_command_line_never_shows_a_value() {
        let root = std::env::temp_dir().join(format!("control-secrets-cli-{}", std::process::id()));
        let scratch = Scratch(root.clone());
        std::fs::create_dir_all(&scratch.0).unwrap();
        let paths = Paths {
            vault: root.join("config/secrets"),
            key: root.join("root.key"),
        };
        let recovery = root.join("recovery.key");
        let mut transcript = vec![call(&paths, &["init", "--recovery-out", recovery.to_str().unwrap()], "").unwrap()];
        transcript.push(call(&paths, &["add", "visa"], &format!("{CANARY}\n")).unwrap());
        transcript.push(call(&paths, &["add", "visa"], CANARY).unwrap_err());
        transcript.push(call(&paths, &["add", "visa", "--replace"], CANARY).unwrap());
        let listing = call(&paths, &["list"], "").unwrap();
        assert!(listing.starts_with("visa\tgeneration 2\t"), "{listing}");
        transcript.push(listing);
        transcript.push(call(&paths, &["rekey"], "").unwrap());
        transcript.push(call(&paths, &["add", "x", CANARY], "").unwrap_err());
        transcript.push(call(&paths, &["show", "visa"], "").unwrap_err());
        transcript.push(call(&paths, &["remove", "visa"], "").unwrap());
        assert_eq!(call(&paths, &["list"], "").unwrap(), "");
        assert!(transcript.iter().all(|line| !line.contains(CANARY)), "{transcript:?}");
        assert!(!paths.key.with_extension("key.next").exists());
    }
}
