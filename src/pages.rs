//! HTML pages and form helpers the routes share: escaping, form fields, the
//! page frame, and the operator pages served at `/`.
use crate::server::routes::Response;
use crate::{
    Read, Reply, State, accounts, bots, chat, collective, design, graveyard, knowledge, lens_library, lens_ui,
    navigation, permissions_page, personas, providers, rooms, runtime, tool_catalog, url_names, usage, web_assets,
};
use std::collections::HashMap;

/// Minimal error page; the browser's Back button keeps the submitted form draft.
pub(crate) fn error_page(message: &str, back: &str) -> String {
    format!(
        "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><title>Control / Not saved</title><link rel='stylesheet' href='/style.css'></head><body><main><h1>Not saved</h1><p role='alert'>{}</p><p>Use the browser's Back button to recover your draft, or <a href='{}'>return</a>.</p></main></body></html>",
        escape(message),
        escape(back)
    )
}
/// HTML-escapes `&`, `<`, `>`, `"` and `'` in one pass.
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    escape_into(&mut out, s);
    out
}
/// [`escape`], appended to `out` without a temporary string.
pub(crate) fn escape_into(out: &mut String, s: &str) {
    // The escaped bytes are ASCII, so every split is on a character boundary.
    let start = s.bytes().enumerate().fold(0, |start, (at, byte)| {
        let entity = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => return start,
        };
        out.push_str(&s[start..at]);
        out.push_str(entity);
        at + 1
    });
    out.push_str(&s[start..]);
}
pub(crate) fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                if let Some(n) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                {
                    out.push(n);
                    i += 2;
                } else {
                    out.push(bytes[i]);
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
pub(crate) fn fields(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|p| p.split_once('=').map(|(k, v)| (decode(k), decode(v))))
        .collect()
}
pub(crate) fn render(state: &State, view: &str, lens: &str, channel: &str) -> String {
    render_with_content(state, view, lens, channel, None)
}
pub(crate) fn render_with_content(
    state: &State,
    view: &str,
    lens: &str,
    channel: &str,
    supplied: Option<String>,
) -> String {
    let view = if view == "manage" { "nodes" } else { view };
    let lens = lens_ui::normalize(lens);
    let supplied = supplied.or_else(|| {
        (view == "authority").then(|| {
            permissions_page::layout(
                permissions_page::Tab::Requests,
                permissions_page::render(state),
                state.collective.render(view, channel).unwrap_or_default(),
            )
        })
    });
    let content = supplied.or_else(|| if view == "monitor" { Some(usage::render(state)) } else if view == "agents" { Some(bots::page(state, &graveyard::Query::default())) } else { state.runtime.render(view,lens) }).or_else(|| state.collective.render(view, channel)).unwrap_or_else(|| match view {
        "models" => providers::Page::of(&state.runtime).render(),
        "providers" => providers::AccountPage::of(&state.runtime, providers::accounts::now()).render(),
        "tools" => tool_catalog::render(state, if channel == "general" { "" } else { channel }),
        "session" => chat::render(state,channel).unwrap_or_else(escape),
        "session-list" | "history" | "artifact-page" | "browser" | "tool-page" => channel.to_owned(),
        "editor" | "knowledge" => knowledge::Page::of(&state.documents,&state.collective,if view=="editor"{knowledge::Request::edit("scratchpad")}else{knowledge::Request::default()}).with_folders(&state.note_folders).render(),
        "knowledge-page" => channel.to_owned(),
        "rooms" => rooms::render(state,channel),
        "lenses" => lens_library::render(lens_library::Sources::of(state),if lens=="none"{"engineering"}else{lens},None,None,false),
        "lens-page" => channel.to_owned(),
        "persona-page" => channel.to_owned(),
        "personas" => personas::render(state, "lead", None, None),
        "agents" => format!("<div class='section-heading'><div><span class='eyebrow'>EXECUTION / SIMULATED</span><h2>Agent sessions</h2></div></div><p class='muted'>Spawn a local demonstration session. Remote execution is not connected.</p>{}<form method='post' action='/spawn'><label>Session objective<input required name='objective' placeholder='Map the knowledge graph…' maxlength='300'></label><label>Provider<select name='provider'><option>Anthropic</option><option>OpenAI</option><option>Self-hosted</option></select></label><button class='primary'>＋ Spawn demo agent</button></form>", state.agents.iter().enumerate().map(|(i,a)| format!("<div class='session'><span class='dot'></span><div><strong>agent / {:03}</strong><p>{}</p></div><span class='tag'>simulated</span></div>", i+1, escape(a))).collect::<String>()),
        "nodes" => NODES.into(),
        // Unknown views (including the retired Overview) show the Usage page.
        _ => usage::render(state),
    });
    shell(view, &content)
}
/// The page frame around content an internal route already rendered. It reads
/// no state, so such routes need not hold or fake one.
pub(crate) fn shell(view: &str, content: &str) -> String {
    let chat_navigation = matches!(view, "session" | "session-list");
    include_str!("../assets/index.html")
        .replace("</head>", "<link rel='stylesheet' href='/collective.css'><link rel='stylesheet' href='/runtime.css'><link rel='stylesheet' href='/workspace.css'><link rel='stylesheet' href='/navigation.css'></head>")
        .replace("{{page_discussion}}", &chat::discussion_link(view))
        .replace("{{navigation}}", &navigation::primary(view))
        .replace("{{section_navigation}}", &navigation::secondary(view))
        .replace("{{layout_class}}", if chat_navigation { "chat-workspace" } else if matches!(view, "knowledge" | "knowledge-page" | "editor") { "knowledge-workspace" } else if view == "rooms" { "rooms-workspace" } else if navigation::managed(view) { "with-section-nav" } else { "" })
        .replace("{{page_title}}", &navigation::heading(view))
        .replace("{{content}}", content)
}
/// Views whose `channel` is trusted, pre-rendered HTML from internal routes only.
pub(crate) const INTERNAL_VIEWS: [&str; 8] = [
    "session-list",
    "history",
    "artifact-page",
    "browser",
    "tool-page",
    "knowledge-page",
    "lens-page",
    "persona-page",
];
/// `GET /?view=…`: query values are untrusted, so internal HTML-carrying views fall back to Usage.
pub(crate) fn public_render(state: &State, query: &HashMap<String, String>, lens: &str) -> String {
    let view = query
        .get("view")
        .map(String::as_str)
        .filter(|v| !INTERNAL_VIEWS.contains(v))
        .unwrap_or("monitor");
    let channel = query
        .get(if view == "tools" { "q" } else { "channel" })
        .map(String::as_str)
        .unwrap_or("general");
    if view == "agents" {
        return shell(view, &bots::page(state, &graveyard::Query::from(query)));
    }
    render(state, view, lens, channel)
}
/// `GET /?view=agents`, the Bots page, served by [`BOTS_PAGE`].
pub(crate) struct BotsPage {
    query: graveyard::Query,
    /// A lens the request chose, which the response remembers in a cookie.
    lens: Option<String>,
}
impl BotsPage {
    pub(crate) fn of(method: &str, path: &str, query: &HashMap<String, String>) -> Option<Self> {
        (method == "GET" && path == "/" && query.get("view").is_some_and(|view| view == "agents")).then(|| Self {
            query: graveyard::Query::from(query),
            lens: query.get("lens").cloned(),
        })
    }
}
pub(crate) const BOTS_PAGE: Read<BotsPage, (bots::Page, String)> = Read {
    view: |state, BotsPage { query, lens }| {
        let cookie = lens.map_or_else(String::new, |lens| {
            lens_ui::cookie(lens_ui::selected(&state.lens_library, "", Some(&lens)))
        });
        (bots::Page::of(state, &query), cookie)
    },
    render: |(page, cookie)| Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: web_assets::with_client(&shell("agents", &page.render())),
        extra: cookie,
        policy: control_http::Policy::Client,
    },
};
/// `GET /` other than the Bots page: an operator page, or a redirect from an
/// older address. Served by [`OPERATOR_PAGES`].
pub(crate) struct OperatorPage {
    query: HashMap<String, String>,
    /// The lens the request names (`lens_ui::requested`).
    lens: String,
    /// The UTC day that ends the Usage page's activity grid.
    today: u64,
    /// The time the Models page's cooling accounts and the waiting
    /// questions' ages count from.
    now: accounts::UnixSeconds,
    /// A page, or the Permissions form, that reads files and no state,
    /// rendered before locking.
    unlocked: Option<String>,
}
impl OperatorPage {
    pub(crate) fn of(method: &str, path: &str, query: &HashMap<String, String>, header: &str) -> Option<Self> {
        (method == "GET" && path == "/").then(|| Self {
            query: query.clone(),
            lens: lens_ui::requested(header, query.get("lens").map(String::as_str)).to_owned(),
            today: usage::today(),
            now: providers::accounts::now(),
            unlocked: match query.get("view").map(String::as_str) {
                Some("authority") => Some(permissions_page::form_for(permissions_page::Tab::of(
                    query.get("section"),
                ))),
                Some("discord-access") => Some(runtime::discord_access()),
                Some("integrations") => Some(runtime::integrations()),
                _ => None,
            },
        })
    }
}
pub(crate) enum Operator {
    /// `/?view=evolution` predates `/dms?improve=1`.
    Improve,
    /// An older address (`legacy_session_location`).
    Moved { location: String, cookie: String },
    Page {
        view: String,
        content: Box<Content>,
        cookie: String,
    },
}
/// An operator page's content, copied out of state.
pub(crate) enum Content {
    Usage {
        page: usage::Page,
        today: u64,
    },
    /// The Permissions form (rendered before locking), the rest of the
    /// Permissions page and the access requests.
    Authority(permissions_page::Tab, String, permissions_page::Page, collective::Page),
    Collective(collective::Page),
    /// Its logins are checked after the state lock.
    Providers(providers::AccountPage),
    Models(providers::Page),
    Tools(tool_catalog::Search),
    Knowledge(knowledge::Page),
    Rooms(rooms::Page),
    /// Content that reads no state.
    Fixed(String),
}
impl Content {
    fn render(self) -> String {
        match self {
            Self::Usage { page, today } => page.render(today),
            Self::Authority(tab, form, permissions, requests) => {
                permissions_page::layout(tab, format!("{form}{}", permissions.render()), requests.render())
            }
            Self::Collective(page) => page.render(),
            Self::Tools(search) => search.render(),
            Self::Rooms(page) => page.render(),
            Self::Providers(page) => page.render(),
            Self::Models(page) => page.render(),
            Self::Knowledge(page) => page.render(),
            Self::Fixed(html) => html,
        }
    }
}
const NODES: &str = "<span class='eyebrow'>NODES · PLANNED</span><h2>Nodes</h2><p class='muted'>Remote nodes are not connected.</p><div class='node-grid'><article><span class='node-icon'>⌘</span><h3>control.local</h3><p>This laptop</p><span class='tag'>local</span></article><article><span class='node-icon'>◇</span><h3>forge.tailnet</h3><p>Development · planned</p><span class='tag'>not connected</span></article><article><span class='node-icon'>◈</span><h3>archive.tailnet</h3><p>Knowledge · planned</p><span class='tag'>not connected</span></article></div>";
pub(crate) const OPERATOR_PAGES: Read<OperatorPage, Operator> = Read {
    view: |state,
           OperatorPage {
               query,
               lens,
               today,
               now,
               unlocked,
           }| {
        if query.get("view").is_some_and(|view| view == "evolution") {
            return Operator::Improve;
        }
        let cookie = if query.contains_key("lens") {
            lens_ui::cookie(lens_ui::known(&state.lens_library, &lens))
        } else {
            String::new()
        };
        if let Some(location) = legacy_session_location(state, &query) {
            return Operator::Moved { location, cookie };
        }
        // Query values are untrusted, so internal HTML-carrying views fall back to Usage.
        let view = match query.get("view").map(String::as_str) {
            Some("manage") => "nodes",
            Some(view) if !INTERNAL_VIEWS.contains(&view) => view,
            _ => "monitor",
        };
        let channel = query
            .get(if view == "tools" { "q" } else { "channel" })
            .map(String::as_str)
            .unwrap_or("general");
        let content = match view {
            "authority" => Content::Authority(
                permissions_page::Tab::of(query.get("section")),
                unlocked.unwrap_or_default(),
                permissions_page::Page::of(state, design::UnixSeconds(now.0)),
                state.collective.access(),
            ),
            "knowledge-review" => Content::Collective(state.collective.review()),
            "providers" => Content::Providers(providers::AccountPage::of(&state.runtime, now)),
            "models" => Content::Models(providers::Page::of(&state.runtime)),
            "tools" => Content::Tools(tool_catalog::Search::of(
                state,
                if channel == "general" { "" } else { channel },
            )),
            "editor" | "knowledge" => Content::Knowledge(
                knowledge::Page::of(
                    &state.documents,
                    &state.collective,
                    if view == "editor" {
                        knowledge::Request::edit("scratchpad")
                    } else {
                        knowledge::Request::default()
                    },
                )
                .with_folders(&state.note_folders),
            ),
            "rooms" => Content::Rooms(rooms::Page::of(state, channel)),
            "nodes" => Content::Fixed(NODES.to_owned()),
            "discord-access" | "integrations" => Content::Fixed(unlocked.unwrap_or_default()),
            _ => Content::Usage {
                page: usage::Page::of(state),
                today,
            },
        };
        Operator::Page {
            view: view.to_owned(),
            content: Box::new(content),
            cookie,
        }
    },
    render: |operator| match operator {
        Operator::Improve => Reply {
            status: "303 See Other",
            mime: "text/plain",
            body: String::new(),
            extra: "Location: /dms?improve=1\r\n".to_owned(),
            policy: control_http::Policy::Embedded,
        },
        Operator::Moved { location, cookie } => Reply {
            status: "303 See Other",
            mime: "text/plain",
            body: String::new(),
            extra: format!("Location: {location}\r\n{cookie}"),
            policy: control_http::Policy::Page,
        },
        Operator::Page { view, content, cookie } => {
            let client = view == "models" || matches!(content.as_ref(), Content::Knowledge(page) if page.interactive());
            let page = shell(&view, &content.render());
            let (body, policy) = if client {
                (web_assets::with_client(&page), control_http::Policy::Client)
            } else {
                (page, control_http::Policy::Page)
            };
            Reply {
                status: "200 OK",
                mime: "text/html; charset=utf-8",
                body,
                extra: cookie,
                policy,
            }
        }
    },
};
/// `GET /` with its response policy. The Bots page's process tree is a
/// pan/zoom canvas run by the Rust/WASM client, which also refreshes the
/// Models page's live server statistics and Knowledge's graph canvas.
pub(crate) fn public_page(
    state: &State,
    query: &HashMap<String, String>,
    lens: &str,
) -> (String, control_http::Policy) {
    let page = public_render(state, query, lens);
    if matches!(query.get("view").map(String::as_str), Some("agents" | "models"))
        || (query.get("view").is_some_and(|view| view == "knowledge") && !state.documents.is_empty())
    {
        (web_assets::with_client(&page), control_http::Policy::Client)
    } else {
        (page, control_http::Policy::Page)
    }
}
/// `/?view=session` predates `/dm/{id}`; send it to the page that renders chat state.
/// `/?view=runs` predates Bots / History and opens it with every DM's turns.
/// `/?view=lenses` predates the DNA page at `/dna`.
/// `/` lands on a new DM; the retired Overview (`/?view=hub`) moved to Usage.
pub(crate) fn legacy_session_location(state: &State, query: &HashMap<String, String>) -> Option<String> {
    let Some(view) = query.get("view") else {
        return Some("/dms?new=1".to_owned());
    };
    match view.as_str() {
        "hub" | "overview" => Some("/?view=monitor".to_owned()),
        "runs" => url_names::history("/bots/history/runs", ""),
        "lenses" => Some("/dna".to_owned()),
        "personas" => Some("/personas".to_owned()),
        "session" => Some(
            query
                .get("channel")
                .filter(|id| chat::valid_id(id) && chat::viewable(&state.chats, id).is_ok())
                .map_or_else(|| "/dms".to_owned(), |id| url_names::dm(id)),
        ),
        _ => None,
    }
}

