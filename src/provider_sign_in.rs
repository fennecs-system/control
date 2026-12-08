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
const KEYS: &str = "/providers/api-key";
const STATUS: &str = "/providers/sign-in/status";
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

pub(crate) fn http(
    sign_ins: &SignIns,
    spawner: &Spawner,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" && path == STATUS {
        let fields = crate::fields(query);
        let id = field(&fields, "attempt").parse().ok();
        let (phase, active, html) = sign_ins.latest().filter(|attempt| Some(attempt.id) == id).map_or_else(
            || {
                (
                    "ended",
                    false,
                    "<p role='status'>This sign-in attempt has ended.</p>".into(),
                )
            },
            |attempt| progress(&attempt),
        );
        let payload = serde_json::json!([phase, active, html]).to_string();
        return Some(Response::built(
            "200 OK",
            "application/json",
            payload.as_bytes(),
            "",
            Policy::Restricted,
        ));
    }
    if !matches!(path, PAGE | KEYS) {
        return None;
    }
    Some(match method {
        "GET" => {
            let fields = crate::fields(query);
            let name = field(&fields, "account");
            let dms = dms();
            if path == KEYS {
                key_page(
                    field(&fields, "provider"),
                    name,
                    field(&fields, "saved"),
                    "",
                    sidebar,
                    &dms,
                )
            } else {
                page(sign_ins, name, "", sidebar, &dms)
            }
        }
        "POST" => {
            let mut fields = crate::fields(&String::from_utf8_lossy(body));
            let bytes = zeroize::Zeroizing::new(fields.remove("key").unwrap_or_default());
            let provider = field(&fields, "provider");
            let name = field(&fields, "account");
            let action = field(&fields, "action");
            let result = match (path, action) {
                (_, "key") => {
                    save_key(spawner, provider, name, bytes.as_bytes()).map(|()| "/providers/api-key?saved=yes")
                }
                (PAGE, "codex") => named(name)
                    .and_then(|name| sign_ins.start(spawner, name))
                    .map(|()| PAGE),
                (PAGE, "primary") => sign_ins
                    .make_primary(field(&fields, "attempt"))
                    .map(|()| "/?view=providers#saved"),
                (PAGE, "cancel") => {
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
                Err(error) if path == KEYS || action == "key" => {
                    key_page(provider, name, "", &error.to_string(), sidebar, &dms())
                }
                Err(error) => page(sign_ins, name, &error.to_string(), sidebar, &dms()),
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

fn progress(attempt: &Attempt) -> (&'static str, bool, String) {
    let progress = attempt.progress();
    let name = crate::escape(attempt.account.as_str());
    let id = attempt.id;
    let check = format!("<a class='provider-secondary' href='{PAGE}'>Check status</a>");
    let cancel = format!(
        "<form method='post' action='{PAGE}'><input type='hidden' name='attempt' value='{id}'><button class='provider-secondary' name='action' value='cancel'>Cancel sign-in</button></form>"
    );
    let (phase, html) = match &*progress {
        Progress::Starting => (
            "starting",
            format!(
                "<p role='status'>Starting Codex sign-in for {name}…</p><div class='provider-actions'>{check}{cancel}</div>"
            ),
        ),
        Progress::Approve(prompt) => (
            "approve",
            format!(
                "<p role='status'>Enter <code class='provider-device-code'>{}</code> in ChatGPT to connect {name}.</p><div class='provider-actions'><a class='primary' href='{}' target='_blank' rel='noopener noreferrer'>Continue to ChatGPT ↗</a>{check}{cancel}</div>",
                crate::escape(prompt.code()),
                prompt.verification_url()
            ),
        ),
        Progress::Saved => (
            "saved",
            format!(
                "<p class='save-confirmation' role='status'>Codex account {name} is connected.</p><div class='provider-actions'><form method='post' action='{PAGE}'><input type='hidden' name='attempt' value='{id}'><button class='primary' name='action' value='primary'>Make {name} the primary Codex account</button></form><a class='provider-secondary' href='{PROVIDERS}'>Back to Providers</a></div>"
            ),
        ),
        Progress::Failed(error) => ("failed", format!("<p role='alert'>{}</p>", crate::escape(error))),
        Progress::Cancelled => ("cancelled", "<p role='status'>Codex sign-in cancelled.</p>".into()),
    };
    (phase, progress.active(), html)
}

fn page(
    sign_ins: &SignIns,
    account: &str,
    error: &str,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> Response {
    let account = crate::escape(account);
    let (active, progress) = sign_ins.latest().map_or_else(
        || (false, String::new()),
        |attempt| {
            let (phase, active, html) = progress(&attempt);
            let live = if active {
                format!(" data-sign-in-status='{STATUS}?attempt={}'", attempt.id)
            } else {
                String::new()
            };
            (active, format!("<div data-sign-in-phase='{phase}'{live}>{html}</div>"))
        },
    );
    let content = format!(
        "<section id='codex-subscription' class='provider-section'><p class='provider-description'>Choose an account nickname to sign in with ChatGPT.</p>{progress}<form class='provider-credentials provider-connect-form' method='post' action='{PAGE}'><label>Account nickname<input placeholder='work' name='account' value='{account}' required maxlength='32' autocomplete='off'></label><div class='provider-actions'><button class='primary' name='action' value='codex'>Sign in with ChatGPT</button></div></form></section>"
    );
    form_page("Connect a Codex subscription", &content, error, active, sidebar, dms)
}

fn key_page(
    provider: &str,
    account: &str,
    saved: &str,
    error: &str,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> Response {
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
    let status = if error.is_empty() && saved == "yes" {
        "<p class='save-confirmation' role='status'>API key saved. Choose the account in the model picker.</p>"
    } else {
        ""
    };
    let content = format!(
        "<section id='api-key' class='provider-section'><p class='provider-description'>Use an API key to run Codex or Claude Code. Usage is billed to the key owner.</p>{status}<form class='provider-credentials' method='post' action='{KEYS}'><label>Run turns with<select name='provider'>{options}</select></label><label>Account nickname<input placeholder='work' name='account' value='{account}' required maxlength='32' autocomplete='off'></label><label>API key<input type='password' name='key' required maxlength='4096' autocomplete='new-password'></label><div class='provider-actions'><button class='primary' name='action' value='key'>Save API key</button></div></form></section>"
    );
    form_page("Add an API key", &content, error, false, sidebar, dms)
}

fn form_page(
    title: &str,
    content: &str,
    error: &str,
    active: bool,
    sidebar: crate::Sidebar,
    dms: &crate::navigation::SidebarDms,
) -> Response {
    let alert = if error.is_empty() {
        String::new()
    } else {
        format!("<p role='alert'>{}</p>", crate::escape(error))
    };
    let body = crate::pages::shell_with_dms(
        "providers",
        &format!(
            "<div class='providers-page provider-sign-in'><p><a href='{PROVIDERS}'>← Providers</a></p><h2>{title}</h2>{alert}{content}</div>",
        ),
        sidebar,
        dms,
    );
    let (body, policy) = if active {
        (crate::web_assets::with_client(&body), Policy::Client)
    } else {
        (body, Policy::Restricted)
    };
    Response::built(
        if error.is_empty() { "200 OK" } else { "400 Bad Request" },
        "text/html; charset=utf-8",
        body.as_bytes(),
        "",
        policy,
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
            KEYS,
            b"action=key&provider=claude&account=test&key=PRIVATE-CANARY%20bad",
            crate::Sidebar::Open,
            crate::navigation::SidebarDms::empty,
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
    fn subscription_and_key_forms_have_separate_destinations() {
        let spawner = Spawner::new(Arc::new(Inline::default()));
        let get = |target| {
            let Response::Built(bytes) = http(
                &SignIns::default(),
                &spawner,
                "GET",
                target,
                &[],
                crate::Sidebar::Open,
                crate::navigation::SidebarDms::empty,
            )
            .unwrap() else {
                panic!("expected a built page");
            };
            String::from_utf8(bytes).unwrap()
        };
        let subscription = get(PAGE);
        assert!(subscription.contains("Sign in with ChatGPT"));
        assert!(!subscription.contains("type='password'"));
        let keys = get("/providers/api-key?provider=claude&account=work");
        assert!(keys.contains("action='/providers/api-key'"));
        assert!(keys.contains("value='claude' selected"));
        assert!(keys.contains("value='work'"));
        assert!(!keys.contains("Sign in with ChatGPT"));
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
        let Response::Built(bytes) = page(
            &sign_ins,
            "",
            "",
            crate::Sidebar::Open,
            &crate::navigation::SidebarDms::empty(),
        ) else {
            panic!("expected the sign-in page")
        };
        let page = String::from_utf8(bytes).unwrap();
        assert!(page.contains("Make work the primary Codex account"));
        assert!(page.contains("name='attempt' value='42'"));
        assert!(!page.contains("Refresh:"));
    }

    #[test]
    fn an_active_attempt_polls_only_its_own_status_fragment() {
        let attempt = Arc::new(Attempt {
            id: 42,
            account: AccountName::try_from("work").unwrap(),
            cancelled: AtomicBool::new(false),
            progress: Mutex::new(Progress::Starting),
        });
        let sign_ins = SignIns(Mutex::new(Some(Arc::clone(&attempt))));
        let spawner = Spawner::new(Arc::new(Inline::default()));
        let body = |response| {
            let Response::Built(bytes) = response else {
                panic!("expected a built response")
            };
            String::from_utf8(bytes).unwrap()
        };
        let page = body(page(
            &sign_ins,
            "",
            "",
            crate::Sidebar::Open,
            &crate::navigation::SidebarDms::empty(),
        ));
        assert!(page.contains("data-sign-in-status='/providers/sign-in/status?attempt=42'"));
        assert!(!page.contains("Refresh:"));
        let status = |id| {
            let response = body(
                http(
                    &sign_ins,
                    &spawner,
                    "GET",
                    &format!("{STATUS}?attempt={id}"),
                    &[],
                    crate::Sidebar::Open,
                    crate::navigation::SidebarDms::empty,
                )
                .unwrap(),
            );
            serde_json::from_str::<(String, bool, String)>(response.split_once("\r\n\r\n").unwrap().1).unwrap()
        };
        assert_eq!(status(41).0, "ended");
        assert_eq!(status(42).0, "starting");
        assert!(status(42).1);
        *attempt.progress() = Progress::Saved;
        let (phase, active, html) = status(42);
        assert_eq!(phase, "saved");
        assert!(!active);
        assert!(html.contains("Make work the primary Codex account"));
    }
}
