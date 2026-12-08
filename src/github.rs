//! Scoped GitHub publication. The trusted broker consumes a private credential;
//! models select immutable outputs, never a remote, token, host path or Git command.
use crate::runtime::RunStatus;
use crate::store::Store;
use crate::{
    State,
    identity::{Action, Actor},
    usage::Attempt,
};
use control_effect::spawn::Spawner;
use control_journal::snapshot::Part;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

static PUBLICATION: Mutex<()> = Mutex::new(());
pub(crate) mod inspection;
pub(crate) mod operations;
pub(crate) mod web;

/// Default vault secret names offered in the `/github` setup UI.
pub(crate) const DEFAULT_TOKEN_SECRET: &str = "github-api-token";
pub(crate) const DEFAULT_SSH_SECRET: &str = "git-ssh-key";
const MAX_REPOSITORIES: usize = 32;

/// How the trusted GitHub adapter obtains its bearer token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialSource {
    Vault(control_secrets::SecretName),
    File(PathBuf),
}

/// An additional authorized GitHub repository sharing the node's default vault
/// credentials unless per-repository secret names are specified.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepositoryBinding {
    pub repository: String,
    pub base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_secret: Option<String>,
    #[serde(default)]
    pub allow_merge: bool,
    #[serde(default)]
    pub allow_dispatch: bool,
}

/// A resolved authorized repository binding with effective credentials and permissions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRepository {
    pub repository: String,
    pub base: String,
    pub credential: CredentialSource,
    pub ssh_secret: Option<String>,
    pub allow_merge: bool,
    pub allow_dispatch: bool,
    pub primary: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub repository: String,
    pub source_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_secret: Option<String>,
    pub base: String,
    #[serde(default)]
    pub allow_merge: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_dispatch: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryBinding>,
}

impl Configuration {
    /// Resolves the single active bearer-token source, rejecting ambiguous or missing configs.
    pub fn credential(&self) -> io::Result<CredentialSource> {
        match (&self.token_secret, &self.token_file) {
            (Some(secret), None) => control_secrets::SecretName::try_from(secret.as_str())
                .map(CredentialSource::Vault)
                .map_err(|_| io::Error::other("Invalid GitHub token vault secret name")),
            (None, Some(path)) => Ok(CredentialSource::File(path.clone())),
            (Some(_), Some(_)) => Err(io::Error::other(
                "Configure either token_secret (vault) or token_file, not both",
            )),
            (None, None) => Err(io::Error::other(
                "GitHub binding requires a vault token_secret or private token_file",
            )),
        }
    }

    /// Resolves the bearer-token source for a repository, using its vault override
    /// when configured and otherwise inheriting the primary binding's credential.
    pub fn credential_for(&self, token_secret_override: Option<&str>) -> io::Result<CredentialSource> {
        match token_secret_override.filter(|s| !s.is_empty()) {
            Some(secret) => control_secrets::SecretName::try_from(secret)
                .map(CredentialSource::Vault)
                .map_err(|_| io::Error::other("Invalid GitHub token vault secret name")),
            None => self.credential(),
        }
    }