/// The response for one of the server's stylesheets, if `path` names one.
pub(crate) fn stylesheet(path: &str) -> Option<Response> {
    let body = match path {
        "/navigation.css" => include_str!("../assets/navigation.css"),
        "/workspace.css" => include_str!("../assets/workspace.css"),
        "/runtime.css" => include_str!("../assets/runtime.css"),
        "/collective.css" => include_str!("../assets/collective.css"),
        "/style.css" => include_str!("../assets/style.css"),
        _ => return None,
    };
    Some(Response::of(
        "200 OK",
        "text/css; charset=utf-8",
        body.as_bytes(),
        "",
        control_http::Policy::Asset,
    ))
}

/// A DM's pending grant requests (`pending_grants`). Each button sends the
/// same command a person would type in that DM.
pub(crate) fn grant_requests(pending: &[serde_json::Value], chat: &str) -> String {
    pending
        .iter()
        .map(|p| {
            let text = |key: &str| crate::escape(p[key].as_str().unwrap_or(""));
            let id = text("request_id");
            let chat = crate::escape(chat);
            format!(
                "<article class='assistant-message pending-decision' data-transcript-key='grant-{id}'><p class='message-status'>{} request · {}</p><h3>{}</h3><p>Asked for {}. Allowing grants exactly this to that chat.</p><form class='decision-form' method='post' action='/dm/{chat}/messages' target='_top'><button class='primary' name='message' value='/grant allow {id}'>Allow</button><button name='message' value='/grant deny {id}'>Deny</button></form></article>",
                text("kind"),
                text("chat_id"),
                text("subject"),
                text("detail"),
            )
        })
        .collect()
}

