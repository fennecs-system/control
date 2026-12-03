//! Operator-only presentation of the shared provider login operations.
use crate::{
    accounts::{AccountKind, AccountName},
    backend::Backend,
    server::routes::Response,
};
use control_agent::ApiKey;
use control_effect::spawn::{Spawner, Start};
use control_http::Policy;
use std::{
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const PAGE: &str = "/providers/sign-in";
const PROVIDERS: &str = "/?view=providers";
const API_KEY_BACKENDS: [Backend; 2] = [Backend::Codex, Backend::Claude];

#[derive(Default)]
pub(crate) struct SignIns(Mutex<Option<Arc<Attempt>>>);

struct Attempt {
    id: u64,
    account: AccountName,
    cancelled: AtomicBool,
    progress: Mutex<Progress>,
}

enum Progress {
    Starting,
    Approve(control_codex::DeviceCode),
    Saved,
    Failed(String),
    Cancelled,
}

impl Progress {
    fn active(&self) -> bool {
        matches!(self, Self::Starting | Self::Approve(_))
    }
}

impl Attempt {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SignIns {
    fn latest(&self) -> Option<Arc<Attempt>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn start(&self, spawner: &Spawner, name: AccountName) -> io::Result<()> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|attempt| attempt.progress().active()) {
            return Err(io::Error::other("Finish or cancel the current Codex sign-in first."));
        }
        let image = crate::logins::codex_device_image()?;
        let account = crate::providers::accounts::ensure_account(Backend::Codex, &name, AccountKind::Subscription)?;
        let attempt = Arc::new(Attempt {
            id: crate::ids::stamp(),
            account: name,
            cancelled: AtomicBool::new(false),
            progress: Mutex::new(Progress::Starting),
        });
        *slot = Some(Arc::clone(&attempt));
        drop(slot);
        let refused = Arc::clone(&attempt);
        spawner.run(
            Start::job(Some("codex-device-login".into()), move || {
                let cancelled = || attempt.cancelled.load(Ordering::Acquire) || crate::shutdown::requested();
                let result = crate::logins::codex_device(&account, &image, &cancelled, |prompt| {
                    *attempt.progress() = Progress::Approve(prompt);
                });
                *attempt.progress() = match result {
                    Ok(()) => Progress::Saved,
                    Err(_) if cancelled() => Progress::Cancelled,
                    Err(error) => Progress::Failed(error.to_string()),
                };
            })
            .or_else(move |_| *refused.progress() = Progress::Failed("Could not start the Codex login job.".into())),
        )
    }

    fn make_primary(&self, id: &str) -> io::Result<()> {
        let attempt = self
            .latest()
            .filter(|attempt| {
                id.parse::<u64>().ok() == Some(attempt.id) && matches!(*attempt.progress(), Progress::Saved)
            })
            .ok_or_else(|| io::Error::other("Finish signing in to this Codex account first."))?;
        crate::providers::accounts::primary_codex_subscription(&attempt.account)
    }
}

pub(crate) fn http(sign_ins: &SignIns, spawner: &Spawner, method: &str, target: &str, body: &[u8]) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != PAGE {
        return None;
    }
    Some(match method {
        "GET" => {
            let fields = crate::fields(query);
            page(
                sign_ins,
                field(&fields, "provider"),
                field(&fields, "account"),
                field(&fields, "saved"),
                "",
            )
        }
        "POST" => {
            let mut fields = crate::fields(&String::from_utf8_lossy(body));
            let bytes = zeroize::Zeroizing::new(fields.remove("key").unwrap_or_default());
            let provider = field(&fields, "provider");
            let name = field(&fields, "account");
            let result = match field(&fields, "action") {
                "key" => save_key(spawner, provider, name, bytes.as_bytes()).map(|()| "/providers/sign-in?saved=yes"),
                "codex" => named(name)
                    .and_then(|name| sign_ins.start(spawner, name))
                    .map(|()| PAGE),
                "primary" => sign_ins
                    .make_primary(field(&fields, "attempt"))
                    .map(|()| "/?view=providers#saved"),
                "cancel" => {
                    if let Some(attempt) = sign_ins.latest()
                        && field(&fields, "attempt").parse::<u64>().ok() == Some(attempt.id)
                    {
                        attempt.cancelled.store(true, Ordering::Release);
                    }
                    Ok(PAGE)
                }
                _ => Err(io::Error::other("Choose a provider sign-in action.")),
            };
            match result {
                Ok(location) => Response::built(
                    "303 See Other",
                    "text/plain",
                    b"",
                    &format!("Location: {location}\r\n"),
                    Policy::Restricted,
                ),
                Err(error) => page(sign_ins, provider, name, "", &error.to_string()),
            }
        }
        _ => Response::built(
            "405 Method Not Allowed",
            "text/plain",
            b"Use GET or POST.",
            "Allow: GET, POST\r\n",
            Policy::Restricted,
        ),
    })
}

