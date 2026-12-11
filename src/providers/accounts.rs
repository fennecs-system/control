//! Host glue for `crate::accounts`: the backends' login locations, the
//! node's accounts.json, the load and holds admission applies, and the one
//! wording of a hold or a cooldown.
use crate::accounts::{
    AccountKind, AccountName, AgentUse, Cooling, Ended, Hold, KeyFile, KeyWriter, Location, Phase, RelativePath,
    RetryAt, SecretRef, Store, UnixSeconds,
};
use crate::backend::Backend;
use std::{io, path::PathBuf, time::SystemTime};

/// Where each backend's login is kept: the one table of these locations.
/// `crate::logins` resolves an account's reference and checks it before
/// handing the login to a backend.
impl crate::accounts::Backend for Backend {
    fn id(self) -> &'static str {
        Backend::id(self)
    }
    fn login_file(self) -> Option<&'static str> {
        match self {
            Self::Codex | Self::Grok => Some("auth.json"),
            Self::Claude => Some(".credentials.json"),
            // A directory: the sign-in is chosen by which file it holds.
            Self::Antigravity | Self::Local => None,
        }
    }
    /// Each CLI's documented API-key path; the backend crate decides how
    /// its CLI is handed the file (docs/LOCAL-MODELS.md).
    fn key_file(self) -> Option<KeyFile> {
        let host = |name| {
            Some(KeyFile {
                name,
                writer: KeyWriter::Host,
            })
        };
        match self {
            // `codex login --with-api-key` writes the key into auth.json.
            Self::Codex => Some(KeyFile {
                name: "auth.json",
                writer: KeyWriter::Cli {
                    field: "OPENAI_API_KEY",
                },
            }),
            Self::Claude => host("anthropic-api-key"),
            Self::Grok => host("xai-api-key"),
            Self::Antigravity => host("gemini-api-key"),
            Self::Local => None,
        }
    }
    fn signs_in(self) -> bool {
        self != Self::Local
    }
    fn implicit(self) -> (AccountKind, SecretRef) {
        let variable = |name: &'static str, join: Option<&'static str>| Location::Variable {
            name,
            join: join.map(fixed),
        };
        let file = self.login_file().unwrap_or_default();
        let locations = match self {
            Self::Codex => vec![
                variable("CONTROL_CODEX_AUTH_FILE", None),
                variable("CODEX_HOME", Some(file)),
                Location::Home(fixed(".codex/auth.json")),
            ],
            Self::Claude => vec![
                variable("CONTROL_CLAUDE_AUTH_FILE", None),
                Location::Config(under(self)),
            ],
            Self::Grok => vec![variable("CONTROL_GROK_AUTH_FILE", None), Location::Config(under(self))],
            Self::Antigravity => vec![Location::Config(under(self))],
            // An endpoint entry in model.json carries its own connection.
            Self::Local => Vec::new(),
        };
        let kind = match self {
            Self::Local => AccountKind::ApiKey,
            Self::Codex | Self::Claude | Self::Grok | Self::Antigravity => AccountKind::Subscription,
        };
        (kind, SecretRef(locations))
    }
}
fn fixed(path: &'static str) -> RelativePath {
    RelativePath::try_from(path).expect("a fixed relative path")
}
/// The login in the backend's own directory, `<config>/ID`, which `control ID login` fills.
fn under(backend: Backend) -> RelativePath {
    let directory = PathBuf::from(crate::accounts::Backend::id(backend));
    let path =
        crate::accounts::Backend::login_file(backend).map_or_else(|| directory.clone(), |file| directory.join(file));
    RelativePath::try_from(path).expect("a backend ID is one plain component")
}

/// The node's accounts.json; a missing file is the empty store.
pub(crate) fn read() -> io::Result<Store<Backend>> {
    crate::accounts::read(&crate::config::directory().map_err(io::Error::other)?)
}
/// Saves accounts.json privately; the server picks the change up (`refresh`).
fn write(store: &Store<Backend>) -> io::Result<()> {
    crate::config::write_private("accounts.json", &store.encode()).map_err(config_error)
}
fn config_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        io::Error::new(
            error.kind(),
            "Initialize this node’s configuration with control config init.",
        )
    } else {
        error
    }
}
/// Serialize account changes made by the standalone CLI and operator forms.
fn edit<T>(change: impl FnOnce(Store<Backend>) -> io::Result<T>) -> io::Result<T> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let directory = crate::config::directory().map_err(io::Error::other)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(".accounts.lock"))
        .map_err(config_error)?;
    let metadata = lock.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::getuid() } {
        return Err(io::Error::other(
            "Account configuration lock must be an owner-only regular file.",
        ));
    }
    lock.lock()?;
    change(read()?)
}

