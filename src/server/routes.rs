//! Request routing: a parsed request (and the store) in, a response out. No
//! socket, thread or clock: the socket module reads the request, writes what
//! these functions return and interprets [`Admission::Events`].
use crate::{
    State, access, artifacts, bots, browser_ui, channel_settings, chat, compaction, error_page, fields, github,
    graveyard, history_view, knowledge, legacy_session_location, lens_library, lens_ui, mcp_http,
    pages::{BOTS_PAGE, BotsPage, OPERATOR_PAGES, OperatorPage, Sidebar},
    permissions_page, personas, ports, posts, previews, projects, providers, public_page_with, rooms, services,
    session_http,
    store::{Stage, Staged, Store},
    stylesheet, tools_http, url_names, web_access, web_assets,
};
use control_effect::spawn::{Spawner, Start};
use std::io::Write;

/// A request's head: its raw header text with the method and target taken
/// from the request line.
pub(crate) struct Request<'a> {
    pub header: &'a str,
    pub method: &'a str,
    pub target: &'a str,
}
impl<'a> Request<'a> {
    pub(crate) fn parse(header: &'a str) -> Self {
        let mut request = header.lines().next().unwrap_or("").split_whitespace();
        let method = request.next().unwrap_or("");
        let target = request.next().unwrap_or("/");
        Self { header, method, target }
    }
}

/// What the socket does once a request's head is read.
pub(crate) enum Admission {
    /// Answer with these bytes; the body is never read.
    Answer(Vec<u8>),
    /// Stream live-update hints (`live_updates`) until the reader or the node
    /// goes away.
    Events,
    /// Read a body of this many bytes, then [`respond`].
    Body(usize),
}

/// A response as data, for the socket to write.
pub(crate) enum Response {
    /// Bytes built for this request.
    Built(Vec<u8>),
    /// A head built for this request and a static body, written as it is so
    /// a large asset is never copied.
    Static { head: String, body: &'static [u8] },
}
impl Response {
    /// `body` under the head `control_http::respond` gives it; nothing when
    /// the head is invalid, as `respond` writes nothing then.
    pub(crate) fn of(status: &str, mime: &str, body: &'static [u8], extra: &str, policy: control_http::Policy) -> Self {
        control_http::head(status, mime, body.len(), extra, policy)
            .map_or_else(|_| Self::Built(Vec::new()), |head| Self::Static { head, body })
    }
    /// A whole response built for this request.
    pub(crate) fn built(status: &str, mime: &str, body: &[u8], extra: &str, policy: control_http::Policy) -> Self {
        let mut out = Vec::new();
        let _ = control_http::respond(&mut out, status, mime, body, extra, policy);
        Self::Built(out)
    }
    /// Materialize the response into raw HTTP bytes.
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Built(bytes) => bytes,
            Self::Static { head, body } => {
                let mut out = head.into_bytes();
                out.extend_from_slice(body);
                out
            }
        }
    }
}

/// Network admission and surface policy for `control serve`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Policy {
    /// Permit private LAN / Tailscale CGNAT / `.local` Host and Origin headers.
    pub(crate) allow_lan: bool,
    /// Explicit additional allowed `Origin` values (e.g. `https://studio.ts.net`).
    pub(crate) allowed_origins: Vec<String>,
    /// Serve only API / machine endpoints (`/mcp`, `/events`, `/health`,
    /// `/secrets/value`, `/unlock`, sealed artifact paths), refusing HTML UI routes.
    pub(crate) headless: bool,
}
impl Policy {
    #[cfg(test)]
    pub(crate) fn loopback() -> Self {
        Self::default()
    }
    pub(crate) fn allows_host(&self, host: &str) -> bool {
        let local_host = ["127.0.0.1", "localhost", "[::1]"].iter().any(|name| {
            host == *name
                || host
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with(':') && rest[1..].parse::<u16>().is_ok())
        });
        if local_host {
            return true;
        }
        let host_only = strip_port(host);
        if self.allow_lan && control_protocol::lan::is_private_lan_host(host_only) {
            return true;
        }
        self.allowed_origins.iter().any(|origin| {
            origin
                .strip_prefix("https://")
                .or_else(|| origin.strip_prefix("http://"))
                .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
        })
    }
    pub(crate) fn allows_origin(&self, host: &str, origin: &str, sealed: bool) -> bool {
        if origin == format!("http://{host}") || (origin == "null" && sealed) {
            return true;
        }
        if self.allow_lan && origin == format!("https://{host}") {
            return true;
        }
        self.allowed_origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(origin))
    }
    pub(crate) fn allows_target(&self, method: &str, target: &str, access: &access::Access) -> bool {
        if !self.headless {
            return true;
        }
        let path = target.split_once('?').map_or(target, |(p, _)| p);
        matches!(
            path,
            "/mcp" | "/events" | "/health" | "/health/build" | "/secrets/value"
        ) || path.starts_with("/unlock/")
            || access.sealed(method, target)
    }
}

fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        rest.split_once(']').map_or(host, |(inner, _)| inner)
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if port.parse::<u16>().is_ok() => name,
            _ => host,
        }
    }
}

/// Checks a request's head before its body is read: the loopback host and
/// origin, operator access, and the body's declared length.
#[cfg(test)]
pub(crate) fn admit(request: &Request<'_>, access: &access::Access) -> Admission {
    admit_with(request, access, &Policy::loopback())
}

/// [`admit`] parameterized by [`Policy`] (loopback by default, or opt-in
/// private LAN / TLS-proxy origins / headless API-only mode).
pub(crate) fn admit_with(request: &Request<'_>, access: &access::Access, policy: &Policy) -> Admission {
    let Request { header, method, target } = *request;
    let host = host(header);
    let origin = header
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
        .map(|(_, v)| v.trim());
    let mut answer = Vec::new();
    let sealed = access.sealed(method, target);
    if !policy.allows_host(host) || origin.is_some_and(|v| !policy.allows_origin(host, v, sealed)) {
        let _ = control_http::respond(
            &mut answer,
            "403 Forbidden",
            "text/plain",
            b"Forbidden",
            "",
            control_http::Policy::Page,
        );
        return Admission::Answer(answer);
    }
    if let Some(response) = access.gate(method, target, header) {
        return Admission::Answer(response.into_bytes());
    }
    if !policy.allows_target(method, target, access) {
        #[cfg(feature = "standard")]
        let message = b"Control backend is running in headless API mode. Connect with `control tui`, `control mcp`, or CLI commands (omit `--headless` to use `control web`).\n";
        #[cfg(not(feature = "standard"))]
        let message = b"Control backend is running in headless API mode. Connect with `control tui`, `control mcp`, or CLI commands from a standard build.\n";
        let _ = control_http::respond(
            &mut answer,
            "404 Not Found",
            "text/plain",
            message,
            "",
            control_http::Policy::Page,
        );
        return Admission::Answer(answer);
    }
    if method == "GET" && target == "/events" {
        return Admission::Events;
    }
    let length = match body_length(header) {
        Body::Length(length) => length,
        Body::Chunked => {
            let _ = control_http::respond(
                &mut answer,
                "411 Length Required",
                "text/plain",
                b"Send a fixed Content-Length.\r\n",
                "",
                control_http::Policy::Page,
            );
            return Admission::Answer(answer);
        }
        Body::Invalid => {
            let _ = control_http::respond(
                &mut answer,
                "400 Bad Request",
                "text/plain",
                b"Invalid Content-Length.\r\n",
                "",
                control_http::Policy::Page,
            );
            return Admission::Answer(answer);
        }
    };
    let limit = body_limit(target);
    if length > limit {
        let _ = control_http::respond(
            &mut answer,
            "413 Content Too Large",
            "text/plain",
            b"Request too large",
            "",
            control_http::Policy::Page,
        );
        return Admission::Answer(answer);
    }
    Admission::Body(length)
}

