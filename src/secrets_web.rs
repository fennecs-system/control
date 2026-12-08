//! Private operator forms over the same command service as `control secrets`.
use crate::node_secrets::{NodeSecrets, Standing};
use crate::pages::escape;
use crate::server::routes::Response;
use control_http::Policy;
use control_secrets::{Tier, UnixSeconds};
use serde_json::json;
use std::fmt::Write;
use zeroize::Zeroize;

fn tier_select(selected: Option<Tier>) -> String {
    let mut html = String::from("<label>Access tier<select name='tier' required>");
    if selected.is_none() {
        html.push_str("<option value=''>Choose tier</option>");
    }
    for (tier, label) in [
        (Tier::Everyday, "Everyday · open while Control runs"),
        (Tier::Standard, "Standard · hardware unlock session"),
        (Tier::Guarded, "Guarded · hardware touch per use"),
    ] {
        let attr = if selected == Some(tier) { " selected" } else { "" };
        let _ = write!(html, "<option value='{tier}'{attr}>{label}</option>");
    }
    html.push_str("</select></label>");
    html
}

pub(crate) fn http(
    secrets: &NodeSecrets,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !matches!(path, "/secrets" | "/secrets/value" | "/secrets/unlock") {
        return None;
    }
    let response = match (method, path) {
        ("GET", "/secrets") => {
            let params = crate::fields(query);
            let just_unlocked = params.get("ok").is_some_and(|v| v == "unlocked");
            render_page(secrets, None, just_unlocked, "200 OK", sidebar, &dms())
        }
        ("POST", "/secrets/unlock") => match unlock(secrets) {
            Ok(()) => redirect("/secrets?ok=unlocked"),
            Err(error) => render_page(
                secrets,
                Some(Notice::Error(error.to_string())),
                false,
                "400 Bad Request",
                sidebar,
                &dms(),
            ),
        },
        ("POST", "/secrets/value") => {
            let fields = crate::fields(query);
            let name = fields.get("name").map(String::as_str).unwrap_or("");
            let tier = fields.get("tier").map(String::as_str).unwrap_or("");
            let mut args = vec!["add".into(), name.into(), "--tier".into(), tier.into()];
            if fields.get("replace").is_some_and(|v| v == "yes") {
                args.push("--replace".into());
            }
            let result = crate::secrets_cli::operator(&args, body);
            let value = match &result {
                Ok(message) => json!({"message":message}),
                Err(error) => json!({"error":error.to_string()}),
            };
            Response::built(
                if result.is_ok() { "200 OK" } else { "400 Bad Request" },
                "application/json",
                value.to_string().as_bytes(),
                "",
                Policy::Restricted,
            )
        }
        ("POST", "/secrets") => {
            let mut fields = crate::fields(&String::from_utf8_lossy(body));
            let args = form_args(&fields);
            let mut value = zeroize::Zeroizing::new(fields.remove("value").unwrap_or_default());
            let result = args.and_then(|args| crate::secrets_cli::operator(&args, value.as_bytes()));
            value.zeroize();
            if result.is_ok()
                && let Some(location) = return_location(&fields)
            {
                return Some(redirect(location));
            }
            let (status, notice) = match result {
                Ok(message) => ("200 OK", Some(Notice::Ok(message))),
                Err(error) => ("400 Bad Request", Some(Notice::Error(error.to_string()))),
            };
            render_page(secrets, notice, false, status, sidebar, &dms())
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

fn return_location(fields: &std::collections::HashMap<String, String>) -> Option<&'static str> {
    match fields.get("return").map(String::as_str) {
        Some("google") => Some("/google"),
        Some("github") => Some("/github?ok=secret_saved"),
        Some("discord") | Some("discord-access") => Some("/discord?ok=token_saved"),
        _ => None,
    }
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

fn unlock(secrets: &NodeSecrets) -> std::io::Result<()> {
    crate::secrets_cli::with_factor(|factor| {
        secrets
            .unlock(factor, || UnixSeconds(crate::config::unix_seconds()))
            .map_err(std::io::Error::other)
    })
}

fn form_args(fields: &std::collections::HashMap<String, String>) -> std::io::Result<Vec<String>> {
    let field = |name| fields.get(name).map(String::as_str).unwrap_or("");
    let mut args = match field("action") {
        "add" | "retier" => vec![
            field("action").into(),
            field("name").into(),
            "--tier".into(),
            field("tier").into(),
        ],
        "remove" => vec![field("action").into(), field("name").into()],
        "init" => vec!["init".into(), "--recovery-out".into(), field("recovery").into()],
        "recover" => vec!["recover".into(), "--recovery-key".into(), field("recovery").into()],
        "rekey" => vec!["rekey".into()],
        _ => return Err(std::io::Error::other("Choose a vault action.")),
    };
    if field("action") == "add" && field("replace") == "yes" {
        args.push("--replace".into());
    }
    if matches!(field("action"), "init" | "recover" | "rekey") && field("enclave") == "yes" {
        args.push("--secure-enclave".into());
    }
    Ok(args)
}

#[derive(Clone, Debug)]
pub(crate) enum Notice {
    Ok(String),
    Error(String),
}

/// One secret row for `/secrets`. Metadata only — never holds secret bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SecretRow {
    pub(crate) name: String,
    pub(crate) tier: Tier,
    pub(crate) generation: u64,
    pub(crate) updated: u64,
}

/// Pure view model for `/secrets`. Never holds secret bytes.
pub(crate) struct VaultView {
    pub(crate) standing: Standing,
    pub(crate) entries: Option<Vec<SecretRow>>,
    pub(crate) notice: Option<Notice>,
    pub(crate) just_unlocked: bool,
}

impl VaultView {
    pub(crate) fn load(secrets: &NodeSecrets, notice: Option<Notice>, just_unlocked: bool) -> Self {
        let now = UnixSeconds(crate::config::unix_seconds());
        let standing = secrets.standing(now);
        let entries = secrets.store().and_then(|store| store.list().ok()).map(|list| {
            list.into_iter()
                .map(|(name, entry)| SecretRow {
                    name: name.as_str().to_owned(),
                    tier: entry.tier,
                    generation: entry.generation.0,
                    updated: entry.updated.0,
                })
                .collect()
        });
        Self {
            standing,
            entries,
            notice,
            just_unlocked,
        }
    }

    #[cfg(test)]
    pub(crate) fn render(&self) -> String {
        self.render_with(crate::Sidebar::Open, &crate::navigation::SidebarDms::empty())
    }
    pub(crate) fn render_with(&self, sidebar: crate::Sidebar, dms: &crate::navigation::SidebarDms) -> String {
        let bar_actions = match self.standing {
            Standing::Locked => {
                "<span class='tag'>locked</span><form class='vault-unlock-form' method='post' action='/secrets/unlock'><button class='primary'>Unlock</button></form>".to_owned()
            }
            Standing::Unlocked { seconds_left } => format!(
                "<span class='vault-unlocked-badge'>Unlocked · {} min {} s</span>",
                seconds_left / 60,
                seconds_left % 60
            ),
            Standing::PerUse => "<span class='tag cyan'>open · key file</span>".to_owned(),
            Standing::Unavailable => "<span class='tag'>unavailable</span>".to_owned(),
        };

        let unlocked_banner = match self.standing {
            Standing::Unlocked { seconds_left } => {
                let fresh = if self.just_unlocked { " fresh" } else { "" };
                format!(
                    "<div class='vault-unlocked-banner{fresh}' role='status'><strong>Unlocked</strong> · {} min {} s remaining</div>",
                    seconds_left / 60,
                    seconds_left % 60
                )
            }
            Standing::PerUse if self.just_unlocked => {
                "<div class='vault-unlocked-banner fresh' role='status'><strong>Vault open</strong> · key file mode</div>"
                    .to_owned()
            }
            _ => String::new(),
        };

        let notice = match &self.notice {
            None => String::new(),
            Some(Notice::Ok(text)) => format!("<p class='save-confirmation' role='status'>{}</p>", escape(text)),
            Some(Notice::Error(text)) => format!("<p class='save-error' role='alert'>{}</p>", escape(text)),
        };

        let add_disclosure = format!(
            "<details class='vault-add'><summary class='primary'>＋ Add secret</summary>\
             <div class='vault-add-panel'>\
             <form method='post' action='/secrets'>\
             <input type='hidden' name='action' value='add'>\
             <label>Name<input name='name' required maxlength='64' placeholder='secret-name'></label>\
             {}\
             <label>Value<input type='password' name='value' required autocomplete='new-password'></label>\
             <label><input type='checkbox' name='replace' value='yes'> Replace existing</label>\
             <div class='actions'><button class='primary'>Save secret</button></div>\
             </form></div></details>",
            tier_select(None),
        );

        let table = match &self.entries {
            None => {
                "<div class='callout'>Vault unavailable. Initialize a new vault or recover an existing one below.</div>"
                    .to_owned()
            }
            Some(rows) if rows.is_empty() => format!(
                "<section class='record'><div class='record-head'><h3>Secrets</h3>{add_disclosure}</div>\
                 <div class='empty'>No secrets stored.</div></section>"
            ),
            Some(rows) => {
                let mut html = format!(
                    "<section class='record'><div class='record-head'><h3>Secrets</h3>{add_disclosure}</div>\
                     <div class='vault-table-wrap'><table class='vault-table'><thead><tr>\
                     <th>Name</th><th>Tier</th><th>Generation</th><th>Updated</th><th class='vault-table-action'>Actions</th>\
                     </tr></thead><tbody>"
                );
                for row in rows {
                    let tier_class = match row.tier {
                        Tier::Everyday => "tag cyan",
                        Tier::Standard | Tier::Guarded => "tag",
                    };
                    let escaped_name = escape(&row.name);
                    let retier_select = tier_select(Some(row.tier));
                    let _ = write!(
                        html,
                        "<tr><td><code>{escaped_name}</code></td>\
                         <td><span class='{tier_class}'>{}</span></td>\
                         <td>#{}</td>\
                         <td>{}</td>\
                         <td class='vault-table-action'>\
                         <details class='vault-row-menu'>\
                         <summary aria-label='Edit secret'>Edit</summary>\
                         <div class='vault-row-panel'>\
                         <div class='vault-row-title'><code>{escaped_name}</code></div>\
                         <form class='vault-row-form' method='post' action='/secrets'>\
                         <input type='hidden' name='action' value='add'>\
                         <input type='hidden' name='name' value='{escaped_name}'>\
                         <input type='hidden' name='tier' value='{}'>\
                         <input type='hidden' name='replace' value='yes'>\
                         <label>Replace value<input type='password' name='value' required autocomplete='new-password' placeholder='New secret value'></label>\
                         <button class='primary'>Replace</button>\
                         </form>\
                         <form class='vault-row-form' method='post' action='/secrets'>\
                         <input type='hidden' name='action' value='retier'>\
                         <input type='hidden' name='name' value='{escaped_name}'>\
                         {retier_select}\
                         <button>Change tier</button>\
                         </form>\
                         <form class='vault-row-form vault-row-remove' method='post' action='/secrets'>\
                         <input type='hidden' name='action' value='remove'>\
                         <input type='hidden' name='name' value='{escaped_name}'>\
                         <button class='vault-danger'>Remove</button>\
                         </form>\
                         </div></details></td></tr>",
                        row.tier,
                        row.generation,
                        format_utc(row.updated),
                        row.tier,
                    );
                }
                html.push_str("</tbody></table></div></section>");
                html
            }
        };

        let body_class = if matches!(self.standing, Standing::Locked) {
            "vault-body vault-locked"
        } else {
            "vault-body"
        };
        let setup_open = if self.entries.is_none() { " open" } else { "" };

        let content = format!(
            "<div class='vault-topbar'><h2>Vault</h2><div class='vault-bar-actions'>{bar_actions}</div></div>\
             {unlocked_banner}{notice}\
             <div class='{body_class}'>\
             {table}\
             <details class='record vault-details'{setup_open}><summary>Setup &amp; recovery</summary>\
             <form method='post' action='/secrets'>\
             <label>Action<select name='action'><option value='init'>Initialize new vault</option><option value='rekey'>Rekey vault</option><option value='recover'>Recover vault</option></select></label>\
             <label>Recovery key path (init / recover)<input name='recovery' placeholder='/absolute/path/recovery.key'></label>\
             <label><input type='checkbox' name='enclave' value='yes'> Require Secure Enclave</label>\
             <div class='actions'><button class='primary'>Apply</button></div>\
             </form></details>\
             </div>"
        );
        crate::pages::shell_with_dms("secrets", &content, sidebar, dms)
    }
}

fn format_utc(seconds: u64) -> String {
    let day = seconds % 86_400;
    format!(
        "{} {:02}:{:02} UTC",
        control_web::usage::day_label(seconds),
        day / 3600,
        day % 3600 / 60
    )
}

fn render_page(
    secrets: &NodeSecrets,
    notice: Option<Notice>,
    just_unlocked: bool,
    status: &str,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> Response {
    let body = VaultView::load(secrets, notice, just_unlocked).render_with(sidebar, dms);
    Response::built(
        status,
        "text/html; charset=utf-8",
        body.as_bytes(),
        "",
        Policy::Restricted,
    )
}

#[cfg(test)]
mod tests;
