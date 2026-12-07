//! Pure HTML renderer for the operator Git & GitHub vault integration page (`/github`).
use crate::html::escape;

pub const CONFIGURE: &str = "/github/configure";
pub const REPO_ADD: &str = "/github/repos/add";
pub const REPO_REMOVE: &str = "/github/repos/remove";
pub const MERGE: &str = "/github/merge";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    Repository,
    Token,
    Ssh,
    Merge,
}

impl Tab {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("") {
            "repository" => Self::Repository,
            "token" => Self::Token,
            "ssh" => Self::Ssh,
            "merge" => Self::Merge,
            _ => Self::Overview,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Repository => "repository",
            Self::Token => "token",
            Self::Ssh => "ssh",
            Self::Merge => "merge",
        }
    }

    fn href(self) -> &'static str {
        match self {
            Self::Overview => "/github",
            Self::Repository => "/github?tab=repository",
            Self::Token => "/github?tab=token",
            Self::Ssh => "/github?tab=ssh",
            Self::Merge => "/github?tab=merge",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Repository => "Repositories",
            Self::Token => "API token",
            Self::Ssh => "SSH key",
            Self::Merge => "Merge PR",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Notice {
    Ok(String),
    Error(String),
}

#[derive(Clone, Copy, Debug)]
pub enum VaultStanding {
    Unavailable,
    PerUse,
    Locked,
    Unlocked { seconds_left: u64 },
}

#[derive(Clone, Copy, Debug)]
pub enum SecretTier {
    Everyday,
    Standard,
    Guarded,
}

impl SecretTier {
    fn tag(self) -> &'static str {
        match self {
            Self::Everyday => "stored · everyday",
            Self::Standard => "stored · standard",
            Self::Guarded => "guarded (use everyday or standard)",
        }
    }
}

/// One authorized repository row for `/github`. Never holds secret bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoEntry {
    pub repository: String,
    pub base: String,
    pub token_secret: Option<String>,
    pub ssh_secret: Option<String>,
    pub allow_merge: bool,
    pub allow_dispatch: bool,
    pub primary: bool,
}

/// Pure view model for `/github`. Never holds secret bytes.
pub struct Page {
    pub tab: Tab,
    pub vault_available: bool,
    pub standing: VaultStanding,
    pub repository: String,
    pub base: String,
    pub token_secret: String,
    pub token_file_legacy: Option<String>,
    pub token_stored: Option<SecretTier>,
    pub ssh_secret: Option<String>,
    pub ssh_stored: Option<SecretTier>,
    pub default_ssh_secret: &'static str,
    pub allow_merge: bool,
    pub allow_dispatch: bool,
    pub repositories: Vec<RepoEntry>,
    pub notice: Option<Notice>,
}

const TIER_SELECT: &str = "<label>Vault tier<select name='tier' required>\
<option value='everyday'>Everyday · available while Control runs</option>\
<option value='standard' selected>Standard · hardware unlock session</option>\
</select></label>";

