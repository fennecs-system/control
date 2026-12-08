//! Operator Web UI for vault-backed Git & GitHub credentials, repository
//! binding, and explicit squash-merge PR execution (`/github`).
//!
//! Secret values (API tokens and SSH private keys) post directly to `/secrets`
//! where they are encrypted into `control-secrets` and immediately zeroized.
//! This module reads only vault metadata (`list()`) to display presence/tier
//! and delegates merges to `super::operations::operator_merge`.
use super::{
    Configuration, CredentialSource, DEFAULT_SSH_SECRET, DEFAULT_TOKEN_SECRET, RepositoryBinding, add_repository,
    configuration, remove_repository, save_configuration,
};
use crate::node_secrets::{NodeSecrets, Standing};
use crate::pages::shell_with_dms;
use crate::server::routes::Response;
use control_context::github::MergeMethod;
use control_http::Policy;
use control_secrets::{Tier, UnixSeconds};
use control_web::github as view;
use std::collections::HashMap;
use std::io;

const PAGE: &str = "/github";
const CONFIGURE: &str = view::CONFIGURE;
const REPO_ADD: &str = view::REPO_ADD;
const REPO_REMOVE: &str = view::REPO_REMOVE;
const MERGE: &str = view::MERGE;
const UNLOCK: &str = "/github/unlock";

pub(crate) fn http(
    secrets: &NodeSecrets,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !matches!(path, PAGE | CONFIGURE | REPO_ADD | REPO_REMOVE | MERGE | UNLOCK) {
        return None;
    }
    let response = match (method, path) {
        ("GET", PAGE) => {
            let params = crate::fields(query);
            let tab = view::Tab::parse(params.get("tab").map(String::as_str));
            let notice = match params.get("ok").map(String::as_str) {
                Some("configured") => Some(Notice::Ok("Repository binding saved.".to_owned())),
                Some("repo_added") => Some(Notice::Ok("Repository added.".to_owned())),
                Some("repo_removed") => Some(Notice::Ok("Repository removed.".to_owned())),
                Some("secret_saved") => Some(Notice::Ok("Credential saved.".to_owned())),
                Some("unlocked") => Some(Notice::Ok("Vault unlocked.".to_owned())),
                Some("merged") => Some(Notice::Ok("PR merged.".to_owned())),
                Some("already_merged") => Some(Notice::Ok("PR already merged.".to_owned())),
                _ => None,
            };
            render_page(secrets, tab, "200 OK", notice, sidebar, &dms())
        }
        ("POST", CONFIGURE) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match configure_from_form(&fields) {
                Ok(()) => redirect("/github?ok=configured"),
                Err(error) => render_page(
                    secrets,
                    view::Tab::Repository,
                    "400 Bad Request",
                    Some(Notice::Error(error.to_string())),
                    sidebar,
                    &dms(),
                ),
            }
        }
        ("POST", REPO_ADD) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match add_repo_from_form(&fields) {
                Ok(()) => redirect("/github?tab=repository&ok=repo_added"),
                Err(error) => render_page(
                    secrets,
                    view::Tab::Repository,
                    "400 Bad Request",
                    Some(Notice::Error(error.to_string())),
                    sidebar,
                    &dms(),
                ),
            }
        }
        ("POST", REPO_REMOVE) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match remove_repo_from_form(&fields) {
                Ok(()) => redirect("/github?tab=repository&ok=repo_removed"),
                Err(error) => render_page(
                    secrets,
                    view::Tab::Repository,
                    "400 Bad Request",
                    Some(Notice::Error(error.to_string())),
                    sidebar,
                    &dms(),
                ),
            }
        }
        ("POST", UNLOCK) => match unlock(secrets) {
            Ok(()) => redirect("/github?ok=unlocked"),
            Err(error) => render_page(
                secrets,
                view::Tab::Overview,
                "400 Bad Request",
                Some(Notice::Error(error.to_string())),
                sidebar,
                &dms(),
            ),
        },
        ("POST", MERGE) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match merge_from_form(secrets, &fields) {
                Ok(outcome) if outcome.already_merged => redirect("/github?tab=merge&ok=already_merged"),
                Ok(_) => redirect("/github?tab=merge&ok=merged"),
                Err(error) => render_page(
                    secrets,
                    view::Tab::Merge,
                    "400 Bad Request",
                    Some(Notice::Error(error.to_string())),
                    sidebar,
                    &dms(),
                ),
            }
        }
        _ => Response::built(
            "405 Method Not Allowed",
            "text/plain",
            b"Method not allowed",
            "",
            Policy::Restricted,
        ),
    };
    Some(response)
}

fn redirect(location: &str) -> Response {
    Response::built(
        "303 See Other",
        "text/plain",
        b"",
        &format!("Location: {location}\r\n"),
        Policy::Restricted,
    )
}

#[derive(Clone, Debug)]
pub(crate) enum Notice {
    Ok(String),
    Error(String),
}