pub(crate) fn ensure_account(
    backend: Backend,
    name: &AccountName,
    kind: AccountKind,
) -> io::Result<crate::logins::Account> {
    edit(|store| {
        if let Some(account) = store.get(backend, name) {
            return if account.kind == kind {
                Ok(account)
            } else {
                Err(io::Error::other(
                    "That account uses a different sign-in method. Choose another name.",
                ))
            };
        }
        let entry = crate::accounts::Entry {
            backend,
            name: name.clone(),
            kind,
            cap: None,
            enabled: true,
            label: None,
            agents: Default::default(),
        };
        let changed = store
            .add(entry.clone())
            .map_err(|error| io::Error::other(error.to_string()))?;
        write(&changed)?;
        Ok(entry.into())
    })
}

/// A completed device sign-in may become primary only while the account
/// still holds a subscription credential.
pub(crate) fn primary_codex_subscription(name: &AccountName) -> io::Result<()> {
    edit(|store| {
        let account = store
            .get(Backend::Codex, name)
            .filter(|account| account.kind == AccountKind::Subscription)
            .ok_or_else(|| io::Error::other("The Codex subscription account has changed. Check Providers."))?;
        crate::logins::locate(&account)?;
        write(&store.set_default(Backend::Codex, name)?)
    })
}

/// Reloads accounts.json when it changed on disk since it was read, so
/// `control accounts` changes apply without a restart. An invalid file keeps
/// the accounts already loaded and says why.
pub(crate) fn refresh(state: &crate::store::Store) {
    let Ok(directory) = crate::config::directory() else {
        return;
    };
    refresh_in(state, &directory);
}

fn refresh_in(state: &crate::store::Store, directory: &std::path::Path) {
    let Ok(previous) = state.read(|s| s.runtime.accounts_read) else {
        return;
    };
    let Some((modified, result)) = reload(previous, directory) else {
        return;
    };
    let _ = state.write(|s| {
        // Another refresh may have published while this one was reading.
        if s.runtime.accounts_read != previous {
            return;
        }
        s.runtime.accounts_read = modified;
        match result {
            Ok(store) => s.runtime.accounts = store,
            Err(error) => s.runtime.notice = format!("accounts.json was not reloaded: {error}"),
        }
    });
}

fn reload(
    previous: Option<SystemTime>,
    directory: &std::path::Path,
) -> Option<(Option<SystemTime>, io::Result<Store<Backend>>)> {
    let modified = std::fs::metadata(directory.join("accounts.json"))
        .ok()
        .and_then(|meta| meta.modified().ok());
    if modified == previous {
        return None;
    }
    Some((modified, crate::accounts::read(directory)))
}

pub(crate) fn now() -> UnixSeconds {
    UnixSeconds(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}

/// Queued and running work captured on each account of `backend`: what a pool
/// balances. Finished runs hold nothing.
pub(crate) fn load(runs: &crate::runtime::Runs, backend: Backend) -> impl Fn(&AccountName) -> usize + '_ {
    move |name| {
        runs.iter()
            .filter(|run| run.status.is_active() && run.target.backend == backend && run.target.account == *name)
            .count()
    }
}
/// Whether the account is cooling down, held or due for its probe: what a
/// pool skips.
pub(crate) fn cooling(runtime: &crate::runtime::Runtime, backend: Backend) -> impl Fn(&AccountName) -> bool + '_ {
    move |name| runtime.account_status.cooling(backend, name).is_some()
}