impl Page {
    pub fn render_body(&self) -> String {
        let note = match &self.notice {
            None => String::new(),
            Some(Notice::Ok(text)) => format!("<p class='save-confirmation' role='status'>{}</p>", escape(text)),
            Some(Notice::Error(text)) => format!("<p class='save-error' role='alert'>{}</p>", escape(text)),
        };

        let vault_banner = match self.standing {
            VaultStanding::Unavailable => "<section class='record'><span class='tag'>vault unavailable</span><h3>Secrets vault unavailable</h3><p class='muted'>Open <a href='/secrets'>Secrets vault</a> to initialize or recover it before storing credentials.</p></section>".to_owned(),
            VaultStanding::Locked => "<section class='record'><span class='tag'>locked</span><h3>Standard vault tier is locked</h3><p class='muted'>Unlock to use Standard-tier tokens or SSH keys.</p><form class='actions' method='post' action='/github/unlock'><button class='primary'>Unlock vault</button></form></section>".to_owned(),
            VaultStanding::PerUse => String::new(),
            VaultStanding::Unlocked { seconds_left } => format!(
                "<p class='muted'>Vault unlocked ({} min {} s remaining).</p>",
                seconds_left / 60,
                seconds_left % 60
            ),
        };

        let tabs = [Tab::Overview, Tab::Repository, Tab::Token, Tab::Ssh, Tab::Merge]
            .into_iter()
            .map(|tab| {
                let current = if tab == self.tab { " aria-current='page'" } else { "" };
                format!("<a href='{}'{current}>{}</a>", tab.href(), tab.label())
            })
            .collect::<String>();

        let content = match self.tab {
            Tab::Overview => self.render_overview(),
            Tab::Repository => self.render_repository(),
            Tab::Token => self.render_token(),
            Tab::Ssh => self.render_ssh(),
            Tab::Merge => self.render_merge(),
        };

        format!(
            "<p class='muted'><a href='/?view=integrations'>← Integrations</a> · <a href='/secrets'>Secrets vault</a></p>\
             <h2>Git &amp; GitHub</h2>\
             <nav class='tabs' aria-label='Git &amp; GitHub sections'>{tabs}</nav>\
             {note}{vault_banner}{content}"
        )
    }

    fn render_overview(&self) -> String {
        let repo_tag = if self.repository.is_empty() {
            "<span class='tag'>not bound</span>"
        } else {
            "<span class='tag cyan'>bound</span>"
        };
        let additional = self.repositories.iter().filter(|r| !r.primary).count();
        let repo_body = if self.repository.is_empty() {
            "<p class='muted'>No repository bound yet. Required before opening or merging pull requests.</p>".to_owned()
        } else {
            let extra = if additional > 0 {
                format!("<dt>Additional repos</dt><dd>{additional}</dd>")
            } else {
                String::new()
            };
            format!(
                "<dl><dt>Repository</dt><dd><code>{}</code></dd><dt>Base</dt><dd><code>{}</code></dd><dt>PR merges</dt><dd>{}</dd><dt>Workflow dispatch</dt><dd>{}</dd>{extra}</dl>",
                escape(&self.repository),
                escape(&self.base),
                if self.allow_merge { "Enabled" } else { "Disabled" },
                if self.allow_dispatch { "Enabled" } else { "Disabled" },
            )
        };

        let (token_tag, token_detail) = match (&self.token_file_legacy, self.token_stored) {
            (Some(path), _) => (
                "<span class='tag cyan'>legacy file</span>".to_owned(),
                format!("Using legacy token file <code>{}</code>.", escape(path)),
            ),
            (None, Some(tier)) => (
                format!("<span class='tag cyan'>{}</span>", tier.tag()),
                format!("Vault entry <code>{}</code>.", escape(&self.token_secret)),
            ),
            (None, None) => (
                "<span class='tag'>required for PRs · not stored</span>".to_owned(),
                format!(
                    "Expected vault entry <code>{}</code> is not stored yet.",
                    escape(&self.token_secret)
                ),
            ),
        };

        let ssh_name = self.ssh_secret.as_deref().unwrap_or(self.default_ssh_secret);
        let (ssh_tag, ssh_detail) = match self.ssh_stored {
            Some(tier) => (
                format!("<span class='tag cyan'>{}</span>", tier.tag()),
                format!("Vault entry <code>{}</code>.", escape(ssh_name)),
            ),
            None => (
                "<span class='tag'>optional · not stored</span>".to_owned(),
                "Not configured. Only needed if you want vault-backed git push, fetch, or private checkouts over SSH."
                    .to_owned(),
            ),
        };

        let any_merge = self.allow_merge || self.repositories.iter().any(|r| r.allow_merge);
        let merge_card = if !self.repository.is_empty() && any_merge {
            format!(
                "<section class='record'><span class='tag cyan'>enabled</span><h3>Pull request merge</h3>\
                 <p class='muted'>Squash-merge an open, non-draft PR into <code>{}</code> by exact 40-character head SHA.</p>\
                 <p><a href='/github?tab=merge'>Merge a pull request →</a></p></section>",
                escape(&self.base)
            )
        } else {
            String::new()
        };

        format!(
            "<p class='intro'>Configure only what you need: an <strong>API token</strong> is required for GitHub pull requests; an <strong>SSH key</strong> is optional and only used for git over SSH.</p>\
             <section class='record'>{repo_tag}<h3>Repository binding</h3>{repo_body}\
             <p><a href='/github?tab=repository'>{}</a></p></section>\
             <section class='record'>{token_tag}<h3>GitHub API token</h3>\
             <p class='muted'>Required for opening and merging pull requests via the GitHub API.</p>\
             <p>{token_detail}</p>\
             <p><a href='/github?tab=token'>{}</a></p></section>\
             <section class='record'>{ssh_tag}<h3>Git SSH key</h3>\
             <p class='muted'>Optional. Used only for vault-backed git operations over SSH; does not replace an API token for PRs.</p>\
             <p>{ssh_detail}</p>\
             <p><a href='/github?tab=ssh'>{}</a></p></section>\
             {merge_card}",
            if self.repository.is_empty() {
                "Bind repository →"
            } else {
                "Edit repository binding →"
            },
            if self.token_stored.is_some() || self.token_file_legacy.is_some() {
                "Replace API token →"
            } else {
                "Add API token →"
            },
            if self.ssh_stored.is_some() {
                "Replace SSH key →"
            } else {
                "Add SSH key →"
            },
        )
    }

