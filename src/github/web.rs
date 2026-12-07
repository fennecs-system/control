//! Operator Web UI for vault-backed Git & GitHub credentials, repository
//! binding, and explicit squash-merge PR execution (`/github`).
//!
//! Secret values (API tokens and SSH private keys) post directly to `/secrets`
//! where they are encrypted into `control-secrets` and immediately zeroized.
//! This module reads only vault metadata (`list()`) to display presence/tier
//! and delegates merges to `super::operations::operator_merge`.
use super::{
    Configuration, CredentialSource, DEFAULT_SSH_SECRET, DEFAULT_TOKEN_SECRET, configuration, save_configuration,
};
use crate::node_secrets::{NodeSecrets, Standing};
use crate::pages::{escape, shell};
use crate::server::routes::Response;
use control_context::github::MergeMethod;
use control_http::Policy;
use control_secrets::{Tier, UnixSeconds};
use std::collections::HashMap;
use std::io;

const PAGE: &str = "/github";
const CONFIGURE: &str = "/github/configure";
const MERGE: &str = "/github/merge";
const UNLOCK: &str = "/github/unlock";

pub(crate) fn http(secrets: &NodeSecrets, method: &str, target: &str, body: &[u8]) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !matches!(path, PAGE | CONFIGURE | MERGE | UNLOCK) {
        return None;
    }
    let response = match (method, path) {
        ("GET", PAGE) => {
            let params = crate::fields(query);
            let notice = match params.get("ok").map(String::as_str) {
                Some("configured") => Some(Notice::Ok("Saved GitHub repository binding.".to_owned())),
                Some("unlocked") => Some(Notice::Ok("Standard vault tier unlocked.".to_owned())),
                Some("merged") => Some(Notice::Ok("Pull request merged.".to_owned())),
                Some("already_merged") => Some(Notice::Ok("Pull request was already merged.".to_owned())),
                _ => None,
            };
            render_page(secrets, "200 OK", notice)
        }
        ("POST", CONFIGURE) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match configure_from_form(&fields) {
                Ok(()) => redirect("/github?ok=configured"),
                Err(error) => render_page(secrets, "400 Bad Request", Some(Notice::Error(error.to_string()))),
            }
        }
        ("POST", UNLOCK) => match unlock(secrets) {
            Ok(()) => redirect("/github?ok=unlocked"),
            Err(error) => render_page(secrets, "400 Bad Request", Some(Notice::Error(error.to_string()))),
        },
        ("POST", MERGE) => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match merge_from_form(secrets, &fields) {
                Ok(outcome) if outcome.already_merged => redirect("/github?ok=already_merged"),
                Ok(_) => redirect("/github?ok=merged"),
                Err(error) => render_page(secrets, "400 Bad Request", Some(Notice::Error(error.to_string()))),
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
    let config = Configuration {
        repository: repository.to_owned(),
        source_root: crate::config::source_root()?,
        token_file,
        token_secret,
        ssh_secret,
        base: base.to_owned(),
        allow_merge,
    };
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
    super::operations::operator_merge_typed(
        secrets,
        super::operations::MergeInput {
            pull_request,
            expected_head_sha,
            method,
        },
    )
}

/// Pure view model copied out of vault metadata and `github.json`. Never holds
/// secret bytes.
pub(crate) struct GitView {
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
    pub(crate) notice: Option<Notice>,
}