/// What decides whether queued runs are held, read once for a whole listing:
/// the time, and how many attempts occupy each account's slots. The slot
/// counts take one pass over the runs, made only when a hold depends on them
/// (an account with a cap or a due cooldown), so a view with no such queued
/// run pays nothing for them and one with many pays once.
pub(crate) struct Holds<'a> {
    runtime: &'a crate::runtime::Runtime,
    now: UnixSeconds,
    /// No account has a cap and none is cooling: nothing can be held, which
    /// is the usual state, so every hold is answered without a look.
    none: bool,
    running: std::cell::OnceCell<Vec<(Backend, &'a AccountName, usize)>>,
    /// Each account's hold, once asked: it depends only on the account, so
    /// a run on an account already seen costs a lookup in this short list.
    decided: std::cell::RefCell<Vec<(Backend, AccountName, Option<Hold>)>>,
}
impl<'a> Holds<'a> {
    pub(crate) fn of(runtime: &'a crate::runtime::Runtime) -> Self {
        Self {
            runtime,
            now: now(),
            none: !runtime.accounts.capped() && runtime.account_status.is_empty(),
            running: std::cell::OnceCell::new(),
            decided: std::cell::RefCell::default(),
        }
    }
    /// Attempts occupying each account's slots, in one pass. Accounts are few,
    /// so a list beats a map.
    fn running(&self) -> &[(Backend, &'a AccountName, usize)] {
        self.running.get_or_init(|| {
            #[cfg(test)]
            tests::SLOT_COUNTS.with(|counts| counts.set(counts.get() + 1));
            self.runtime
                .runs
                .iter()
                .filter(|run| control_core::scheduling::RunView::occupies_slot(*run))
                .fold(Vec::new(), |mut running, run| {
                    let (backend, account) = (run.target.backend, &run.target.account);
                    match running.iter_mut().find(|(b, a, _)| *b == backend && *a == account) {
                        Some((_, _, count)) => *count += 1,
                        None => running.push((backend, account, 1)),
                    }
                    running
                })
        })
    }
    /// Why `run` may not start on its captured account now: its account runs
    /// as many attempts as its cap allows, is cooling down, or is being
    /// probed. An account no longer in accounts.json starts as it was admitted.
    pub(crate) fn hold(&self, run: &crate::runtime::Run) -> Option<Hold> {
        if self.none {
            return None;
        }
        let target = &run.target;
        let known = |(backend, name, _): &&(Backend, AccountName, Option<Hold>)| {
            *backend == target.backend && *name == target.account
        };
        if let Some((_, _, hold)) = self.decided.borrow().iter().find(known) {
            return hold.clone();
        }
        let hold = self.decide(run);
        self.decided
            .borrow_mut()
            .push((target.backend, target.account.clone(), hold.clone()));
        hold
    }
    fn decide(&self, run: &crate::runtime::Run) -> Option<Hold> {
        let target = &run.target;
        let account = self.runtime.accounts.get(target.backend, &target.account)?;
        let running = || {
            self.running()
                .iter()
                .find(|(backend, name, _)| *backend == target.backend && **name == target.account)
                .map_or(0, |(_, _, count)| *count)
        };
        crate::accounts::may_start(&account, &self.runtime.account_status, running, self.now).err()
    }
    /// Why `run` waits in the queue for its account, when it is queued and
    /// held. Other runs cost nothing.
    pub(crate) fn held(&self, run: &crate::runtime::Run) -> Option<String> {
        (run.status == crate::runtime::RunStatus::Queued)
            .then(|| self.hold(run))
            .flatten()
            .map(|hold| self.reason(&hold, run))
    }
    /// Whether any run could be held, so a listing can skip asking for each.
    pub(crate) fn possible(&self) -> bool {
        !self.none
    }
    /// `hold` on `run`, in the words every interface shows.
    pub(crate) fn reason(&self, hold: &Hold, run: &crate::runtime::Run) -> String {
        held(hold, &run.target, self.now)
    }
}

/// Queued runs newly held by a cooling account, each with the notice to send
/// for it: only the first of its chat and account while none noticed earlier
/// still waits, so a pile of held turns is one message. A run at its cap is
/// ordinary queueing and sends nothing.
pub(crate) fn held_notices(runtime: &crate::runtime::Runtime) -> Vec<(usize, Option<String>)> {
    use crate::runtime::RunStatus;
    let holds = Holds::of(runtime);
    let now = holds.now;
    let key = |run: &crate::runtime::Run| (run.chat_id.clone(), run.target.backend, run.target.account.clone());
    let noticed: Vec<_> = runtime
        .runs
        .iter()
        .filter(|run| run.status == RunStatus::Queued && run.emitted == Some(RunStatus::Queued))
        .map(key)
        .collect();
    runtime
        .runs
        .iter()
        .enumerate()
        .filter(|(_, run)| run.status == RunStatus::Queued && run.emitted.is_none())
        .filter_map(|(index, run)| match holds.hold(run)? {
            hold @ (Hold::Cooling(_) | Hold::Probing) => Some((index, run, held(&hold, &run.target, now))),
            Hold::Cap(_) => None,
        })
        .fold(
            (noticed, Vec::new()),
            |(mut noticed, mut notices), (index, run, text)| {
                let first = !noticed.contains(&key(run));
                if first {
                    noticed.push(key(run));
                }
                notices.push((index, first.then_some(text)));
                (noticed, notices)
            },
        )
        .1
}
/// Why a queued run waits, in the words every interface shows: the chat
/// transcript, the chat MCP, the TUI and a Discord notice.
pub(crate) fn held(hold: &Hold, target: &crate::providers::Target, now: UnixSeconds) -> String {
    let (id, name) = (target.backend.id(), &target.account);
    let clear = format!("Clear on the providers page or run `control accounts clear {id} {name}`.");
    match hold {
        Hold::Cap(cap) => format!("Held: {id} account {name} is running its limit of {cap} at once."),
        Hold::Cooling(until) => format!(
            "Held: {id} account {name} reached its usage limit; retrying at {}. {clear}",
            when(*until, now)
        ),
        Hold::Probing => format!(
            "Held: {id} account {name} reached its usage limit; one turn is checking whether it has lifted. {clear}"
        ),
    }
}
/// A cooling account's state for its line in `control accounts list`,
/// `control BACKEND check` and the providers page, with the turns it holds.
pub(crate) fn note(cooling: &Cooling<Backend>, held: usize, now: UnixSeconds) -> String {
    let state = match cooling.phase(now) {
        Phase::Waiting(until) => format!("cooling until {}", when(until, now)),
        Phase::Due => "cooling: one turn is checking whether the limit has lifted".to_owned(),
    };
    match held {
        0 => state,
        1 => format!("{state}, 1 turn held"),
        _ => format!("{state}, {held} turns held"),
    }
}
/// `14:05 UTC (in 12m)`, with the date when it is another day.
fn when(RetryAt(at): RetryAt, now: UnixSeconds) -> String {
    let date = if at.0 / 86_400 == now.0 / 86_400 {
        String::new()
    } else {
        format!("{} ", crate::intel::date(at.0))
    };
    format!(
        "{date}{:02}:{:02} UTC (in {})",
        at.0 % 86_400 / 3600,
        at.0 % 3600 / 60,
        control_protocol::operator::age(at.0.saturating_sub(now.0))
    )
}
/// One cooling account's note, as the server serves it to the CLI.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Note {
    pub backend: Backend,
    pub account: AccountName,
    pub note: String,
}
/// Every cooling account's note, counting the queued turns it holds.
pub(crate) fn notes(runtime: &crate::runtime::Runtime, now: UnixSeconds) -> Vec<Note> {
    runtime
        .account_status
        .all()
        .map(|cooling| {
            let held = runtime
                .runs
                .iter()
                .filter(|run| {
                    run.status == crate::runtime::RunStatus::Queued
                        && run.target.backend == cooling.backend
                        && run.target.account == cooling.name
                })
                .count();
            Note {
                backend: cooling.backend,
                account: cooling.name.clone(),
                note: note(cooling, held, now),
            }
        })
        .collect()
}