    fn render_repository(&self) -> String {
        let merge_checked = if self.allow_merge { " checked" } else { "" };
        let dispatch_checked = if self.allow_dispatch { " checked" } else { "" };
        let legacy_keep = match &self.token_file_legacy {
            Some(path) => format!(
                "<label><input type='checkbox' name='keep_legacy_token_file' value='yes' checked> Keep legacy token file (<code>{}</code>); uncheck to use the vault secret</label>",
                escape(path)
            ),
            None => String::new(),
        };
        let default_ssh = self.default_ssh_secret;
        let primary_card = format!(
            "<section class='record'><span class='tag'>required for PRs</span><h3>Primary repository binding</h3>\
             <p class='muted'>Choose which GitHub repository Control targets and which vault entries it reads. Leave the SSH key name blank if you only use the API token.</p>\
             <form method='post' action='{CONFIGURE}'>\
             <label>Repository (OWNER/REPO)<input name='repository' value='{}' placeholder='owner/repo' required maxlength='201'></label>\
             <label>Base branch<input name='base' value='{}' placeholder='main' required maxlength='200'></label>\
             <label>API token vault name (required for PRs)<input name='token_secret' value='{}' required maxlength='64'></label>\
             {legacy_keep}\
             <label>SSH key vault name (optional · git SSH only)<input name='ssh_secret' value='{}' placeholder='{default_ssh}' maxlength='64'></label>\
             <label><input type='checkbox' name='allow_merge' value='yes'{merge_checked}> Allow PR merges (exact 40-char head SHA required)</label>\
             <label><input type='checkbox' name='allow_dispatch' value='yes'{dispatch_checked}> Allow GitHub Actions workflow dispatch</label>\
             <div class='actions'><button class='primary'>Save repository binding</button></div>\
             </form></section>",
            escape(&self.repository),
            escape(&self.base),
            escape(&self.token_secret),
            escape(self.ssh_secret.as_deref().unwrap_or("")),
        );

        if self.repository.is_empty() {
            return primary_card;
        }

        let rows: String = self
            .repositories
            .iter()
            .map(|entry| {
                let role = if entry.primary {
                    "<span class='tag cyan'>primary</span>"
                } else {
                    "<span class='tag'>shared credentials</span>"
                };
                let mut perms = Vec::new();
                if entry.allow_merge {
                    perms.push("merge");
                }
                if entry.allow_dispatch {
                    perms.push("dispatch");
                }
                let perm_text = if perms.is_empty() {
                    "read-only".to_owned()
                } else {
                    perms.join(" · ")
                };
                let cred_note = match (&entry.token_secret, &entry.ssh_secret) {
                    (None, None) => "inherits default vault token / SSH".to_owned(),
                    (Some(tok), None) => format!("token <code>{}</code>", escape(tok)),
                    (None, Some(ssh)) => format!("default token · SSH <code>{}</code>", escape(ssh)),
                    (Some(tok), Some(ssh)) => {
                        format!("token <code>{}</code> · SSH <code>{}</code>", escape(tok), escape(ssh))
                    }
                };
                let remove = if entry.primary {
                    String::new()
                } else {
                    format!(
                        "<form class='inline' method='post' action='{REPO_REMOVE}'>\
                         <input type='hidden' name='repository' value='{}'>\
                         <button>Remove</button></form>",
                        escape(&entry.repository)
                    )
                };
                format!(
                    "<div class='row'>{role} <code>{}</code> <span class='muted'>base <code>{}</code> · {perm_text} · {cred_note}</span> {remove}</div>",
                    escape(&entry.repository),
                    escape(&entry.base),
                )
            })
            .collect();

        let authorized_card = format!(
            "<section class='record'><span class='tag cyan'>{} authorized</span><h3>Authorized repositories</h3>\
             <p class='muted'>Additional repositories share the configured API token and SSH key unless an override vault name is supplied.</p>\
             {rows}\
             <form method='post' action='{REPO_ADD}'>\
             <label>Add repository (OWNER/REPO)<input name='repository' placeholder='owner/other-repo' required maxlength='201'></label>\
             <label>Base branch<input name='base' value='main' placeholder='main' required maxlength='200'></label>\
             <label>API token vault override (optional)<input name='token_secret' placeholder='inherit {}' maxlength='64'></label>\
             <label>SSH key vault override (optional)<input name='ssh_secret' placeholder='inherit default' maxlength='64'></label>\
             <label><input type='checkbox' name='allow_merge' value='yes'> Allow PR merges</label>\
             <label><input type='checkbox' name='allow_dispatch' value='yes'> Allow GitHub Actions workflow dispatch</label>\
             <div class='actions'><button class='primary'>Add repository</button></div>\
             </form></section>",
            self.repositories.len().max(1),
            escape(&self.token_secret),
        );

        format!("{primary_card}{authorized_card}")
    }