/// Limits follow the current path, so a legacy path redirected with its body
/// (`/chat/ID/messages` → `/dm/ID/messages`) is admitted like its new name.
pub(crate) fn body_limit(target: &str) -> usize {
    let path = target.split('?').next().unwrap_or(target);
    let renamed = url_names::renamed(path);
    let path = renamed.as_deref().unwrap_or(path);
    if path == "/secrets/value" {
        control_secrets::VALUE_LIMIT
    } else if path == "/secrets" {
        // URL encoding can expand each value byte to three characters.
        3 * control_secrets::VALUE_LIMIT + 4096
    } else if ["/knowledge/save", "/save", "/dna/save"].contains(&path) {
        512 * 1024
    } else if ["/dms", "/mcp"].contains(&path)
        || path
            .strip_prefix("/dm/")
            .and_then(|p| p.strip_suffix("/messages"))
            .is_some_and(chat::valid_id)
    {
        control_context::limits::CHAT_REQUEST_BYTES
    } else {
        32768
    }
}
pub(crate) enum Body {
    Length(usize),
    Invalid,
    Chunked,
}
pub(crate) fn body_length(header: &str) -> Body {
    let values = |name: &str| {
        header
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .collect::<Vec<_>>()
    };
    if !values("transfer-encoding").is_empty() {
        return Body::Chunked;
    }
    match values("content-length").as_slice() {
        [] => Body::Length(0),
        [first, rest @ ..] if rest.iter().all(|v| v == first) && first.bytes().all(|b| b.is_ascii_digit()) => {
            first.parse().map_or(Body::Invalid, Body::Length)
        }
        _ => Body::Invalid,
    }
}

/// What `store::Gated` does for a reply built as a value: before its first
/// byte leaves, wait for the newest released change.
fn gated(state: &Store, reply: Vec<u8>) -> Vec<u8> {
    if !reply.is_empty() {
        state.pending().wait();
    }
    reply
}

pub(crate) fn gated_response(state: &Store, response: Response) -> Response {
    match response {
        Response::Built(reply) => Response::Built(gated(state, reply)),
        other => other,
    }
}

/// The `Host` a request names; [`admit`] answers only a loopback one.
fn host(header: &str) -> &str {
    header
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map_or("", |(_, v)| v.trim())
}