/// Settles the account's cooldown after an attempt on it ended: a usage limit
/// cools it, a probe's ending clears or extends it. The caller saves the state.
pub(crate) fn ended(runtime: &mut crate::runtime::Runtime, attempt: &crate::usage::Attempt, ended: Ended) {
    runtime.account_status = runtime.account_status.ended(
        attempt.backend,
        &attempt.account,
        UnixSeconds(attempt.started_unix),
        ended,
        now(),
    );
}
/// Clears an account's cooldown; its held attempts may start. The caller saves.
pub(crate) fn clear(runtime: &mut crate::runtime::Runtime, backend: Backend, account: &AccountName) {
    runtime.account_status = runtime.account_status.clear(backend, account);
}

/// `control accounts …`, parsed once.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    List { json: bool },
    Add(crate::accounts::Entry<Backend>),
    Remove(Backend, AccountName),
    Default(Backend, AccountName),
    Clear(Backend, AccountName),
    Agents(Backend, AccountName, AgentUse),
}
pub(crate) const USAGE: &str = "Use control accounts list [--json] | add BACKEND NAME [--kind subscription|api-key|cloud] [--cap N] [--label TEXT] [--disabled] [--agents-may-use] | remove BACKEND NAME | default BACKEND NAME | clear BACKEND NAME | agents BACKEND NAME on|off";
impl TryFrom<&[String]> for Command {
    type Error = String;
    fn try_from(args: &[String]) -> Result<Self, String> {
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        let backend = |id: &str| {
            Backend::named(id).ok_or_else(|| {
                let ids = Backend::ALL.map(Backend::id).join(", ");
                format!("Unknown backend {id:?}. Backends: {ids}.")
            })
        };
        let name = |text: &str| AccountName::try_from(text).map_err(|error| format!("Invalid account: {error}."));
        match words.as_slice() {
            [] | ["list"] => Ok(Self::List { json: false }),
            ["--json"] | ["list", "--json"] => Ok(Self::List { json: true }),
            ["remove", id, account] => Ok(Self::Remove(backend(id)?, name(account)?)),
            ["default", id, account] => Ok(Self::Default(backend(id)?, name(account)?)),
            ["clear", id, account] => Ok(Self::Clear(backend(id)?, name(account)?)),
            ["agents", id, account, "on"] => Ok(Self::Agents(backend(id)?, name(account)?, AgentUse::Agents)),
            ["agents", id, account, "off"] => Ok(Self::Agents(backend(id)?, name(account)?, AgentUse::OperatorOnly)),
            ["add", id, account, options @ ..] => {
                let mut entry = crate::accounts::Entry {
                    backend: backend(id)?,
                    name: name(account)?,
                    kind: AccountKind::Subscription,
                    cap: None,
                    enabled: true,
                    label: None,
                    agents: AgentUse::OperatorOnly,
                };
                let mut rest = options;
                while let Some((option, tail)) = rest.split_first() {
                    rest = match (*option, tail) {
                        ("--disabled", tail) => {
                            entry.enabled = false;
                            tail
                        }
                        ("--agents-may-use", tail) => {
                            entry.agents = AgentUse::Agents;
                            tail
                        }
                        ("--kind", [kind, tail @ ..]) => {
                            entry.kind = AccountKind::try_from(*kind).map_err(str::to_owned)?;
                            tail
                        }
                        ("--cap", [cap, tail @ ..]) => {
                            entry.cap = Some(cap.parse().map_err(|_| "--cap is a number from 1 to 255".to_owned())?);
                            tail
                        }
                        ("--label", [label, tail @ ..]) => {
                            entry.label =
                                Some(crate::accounts::Label::try_from((*label).to_owned()).map_err(str::to_owned)?);
                            tail
                        }
                        _ => return Err(USAGE.into()),
                    };
                }
                Ok(Self::Add(entry))
            }
            _ => Err(USAGE.into()),
        }
    }
}
/// Runs `control accounts …`: reads accounts.json, applies the change and
/// saves it privately. A running Control picks the change up by itself. A
/// cooldown is node state, so listing and clearing ask the running server.
pub(crate) fn command(args: &[String]) -> io::Result<()> {
    let command = Command::try_from(args).map_err(io::Error::other)?;
    match &command {
        Command::List { json } => {
            let store = read()?;
            let cooling = live();
            let notes = cooling.as_deref().unwrap_or_default();
            if *json {
                let entries: Vec<serde_json::Value> = Backend::hosted()
                    .flat_map(|backend| listing_json(backend, &store, notes))
                    .collect();
                let body = serde_json::json!({
                    "accounts": entries,
                    "cooldown_error": cooling.as_ref().err(),
                });
                println!("{}", serde_json::to_string_pretty(&body).map_err(io::Error::other)?);
            } else {
                Backend::hosted()
                    .flat_map(|backend| listing(backend, &store, notes))
                    .chain(cooling.as_ref().err().cloned())
                    .for_each(|line| println!("{line}"));
            }
            return Ok(());
        }
        Command::Clear(backend, name) => {
            let store = read()?;
            store
                .get(*backend, name)
                .ok_or_else(|| io::Error::other(format!("{} has no account {name}", backend.id())))?;
            hive()?.clear_account(backend.id(), name.as_str())?;
            println!("Cleared {}+{name}: its held turns may start.", backend.id());
            return Ok(());
        }
        _ => {}
    }
    edit(|store| {
        let changed = match &command {
            Command::Add(entry) => store.add(entry.clone()),
            Command::Remove(backend, name) => store.remove(*backend, name),
            Command::Default(backend, name) => store.set_default(*backend, name),
            Command::Agents(backend, name, agents) => store.set_agents(*backend, name, *agents),
            Command::List { .. } | Command::Clear(..) => unreachable!("read or server action completed above"),
        }?;
        write(&changed)
    })?;
    match command {
        Command::Add(entry) => println!(
            "Added {}+{} ({}). Set it up with {}.",
            entry.backend.id(),
            entry.name,
            entry.kind.as_str(),
            crate::logins::sign_in_command(&entry.clone().into())
        ),
        Command::Remove(backend, name) => println!(
            "Removed {}+{name}. Its login directory was left in place: {}",
            backend.id(),
            crate::logins::directory(backend, &name)?.display()
        ),
        Command::Default(backend, name) => println!(
            "{} now runs on {name} unless a selection names an account.",
            backend.id()
        ),
        Command::Agents(backend, name, agents) => println!(
            "{}+{name}: {}.",
            backend.id(),
            match agents {
                AgentUse::Agents => "agents may use it",
                AgentUse::OperatorOnly => "only the operator chooses it",
            }
        ),
        Command::List { .. } | Command::Clear(..) => {}
    }
    Ok(())
}
fn hive() -> io::Result<control_client::Hive> {
    control_client::Hive::connect_configured()
}
/// The running server's cooling accounts for an account listing; when it
/// cannot be asked, the reason, said once instead of a cooldown that might
/// be missing.
pub(crate) fn live() -> Result<Vec<Note>, String> {
    hive()
        .and_then(|hive| hive.account_notes())
        .and_then(|notes| serde_json::from_value(notes).map_err(io::Error::other))
        .map_err(|error| format!("Cooldowns unknown: {error}"))
}
/// Whether agents may choose an API-key account, as `control accounts list`
/// and the providers page say it; nothing for other kinds, which agents
/// may always use.
pub(crate) fn agent_use(account: &crate::accounts::Account<Backend>) -> Option<&'static str> {
    match (account.kind, account.agents) {
        (AccountKind::ApiKey, AgentUse::Agents) => Some("agents may use"),
        (AccountKind::ApiKey, AgentUse::OperatorOnly) => Some("operator only"),
        (AccountKind::Subscription | AccountKind::Cloud, _) => None,
    }
}
/// One line per account of `backend` for `control accounts list`.
fn listing(backend: Backend, store: &Store<Backend>, cooling: &[Note]) -> Vec<String> {
    let default = store.default_name(backend);
    crate::logins::report(backend, store, cooling)
        .into_iter()
        .zip(store.of(backend))
        .map(|(line, account)| {
            let name = &account.id.name;
            let mut notes = Vec::new();
            if *name == default {
                notes.push("default".to_owned());
            }
            if let Some(cap) = account.cap {
                notes.push(format!("cap {cap}"));
            }
            notes.extend(agent_use(&account).map(str::to_owned));
            if notes.is_empty() {
                line
            } else {
                format!("{line} [{}]", notes.join(", "))
            }
        })
        .collect()
}

/// Structured JSON per account of `backend` for `control accounts list --json`.
fn listing_json(backend: Backend, store: &Store<Backend>, cooling: &[Note]) -> Vec<serde_json::Value> {
    let default = store.default_name(backend);
    crate::logins::report(backend, store, cooling)
        .into_iter()
        .zip(store.of(backend))
        .map(|(status, account)| {
            serde_json::json!({
                "backend": backend.id(),
                "name": account.id.name.as_str(),
                "kind": account.kind.as_str(),
                "enabled": account.enabled,
                "default": account.id.name == default,
                "cap": account.cap,
                "label": account.label.as_ref().map(|l| l.as_str()),
                "agent_use": agent_use(&account),
                "status": status,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
