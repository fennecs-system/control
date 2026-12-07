//! Pure HTML renderer for the operator Git & GitHub vault integration page (`/github`).
use crate::html::escape;

pub const CONFIGURE: &str = "/github/configure";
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
            Self::Repository => "Repository",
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
        let repo_body = if self.repository.is_empty() {
            "<p class='muted'>No repository bound yet. Required before opening or merging pull requests.</p>".to_owned()
        } else {
            format!(
                "<dl><dt>Repository</dt><dd><code>{}</code></dd><dt>Base</dt><dd><code>{}</code></dd><dt>PR merges</dt><dd>{}</dd></dl>",
                escape(&self.repository),
                escape(&self.base),
                if self.allow_merge { "Enabled" } else { "Disabled" }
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

        let merge_card = if !self.repository.is_empty() && self.allow_merge {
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
        let legacy_keep = match &self.token_file_legacy {
            Some(path) => format!(
                "<label><input type='checkbox' name='keep_legacy_token_file' value='yes' checked> Keep legacy token file (<code>{}</code>); uncheck to use the vault secret</label>",
                escape(path)
            ),
            None => String::new(),
        };
        let default_ssh = self.default_ssh_secret;
        format!(
            "<section class='record'><span class='tag'>required for PRs</span><h3>Repository binding</h3>\
             <p class='muted'>Choose which GitHub repository Control targets and which vault entries it reads. Leave the SSH key name blank if you only use the API token.</p>\
             <form method='post' action='{CONFIGURE}'>\
             <label>Repository (OWNER/REPO)<input name='repository' value='{}' placeholder='owner/repo' required maxlength='201'></label>\
             <label>Base branch<input name='base' value='{}' placeholder='main' required maxlength='200'></label>\
             <label>API token vault name (required for PRs)<input name='token_secret' value='{}' required maxlength='64'></label>\
             {legacy_keep}\
             <label>SSH key vault name (optional · git SSH only)<input name='ssh_secret' value='{}' placeholder='{default_ssh}' maxlength='64'></label>\
             <label><input type='checkbox' name='allow_merge' value='yes'{merge_checked}> Allow PR merges (exact 40-char head SHA required)</label>\
             <div class='actions'><button class='primary'>Save repository binding</button></div>\
             </form></section>",
            escape(&self.repository),
            escape(&self.base),
            escape(&self.token_secret),
            escape(self.ssh_secret.as_deref().unwrap_or("")),
        )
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
        if self.repository.is_empty() || !self.allow_merge {
            return "<section class='record'><span class='tag'>disabled</span><h3>Squash-merge pull request</h3>\
                    <p class='muted'>Bind a repository and enable <strong>Allow PR merges</strong> in <a href='/github?tab=repository'>Repository</a> first.</p></section>"
                .to_owned();
        }
        format!(
            "<section class='record'><span class='tag cyan'>enabled</span><h3>Squash-merge pull request</h3>\
             <p class='muted'>Merges only an open, non-draft PR targeting <code>{}</code> whose current head matches the exact 40-character SHA.</p>\
             <form method='post' action='{MERGE}'>\
             <label>PR number<input type='number' name='pull_request' min='1' required></label>\
             <label>Expected head SHA (40 hex chars)<input name='expected_head_sha' required pattern='[0-9a-fA-F]{{40}}' maxlength='40' placeholder='0123456789abcdef…'></label>\
             <label>Method<select name='method'><option value='squash' selected>Squash and merge</option><option value='merge'>Create merge commit</option><option value='rebase'>Rebase and merge</option></select></label>\
             <div class='actions'><button class='primary'>Merge pull request</button></div>\
             </form></section>",
            escape(&self.base),
        )
    }
}