    pub fn ssh_key_secret(&self) -> io::Result<Option<control_secrets::SecretName>> {
        self.ssh_secret
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|name| {
                control_secrets::SecretName::try_from(name)
                    .map_err(|_| io::Error::other("Invalid Git SSH key vault secret name"))
            })
            .transpose()
    }

    /// Every authorized repository in this binding (primary first), with unset
    /// per-repository secret overrides inherited from the primary configuration.
    pub fn authorized_repositories(&self) -> Vec<RepositoryBinding> {
        let mut all = Vec::with_capacity(1 + self.repositories.len());
        all.push(RepositoryBinding {
            repository: self.repository.clone(),
            base: self.base.clone(),
            token_secret: self.token_secret.clone(),
            ssh_secret: self.ssh_secret.clone(),
            allow_merge: self.allow_merge,
            allow_dispatch: self.allow_dispatch,
        });
        for binding in &self.repositories {
            all.push(RepositoryBinding {
                repository: binding.repository.clone(),
                base: binding.base.clone(),
                token_secret: binding.token_secret.clone().or_else(|| self.token_secret.clone()),
                ssh_secret: binding.ssh_secret.clone().or_else(|| self.ssh_secret.clone()),
                allow_merge: binding.allow_merge,
                allow_dispatch: binding.allow_dispatch,
            });
        }
        all
    }

    /// Resolves an optional target repository against the explicitly authorized list,
    /// falling back to the primary repository when omitted and inheriting default
    /// vault credentials when per-repository overrides are unset.
    pub fn resolve_repository(&self, target: Option<&str>) -> io::Result<ResolvedRepository> {
        let primary = || -> io::Result<ResolvedRepository> {
            Ok(ResolvedRepository {
                repository: self.repository.clone(),
                base: self.base.clone(),
                credential: self.credential()?,
                ssh_secret: self.ssh_secret.clone(),
                allow_merge: self.allow_merge,
                allow_dispatch: self.allow_dispatch,
                primary: true,
            })
        };
        let Some(target) = target else {
            return primary();
        };
        if !repository(target) {
            return Err(io::Error::other("Invalid repository; expected OWNER/REPO"));
        }
        if target.eq_ignore_ascii_case(&self.repository) {
            return primary();
        }
        if let Some(binding) = self
            .repositories
            .iter()
            .find(|entry| entry.repository.eq_ignore_ascii_case(target))
        {
            return Ok(ResolvedRepository {
                repository: binding.repository.clone(),
                base: binding.base.clone(),
                credential: self.credential_for(binding.token_secret.as_deref())?,
                ssh_secret: binding.ssh_secret.clone().or_else(|| self.ssh_secret.clone()),
                allow_merge: binding.allow_merge,
                allow_dispatch: binding.allow_dispatch,
                primary: false,
            });
        }
        Err(io::Error::other(format!(
            "Repository '{target}' is not authorized in Control's GitHub configuration; add it at /github or with control github add-repo"
        )))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    pub repository: String,
    pub source_root: PathBuf,
    pub commit: String,
    pub baseline: String,
}
crate::application::status_text::status_enum! {
    /// How far a pull request publication got, saved as its snake_case name.
    pub enum PublicationStatus {
        Preparing = "preparing",
        BranchCreated = "branch_created",
        Opened = "opened",
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Publication {
    pub run: String,
    pub artifact: String,
    pub repository: String,
    pub branch: String,
    pub base: String,
    pub base_commit: String,
    pub tree: Option<String>,
    pub commit: Option<String>,
    pub url: Option<String>,
    pub status: PublicationStatus,
    pub title: String,
    pub body: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub run_id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
}
fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn repository(value: &str) -> bool {
    let parts: Vec<_> = value.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.len() <= 100
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}
fn branch(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && !value.contains("..")
        && !value.ends_with(['/', '.', ' '])
        && !value.starts_with(['/', '.'])
        && value
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock"))
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_/ .".contains(&b))
        && !value.contains(' ')
}
fn read_private(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    crate::config::read_regular(
        path,
        usize::try_from(limit).map_err(|_| io::Error::other("Invalid file limit"))?,
        true,
    )
    .map_err(|_| io::Error::other("GitHub configuration and credentials must be bounded private regular files"))
}
fn configuration() -> io::Result<Option<Configuration>> {
    let path = crate::config::directory()
        .map_err(io::Error::other)?
        .join("github.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let value: Configuration = serde_json::from_slice(&read_private(&path, 16384)?)
        .map_err(|_| io::Error::other("Invalid github.json configuration"))?;
    validate_configuration(&value)?;
    Ok(Some(value))
}
fn validate_binding(binding: &RepositoryBinding) -> io::Result<()> {
    if !repository(&binding.repository) || !branch(&binding.base) {
        return Err(io::Error::other(
            "Repository binding requires OWNER/REPO and a valid base branch",
        ));
    }
    if let Some(secret) = binding.token_secret.as_deref()
        && (secret.is_empty() || control_secrets::SecretName::try_from(secret).is_err())
    {
        return Err(io::Error::other("Invalid GitHub token vault secret name"));
    }
    if let Some(secret) = binding.ssh_secret.as_deref()
        && (secret.is_empty() || control_secrets::SecretName::try_from(secret).is_err())
    {
        return Err(io::Error::other("Invalid Git SSH key vault secret name"));
    }
    Ok(())
}

pub(crate) fn add_repository(config: &mut Configuration, mut binding: RepositoryBinding) -> io::Result<()> {
    binding.repository = binding.repository.trim().to_owned();
    binding.base = binding.base.trim().to_owned();
    binding.token_secret = binding
        .token_secret
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    binding.ssh_secret = binding
        .ssh_secret
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    validate_binding(&binding)?;
    if binding.repository.eq_ignore_ascii_case(&config.repository) {
        return Err(io::Error::other(
            "Repository is already configured as the primary repository; edit the primary binding instead",
        ));
    }
    if let Some(existing) = config
        .repositories
        .iter_mut()
        .find(|entry| entry.repository.eq_ignore_ascii_case(&binding.repository))
    {
        *existing = binding;
        return Ok(());
    }
    if config.repositories.len() >= MAX_REPOSITORIES {
        return Err(io::Error::other(
            "Too many authorized GitHub repositories configured (limit 32)",
        ));
    }
    config.repositories.push(binding);
    Ok(())
}

pub(crate) fn remove_repository(config: &mut Configuration, target: &str) -> io::Result<()> {
    let target = target.trim();
    if !repository(target) {
        return Err(io::Error::other("Invalid repository; expected OWNER/REPO"));
    }
    if target.eq_ignore_ascii_case(&config.repository) {
        return Err(io::Error::other(
            "Cannot remove the primary repository binding; edit it instead",
        ));
    }
    let Some(pos) = config
        .repositories
        .iter()
        .position(|entry| entry.repository.eq_ignore_ascii_case(target))
    else {
        return Err(io::Error::other("Repository binding not found"));
    };
    config.repositories.remove(pos);
    Ok(())
}

fn validate_configuration(value: &Configuration) -> io::Result<()> {
    if !repository(&value.repository) || !branch(&value.base) || !value.source_root.is_absolute() {
        return Err(io::Error::other(
            "GitHub binding requires owner/repository, a valid base branch and an absolute source root",
        ));
    }
    let root = crate::config::source_root()?;
    if root != value.source_root {
        return Err(io::Error::other(
            "GitHub source must match the authorized improvement root",
        ));
    }
    if value.repositories.len() > MAX_REPOSITORIES {
        return Err(io::Error::other(
            "Too many authorized GitHub repositories configured (limit 32)",
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(1 + value.repositories.len());
    seen.insert(value.repository.to_ascii_lowercase());
    for binding in &value.repositories {
        validate_binding(binding)?;
        if !seen.insert(binding.repository.to_ascii_lowercase()) {
            return Err(io::Error::other("Duplicate GitHub repository binding"));
        }
    }
    let _ = value.ssh_key_secret()?;
    match value.credential()? {
        CredentialSource::Vault(_) => Ok(()),
        CredentialSource::File(path) => {
            if !path.is_absolute() {
                return Err(io::Error::other("GitHub token_file must be an absolute path"));
            }
            let credential = path
                .canonicalize()
                .map_err(|_| io::Error::other("GitHub credential reference is unavailable"))?;
            if credential.starts_with(&root)
                || credential.starts_with(crate::config::state_directory().map_err(io::Error::other)?)
            {
                return Err(io::Error::other("GitHub credentials must be outside source and state"));
            }
            Ok(())
        }
    }
}

pub(crate) fn save_configuration(value: &Configuration) -> io::Result<()> {
    validate_configuration(value)?;
    if let CredentialSource::File(path) = value.credential()? {
        // Metadata only during setup. Only the API adapter consumes the credential.
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(&path).map_err(|_| io::Error::other("Credential file is unavailable"))?;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 || meta.len() > 4096 {
            return Err(io::Error::other(
                "Credential must be a private regular file, at most 4 KiB",
            ));
        }
    }
    crate::config::write_private("github.json", &serde_json::to_vec_pretty(value)?)?;
    refresh_availability();
    Ok(())
}

pub fn cli(args: &[String]) -> io::Result<()> {
    const CHECKOUT_USAGE: &str = "control github allow-checkout OWNER/REPO --secret NAME";
    const OPEN_PR_USAGE: &str = "control github open-pr --head BRANCH --title TITLE [--body TEXT] [--base BRANCH] [--draft] [--repo OWNER/REPO]";
    const MERGE_USAGE: &str =
        "control github merge PR_NUMBER --sha 40_HEX_SHA [--repo OWNER/REPO] [--method squash|merge|rebase]";
    const DISPATCH_USAGE: &str =
        "control github dispatch WORKFLOW [--repo OWNER/REPO] [--ref REF] [--input KEY=VAL]...";
    const ADD_REPO_USAGE: &str = "control github add-repo OWNER/REPO [--base main] [--token-secret NAME] [--ssh-secret NAME] [--allow-merge] [--allow-dispatch]";
    const REMOVE_REPO_USAGE: &str = "control github remove-repo OWNER/REPO";
    if args.first().map(String::as_str) == Some("allow-checkout") {
        if let [_, repository, flag, secret] = args
            && flag == "--secret"
        {
            return crate::projects::configure_github_checkout(repository, secret);
        }
        return Err(io::Error::other(CHECKOUT_USAGE));
    }
    if args.first().map(String::as_str) == Some("add-repo") {
        let repo = args
            .get(1)
            .filter(|s| !s.starts_with('-'))
            .ok_or_else(|| io::Error::other(ADD_REPO_USAGE))?;
        let rest = &args[2..];
        let mut base = "main".to_owned();
        let mut token_secret = None;
        let mut ssh_secret = None;
        let mut allow_merge = false;
        let mut allow_dispatch = false;
        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "--base" => {
                    base = rest.get(i + 1).ok_or_else(|| io::Error::other(ADD_REPO_USAGE))?.clone();
                    i += 2;
                }
                "--token-secret" => {
                    token_secret = Some(rest.get(i + 1).ok_or_else(|| io::Error::other(ADD_REPO_USAGE))?.clone());
                    i += 2;
                }
                "--ssh-secret" => {
                    ssh_secret = Some(rest.get(i + 1).ok_or_else(|| io::Error::other(ADD_REPO_USAGE))?.clone());
                    i += 2;
                }
                "--allow-merge" => {
                    allow_merge = true;
                    i += 1;
                }
                "--allow-dispatch" => {
                    allow_dispatch = true;
                    i += 1;
                }
                _ => return Err(io::Error::other(ADD_REPO_USAGE)),
            }
        }
        let mut config = configuration()?.ok_or_else(|| {
            io::Error::other("Configure a primary GitHub repository first with control github configure")
        })?;
        add_repository(
            &mut config,
            RepositoryBinding {
                repository: repo.clone(),
                base: base.clone(),
                token_secret,
                ssh_secret,
                allow_merge,
                allow_dispatch,
            },
        )?;
        save_configuration(&config)?;
        println!(
            "Authorized GitHub repository {} (base: {}, merge: {}, dispatch: {}).",
            repo, base, allow_merge, allow_dispatch
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("remove-repo") {
        let [_, repo] = args else {
            return Err(io::Error::other(REMOVE_REPO_USAGE));
        };
        let mut config = configuration()?.ok_or_else(|| {
            io::Error::other("Configure a primary GitHub repository first with control github configure")
        })?;
        remove_repository(&mut config, repo)?;
        save_configuration(&config)?;
        println!("Removed GitHub repository binding for {repo}.");
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("merge") {
        let option = |name: &str| args.windows(2).find(|p| p[0] == name).map(|p| p[1].clone());
        let pull_request: u32 = args
            .get(1)
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| io::Error::other(MERGE_USAGE))?;
        let expected_head_sha = option("--sha").ok_or_else(|| io::Error::other(MERGE_USAGE))?;
        let method = option("--method").unwrap_or_else(|| "squash".into());
        let mut payload = json!({
            "pull_request": pull_request,
            "expected_head_sha": expected_head_sha,
            "method": method,
        });
        if let Some(repo) = option("--repo").or_else(|| option("--repository")) {
            payload["repository"] = json!(repo);
        }
        let result = control_client::Hive::connect_configured()?.tool("control.github.merge_pr", payload)?;
        println!("{}", serde_json::to_string_pretty(&result).map_err(io::Error::other)?);
        return Ok(());
    }
    if args.first().map(String::as_str) != Some("configure") {
        println!(
            "control github configure --repository OWNER/REPO (--token-secret NAME | --token-file /private/path) [--ssh-secret NAME] [--base main] [--allow-merge] [--allow-dispatch]\nBinds GitHub tools to the configured improvement source. Merge and workflow dispatch are disabled unless explicitly enabled. Credential contents are never displayed.\n{ADD_REPO_USAGE}\nAuthorize an additional repository sharing the configured vault credentials.\n{REMOVE_REPO_USAGE}\nRemove an additional authorized repository.\n{OPEN_PR_USAGE}\nOpen a pull request (or return an already-open PR) on an authorized repository.\n{MERGE_USAGE}\nSquash-merge (or merge/rebase) an open non-draft PR against the bound base branch.\n{DISPATCH_USAGE}\nDispatch a GitHub Actions workflow on an authorized repository.\n{CHECKOUT_USAGE}\nAuthorize vault-backed checkout for a single repository. In chat, use /open github:OWNER/REPO."
        );
        return Ok(());
    }
    let option = |name: &str| args.windows(2).find(|p| p[0] == name).map(|p| p[1].clone());
    let token_secret = option("--token-secret");
    let token_file = option("--token-file").map(PathBuf::from);
    if token_secret.is_none() && token_file.is_none() {
        return Err(io::Error::other(
            "Supply --token-secret NAME (recommended, stored in vault) or --token-file /private/path",
        ));
    }
    let repo = option("--repository").ok_or_else(|| io::Error::other("Supply --repository OWNER/REPO"))?;
    let repositories = configuration()
        .ok()
        .flatten()
        .map(|existing| {
            existing
                .repositories
                .into_iter()
                .filter(|entry| !entry.repository.eq_ignore_ascii_case(&repo))
                .collect()
        })
        .unwrap_or_default();
    let value = Configuration {
        repository: repo,
        source_root: crate::config::source_root()?,
        token_file,
        token_secret,
        ssh_secret: option("--ssh-secret"),
        base: option("--base").unwrap_or_else(|| "main".into()),
        allow_merge: args.iter().any(|arg| arg == "--allow-merge"),
        allow_dispatch: args.iter().any(|arg| arg == "--allow-dispatch"),
        repositories,
    };
    save_configuration(&value)?;
    println!(
        "GitHub tools configured for {}. Merge permission: {}. Dispatch permission: {}.",
        value.repository, value.allow_merge, value.allow_dispatch
    );
    Ok(())
}
pub fn inherit(runs: &crate::runtime::Runs, parent: Option<&str>) -> Option<Box<Source>> {
    let parent = parent?;
    runs.iter()
        .filter(|r| r.action == Action::Improve)
        .flat_map(|r| &r.attempts)
        .find(|a| a.artifact.as_deref() == Some(parent))
        .and_then(|a| a.github_source.clone())
}
/// `spawner` reads each source Git command's output while it runs.
pub fn prepare(spawner: &Spawner, attempt: &mut Attempt, baseline: &Path) -> io::Result<()> {
    if attempt.github_source.is_some() {
        return Ok(());
    }
    let Some(config) = configuration()? else {
        return Ok(());
    };
    let id = format!(
        "github-base-{}",
        attempt
            .workspace_id
            .as_deref()
            .ok_or_else(|| io::Error::other("Missing attempt identity"))?
    );
    let manifest = crate::artifacts::publish(baseline, &id)?;
    let paths: Vec<_> = manifest.files.iter().map(|entry| entry.path.as_str()).collect();
    let commit = verify_source(spawner, &config.source_root, &paths, |path| {
        crate::artifacts::read(&manifest, path)
    })?;
    attempt.github_source = Some(Box::new(Source {
        repository: config.repository,
        source_root: config.source_root,
        commit,
        baseline: id,
    }));
    Ok(())
}
// This Git process only inspects the operator-bound checkout, never agent files.
fn source_git(spawner: &Spawner, root: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut command = std::process::Command::new("git");
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    bounded_output(spawner, command, LIMIT, SOURCE_GIT_TIMEOUT)
}
/// Guards against a hung Git (a stuck lock or filesystem), not a slow one.
/// It was 5 s, which a loaded machine exceeds: the Nix package build runs the
/// whole test suite on every core while these tests spawn several Git
/// processes each, and process start alone can take seconds there.
const SOURCE_GIT_TIMEOUT: Duration = Duration::from_secs(60);
fn bounded_output(
    spawner: &Spawner,
    mut command: std::process::Command,
    limit: u64,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let mut child = command
        .spawn()
        .map_err(|_| io::Error::other("Cannot capture the source Git revision"))?;
    let reader = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing Git output"))?;
    let (output, status) = spawner.alongside(
        move || {
            let mut bytes = Vec::new();
            reader.take(limit + 1).read_to_end(&mut bytes).map(|_| bytes)
        },
        || {
            let started = std::time::Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Ok(s),
                    Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
                    // Killing the child closes its pipe, so the reader ends too.
                    waited => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(waited
                            .err()
                            .unwrap_or_else(|| io::Error::other("Source revision lookup timed out")));
                    }
                }
            }
        },
    );
    let status = status?;
    let bytes = output.map_err(|_| io::Error::other("Git output reader stopped"))??;
    if !status.success() || bytes.len() as u64 > limit {
        return Err(io::Error::other("Source Git inspection failed or exceeded its bound"));
    }
    Ok(bytes)
}
fn verify_source(
    spawner: &Spawner,
    root: &Path,
    paths: &[&str],
    mut read: impl FnMut(&str) -> io::Result<Vec<u8>>,
) -> io::Result<String> {
    let head = source_git(spawner, root, &["rev-parse", "--verify", "HEAD"])?;
    let commit = std::str::from_utf8(&head).unwrap_or("").trim();
    if !sha(commit) {
        return Err(io::Error::other("Source must have a committed Git baseline"));
    }
    let clean = || -> io::Result<()> {
        if !source_git(spawner, root, &["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty() {
            return Err(io::Error::other(
                "GitHub publication requires a clean committed source checkout; commit or move local changes, then start a fresh improvement",
            ));
        }
        Ok(())
    };
    clean()?;
    let listing = source_git(spawner, root, &["ls-tree", "-rz", "--full-tree", commit])?;
    let mut objects = BTreeMap::new();
    for record in listing.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = std::str::from_utf8(record).map_err(|_| io::Error::other("Source Git paths must be UTF-8"))?;
        let (metadata, path) = record
            .split_once('\t')
            .ok_or_else(|| io::Error::other("Invalid Git tree"))?;
        let fields: Vec<_> = metadata.split_whitespace().collect();
        if fields.len() != 3 {
            return Err(io::Error::other("Invalid Git tree"));
        }
        objects.insert(path, (fields[0], fields[1], fields[2]));
    }
    // Status omits ignored files. Verify every included snapshot file against
    // the pinned Git object instead of silently trusting ignored dependencies.
    for path in paths {
        let Some((mode, kind, hash)) = objects.get(path) else {
            return Err(io::Error::other(
                "Source baseline contains an uncommitted or ignored input; commit it or exclude it before starting an improvement",
            ));
        };
        let bytes = read(path)?;
        if !matches!(*mode, "100644" | "100755") || *kind != "blob" || git_blob(&bytes) != *hash {
            return Err(io::Error::other(
                "Source baseline differs from its committed Git objects; refresh the checkout and start a fresh improvement",
            ));
        }
    }
    clean()?;
    if source_git(spawner, root, &["rev-parse", "--verify", "HEAD"])? != head {
        return Err(io::Error::other(
            "Source revision changed during capture; start a fresh improvement",
        ));
    }
    Ok(commit.into())
}
pub fn definition() -> Value {
    json!({
        "name": "control_github_open_pr",
        "description": concat!(
            "Publish a completed successful improvement checkpoint to the operator-bound GitHub repository and open a ",
            "draft pull request. Uses private broker credentials; never merges, force-pushes, edits the host checkout ",
            "or accepts arbitrary destinations. Select a previous completed improvement run in this chat."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_id": {"type": "string"},
                "title": {"type": "string", "maxLength": 200},
                "body": {"type": "string", "maxLength": 16000}
            },
            "required": ["run_id", "title"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}
    })
}
fn validate_input(input: &Input) -> io::Result<()> {
    if !crate::chat::valid_id(&input.run_id)
        || input.title.trim().is_empty()
        || input.title.len() > 200
        || input.title.contains(['\n', '\r'])
        || input.body.len() > 16000
    {
        return Err(io::Error::other(
            "Expected a completed run, a short title and optional bounded description",
        ));
    }
    Ok(())
}
fn selected(
    chats: &[Part<crate::chat::Session>],
    runs: &crate::runtime::Runs,
    chat: &str,
    input: &Input,
) -> io::Result<(Attempt, Actor)> {
    validate_input(input)?;
    let session = chats
        .iter()
        .find(|c| c.id == chat)
        .ok_or_else(|| io::Error::other("Chat not found"))?;
    crate::identity::authorize(&session.actor, Action::Improve).map_err(io::Error::other)?;
    let run = runs
        .get(&input.run_id)
        .filter(|r| {
            r.chat_id.as_deref() == Some(chat)
                && r.actor == session.actor
                && r.action == Action::Improve
                && r.status == RunStatus::Completed
        })
        .ok_or_else(|| io::Error::other("Select a completed improvement in this chat"))?;
    if crate::delegation::is_judge(run) {
        return Err(io::Error::other("Judge runs cannot publish improvements"));
    }
    let attempt = run
        .attempts
        .last()
        .filter(|a| {
            a.status == crate::usage::AttemptStatus::Completed
                && !a.review_only
                && a.github_source.is_some()
                && a.artifact.is_some()
        })
        .ok_or_else(|| {
            io::Error::other(
                "This run has no captured GitHub source/checkpoint; configure GitHub and start a new improvement",
            )
        })?;
    Ok((attempt.clone(), run.actor.clone()))
}
#[derive(Clone)]
struct Change {
    path: String,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
}
fn changes(source: &Source, artifact: &str) -> io::Result<Vec<Change>> {
    let before = crate::artifacts::manifest(&source.baseline)?;
    let after = crate::artifacts::manifest(artifact)?;
    if !before.omitted.is_empty() || !after.omitted.is_empty() {
        return Err(io::Error::other("Cannot publish an incomplete checkpoint"));
    }
    let mut paths = BTreeMap::new();
    for entry in &before.files {
        paths.insert(entry.path.clone(), (Some(entry.sha256.clone()), None));
    }
    for entry in &after.files {
        paths.entry(entry.path.clone()).or_insert((None, None)).1 = Some(entry.sha256.clone());
    }
    let mut result = Vec::new();
    let mut bytes = 0;
    for (path, (old, new)) in paths {
        if old == new {
            continue;
        }
        if result.len() >= 64 {
            return Err(io::Error::other("GitHub publication is limited to 64 changed files"));
        }
        let old = old.map(|_| crate::artifacts::read(&before, &path)).transpose()?;
        let new = new.map(|_| crate::artifacts::read(&after, &path)).transpose()?;
        bytes += new.as_ref().map_or(0, Vec::len);
        if bytes > 512 * 1024 {
            return Err(io::Error::other(
                "GitHub publication exceeds the 512 KiB changed-content limit",
            ));
        }
        if new.as_ref().is_some_and(|b| std::str::from_utf8(b).is_err()) {
            return Err(io::Error::other("This publisher supports text changes only"));
        }
        result.push(Change { path, old, new });
    }
    if result.is_empty() {
        return Err(io::Error::other("No changes to publish"));
    }
    Ok(result)
}
fn git_blob(bytes: &[u8]) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    context.update(format!("blob {}\0", bytes.len()).as_bytes());
    context.update(bytes);
    context.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
}
trait Api {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value>;
    fn post_no_content(&self, _path: &str, _body: Value) -> io::Result<()> {
        Err(io::Error::other("No-content POST is not supported by this API client"))
    }
}
/// Reads an Everyday or unlocked Standard secret from the node vault, passing
/// its `Secret` directly to `use_secret` without persisting plaintext.
pub(crate) fn with_vault_secret<T>(
    secrets: &crate::node_secrets::NodeSecrets,
    name: &control_secrets::SecretName,
    use_secret: impl FnOnce(&control_secrets::Secret) -> io::Result<T>,
) -> io::Result<T> {
    use control_secrets::{Tier, UnixSeconds, Unlock};
    let store = secrets
        .store()
        .ok_or_else(|| io::Error::other("Secrets vault is unavailable. Open /secrets to initialize or recover it."))?;
    let tier = store
        .list()
        .map_err(io::Error::other)?
        .into_iter()
        .find(|(entry_name, _)| entry_name == name)
        .map(|(_, entry)| entry.tier)
        .ok_or_else(|| {
            io::Error::other(format!(
                "Vault secret '{}' was not found. Add it at /github or /secrets.",
                name.as_str()
            ))
        })?;
    let now = UnixSeconds(crate::config::unix_seconds());
    match tier {
        Tier::Everyday => {
            let (outcome, _) = store
                .with_secret(name, Unlock::Everyday, now, use_secret)
                .map_err(io::Error::other)?;
            outcome
        }
        Tier::Standard => {
            let (outcome, _) = secrets
                .with_standard(now, |store, session| {
                    store.with_secret(name, Unlock::Standard(session), now, use_secret)
                })
                .map_err(|err| match err {
                    control_secrets::Error::Locked => io::Error::other(
                        "Secrets vault is locked for Standard secrets. Unlock it on /github or /secrets first.",
                    ),
                    other => io::Error::other(other),
                })?;
            outcome
        }
        Tier::Guarded => Err(io::Error::other(
            "Guarded vault secrets require per-use hardware approval; store this credential in Everyday or Standard tier.",
        )),
    }
}

/// Validates that a vault-stored SSH key looks like a PEM/OpenSSH private key
/// and never exceeds 64 KiB.
pub(crate) fn validate_ssh_private_key(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty() || bytes.len() > 64 * 1024 {
        return Err("SSH private key must be between 1 byte and 64 KiB.");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "SSH private key must be UTF-8 text.")?;
    let trimmed = text.trim();
    if trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----") && trimmed.contains("-----END ") {
        Ok(())
    } else {
        Err("Expected a PEM/OpenSSH private key block (-----BEGIN ... PRIVATE KEY-----).")
    }
}

/// Ephemeral `0600` key file inside a `0700` temp dir; overwritten with zeros
/// and unlinked on `Drop` so vault SSH keys never linger on disk.
pub(crate) struct EphemeralSshKey {
    dir: PathBuf,
    path: PathBuf,
    len: usize,
}

impl EphemeralSshKey {
    pub(crate) fn materialize(bytes: &[u8]) -> io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        validate_ssh_private_key(bytes).map_err(io::Error::other)?;
        // Normalize browser `<textarea>` CRLF line endings so OpenSSH parses keys cleanly.
        let mut normalized = zeroize::Zeroizing::new(Vec::with_capacity(bytes.len() + 1));
        for &b in bytes {
            if b != b'\r' {
                normalized.push(b);
            }
        }
        if !normalized.ends_with(b"\n") {
            normalized.push(b'\n');
        }
        let len = normalized.len();
        let mut nonce = [0u8; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let suffix: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let parent = crate::config::state("ssh-ephemeral").unwrap_or_else(|_| std::env::temp_dir());
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(&parent);
        let dir = parent.join(format!("k-{suffix}"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("id");
        // Construct the guard before writing so `Drop` always scrubs/unlinks on partial failure.
        let guard = Self {
            dir,
            path: path.clone(),
            len,
        };
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        file.write_all(&normalized)?;
        file.sync_all()?;
        Ok(guard)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for EphemeralSshKey {
    fn drop(&mut self) {
        if let Ok(mut file) = fs::OpenOptions::new().write(true).open(&self.path) {
            let zeros = vec![0u8; self.len];
            let _ = file.write_all(&zeros);
            let _ = file.sync_all();
        }
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Runs a trusted host Git operation with a vault-stored SSH private key
/// materialized only for the duration of `run` and zeroized on drop.
/// Releases `NodeSecrets` lock and zeroizes the in-memory `Secret` BEFORE invoking `run`.
#[allow(dead_code)]
pub(crate) fn with_vault_ssh_key<T>(
    secrets: &crate::node_secrets::NodeSecrets,
    name: &control_secrets::SecretName,
    run: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let key = with_vault_secret(secrets, name, |secret| EphemeralSshKey::materialize(secret.expose()))?;
    run(key.path())
}

struct Rest {
    repository: String,
    client: reqwest::blocking::Client,
    authorization: reqwest::header::HeaderValue,
}
impl Rest {
    fn new(secrets: &crate::node_secrets::NodeSecrets, config: &Configuration) -> io::Result<Self> {
        Self::for_target(secrets, &config.repository, &config.credential()?)
    }

    fn for_repository(secrets: &crate::node_secrets::NodeSecrets, target: &ResolvedRepository) -> io::Result<Self> {
        Self::for_target(secrets, &target.repository, &target.credential)
    }

    fn for_target(
        secrets: &crate::node_secrets::NodeSecrets,
        repository: &str,
        credential: &CredentialSource,
    ) -> io::Result<Self> {
        let build = |raw: &[u8]| -> io::Result<reqwest::header::HeaderValue> {
            let token = std::str::from_utf8(raw)
                .map_err(|_| io::Error::other("Invalid GitHub credential"))?
                .trim();
            if token.is_empty() || token.contains(char::is_whitespace) {
                return Err(io::Error::other("Invalid GitHub credential"));
            }
            let header = zeroize::Zeroizing::new(format!("Bearer {token}"));
            let mut authorization = reqwest::header::HeaderValue::from_str(&header)
                .map_err(|_| io::Error::other("Invalid GitHub credential"))?;
            authorization.set_sensitive(true);
            Ok(authorization)
        };
        let authorization = match credential {
            CredentialSource::Vault(name) => with_vault_secret(secrets, name, |secret| build(secret.expose()))?,
            CredentialSource::File(path) => {
                let bytes = zeroize::Zeroizing::new(read_private(path, 4096)?);
                build(&bytes)?
            }
        };
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| io::Error::other("Cannot initialize GitHub client"))?;
        Ok(Self {
            repository: repository.to_owned(),
            client,
            authorization,
        })
    }

    fn send_request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<reqwest::blocking::Response> {
        if !path.starts_with(&format!("/repos/{}/", self.repository))
            || !["GET", "POST", "PATCH", "PUT"].contains(&method)
        {
            return Err(io::Error::other(
                "GitHub request is outside the configured repository capability",
            ));
        }
        let method =
            reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| io::Error::other("Invalid API method"))?;
        let mut request = self
            .client
            .request(method, format!("https://api.github.com{path}"))
            .header("Authorization", self.authorization.clone())
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
            .header("User-Agent", "control");
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().map_err(|_| {
            io::Error::other("GitHub request outcome is unknown; inspect remote state before any explicit retry")
        })
    }
}
impl Api for Rest {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value> {
        let response = self.send_request(method, path, body)?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Ok(Value::Null);
        }
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "GitHub rejected the request (HTTP {}); check permissions, branch rules and current remote state",
                status.as_u16()
            )));
        }
        let mut bytes = Vec::new();
        response
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| io::Error::other("Could not read GitHub response"))?;
        if bytes.len() > 1024 * 1024 {
            return Err(io::Error::other("GitHub response exceeds its bound"));
        }
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("Invalid GitHub response"))
    }

    fn post_no_content(&self, path: &str, body: Value) -> io::Result<()> {
        let response = self.send_request("POST", path, Some(body))?;
        let status = response.status();
        if is_dispatch_accepted(status.as_u16()) {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "GitHub rejected the workflow dispatch (HTTP {}); check permissions, workflow file name, ref and inputs",
            status.as_u16()
        )))
    }
}

