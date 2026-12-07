//! Private operator forms over the same command service as `control secrets`.
use crate::server::routes::Response;
use control_http::Policy;
use serde_json::json;
use zeroize::Zeroize;

pub(crate) fn http(method: &str, target: &str, body: &[u8]) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !matches!(path, "/secrets" | "/secrets/value") {
        return None;
    }
    let response = match (method, path) {
        ("GET", "/secrets") => page(""),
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
                && let Some(location) = match fields.get("return").map(String::as_str) {
                    Some("google") => Some("Location: /google\r\n"),
                    Some("github") => Some("Location: /github?ok=secret_saved\r\n"),
                    _ => None,
                }
            {
                return Some(Response::built(
                    "303 See Other",
                    "text/plain",
                    b"",
                    location,
                    Policy::Restricted,
                ));
            }
            page(&match result {
                Ok(message) => message,
                Err(error) => error.to_string(),
            })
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

fn page(note: &str) -> Response {
    let metadata = crate::secrets_cli::operator(&["list".into()], b"")
        .map(|text| {
            if text.is_empty() {
                "Vault available. No secrets stored yet.".into()
            } else {
                text
            }
        })
        .unwrap_or_else(|error| {
            format!(
                "Vault unavailable: {error}. Initialize only if this is a new vault; otherwise recover or unlock it."
            )
        });
    let metadata = crate::pages::escape(&metadata);
    let note = crate::pages::escape(note);
    let tier = "<label>Access tier<select name='tier' required><option value=''>Choose an access tier</option><option value='everyday'>Everyday · available while Control runs</option><option value='standard'>Standard · unlock session with hardware</option><option value='guarded'>Guarded · hardware approval per use</option></select></label>";
    let body = crate::pages::shell(
        "integrations",
        &format!(
            "<p><a href='/?view=integrations'>← Integrations</a> · <a href='/github'>Git &amp; GitHub</a> · <a href='/google'>Google Docs &amp; Sheets</a></p><h2>Secrets vault</h2><p>Every Control interface uses this vault. Values are accepted here or at a hidden terminal prompt and are never displayed. Touch ID unlocks the vault; it does not create an entry.</p><p role='status'>{note}</p><pre>{metadata}</pre><h3>Add or replace a secret</h3><form method='post' action='/secrets'><input type='hidden' name='action' value='add'><label>Name<input name='name' required maxlength='64'></label>{tier}<label>Value<input type='password' name='value' required autocomplete='new-password'></label><label><input type='checkbox' name='replace' value='yes'> Replace existing value</label><button class='primary'>Save secret</button></form><details><summary>Vault setup and recovery</summary><p>The recovery path is on the server. Move the recovery key off this machine after initialization. Rekey reseals all entries; recovery needs the offline recovery key.</p><form method='post' action='/secrets'><label>Action<select name='action'><option value='init'>Initialize new vault</option><option value='rekey'>Rekey existing vault</option><option value='recover'>Recover existing vault</option></select></label><label>Recovery key path (init / recover)<input name='recovery' placeholder='/absolute/path/recovery.key'></label><label><input type='checkbox' name='enclave' value='yes'> Require this Mac's Secure Enclave</label><button class='primary'>Apply vault action</button></form></details><details><summary>Change a secret’s access tier</summary><form method='post' action='/secrets'><input type='hidden' name='action' value='retier'><label>Name<input name='name' required></label>{tier}<button>Change access tier</button></form></details><details><summary>Remove a secret</summary><form method='post' action='/secrets'><input type='hidden' name='action' value='remove'><label>Name<input name='name' required></label><button>Remove secret</button></form><p>Use Disconnect on the Google page to forget a Google sign-in.</p></details>"
        ),
    );
    Response::built(
        "200 OK",
        "text/html; charset=utf-8",
        body.as_bytes(),
        "",
        Policy::Restricted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn form_preserves_paths_with_spaces_and_never_puts_values_in_args() {
        let fields = crate::fields("action=init&recovery=%2Ftmp%2Fmy+offline+key&enclave=yes&value=CANARY");
        assert_eq!(
            form_args(&fields).unwrap(),
            ["init", "--recovery-out", "/tmp/my offline key", "--secure-enclave"]
        );
        let fields = crate::fields("action=add&name=google-client-secret&tier=standard&replace=yes&value=CANARY");
        assert_eq!(
            form_args(&fields).unwrap(),
            ["add", "google-client-secret", "--tier", "standard", "--replace"]
        );
    }
}