fn field<'a>(fields: &'a std::collections::HashMap<String, String>, name: &str) -> &'a str {
    fields.get(name).map_or("", String::as_str)
}

fn named(name: &str) -> io::Result<AccountName> {
    let name = AccountName::try_from(name).map_err(|error| io::Error::other(error.to_string()))?;
    if name.is_implicit() {
        return Err(io::Error::other("Choose a name for this account other than default."));
    }
    Ok(name)
}

fn save_key(spawner: &Spawner, provider: &str, name: &str, bytes: &[u8]) -> io::Result<()> {
    let backend = API_KEY_BACKENDS
        .into_iter()
        .find(|backend| backend.id() == provider)
        .ok_or_else(|| io::Error::other("Choose Codex or Claude Code."))?;
    let name = named(name)?;
    let key = ApiKey::read(bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let account = crate::providers::accounts::ensure_account(backend, &name, AccountKind::ApiKey)?;
    crate::logins::save_key(spawner, &account, &key)
}

fn page(sign_ins: &SignIns, provider: &str, account: &str, saved: &str, error: &str) -> Response {
    let options: String = API_KEY_BACKENDS
        .into_iter()
        .map(|backend| {
            let id = backend.id();
            let selected = if provider == id { " selected" } else { "" };
            format!(
                "<option value='{id}'{selected}>{}</option>",
                crate::escape(backend.label())
            )
        })
        .collect();
    let account = crate::escape(account);
    let latest = sign_ins.latest();
    let mut progress = String::new();
    let mut refresh = "";
    if let Some(attempt) = latest {
        let name = crate::escape(attempt.account.as_str());
        let check = "<a class='provider-secondary' href='/providers/sign-in'>Check status</a>";
        let cancel = || {
            format!(
                "<form method='post' action='{PAGE}'><input type='hidden' name='attempt' value='{}'><button class='provider-secondary' name='action' value='cancel'>Cancel sign-in</button></form>",
                attempt.id
            )
        };
        progress = match &*attempt.progress() {
            Progress::Starting => {
                refresh = "Refresh: 2\r\n";
                format!(
                    "<p role='status'>Starting Codex sign-in for {name}…</p>{check}{}",
                    cancel()
                )
            }
            Progress::Approve(prompt) => {
                refresh = "Refresh: 5\r\n";
                format!(
                    "<p role='status'>Continue in your browser and enter <code>{}</code> to connect {name}.</p><p><a class='provider-secondary' href='{}' target='_blank' rel='noopener noreferrer'>Continue to ChatGPT ↗</a> {check}</p>{}",
                    crate::escape(prompt.code()),
                    prompt.verification_url(),
                    cancel()
                )
            }
            Progress::Saved => {
                format!(
                    "<p class='save-confirmation' role='status'>Codex account {name} is connected.</p><p>Use {name} for Codex turns that do not specify an account.</p><form method='post' action='{PAGE}'><input type='hidden' name='attempt' value='{}'><button class='primary' name='action' value='primary'>Make {name} the primary Codex account</button></form>",
                    attempt.id
                )
            }
            Progress::Failed(error) => format!("<p role='alert'>{}</p>", crate::escape(error)),
            Progress::Cancelled => "<p role='status'>Codex sign-in cancelled.</p>".into(),
        };
    }
    let status = if !error.is_empty() {
        format!("<p role='alert'>{}</p>", crate::escape(error))
    } else if saved == "yes" {
        "<p class='save-confirmation' role='status'>API key saved. Choose the account in the model picker.</p>".into()
    } else {
        String::new()
    };
    let body = crate::pages::shell(
        "providers",
        &format!(
            "<p><a href='{PROVIDERS}'>← Providers</a></p><h2>Connect a provider</h2>{status}<div class='provider-page'><section id='codex-subscription' class='provider-section'><h3>Codex subscription</h3><p>Choose a nickname for this account in Control, then sign in with ChatGPT.</p>{progress}<form method='post' action='{PAGE}'><label>Account nickname<input placeholder='work' name='account' value='{account}' required maxlength='32' autocomplete='off'></label><button class='primary' name='action' value='codex'>Sign in with ChatGPT</button></form></section><section id='api-key' class='provider-section'><h3>API key</h3><p>Usage is billed to the key owner.</p><form method='post' action='{PAGE}'><label>Provider<select name='provider'>{options}</select></label><label>Account nickname<input placeholder='work' name='account' value='{account}' required maxlength='32' autocomplete='off'></label><label>API key<input type='password' name='key' required maxlength='4096' autocomplete='new-password'></label><button class='primary' name='action' value='key'>Save API key</button></form></section></div>",
        ),
    );
    Response::built(
        if error.is_empty() { "200 OK" } else { "400 Bad Request" },
        "text/html; charset=utf-8",
        body.as_bytes(),
        refresh,
        Policy::Restricted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::routes::{Admission, Request, admit};
    use control_effect::spawn::Inline;

    const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn sign_in_requires_operator_admission_and_a_same_origin_post() {
        let access = crate::access::Access::for_tests(TOKEN);
        let header =
            |extra: &str| format!("POST {PAGE} HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n{extra}Content-Length: 0\r\n\r\n");
        let cookie = format!("Cookie: control_operator={TOKEN}\r\n");
        for denied in [
            header(""),
            header(&format!("{cookie}Origin: https://foreign.example\r\n")),
        ] {
            assert!(matches!(admit(&Request::parse(&denied), &access), Admission::Answer(_)));
        }
        assert!(matches!(
            admit(
                &Request::parse(&header(&format!("{cookie}Origin: http://127.0.0.1:8080\r\n"))),
                &access
            ),
            Admission::Body(_)
        ));
    }

    #[test]
    fn a_private_key_error_does_not_reflect_the_submitted_input() {
        let spawner = Spawner::new(Arc::new(Inline::default()));
        let response = http(
            &SignIns::default(),
            &spawner,
            "POST",
            PAGE,
            b"action=key&provider=claude&account=test&key=PRIVATE-CANARY%20bad",
        )
        .unwrap();
        let Response::Built(bytes) = response else {
            panic!("expected a built page")
        };
        let page = String::from_utf8(bytes).unwrap();
        assert!(page.starts_with("HTTP/1.1 400"));
        assert!(page.contains("type='password'"));
        assert!(!page.contains("PRIVATE-CANARY"));
    }

    #[test]
    fn primary_action_belongs_to_the_completed_sign_in() {
        let attempt = Arc::new(Attempt {
            id: 42,
            account: AccountName::try_from("work").unwrap(),
            cancelled: AtomicBool::new(false),
            progress: Mutex::new(Progress::Starting),
        });
        let sign_ins = SignIns(Mutex::new(Some(Arc::clone(&attempt))));
        assert!(sign_ins.make_primary("42").is_err());
        *attempt.progress() = Progress::Saved;
        assert!(sign_ins.make_primary("41").is_err());
        let Response::Built(bytes) = page(&sign_ins, "", "", "", "") else {
            panic!("expected the sign-in page")
        };
        let page = String::from_utf8(bytes).unwrap();
        assert!(page.contains("Make work the primary Codex account"));
        assert!(page.contains("name='attempt' value='42'"));
        assert!(!page.contains("Refresh:"));
    }
}