    fn render_token(&self) -> String {
        if !self.vault_available {
            return "<section class='record'><h3>GitHub API token</h3><p class='muted'>Initialize or recover the <a href='/secrets'>Secrets vault</a> first.</p></section>".to_owned();
        }
        let status_tag = match self.token_stored {
            Some(tier) => format!("<span class='tag cyan'>{}</span>", tier.tag()),
            None => "<span class='tag'>required for PRs</span>".to_owned(),
        };
        format!(
            "<section class='record'>{status_tag}<h3>Store GitHub API token in vault</h3>\
             <p class='muted'>Required for opening and merging pull requests. Stored encrypted in Control's vault and never displayed or mounted into worker containers.</p>\
             <form method='post' action='/secrets'>\
             <input type='hidden' name='action' value='add'>\
             <input type='hidden' name='return' value='github'>\
             <label>Secret name<input name='name' value='{}' required maxlength='64'></label>\
             {TIER_SELECT}\
             <label>GitHub personal access token<input type='password' name='value' required autocomplete='new-password'></label>\
             <label><input type='checkbox' name='replace' value='yes' checked> Replace existing secret</label>\
             <div class='actions'><button class='primary'>Save API token to vault</button></div>\
             </form></section>",
            escape(&self.token_secret),
        )
    }