/// What the Google page shows: no secret, only whether one is stored.
pub(crate) struct GoogleView {
    pub client_id: Option<String>,
    /// `None` when the secrets vault is not set up or cannot be opened.
    pub connected: Option<bool>,
    /// Whether the standard tier (the refresh token, the client secret) is open.
    pub standing: crate::node_secrets::Standing,
    pub client_secret: bool,
    pub callback: String,
    pub note: &'static str,
}
/// Integrations → Google: the client id, then Connect Google.
pub(crate) fn google(view: &GoogleView) -> String {
    use crate::node_secrets::Standing;
    let status = match view.connected {
        Some(true) => "Connected. Doc creation and reads are allowed; edits need per-chat approval.",
        Some(false) => "Not connected.",
        None => "The secrets vault could not be opened. Open the vault to initialize, unlock or recover it.",
    };
    let vault = match view.standing {
        Standing::Unavailable => String::new(),
        Standing::PerUse => {
            "<p class='muted'>Standard secrets are read from the key file at each use (no hardware factor).</p>".into()
        }
        Standing::Locked => "<p>Standard secrets are locked. Google tools wait until you unlock; unlocking asks for Touch ID on this Mac.</p><form method='post' action='/google/unlock'><button>Unlock</button></form>".into(),
        Standing::Unlocked { seconds_left } => format!(
            "<p>Standard secrets are unlocked: they lock again in {} min {} s.</p>",
            seconds_left / 60,
            seconds_left % 60
        ),
    };
    let client = view.client_id.as_deref().map(escape).unwrap_or_default();
    let connect = if view.client_id.is_some() && view.connected.is_some() && view.client_secret {
        "<form method='post' action='/google/connect'><button class='primary'>Connect Google</button></form>"
    } else {
        ""
    };
    let secret = if view.client_secret {
        "<p class='muted'>Matching client secret: stored in the vault.</p>"
    } else {
        "<p class='muted'><strong>Client secret needed.</strong> Save the matching secret below, or run <code>control secrets add google-client-secret --tier standard</code> at a hidden terminal prompt. Both save the same vault entry.</p>"
    };
    let secret_form = if view.connected.is_some() {
        "<form method='post' action='/secrets'><input type='hidden' name='action' value='add'><input type='hidden' name='name' value='google-client-secret'><input type='hidden' name='tier' value='standard'><input type='hidden' name='return' value='google'><label>OAuth client secret<input type='password' name='value' required autocomplete='new-password'></label><label><input type='checkbox' name='replace' value='yes'> Replace existing client secret</label><button class='primary'>Save client secret</button></form>"
    } else {
        ""
    };
    let callback = escape(&view.callback);
    let operations = if view.connected == Some(true) {
        "<p><a href='/google/documents'>Create, read or edit a document →</a></p><form method='post' action='/google/disconnect'><button class='secondary'>Disconnect Google</button></form>"
    } else {
        ""
    };
    let setup_open = if view.connected == Some(true) { "" } else { " open" };
    let note = if view.note.is_empty() {
        String::new()
    } else {
        format!("<p class='save-confirmation' role='status'>{}</p>", escape(view.note))
    };
    shell(
        "integrations",
        &format!(
            "<p><a href='/?view=integrations'>← Integrations</a> · <a href='/secrets'>Secrets vault</a></p><h2>Google Docs and Sheets</h2>{note}<p>{status}</p>{vault}{operations}<details{setup_open}><summary>Connection setup</summary><p class='muted'>Use your own Google Cloud Desktop app client (see docs/GOOGLE.md).</p><p class='muted'>Callback address: <code>{callback}</code>. If using a Web application client, add this exact address under Authorized redirect URIs.</p><form method='post' action='/google/client'><label>OAuth client id<input name='client_id' value='{client}' placeholder='….apps.googleusercontent.com' required maxlength='250'></label><button class='primary'>Save client id</button></form>{secret}{secret_form}{connect}</details><p class='muted'>CLI: <code>control google status</code> · TUI: <code>/google status</code> · MCP: <code>control.google</code>. All use this node's connection.</p>"
        ),
    )
}