fn unlock(secrets: &NodeSecrets) -> io::Result<()> {
    crate::secrets_cli::with_factor(|factor| {
        secrets
            .unlock(factor, || UnixSeconds(crate::config::unix_seconds()))
            .map_err(io::Error::other)
    })
}

fn configure_from_form(fields: &HashMap<String, String>) -> io::Result<()> {
    let field = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or("");
    let repository = field("repository");
    let base = match field("base") {
        "" => "main",
        other => other,
    };
    let existing = configuration().ok().flatten();
    let use_legacy_file = field("keep_legacy_token_file") == "yes";
    let (token_file, token_secret) = if use_legacy_file {
        let file = existing.as_ref().and_then(|c| c.token_file.clone());
        if file.is_some() {
            (file, None)
        } else {
            let name = match field("token_secret") {
                "" => DEFAULT_TOKEN_SECRET,
                other => other,
            };
            (None, Some(name.to_owned()))
        }
    } else {
        let name = match field("token_secret") {
            "" => DEFAULT_TOKEN_SECRET,
            other => other,
        };
        (None, Some(name.to_owned()))
    };
    let ssh_secret = match field("ssh_secret") {
        "" => None,
        other => Some(other.to_owned()),
    };
    let allow_merge = field("allow_merge") == "yes";
    let allow_dispatch = field("allow_dispatch") == "yes";
    let repositories = existing
        .map(|cfg| {
            cfg.repositories
                .into_iter()
                .filter(|entry| !entry.repository.eq_ignore_ascii_case(repository))
                .collect()
        })
        .unwrap_or_default();
    let config = Configuration {
        repository: repository.to_owned(),
        source_root: crate::config::source_root()?,
        token_file,
        token_secret,
        ssh_secret,
        base: base.to_owned(),
        allow_merge,
        allow_dispatch,
        repositories,
    };
    save_configuration(&config)
}

fn add_repo_from_form(fields: &HashMap<String, String>) -> io::Result<()> {
    let field = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or("");
    let mut config = configuration()?
        .ok_or_else(|| io::Error::other("Bind a primary repository first before adding additional repositories."))?;
    let binding = RepositoryBinding {
        repository: field("repository").to_owned(),
        base: match field("base") {
            "" => "main".to_owned(),
            other => other.to_owned(),
        },
        token_secret: match field("token_secret") {
            "" => None,
            other => Some(other.to_owned()),
        },
        ssh_secret: match field("ssh_secret") {
            "" => None,
            other => Some(other.to_owned()),
        },
        allow_merge: field("allow_merge") == "yes",
        allow_dispatch: field("allow_dispatch") == "yes",
    };
    add_repository(&mut config, binding)?;
    save_configuration(&config)
}

fn remove_repo_from_form(fields: &HashMap<String, String>) -> io::Result<()> {
    let repository = fields.get("repository").map(|v| v.trim()).unwrap_or("");
    let mut config = configuration()?.ok_or_else(|| io::Error::other("GitHub binding is not configured."))?;
    remove_repository(&mut config, repository)?;
    save_configuration(&config)
}

fn merge_from_form(
    secrets: &NodeSecrets,
    fields: &HashMap<String, String>,
) -> io::Result<super::operations::MergeOutcome> {
    let field = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or("");
    let pull_request: u32 = field("pull_request")
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| io::Error::other("Enter a valid pull request number."))?;
    let expected_head_sha = field("expected_head_sha").to_owned();
    let method = match field("method") {
        "" | "squash" => MergeMethod::Squash,
        "merge" => MergeMethod::Merge,
        "rebase" => MergeMethod::Rebase,
        _ => return Err(io::Error::other("Choose squash, merge or rebase.")),
    };
    let repository = match field("repository") {
        "" => None,
        other => Some(other.to_owned()),
    };
    super::operations::operator_merge_typed(
        secrets,
        super::operations::MergeInput {
            pull_request,
            expected_head_sha,
            method,
            repository,
        },
    )
}

/// Pure view model copied out of vault metadata and `github.json`. Never holds
/// secret bytes.
pub(crate) struct GitView {
    pub(crate) tab: view::Tab,
    pub(crate) vault_available: bool,
    pub(crate) standing: Standing,
    pub(crate) repository: String,
    pub(crate) base: String,
    pub(crate) token_secret: String,
    pub(crate) token_file_legacy: Option<String>,
    pub(crate) token_stored: Option<Tier>,
    pub(crate) ssh_secret: Option<String>,
    pub(crate) ssh_stored: Option<Tier>,
    pub(crate) allow_merge: bool,
    pub(crate) allow_dispatch: bool,
    pub(crate) repositories: Vec<view::RepoEntry>,
    pub(crate) notice: Option<Notice>,
}