fn is_dispatch_accepted(status_code: u16) -> bool {
    matches!(status_code, 200 | 204)
}
struct Scoped<'a> {
    rest: Rest,
    actor: &'a Actor,
    configuration: &'a Configuration,
}
impl Api for Scoped<'_> {
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> io::Result<Value> {
        if crate::shutdown::requested() {
            return Err(io::Error::other("Control is stopping; publication intent is retained"));
        }
        crate::identity::authorize(self.actor, Action::Improve).map_err(io::Error::other)?;
        if configuration()?.as_ref() != Some(self.configuration) {
            return Err(io::Error::other("GitHub binding changed; publication was stopped"));
        }
        self.rest.request(method, path, body)
    }
}
fn encoded(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn request_path(repo: &str, suffix: &str) -> String {
    format!("/repos/{repo}/{suffix}")
}
fn object_sha(value: &Value, key: &str) -> io::Result<String> {
    value[key]
        .as_str()
        .filter(|s| sha(s))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("GitHub returned an invalid object identity"))
}
fn create_tree(api: &impl Api, publication: &Publication, changes: &[Change]) -> io::Result<String> {
    let repo = &publication.repository;
    let commit = api.request(
        "GET",
        &request_path(repo, &format!("git/commits/{}", publication.base_commit)),
        None,
    )?;
    let tree = object_sha(&commit["tree"], "sha")?;
    // Inspect each changed path, never infer deletion from a truncated recursive listing.
    let mut entries = Vec::new();
    let mut trees = std::collections::HashMap::new();
    for change in changes {
        let path = change.path.split('/').map(encoded).collect::<Vec<_>>().join("/");
        let old = api.request(
            "GET",
            &request_path(repo, &format!("contents/{path}?ref={}", publication.base_commit)),
            None,
        )?;
        let old_sha = old["sha"].as_str();
        if old_sha != change.old.as_ref().map(|b| git_blob(b)).as_deref() {
            return Err(io::Error::other(
                "Source baseline differs from GitHub; refresh source and start a new improvement",
            ));
        }
        if !old.is_null() && old["type"] != "file" {
            return Err(io::Error::other("Changed path is not a regular GitHub file"));
        }
        let mode = if old.is_null() {
            "100644"
        } else {
            // File contents APIs omit executable mode; query the containing tree.
            let mut current = tree.clone();
            let components: Vec<_> = change.path.split('/').collect();
            let mut found = None;
            for (index, name) in components.iter().enumerate() {
                if !trees.contains_key(&current) {
                    // Bound retained API responses even for changes spanning many directories.
                    if trees.len() == 32 {
                        trees.clear();
                    }
                    let listing = api.request("GET", &request_path(repo, &format!("git/trees/{current}")), None)?;
                    trees.insert(current.clone(), listing);
                }
                let listing = &trees[&current];
                if listing["truncated"] == true {
                    return Err(io::Error::other("GitHub tree listing is truncated"));
                }
                let entry = listing["tree"]
                    .as_array()
                    .and_then(|a| a.iter().find(|e| e["path"].as_str() == Some(name)))
                    .ok_or_else(|| io::Error::other("GitHub path is missing from its tree"))?;
                if index + 1 == components.len() {
                    found = entry["mode"].as_str().map(str::to_owned);
                } else {
                    current = object_sha(entry, "sha")?;
                }
            }
            match found.as_deref() {
                Some("100755") => "100755",
                Some("100644") => "100644",
                _ => return Err(io::Error::other("Changed GitHub path has an unsupported mode")),
            }
        };
        let mut entry = json!({"path":change.path,"mode":mode,"type":"blob"});
        match &change.new {
            Some(bytes) => {
                entry["content"] =
                    json!(std::str::from_utf8(bytes).map_err(|_| io::Error::other("Text publication only"))?)
            }
            None => entry["sha"] = Value::Null,
        }
        entries.push(entry);
    }
    let response = api.request(
        "POST",
        &request_path(repo, "git/trees"),
        Some(json!({"base_tree":tree,"tree":entries})),
    )?;
    object_sha(&response, "sha")
}
fn finish(
    api: &impl Api,
    publication: &mut Publication,
    changes: &[Change],
    mut checkpoint: impl FnMut(&Publication) -> io::Result<()>,
) -> io::Result<String> {
    if !repository(&publication.repository)
        || !branch(&publication.branch)
        || !branch(&publication.base)
        || !sha(&publication.base_commit)
        || publication.tree.as_ref().is_some_and(|s| !sha(s))
        || publication.commit.as_ref().is_some_and(|s| !sha(s))
    {
        return Err(io::Error::other("Invalid captured publication identity"));
    }
    let base = api.request(
        "GET",
        &request_path(
            &publication.repository,
            &format!("git/ref/heads/{}", encoded(&publication.base)),
        ),
        None,
    )?;
    if base["object"]["sha"].as_str() != Some(&publication.base_commit) {
        return Err(io::Error::other(
            "Configured GitHub base differs from the captured source revision; refresh the clean source checkout from that base and start a fresh improvement",
        ));
    }
    if publication.tree.is_none() {
        publication.tree = Some(create_tree(api, publication, changes)?);
        checkpoint(publication)?;
    }
    if publication.commit.is_none() {
        let result = api.request(
            "POST",
            &request_path(&publication.repository, "git/commits"),
            Some(json!({"message":publication.title,"tree":publication.tree,"parents":[publication.base_commit]})),
        )?;
        publication.commit = Some(object_sha(&result, "sha")?);
        checkpoint(publication)?;
    }
    let reference = request_path(
        &publication.repository,
        &format!("git/ref/heads/{}", encoded(&publication.branch)),
    );
    let existing = api.request("GET", &reference, None)?;
    if existing.is_null() {
        api.request(
            "POST",
            &request_path(&publication.repository, "git/refs"),
            Some(json!({"ref":format!("refs/heads/{}",publication.branch),"sha":publication.commit})),
        )?;
    } else if existing["object"]["sha"].as_str() != publication.commit.as_deref() {
        return Err(io::Error::other("Publication branch changed; it was not overwritten"));
    }
    publication.status = PublicationStatus::BranchCreated;
    checkpoint(publication)?;
    let owner = publication.repository.split('/').next().unwrap();
    let existing = api.request(
        "GET",
        &request_path(
            &publication.repository,
            &format!(
                "pulls?state=all&head={}&base={}",
                encoded(&format!("{owner}:{}", publication.branch)),
                encoded(&publication.base)
            ),
        ),
        None,
    )?;
    let result = if let Some(first) = existing.as_array().and_then(|a| a.first()) {
        first.clone()
    } else {
        api.request("POST",&request_path(&publication.repository,"pulls"),Some(json!({"title":publication.title,"body":publication.body,"head":publication.branch,"base":publication.base,"draft":true,"maintainer_can_modify":false})))?
    };
    let url = result["html_url"]
        .as_str()
        .ok_or_else(|| io::Error::other("GitHub did not return a pull request URL"))?;
    let parsed = reqwest::Url::parse(url).map_err(|_| io::Error::other("Invalid GitHub pull request URL"))?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("github.com")
        || !parsed.path().starts_with(&format!("/{}/pull/", publication.repository))
    {
        return Err(io::Error::other("Invalid GitHub pull request destination"));
    }
    publication.url = Some(url.into());
    publication.status = PublicationStatus::Opened;
    checkpoint(publication)?;
    Ok(url.into())
}
pub fn open(shared: &Store, chat: &str, input: Input) -> io::Result<Value> {
    let _guard = PUBLICATION
        .try_lock()
        .map_err(|_| io::Error::other("A GitHub publication is already running"))?;
    let (attempt, actor) = shared.read(|state| selected(&state.chats, &state.runtime.runs, chat, &input))??;
    let config = configuration()?.ok_or_else(|| {
        io::Error::other("Configure a repository and credential reference with control github configure")
    })?;
    let source = attempt.github_source.as_ref().unwrap();
    if source.repository != config.repository || source.source_root != config.source_root {
        return Err(io::Error::other("Repository binding changed; start a new improvement"));
    }
    let artifact = attempt.artifact.as_deref().unwrap();
    let edits = changes(source, artifact)?;
    let mut publication = match intend(
        shared,
        chat,
        input,
        artifact,
        &config,
        &source.commit,
        crate::storage::submit,
    )? {
        Prepared::Opened(value) => return Ok(value),
        Prepared::Publication(publication) => *publication,
    };
    let api = Scoped {
        rest: Rest::new(shared.integrations().secrets(), &config)?,
        actor: &actor,
        configuration: &config,
    };
    let result = finish(&api, &mut publication, &edits, |publication| {
        if crate::shutdown::requested() {
            return Err(io::Error::other("Control is stopping; publication intent is retained"));
        }
        crate::identity::authorize(&actor, Action::Improve).map_err(io::Error::other)?;
        // Each step is acknowledged to the next only once durable.
        shared
            .staged(|state, stage| {
                let index = state
                    .github_publications
                    .iter()
                    .position(|p| {
                        p.run == publication.run
                            && p.repository == publication.repository
                            && p.artifact == publication.artifact
                    })
                    .ok_or_else(|| io::Error::other("Publication intent missing"))?;
                let old = state.github_publications[index].clone();
                state.github_publications[index] = publication.clone();
                for c in state.chats.iter_mut().filter(|c| c.id == chat) {
                    c.revision = c.revision.saturating_add(1);
                }
                if stage.save(state).is_err() {
                    state.github_publications[index] = old;
                    return Err(io::Error::other(
                        "Could not checkpoint publication; inspect its retained intent",
                    ));
                }
                Ok(())
            })?
            .wait()?
    });
    match result {
        Ok(url) => Ok(json!({"url":url,"status":PublicationStatus::Opened})),
        Err(error) => Err(error),
    }
}
/// Stages the publication's intent by `submit` under the lock and returns it
/// once durable: GitHub is called only after (tests script the disk).
fn intend(
    shared: &Store,
    chat: &str,
    input: Input,
    artifact: &str,
    config: &Configuration,
    source_commit: &str,
    submit: impl FnMut(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> io::Result<Prepared> {
    shared
        .staged_with(
            |state, stage| -> io::Result<Prepared> {
                selected(&state.chats, &state.runtime.runs, chat, &input)?;
                if let Some(existing) = state
                    .github_publications
                    .iter()
                    .find(|p| p.run == input.run_id && p.artifact == artifact && p.repository == config.repository)
                {
                    if existing.base != config.base || existing.base_commit != source_commit {
                        return Err(io::Error::other(
                            "GitHub base binding changed; inspect retained publication",
                        ));
                    }
                    if let Some(url) = &existing.url {
                        return Ok(Prepared::Opened(json!({"url":url,"status":existing.status})));
                    }
                    Ok(Prepared::Publication(Box::new(existing.clone())))
                } else {
                    let publication = Publication {
                        run: input.run_id.clone(),
                        artifact: artifact.into(),
                        repository: config.repository.clone(),
                        branch: format!("control/{}", input.run_id),
                        base: config.base.clone(),
                        base_commit: source_commit.to_owned(),
                        tree: None,
                        commit: None,
                        url: None,
                        status: PublicationStatus::Preparing,
                        title: input.title.trim().into(),
                        body: input.body,
                    };
                    state.github_publications.push(publication.clone());
                    if stage.save(state).is_err() {
                        state.github_publications.pop();
                        return Err(io::Error::other("Could not save publication intent"));
                    }
                    Ok(Prepared::Publication(Box::new(publication)))
                }
            },
            submit,
        )?
        .wait()?
}
/// What a publication request found under the lock: a pull request already
/// opened, or the intent to continue.
enum Prepared {
    Opened(Value),
    Publication(Box<Publication>),
}
static CONFIGURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// UI availability only. Publication still revalidates configuration and authority.
/// Called by supervision outside the global state lock, including after config changes.
pub fn refresh_availability() {
    CONFIGURED.store(
        configuration().ok().flatten().is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
}
pub fn panel(publications: &[Publication], runs: &crate::runtime::Runs, chat: &str) -> String {
    let mut html = String::new();
    for publication in publications
        .iter()
        .filter(|p| runs.get(&p.run).is_some_and(|r| r.chat_id.as_deref() == Some(chat)))
    {
        if let Some(url) = &publication.url {
            html.push_str(&format!(
                "<p><a href='{}' target='_blank' rel='noopener noreferrer'>Pull request ↗</a></p>",
                crate::escape(url)
            ));
        }
    }
    if !CONFIGURED.load(std::sync::atomic::Ordering::Relaxed) {
        return html;
    }
    if let Some(run) = runs.iter().rev().find(|r| {
        r.chat_id.as_deref() == Some(chat)
            && r.action == Action::Improve
            && r.status == RunStatus::Completed
            && r.attempts
                .last()
                .is_some_and(|a| a.github_source.is_some() && a.artifact.is_some())
    }) && !publications.iter().any(|p| run.id() == p.run && p.url.is_some())
    {
        html.push_str(&format!("<details class='project-picker' data-transcript-key='github-publication'><summary>Open pull request</summary><form method='post' target='_top' action='/dm/{chat}/github'><input type='hidden' name='run_id' value='{}'><label>Title<input name='title' value='{}' maxlength='200' required></label><label>Description<textarea name='body' maxlength='16000'></textarea></label><button>Open draft pull request</button></form></details>",crate::escape(run.id()),crate::escape(&run.objective.chars().take(160).collect::<String>())));
    }
    html
}
/// The `/mcp` reply for `control_github_open_pr`; the caller frames it.
pub(crate) fn mcp_open_pr(shared: &Store, request: &Value) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if id.is_null() || request["jsonrpc"] != "2.0" {
        return control_mcp::error(
            &id,
            control_mcp::INVALID_REQUEST,
            "Publication requires an acknowledged JSON-RPC request",
        );
    }
    let result = serde_json::from_value::<Input>(request["params"]["arguments"].clone())
        .map_err(|_| io::Error::other("Expected run_id, title and optional body"))
        .and_then(|input| {
            let chat = shared.read(|state| {
                state
                    .runtime
                    .runs
                    .get(&input.run_id)
                    .and_then(|r| r.chat_id.clone())
                    .ok_or_else(|| io::Error::other("Run not found"))
            })??;
            open(shared, &chat, input)
        });
    control_mcp::reply(&id, crate::toolbox::result(result))
}
pub(crate) fn http(shared: &Store, method: &str, path: &str, body: &[u8]) -> Option<crate::server::routes::Response> {
    let chat = path
        .strip_prefix("/dm/")
        .and_then(|s| s.strip_suffix("/github"))
        .filter(|s| crate::chat::valid_id(s))?;
    let result = if method != "POST" {
        Err(io::Error::other("Use POST"))
    } else {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        open(
            shared,
            chat,
            Input {
                run_id: fields.get("run_id").cloned().unwrap_or_default(),
                title: fields.get("title").cloned().unwrap_or_default(),
                body: fields.get("body").cloned().unwrap_or_default(),
            },
        )
    };
    let response = match result {
        Ok(_) => crate::server::routes::Response::built(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: /dm/{chat}\r\n"),
            control_http::Policy::Restricted,
        ),
        Err(error) => {
            let body = crate::error_page(&error.to_string(), &format!("/dm/{chat}"));
            crate::server::routes::Response::built(
                "400 Bad Request",
                "text/html; charset=utf-8",
                body.as_bytes(),
                "",
                control_http::Policy::Restricted,
            )
        }
    };
    Some(response)
}

#[cfg(test)]
mod tests;