pub(crate) fn google_documents(chats: &[(String, String)]) -> String {
    let options: String = chats
        .iter()
        .map(|(id, title)| format!("<option value='{}'>{}</option>", escape(id), escape(title)))
        .collect();
    let chat = format!(
        "<label>Conversation<select name='chat_id' required><option value=''>Choose a DM</option>{options}</select></label>"
    );
    shell(
        "integrations",
        &format!(
            "<p><a href='/google'>← Google Docs &amp; Sheets</a></p><h2>Create, read or edit a document</h2><p>Choose the conversation whose document permissions apply. Missing access appears under Permissions → Requests.</p><details open><summary>Google Doc</summary><form method='post' action='/google/document'><input type='hidden' name='kind' value='doc'>{chat}<label>Document URL or id (existing documents)<input name='document'></label><label>Title (create only)<input name='title' maxlength='200'></label><label>Action<select name='action'><option value='create'>Create a document</option><option value='read' selected>Read</option><option value='append'>Append text</option><option value='replace'>Replace matching text</option></select></label><label>Text to add<textarea name='text'></textarea></label><label>Text to find (replace only)<input name='find'></label><button class='primary'>Run Doc operation</button></form></details><details><summary>Google Sheet</summary><form method='post' action='/google/document'><input type='hidden' name='kind' value='sheet'>{chat}<label>Spreadsheet URL or id<input name='document' required></label><label>Range<input name='range' placeholder='Sheet1!A1:C10' required></label><label>Action<select name='action'><option value='read'>Read cells</option><option value='append'>Append rows</option><option value='write'>Overwrite cells</option></select></label><label>Rows (paste cells from a spreadsheet)<textarea name='rows'></textarea></label><p class='muted'>One row per line; tabs separate cells. Values are stored as entered.</p><button class='primary'>Run Sheet operation</button></form></details>"
        ),
    )
}