impl GitView {
    pub(crate) fn load(secrets: &NodeSecrets, tab: view::Tab, notice: Option<Notice>) -> Self {
        let now = UnixSeconds(crate::config::unix_seconds());
        let standing = secrets.standing(now);
        let config = configuration().ok().flatten();
        let (repository, base, token_secret, token_file_legacy, ssh_secret, allow_merge, allow_dispatch, repositories) =
            match config {
                Some(cfg) => {
                    let (secret, file) = match cfg.credential() {
                        Ok(CredentialSource::Vault(name)) => (name.as_str().to_owned(), None),
                        Ok(CredentialSource::File(path)) => {
                            (DEFAULT_TOKEN_SECRET.to_owned(), Some(path.display().to_string()))
                        }
                        Err(_) => (DEFAULT_TOKEN_SECRET.to_owned(), None),
                    };
                    let repos: Vec<view::RepoEntry> = cfg
                        .authorized_repositories()
                        .into_iter()
                        .enumerate()
                        .map(|(idx, entry)| view::RepoEntry {
                            repository: entry.repository,
                            base: entry.base,
                            token_secret: (idx > 0 && entry.token_secret != cfg.token_secret)
                                .then_some(entry.token_secret)
                                .flatten(),
                            ssh_secret: (idx > 0 && entry.ssh_secret != cfg.ssh_secret)
                                .then_some(entry.ssh_secret)
                                .flatten(),
                            allow_merge: entry.allow_merge,
                            allow_dispatch: entry.allow_dispatch,
                            primary: idx == 0,
                        })
                        .collect();
                    (
                        cfg.repository,
                        cfg.base,
                        secret,
                        file,
                        cfg.ssh_secret,
                        cfg.allow_merge,
                        cfg.allow_dispatch,
                        repos,
                    )
                }
                None => (
                    String::new(),
                    "main".to_owned(),
                    DEFAULT_TOKEN_SECRET.to_owned(),
                    None,
                    None,
                    false,
                    false,
                    Vec::new(),
                ),
            };
        let entries = secrets.store().and_then(|store| store.list().ok());
        let vault_available = entries.is_some();
        let find_tier = |target: &str| {
            entries.as_ref().and_then(|list| {
                list.iter()
                    .find(|(name, _)| name.as_str() == target)
                    .map(|(_, entry)| entry.tier)
            })
        };
        let ssh_lookup = ssh_secret.as_deref().unwrap_or(DEFAULT_SSH_SECRET);
        Self {
            tab,
            vault_available,
            standing,
            repository,
            base,
            token_secret: token_secret.clone(),
            token_file_legacy,
            token_stored: find_tier(&token_secret),
            ssh_stored: find_tier(ssh_lookup),
            ssh_secret,
            allow_merge,
            allow_dispatch,
            repositories,
            notice,
        }
    }

    #[cfg(test)]
    pub(crate) fn render(&self) -> String {
        self.render_with(crate::Sidebar::Open, &crate::navigation::SidebarDms::empty())
    }
    pub(crate) fn render_with(&self, sidebar: crate::Sidebar, dms: &crate::navigation::SidebarDms) -> String {
        let standing = match self.standing {
            Standing::Unavailable => view::VaultStanding::Unavailable,
            Standing::PerUse => view::VaultStanding::PerUse,
            Standing::Locked => view::VaultStanding::Locked,
            Standing::Unlocked { seconds_left } => view::VaultStanding::Unlocked { seconds_left },
        };
        let map_tier = |tier: Option<Tier>| {
            tier.map(|t| match t {
                Tier::Everyday => view::SecretTier::Everyday,
                Tier::Standard => view::SecretTier::Standard,
                Tier::Guarded => view::SecretTier::Guarded,
            })
        };
        let notice = self.notice.as_ref().map(|n| match n {
            Notice::Ok(text) => view::Notice::Ok(text.clone()),
            Notice::Error(text) => view::Notice::Error(text.clone()),
        });
        let page = view::Page {
            tab: self.tab,
            vault_available: self.vault_available,
            standing,
            repository: self.repository.clone(),
            base: self.base.clone(),
            token_secret: self.token_secret.clone(),
            token_file_legacy: self.token_file_legacy.clone(),
            token_stored: map_tier(self.token_stored),
            ssh_secret: self.ssh_secret.clone(),
            ssh_stored: map_tier(self.ssh_stored),
            default_ssh_secret: DEFAULT_SSH_SECRET,
            allow_merge: self.allow_merge,
            allow_dispatch: self.allow_dispatch,
            repositories: self.repositories.clone(),
            notice,
        };
        shell_with_dms("integrations-github", &page.render_body(), sidebar, dms)
    }
}

fn render_page(
    secrets: &NodeSecrets,
    tab: view::Tab,
    status: &str,
    notice: Option<Notice>,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> Response {
    let html = GitView::load(secrets, tab, notice).render_with(sidebar, dms);
    Response::built(
        status,
        "text/html; charset=utf-8",
        html.as_bytes(),
        "",
        Policy::Restricted,
    )
}

#[cfg(test)]
mod tests;