    fn render_ssh(&self) -> String {
        if !self.vault_available {
            return "<section class='record'><h3>Git SSH key</h3><p class='muted'>Initialize or recover the <a href='/secrets'>Secrets vault</a> first.</p></section>".to_owned();
        }
        let ssh_default_name = self.ssh_secret.as_deref().unwrap_or(self.default_ssh_secret);
        let status_tag = match self.ssh_stored {
            Some(tier) => format!("<span class='tag cyan'>{}</span>", tier.tag()),
            None => "<span class='tag'>optional</span>".to_owned(),
        };
        format!(
            "<section class='record'>{status_tag}<h3>Store Git SSH private key in vault</h3>\
             <p class='muted'>Optional. Only needed for vault-backed git SSH operations (push, fetch, or private repo checkouts). Encrypted into the vault and zeroized from memory immediately.</p>\
             <form method='post' action='/secrets'>\
             <input type='hidden' name='action' value='add'>\
             <input type='hidden' name='return' value='github'>\
             <label>Secret name<input name='name' value='{}' required maxlength='64'></label>\
             {TIER_SELECT}\
             <label>SSH private key<textarea name='value' rows='6' required autocomplete='off' spellcheck='false' placeholder='-----BEGIN OPENSSH PRIVATE KEY-----'></textarea></label>\
             <label><input type='checkbox' name='replace' value='yes' checked> Replace existing secret</label>\
             <div class='actions'><button class='primary'>Save SSH key to vault</button></div>\
             </form></section>",
            escape(ssh_default_name),
        )
    }

    fn render_merge(&self) -> String {
        let mergeable: Vec<(&str, &str)> = if self.repositories.is_empty() {
            if !self.repository.is_empty() && self.allow_merge {
                vec![(self.repository.as_str(), self.base.as_str())]
            } else {
                Vec::new()
            }
        } else {
            self.repositories
                .iter()
                .filter(|r| r.allow_merge)
                .map(|r| (r.repository.as_str(), r.base.as_str()))
                .collect()
        };
        if mergeable.is_empty() {
            return "<section class='record'><span class='tag'>disabled</span><h3>Squash-merge pull request</h3>\
                    <p class='muted'>Bind a repository and enable <strong>Allow PR merges</strong> in <a href='/github?tab=repository'>Repositories</a> first.</p></section>"
                .to_owned();
        }
        let repo_select = if mergeable.len() > 1 {
            let options: String = mergeable
                .iter()
                .enumerate()
                .map(|(idx, (repo, base))| {
                    let selected = if idx == 0 { " selected" } else { "" };
                    format!(
                        "<option value='{}'{selected}>{} (base {})</option>",
                        escape(repo),
                        escape(repo),
                        escape(base)
                    )
                })
                .collect();
            format!("<label>Repository<select name='repository'>{options}</select></label>")
        } else {
            format!(
                "<input type='hidden' name='repository' value='{}'>",
                escape(mergeable[0].0)
            )
        };
        format!(
            "<section class='record'><span class='tag cyan'>enabled</span><h3>Squash-merge pull request</h3>\
             <p class='muted'>Merges only an open, non-draft PR targeting the bound base branch (<code>{}</code>) whose current head matches the exact 40-character SHA.</p>\
             <form method='post' action='{MERGE}'>\
             {repo_select}\
             <label>PR number<input type='number' name='pull_request' min='1' required></label>\
             <label>Expected head SHA (40 hex chars)<input name='expected_head_sha' required pattern='[0-9a-fA-F]{{40}}' maxlength='40' placeholder='0123456789abcdef…'></label>\
             <label>Method<select name='method'><option value='squash' selected>Squash and merge</option><option value='merge'>Create merge commit</option><option value='rebase'>Rebase and merge</option></select></label>\
             <div class='actions'><button class='primary'>Merge pull request</button></div>\
             </form></section>",
            escape(mergeable[0].1),
        )
    }
}
