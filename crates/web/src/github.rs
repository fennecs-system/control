//! Pure HTML renderer for the operator Git & GitHub vault integration page (`/github`).
use crate::html::escape;

pub const CONFIGURE: &str = "/github/configure";
pub const MERGE: &str = "/github/merge";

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

/// Pure view model for `/github`. Never holds secret bytes.
pub struct Page {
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

impl Page {
    pub fn render_body(&self) -> String {
        let note = match &self.notice {
            None => String::new(),
            Some(Notice::Ok(text)) => format!("<p class='save-confirmation' role='status'>{}</p>", escape(text)),
            Some(Notice::Error(text)) => format!("<p class='save-error' role='alert'>{}</p>", escape(text)),
        };

        let vault_status = match self.standing {
            VaultStanding::Unavailable => "<p>The secrets vault could not be opened. Open <a href='/secrets'>Secrets vault</a> to initialize or recover it before saving credentials.</p>".to_owned(),
            VaultStanding::PerUse => "<p class='muted'>Vault ready (no hardware factor; Standard secrets open per use).</p>".to_owned(),
            VaultStanding::Locked => "<p>Standard vault tier is locked. Unlock to use Standard-tier GitHub tokens or SSH keys.</p><form method='post' action='/github/unlock'><button>Unlock vault</button></form>".to_owned(),
            VaultStanding::Unlocked { seconds_left } => format!(
                "<p class='muted'>Standard vault tier unlocked ({} min {} s remaining).</p>",
                seconds_left / 60,
                seconds_left % 60
            ),
        };

        let tier_label = |tier: Option<SecretTier>| match tier {
            Some(SecretTier::Everyday) => "stored in vault (everyday)",
            Some(SecretTier::Standard) => "stored in vault (standard)",
            Some(SecretTier::Guarded) => "stored in vault (guarded — move to everyday or standard for API use)",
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
        let default_ssh = self.default_ssh_secret;
        let ssh_default_name = self.ssh_secret.as_deref().unwrap_or(default_ssh);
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
             <label>SSH key vault name (optional)<input name='ssh_secret' value='{}' placeholder='{default_ssh}' maxlength='64'></label>\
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

        format!(
            "<p><a href='/?view=integrations'>← Integrations</a> · <a href='/secrets'>Secrets vault</a></p>\
             <h2>Git &amp; GitHub</h2>\
             {note}{binding_summary}{vault_status}{vault_forms}{binding_form}{merge_section}\
             <p class='muted'>CLI: <code>control github configure --repository OWNER/REPO --token-secret {} [--ssh-secret {}] --allow-merge</code> · <code>control github merge PR --sha SHA</code> · MCP: <code>control.github.merge_pr</code>.</p>",
            escape(&self.token_secret),
            escape(ssh_default_name),
        )
    }
}