/// Value of the first `Cookie` entry named `name` in `header`.
pub(crate) fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.eq_ignore_ascii_case("cookie"))
        .flat_map(|(_, value)| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// The response to an admitted request and its `body`, with the work it asks for added to `effects`: the
/// socket edge sends the reply, then starts the work. A handler never starts
/// concurrent work itself; `spawner` reaches only the handlers that wait on
/// work within a deadline (live views, DNS) or read a child's pipes.
pub(crate) fn respond(
    request: &Request<'_>,
    body: &[u8],
    state: &Store,
    access: &access::Access,
    spawner: &Spawner,
    effects: &mut Vec<Start>,
) -> Response {
    let Request { header, method, target } = *request;
    let sidebar = Sidebar::of(header);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if let Some((status, location)) = url_names::redirect(method, path, query) {
        let mut out = Vec::new();
        let _ = control_http::respond(
            &mut out,
            status,
            "text/plain",
            b"",
            &format!("Location: {location}\r\n"),
            control_http::Policy::Page,
        );
        return Response::Built(out);
    }
    // First, so a sealed render path (admitted without the cookie) reaches
    // only this route.
    if method == "GET"
        && let Some(grant) = access.render().open(path)
    {
        let render_request = artifacts::pane::render::Request::of(grant, host(header));
        return Response::Built(read_reply(state, &artifacts::pane::render::RENDER, render_request));
    }
    // Routes below read state their own way: replies wait for released changes.
    if let Some(response) = compaction::http(state, method, path, query, body, effects) {
        return gated_response(state, response);
    }
    if let Some(response) = providers::live_http(state, spawner, method, path) {
        return gated_response(state, response);
    }
    if let Some(response) = ports::http(state, spawner, method, path, body, sidebar) {
        return gated_response(state, response);
    }
    if let Some(response) = bots::http(state, method, path, body) {
        return gated_response(state, response);
    }
    if let Some(response) = channel_settings::http(state, method, path, body) {
        return response;
    }
    if let Some(response) = permissions_page::http(method, path, body) {
        return response;
    }
    if let Some(response) = services::http(state, spawner, method, path, body, sidebar) {
        return gated_response(state, response);
    }
    if let Some(response) = web_access::http(state, method, path, body, sidebar) {
        return gated_response(state, response);
    }
    if let Some(reply) = mcp_http::handle_with_effects(state, spawner, method, path, header, body, effects) {
        return Response::Built(gated(state, reply));
    }
    if let Some(response) = github::http(state, method, path, body) {
        return gated_response(state, response);
    }
    if let Some(response) = projects::http(state, method, path, query, body, effects) {
        return gated_response(state, response);
    }
    let sidebar_dms = || {
        state
            .read(|s| crate::navigation::SidebarDms::of(s, ""))
            .unwrap_or_else(|_| crate::navigation::SidebarDms::empty())
    };
    if let Some(response) = tools_http::http(
        state.integrations(),
        spawner,
        method,
        target,
        body,
        sidebar,
        sidebar_dms,
    ) {
        return response;
    }
    if let Some(response) = crate::desktop_setup::http(method, path) {
        return response;
    }
    if let Some(response) = crate::provider_sign_in::http(
        state.integrations().provider_sign_ins(),
        spawner,
        method,
        target,
        body,
        sidebar,
        sidebar_dms,
    ) {
        return response;
    }
    if let Some(response) = crate::secrets_web::http(
        state.integrations().secrets(),
        method,
        target,
        body,
        sidebar,
        sidebar_dms,
    ) {
        return response;
    }
    if let Some(response) = crate::github::web::http(
        state.integrations().secrets(),
        method,
        target,
        body,
        sidebar,
        sidebar_dms,
    ) {
        return response;
    }
    if let Some(response) = crate::runtime::discord_http(method, target, sidebar, sidebar_dms) {
        return response;
    }
    if let Some(response) = crate::operator_integrations::http(state, method, target, body, sidebar) {
        return response;
    }
    if let Some(response) =
        crate::google_connect::http(state.integrations(), method, target, body, sidebar, sidebar_dms)
    {
        return response;
    }
    if let Some(response) = browser_ui::http(method, target, body, sidebar, sidebar_dms) {
        return response;
    }
    if method == "GET" && path.starts_with("/tool-window/") {
        return web_assets::serve(path);
    }
    let query = fields(query);
    if method == "GET"
        && let Some(stylesheet) = stylesheet(path)
    {
        return stylesheet;
    }
    if method == "GET" && path == "/sidebar/dms" {
        return Response::Built(read_reply(
            state,
            &crate::navigation::SIDEBAR_DMS,
            crate::navigation::SidebarDmsRequest::of(&query),
        ));
    }
    if let Some(page) = session_http::ChatPage::of(method, path, header) {
        return Response::Built(read_reply(state, &session_http::CHAT_PAGES, page));
    }
    if let Some(page) = session_http::FilePage::of(method, path, &query, sidebar) {
        return Response::Built(read_reply(state, &session_http::FILE_PAGES, page));
    }
    if let Some(request) = artifacts::pane::Request::of(method, path, &query, access.render()) {
        return Response::Built(read_reply(state, &artifacts::pane::PANE, request));
    }
    if let Some(request) = previews::pane::Request::of(method, path) {
        return Response::Built(read_reply(state, &previews::pane::PANE, request));
    }
    if let Some(page) = BotsPage::of(method, path, &query, sidebar) {
        return Response::Built(read_reply(state, &BOTS_PAGE, page));
    }
    if method == "GET" && path == "/dms" {
        let lens = lens_ui::requested(header, query.get("lens").map(String::as_str)).to_owned();
        let dms = session_http::Dms::of(&query, header, lens);
        return Response::Built(read_reply(state, &session_http::DMS, dms));
    }
    if method == "GET" && path == "/bots/factory" {
        let search = query.get("q").cloned().unwrap_or_default();
        return Response::Built(read_reply(state, &crate::factory::FACTORY_PAGE, (search, sidebar)));
    }
    if method == "GET" && path == "/bots/factory.json" {
        let search = query.get("q").cloned().unwrap_or_default();
        return Response::Built(read_reply(state, &crate::factory::FACTORY_JSON, search));
    }
    if method == "GET" && path == history_view::PATH {
        return Response::Built(read_reply(
            state,
            &history_view::HISTORY,
            (history_view::Filter::from(&query), sidebar),
        ));
    }
    if method == "GET" && path == "/bots/history/turns" {
        return Response::Built(read_reply(
            state,
            &history_view::DM_TURNS,
            history_view::Filter::from(&query),
        ));
    }
    if method == "GET" && path == "/bots/graveyard" {
        let page = graveyard::Query::from(&query);
        return Response::Built(read_reply(state, &graveyard::NEXT_PAGE, page));
    }
    if let Some(page) = OperatorPage::of(method, path, &query, header) {
        return Response::Built(read_reply(state, &OPERATOR_PAGES, page));
    }
    if method == "GET" && path == "/knowledge" {
        return Response::Built(read_reply(
            state,
            &knowledge::PAGE,
            (knowledge::Request::from(&query), sidebar),
        ));
    }
    if let Some(reply) = lens_library::http(state, method, path, body, sidebar) {
        return Response::Built(reply);
    }
    if let Some(post) = posts::Post::of(method, path) {
        return Response::Built(posts::respond(state, post, body));
    }
    if method == "POST" && path == "/bots/history/prune" {
        let f = fields(&String::from_utf8_lossy(body));
        let delete_finished = f.get("delete_finished").is_some_and(|v| v == "1" || v == "true");
        let mut reply = Vec::new();
        match crate::cleanup::prune_store(
            state,
            &serde_json::json!({"delete_finished_chats": delete_finished, "dry_run": false}),
        ) {
            Ok(_) => {
                let _ = control_http::respond(
                    &mut reply,
                    "303 See Other",
                    "text/plain",
                    b"",
                    "Location: /bots/history\r\n",
                    control_http::Policy::Page,
                );
            }
            Err(message) => {
                let _ = control_http::respond(
                    &mut reply,
                    "400 Bad Request",
                    "text/plain",
                    message.as_bytes(),
                    "",
                    control_http::Policy::Page,
                );
            }
        }
        return Response::Built(reply);
    }
    if method == "POST"
        && let Some(id) = path.strip_prefix("/dm/").and_then(|rest| rest.strip_suffix("/delete"))
        && chat::valid_id(id)
    {
        let f = fields(&String::from_utf8_lossy(body));
        let location = if f.get("from").map(String::as_str) == Some("history") {
            "/bots/history"
        } else {
            "/dms"
        };
        let mut reply = Vec::new();
        match crate::cleanup::delete_store(state, &serde_json::json!({"id": id, "include_children": true})) {
            Ok(_) => {
                let _ = control_http::respond(
                    &mut reply,
                    "303 See Other",
                    "text/plain",
                    b"",
                    &format!("Location: {location}\r\n"),
                    control_http::Policy::Page,
                );
            }
            Err(message) => {
                let _ = control_http::respond(
                    &mut reply,
                    "400 Bad Request",
                    "text/plain",
                    message.as_bytes(),
                    "",
                    control_http::Policy::Page,
                );
            }
        }
        return Response::Built(reply);
    }
    if let Some(reply) =
        session_http::messages(state, method, path, header, query.get("lens").map(String::as_str), body)
    {
        return Response::Built(reply);
    }
    Response::Built(state_reply(state, |stream, state, stage| {
        let lens = lens_ui::selected(&state.lens_library, header, query.get("lens").map(String::as_str));
        if method == "POST" && path == "/lens" {
            let f = fields(&String::from_utf8_lossy(body));
            let selected = lens_ui::selected(&state.lens_library, "", f.get("lens").map(String::as_str));
            let location = lens_ui::return_to(f.get("next").map(String::as_str).unwrap_or("/"));
            let _ = control_http::respond(
                stream,
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: {location}\r\n{}", lens_ui::cookie(selected)),
                control_http::Policy::Page,
            );
            return;
        }
        if method == "POST" && path == "/providers" {
            let f = fields(&String::from_utf8_lossy(body));
            // Clearing a cooldown changes node state, saved like any run change.
            let account = f.get("action").is_some_and(|a| a == "account-clear");
            let result = if account {
                providers::clear_account(&mut state.runtime, &f)
                    .and_then(|()| stage.save(state).map_err(|_| "Could not save the cleared account"))
            } else {
                providers::save_with(&mut state.runtime, &f, providers::save_settings)
            };
            let (status, extra, body) = match result {
                Ok(()) => {
                    let location = if account {
                        "Location: /?view=providers#saved\r\n"
                    } else {
                        "Location: /?view=models#saved\r\n"
                    };
                    ("303 See Other", location, String::new())
                }
                Err(message) => ("400 Bad Request", "", message.to_owned()),
            };
            let _ = control_http::respond(
                stream,
                status,
                "text/plain; charset=utf-8",
                body.as_bytes(),
                extra,
                control_http::Policy::Page,
            );
            return;
        }
        if let Some(response) = personas::handle(state, &mut *stage, method, path, &query, body, sidebar) {
            *stream = response.into_bytes();
            return;
        }
        if let Some(response) = lens_library::handle(state, method, path, &query, sidebar) {
            *stream = response.into_bytes();
            return;
        }
        if let Some(response) = knowledge::handle(state, &mut *stage, method, path, &query, body, sidebar) {
            *stream = response.into_bytes();
            return;
        }
        if let Some(response) = session_http::handle_with(state, &mut *stage, method, target, lens, header, body) {
            *stream = response.into_bytes();
            return;
        }
        let mut policy = control_http::Policy::Page;
        let (status, mime, body, extra) = if method == "POST" {
            let f = fields(&String::from_utf8_lossy(body));
            let field = |key: &str| f.get(key).map(String::as_str).unwrap_or("");
            let location = match path {
                // POST /chat and /improve are handled by session_http.
                "/propose" => {
                    state.collective.propose_claim(
                        field("claim"),
                        field("evidence"),
                        field("scope"),
                        field("validity"),
                    );
                    "/?view=knowledge"
                }
                "/review" => {
                    let id = field("id").trim().parse::<usize>().ok();
                    let decision = crate::collective::ProposalStatus::parse(field("decision").trim());
                    state.collective.review_proposal(id, decision);
                    "/?view=knowledge"
                }
                "/request" => {
                    state.collective.request_access(
                        field("capability"),
                        field("resource"),
                        field("purpose"),
                        field("authority"),
                    );
                    "/?view=authority"
                }
                "/decide" => {
                    let id = field("id").trim().parse::<usize>().ok();
                    let decision = crate::collective::RequestStatus::parse(field("decision").trim());
                    state.collective.decide_access(id, decision);
                    "/?view=authority"
                }
                "/room-claim-release" => {
                    rooms::claims::operator_action(state, &f);
                    "/?view=rooms"
                }
                _ => "/",
            };
            let thread_location = (path == "/room-claim-release")
                .then(|| f.get("channel"))
                .flatten()
                .filter(|room| rooms::valid(room))
                .map(|room| format!("/?view=rooms&channel={room}"));
            let location = thread_location.as_deref().unwrap_or(location);
            if stage.save(state).is_err() {
                let body = error_page("Could not persist the local change.", location);
                let _ = control_http::respond(
                    stream,
                    "500 Internal Server Error",
                    "text/html; charset=utf-8",
                    body.as_bytes(),
                    "",
                    control_http::Policy::Page,
                );
                return;
            }
            (
                "303 See Other",
                "text/plain",
                String::new(),
                format!("Location: {location}\r\n"),
            )
        } else if let Some(location) = (path == "/").then(|| legacy_session_location(state, &query)).flatten() {
            (
                "303 See Other",
                "text/plain",
                String::new(),
                format!("Location: {location}\r\n"),
            )
        } else if path == "/" {
            let page;
            (page, policy) = public_page_with(state, &query, lens, sidebar);
            ("200 OK", "text/html; charset=utf-8", page, String::new())
        } else {
            ("404 Not Found", "text/plain", "Not found".into(), String::new())
        };
        let preference = if method == "GET" && query.contains_key("lens") {
            lens_ui::cookie(lens)
        } else {
            String::new()
        };
        let _ = control_http::respond(
            stream,
            status,
            mime,
            body.as_bytes(),
            &format!("{extra}{preference}"),
            policy,
        );
    }))
}

// Change and stage the save while locked, then release state before waiting
// for the disk and touching the socket. Slow disks and readers must never
// prevent other clients or the supervisor from progressing. Routes that
// change state run here; routes that only read it use `Read`.
pub(crate) fn state_reply(state: &Store, respond: impl FnOnce(&mut Vec<u8>, &mut State, &mut Stage<'_>)) -> Vec<u8> {
    let mut response = Vec::new();
    // The reply goes out once its change is durable, and once any change
    // another request let others see before it was durable is.
    match state
        .staged(|state, stage| respond(&mut response, state, stage))
        .map(Staged::wait)
    {
        Ok(Ok(())) => {}
        // Others may already see the change, so it stays and is saved when
        // storage recovers; the reply built for it is withheld.
        Ok(Err(unsaved)) => not_saved_yet(&mut response, &unsaved),
        Err(_) => unavailable(&mut response),
    }
    response
}
/// A change applied and visible to others that storage failed to save after
/// the release: it is saved once storage recovers.
pub(crate) fn not_saved_yet(response: &mut Vec<u8>, unsaved: &control_journal::writer::Unsaved) {
    response.clear();
    let _ = control_http::respond(
        response,
        "503 Service Unavailable",
        "text/plain; charset=utf-8",
        unsaved.to_string().as_bytes(),
        "",
        control_http::Policy::Page,
    );
}
pub(crate) fn unavailable(response: &mut Vec<u8>) {
    let body = "State unavailable. Restart Control after checking.";
    let _ = control_http::respond(
        response,
        "503 Service Unavailable",
        "text/plain",
        body.as_bytes(),
        "",
        control_http::Policy::Page,
    );
}
/// A route that only reads state, in two steps: `view` copies what the page
/// shows out of one critical section, and `render` builds the response after
/// the lock is released. `render` gets nothing but that copy: the copy is
/// `'static`, so it cannot borrow `State`, and a `fn` captures nothing that
/// could reach the lock. `view` gets `&State`, so it cannot change state.
pub(crate) struct Read<Q, V: 'static, B = String> {
    pub view: fn(&State, Q) -> V,
    pub render: fn(V) -> Reply<B>,
}
/// A response that a read route built without the state lock: a page as
/// text, or (`B = Vec<u8>`) a file's bytes.
pub(crate) struct Reply<B = String> {
    pub status: &'static str,
    pub mime: &'static str,
    pub body: B,
    pub extra: String,
    pub policy: control_http::Policy,
}
impl<B: AsRef<[u8]>> Reply<B> {
    pub(crate) fn write(&self, output: &mut impl Write) -> std::io::Result<()> {
        control_http::respond(
            output,
            self.status,
            self.mime,
            self.body.as_ref(),
            &self.extra,
            self.policy.clone(),
        )
    }
    pub(crate) fn into_response(self) -> Response {
        Response::built(self.status, self.mime, self.body.as_ref(), &self.extra, self.policy)
    }
}
impl<Q, V: 'static, B> Read<Q, V, B> {
    /// The response for a caller that already holds the state.
    pub(crate) fn reply(&self, state: &State, request: Q) -> Reply<B> {
        (self.render)((self.view)(state, request))
    }
}
// Not inlined, so profiles can tell its wait for the state lock from rendering.
#[inline(never)]
pub(crate) fn read_reply<Q, V: 'static, B: AsRef<[u8]>>(state: &Store, route: &Read<Q, V, B>, request: Q) -> Vec<u8> {
    // The guard is dropped as soon as the view is copied.
    let view = state.read_seen(|state| (route.view)(state, request));
    let mut response = Vec::new();
    match view {
        Ok((view, seen)) => {
            let _ = (route.render)(view).write(&mut response);
            // Rendering first overlaps the wait for a change the view showed.
            seen.wait();
        }
        Err(_) => unavailable(&mut response),
    }
    response
}

#[cfg(test)]
#[path = "routes/tests.rs"]
mod tests;

#[test]
fn headless_not_found_only_suggests_omitting_the_flag_in_standard_builds() {
    let access = access::Access::for_tests("session");
    let request = Request::parse("GET / HTTP/1.1\r\nHost: localhost\r\nCookie: control_operator=session\r\n\r\n");
    let policy = Policy {
        headless: true,
        ..Policy::default()
    };
    let Admission::Answer(bytes) = admit_with(&request, &access, &policy) else {
        panic!("headless server admitted HTML");
    };
    let response = String::from_utf8(bytes).unwrap();
    assert!(response.contains("404 Not Found"));
    assert_eq!(response.contains("omit `--headless`"), cfg!(feature = "standard"));
}