impl GitView {
    pub(crate) fn load(secrets: &NodeSecrets, notice: Option<Notice>) -> Self {
        let now = UnixSeconds(crate::config::unix_seconds());
        let standing = secrets.standing(now);
        let config = configuration().ok().flatten();
        let (repository, base, token_secret, token_file_legacy, ssh_secret, allow_merge) = match config {
            Some(cfg) => {
                let (secret, file) = match cfg.credential() {
                    Ok(CredentialSource::Vault(name)) => (name.as_str().to_owned(), None),
                    Ok(CredentialSource::File(path)) => {
                        (DEFAULT_TOKEN_SECRET.to_owned(), Some(path.display().to_string()))
                    }
                    Err(_) => (DEFAULT_TOKEN_SECRET.to_owned(), None),
                };
                (cfg.repository, cfg.base, secret, file, cfg.ssh_secret, cfg.allow_merge)
            }
            None => (
                String::new(),
                "main".to_owned(),
                DEFAULT_TOKEN_SECRET.to_owned(),
                None,
                None,
                false,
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
            notice,
        }
    }

    pub(crate) fn render(&self) -> String {
        let note = match &self.notice {
            None => String::new(),
            Some(Notice::Ok(text)) => format!("<p class='save-confirmation' role='status'>{}</p>", escape(text)),
            Some(Notice::Error(text)) => format!("<p class='save-error' role='alert'>{}</p>", escape(text)),
        };

        let vault_status = match self.standing {
            Standing::Unavailable => "<p>The secrets vault could not be opened. Open <a href='/secrets'>Secrets vault</a> to initialize or recover it before saving credentials.</p>".to_owned(),
            Standing::PerUse => "<p class='muted'>Vault ready (no hardware factor; Standard secrets open per use).</p>".to_owned(),
            Standing::Locked => "<p>Standard vault tier is locked. Unlock to use Standard-tier GitHub tokens or SSH keys.</p><form method='post' action='/github/unlock'><button>Unlock vault</button></form>".to_owned(),
            Standing::Unlocked { seconds_left } => format!(
                "<p class='muted'>Standard vault tier unlocked ({} min {} s remaining).</p>",
                seconds_left / 60,
                seconds_left % 60
            ),
        };

        let tier_label = |tier: Option<Tier>| match tier {
            Some(Tier::Everyday) => "stored in vault (everyday)",
            Some(Tier::Standard) => "stored in vault (standard)",
            Some(Tier::Guarded) => "stored in vault (guarded — move to everyday or standard for API use)",
            None => "not stored in vault yet",
        };
        let binding_summary = if self.repository.is_empty() {
            "<p>No repository bound yet.</p>".to_owned()
        } else {
            let source = match &self.token_file_legacy {
                Some(path) => format!("legacy file <code>{}</code>", escape(path)),
                None => format!(
                    "vault entry <code>{}</code> ({})",
                    escape(&self.token_secret),
                    tier_label(self.token_stored)
                ),
            };
            let ssh_summary = match &self.ssh_secret {
                Some(name) => format!(
                    " · SSH key <code>{}</code> ({})",
                    escape(name),
                    tier_label(self.ssh_stored)
                ),
                None => String::new(),
            };
            format!(
                "<p>Bound to <code>{}</code> (base <code>{}</code>) · API token: {source}{ssh_summary} · Merge: <strong>{}</strong>.</p>",
                escape(&self.repository),
                escape(&self.base),
                if self.allow_merge { "enabled" } else { "disabled" }
            )
        };

        let tier_select = "<label>Vault tier<select name='tier' required><option value='everyday'>Everyday · available while Control runs</option><option value='standard' selected>Standard · hardware unlock session</option></select></label>";

        let token_open = if self.token_stored.is_none() && self.token_file_legacy.is_none() {
            " open"
        } else {
            ""
        };
        let ssh_default_name = self.ssh_secret.as_deref().unwrap_or(DEFAULT_SSH_SECRET);
        let vault_forms = if self.vault_available {
            format!(
                "<details{token_open}><summary>Store GitHub API token in vault</summary>\
                 <p class='muted'>Stored encrypted in Control's vault and never displayed or mounted into worker containers.</p>\
                 <form method='post' action='/secrets'>\
                 <input type='hidden' name='action' value='add'>\
                 <input type='hidden' name='return' value='github'>\
                 <label>Secret name<input name='name' value='{}' required maxlength='64'></label>\
                 {tier_select}\
                 <label>GitHub personal access token<input type='password' name='value' required autocomplete='new-password'></label>\
                 <label><input type='checkbox' name='replace' value='yes' checked> Replace existing secret</label>\
                 <button class='primary'>Save API token to vault</button></form></details>\
                 <details><summary>Store Git SSH private key in vault</summary>\
                 <p class='muted'>Paste an OpenSSH/PEM private key. It is encrypted into the vault and zeroized from memory immediately.</p>\
                 <form method='post' action='/secrets'>\
                 <input type='hidden' name='action' value='add'>\
                 <input type='hidden' name='return' value='github'>\
                 <label>Secret name<input name='name' value='{}' required maxlength='64'></label>\
                 {tier_select}\
                 <label>SSH private key<textarea name='value' rows='6' required autocomplete='off' spellcheck='false' placeholder='-----BEGIN OPENSSH PRIVATE KEY-----'></textarea></label>\
                 <label><input type='checkbox' name='replace' value='yes' checked> Replace existing secret</label>\
                 <button class='primary'>Save SSH key to vault</button></form></details>",
                escape(&self.token_secret),
                escape(ssh_default_name),
            )
        } else {
            String::new()
        };

        let merge_checked = if self.allow_merge { " checked" } else { "" };
        let legacy_keep = match &self.token_file_legacy {
            Some(path) => format!(
                "<label><input type='checkbox' name='keep_legacy_token_file' value='yes' checked> Keep legacy token file (<code>{}</code>); uncheck to switch to vault secret</label>",
                escape(path)
            ),
            None => String::new(),
        };
        let binding_form = format!(
            "<details{open}><summary>Repository binding</summary>\
             <form method='post' action='{CONFIGURE}'>\
             <label>Repository (OWNER/REPO)<input name='repository' value='{}' placeholder='owner/repo' required maxlength='201'></label>\
             <label>Base branch<input name='base' value='{}' placeholder='main' required maxlength='200'></label>\
             <label>API token vault name<input name='token_secret' value='{}' required maxlength='64'></label>\
             {legacy_keep}\
             <label>SSH key vault name (optional)<input name='ssh_secret' value='{}' placeholder='{DEFAULT_SSH_SECRET}' maxlength='64'></label>\
             <label><input type='checkbox' name='allow_merge' value='yes'{merge_checked}> Allow PR merges (exact head SHA required)</label>\
             <button class='primary'>Save repository binding</button></form></details>",
            escape(&self.repository),
            escape(&self.base),
            escape(&self.token_secret),
            escape(self.ssh_secret.as_deref().unwrap_or("")),
            open = if self.repository.is_empty() { " open" } else { "" },
        );

        let merge_section = if !self.repository.is_empty() && self.allow_merge {
            format!(
                "<details open><summary>Squash-merge pull request</summary>\
                 <p class='muted'>Merges only an open, non-draft PR targeting <code>{}</code> whose current head matches the exact 40-character SHA.</p>\
                 <form method='post' action='{MERGE}'>\
                 <label>PR number<input type='number' name='pull_request' min='1' required></label>\
                 <label>Expected head SHA (40 hex chars)<input name='expected_head_sha' required pattern='[0-9a-fA-F]{{40}}' maxlength='40' placeholder='0123456789abcdef…'></label>\
                 <label>Method<select name='method'><option value='squash' selected>Squash and merge</option><option value='merge'>Create merge commit</option><option value='rebase'>Rebase and merge</option></select></label>\
                 <button class='primary'>Merge pull request</button></form></details>",
                escape(&self.base),
            )
        } else {
            "<p class='muted'>Enable <strong>Allow PR merges</strong> in the repository binding above to squash-merge pull requests from Control.</p>".to_owned()
        };

        shell(
            "integrations",
            &format!(
                "<p><a href='/?view=integrations'>← Integrations</a> · <a href='/secrets'>Secrets vault</a></p>\
                 <h2>Git &amp; GitHub</h2>\
                 {note}{binding_summary}{vault_status}{vault_forms}{binding_form}{merge_section}\
                 <p class='muted'>CLI: <code>control github configure --repository OWNER/REPO --token-secret {} [--ssh-secret {}] --allow-merge</code> · <code>control github merge PR --sha SHA</code> · MCP: <code>control.github.merge_pr</code>.</p>",
                escape(&self.token_secret),
                escape(ssh_default_name),
            ),
        )
    }
}

fn render_page(secrets: &NodeSecrets, status: &str, notice: Option<Notice>) -> Response {
    let html = GitView::load(secrets, notice).render();
    Response::built(
        status,
        "text/html; charset=utf-8",
        html.as_bytes(),
        "",
        Policy::Restricted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_view_never_renders_secrets_and_shows_vault_forms_when_available() {
        let view = GitView {
            vault_available: true,
            standing: Standing::PerUse,
            repository: "fennecs-system/control".into(),
            base: "main".into(),
            token_secret: DEFAULT_TOKEN_SECRET.into(),
            token_file_legacy: None,
            token_stored: Some(Tier::Standard),
            ssh_secret: Some(DEFAULT_SSH_SECRET.into()),
            ssh_stored: None,
            allow_merge: true,
            notice: None,
        };
        let html = view.render();
        assert!(html.contains("fennecs-system/control"));
        assert!(html.contains("action='/secrets'"));
        assert!(html.contains("name='return' value='github'"));
        assert!(html.contains("Store GitHub API token in vault"));
        assert!(html.contains("Store Git SSH private key in vault"));
        assert!(html.contains("action='/github/merge'"));
        assert!(html.contains("<option value='squash' selected>"));
        assert!(
            !html.contains("value='guarded'"),
            "unusable Guarded tier must not be offered"
        );
    }

    #[test]
    fn ssh_key_materialization_validates_normalizes_crlf_and_scrubs_on_drop() {
        assert!(super::super::validate_ssh_private_key(b"not-a-key").is_err());
        let sample = b"-----BEGIN OPENSSH PRIVATE KEY-----\r\ntest-material\r\n-----END OPENSSH PRIVATE KEY-----";
        let path = {
            let key = super::super::EphemeralSshKey::materialize(sample).expect("materialize");
            let p = key.path().to_path_buf();
            assert!(p.exists());
            let written = std::fs::read(&p).unwrap();
            assert!(!written.contains(&b'\r'), "CRLF must be normalized for OpenSSH");
            assert!(written.ends_with(b"\n"));
            p
        };
        assert!(!path.exists(), "ephemeral SSH key must be scrubbed and deleted on drop");
    }
}
