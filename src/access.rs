//! Operator access is separate from worker and Discord identities.
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    process::Command,
};

pub struct Access {
    session: String,
    render: crate::artifacts::pane::render::Key,
}
fn random() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn private_file(path: &Path, text: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}
fn equal(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}
impl Access {
    pub fn load() -> io::Result<Self> {
        let path = crate::config::state("operator-session").map_err(io::Error::other)?;
        let session = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = random()?;
                private_file(&path, &s)?;
                s
            }
            Err(e) => return Err(e),
        };
        if session.len() != 64 || !session.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("Invalid operator session file"));
        }
        Ok(Self {
            render: crate::artifacts::pane::render::Key::of(&session),
            session,
        })
    }
    /// A fixed operator session for request tests that drive the whole handler.
    #[cfg(test)]
    pub fn for_tests(session: &str) -> Self {
        Self {
            render: crate::artifacts::pane::render::Key::of(session),
            session: session.to_owned(),
        }
    }
    /// Seals and opens the paths a rendered artifact loads its files from.
    pub(crate) fn render(&self) -> &crate::artifacts::pane::render::Key {
        &self.render
    }
    /// Whether a request is a GET of a path this node sealed for rendering.
    /// Such a page runs in an opaque origin: it sends no cookie and its
    /// subresource requests say `Origin: null`.
    pub(crate) fn sealed(&self, method: &str, target: &str) -> bool {
        method == "GET" && self.render.open(target.split('?').next().unwrap_or(target)).is_some()
    }
    fn authorized(&self, header: &str) -> bool {
        let cookie_ok = header
            .lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .flat_map(|(_, v)| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .any(|(name, value)| name == "control_operator" && equal(value, &self.session));
        if cookie_ok {
            return true;
        }
        header
            .lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .filter_map(|(_, v)| {
                v.trim()
                    .strip_prefix("Bearer ")
                    .or_else(|| v.trim().strip_prefix("bearer "))
            })
            .any(|token| equal(token.trim(), &self.session))
    }
    pub fn gate(&self, stream: &mut impl Write, method: &str, target: &str, header: &str) -> bool {
        if method == "GET" && target == "/health/build" {
            let body = serde_json::to_string(&crate::build_info::current()).expect("Build metadata is serializable");
            let _ = control_http::respond(
                stream,
                "200 OK",
                "application/json",
                body.as_bytes(),
                "",
                control_http::Policy::Access,
            );
            return true;
        }
        if method == "GET" && target == "/health" {
            let _ = control_http::respond(
                stream,
                "200 OK",
                "text/plain",
                b"Control is running.",
                "",
                control_http::Policy::Access,
            );
            return true;
        }
        if method == "GET"
            && let Some(rest) = target.strip_prefix("/unlock")
        {
            let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
            let destination = if query == "desktop-setup=1" {
                "/desktop-setup"
            } else {
                "/"
            };
            let token = path
                .strip_prefix('/')
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
            let unlocked = token.is_some_and(|token| {
                crate::config::state("operator-unlock").is_ok_and(|path| {
                    fs::read_to_string(&path).is_ok_and(|expected| equal(token, &expected))
                        && fs::remove_file(path).is_ok()
                })
            });
            if unlocked {
                let _ = control_http::respond(
                    stream,
                    "303 See Other",
                    "text/plain",
                    b"",
                    &format!(
                        "Location: {destination}\r\nSet-Cookie: control_operator={}; Path=/; Max-Age=2592000; HttpOnly; SameSite=Strict\r\n",
                        self.session
                    ),
                    control_http::Policy::Access,
                );
            } else if self.authorized(header) {
                // A used or stale link from a browser that is already signed in.
                let _ = control_http::respond(
                    stream,
                    "303 See Other",
                    "text/plain",
                    b"",
                    &format!("Location: {destination}\r\n"),
                    control_http::Policy::Access,
                );
            } else {
                denied(
                    stream,
                    "This sign-in link was already used or has expired. Links work once.",
                );
            }
            return true;
        }
        // A rendered artifact runs in an opaque origin that sends no cookie;
        // its sealed path is the grant, and opens only that output's files.
        if self.authorized(header) || self.sealed(method, target) || sign_in_callback(method, target) {
            return false;
        }
        denied(stream, "");
        true
    }
}
/// The one route outside the operator cookie: Google sends the browser back
/// cross-site, so the `SameSite=Strict` cookie is absent. A GET to exactly
/// this path completes only a sign-in the operator started from a gated
/// page, by its one-shot `state`; nothing else is reachable through it.
fn sign_in_callback(method: &str, target: &str) -> bool {
    method == "GET" && target.split_once('?').map_or(target, |(path, _)| path) == crate::google_connect::CALLBACK
}
fn denied(stream: &mut impl Write, reason: &str) {
    let reason = if reason.is_empty() {
        String::new()
    } else {
        format!("<p>{reason}</p>")
    };
    let _ = control_http::respond(stream, "401 Unauthorized", "text/html; charset=utf-8", format!("<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><title>Control / operator access</title></head><body><h1>Operator access required</h1>{reason}<p>On this laptop, run <code>control open</code> to open an authenticated browser session.</p><p>Discord users and worker containers cannot obtain operator access from the website.</p></body></html>").as_bytes(), "", control_http::Policy::Access);
}
fn sign_in_link() -> io::Result<String> {
    crate::storage::initialize()?;
    let unlock = random()?;
    private_file(
        &crate::config::state("operator-unlock").map_err(io::Error::other)?,
        &unlock,
    )?;
    // Match Discord's links (the bound address) so browser cookies use the same host.
    Ok(format!("{}/unlock/{unlock}", crate::config::server_url()))
}

#[derive(Debug, PartialEq, Eq)]
enum OpenMode {
    Browser,
    DesktopSetup,
    Link,
    Help,
}
fn open_mode(args: &[String]) -> io::Result<OpenMode> {
    match args {
        [] => Ok(OpenMode::Browser),
        [flag] if flag == "--desktop-setup" => Ok(OpenMode::DesktopSetup),
        [flag] if flag == "--link" => Ok(OpenMode::Link),
        [flag] if matches!(flag.as_str(), "--help" | "-h") => Ok(OpenMode::Help),
        _ => Err(io::Error::other("Use control open [--link | --desktop-setup]")),
    }
}
pub fn command(args: &[String]) -> io::Result<()> {
    let mode = open_mode(args)?;
    if mode == OpenMode::Help {
        println!(
            "control open: open a local sign-in link in the default browser\ncontrol open --desktop-setup: open the desktop setup page after sign-in\ncontrol open --link: print a one-use local sign-in link without opening a browser"
        );
        return Ok(());
    }
    let mut url = sign_in_link()?;
    if mode == OpenMode::Link {
        // Only the explicitly requested one-use link is printed, never the
        // persistent operator credential. Ordinary open keeps its output quiet.
        writeln!(io::stdout().lock(), "{url}")?;
        return Ok(());
    }
    if mode == OpenMode::DesktopSetup {
        url.push_str("?desktop-setup=1");
    }
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&url).status()?;
    #[cfg(not(target_os = "macos"))]
    let status = Command::new("xdg-open").arg(&url).status()?;
    if !status.success() {
        return Err(io::Error::other("Could not open the operator browser"));
    }
    Ok(())
}
#[cfg(test)]
mod tests;
