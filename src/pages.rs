//! HTML pages and form helpers the routes share: escaping, form fields, the
//! page frame, and the operator pages served at `/`.
use crate::server::routes::Response;
use crate::{
    Read, Reply, State, accounts, bots, chat, collective, design, graveyard, knowledge, lens_library, lens_ui,
    navigation, permissions_page, personas, providers, rooms, runtime, tool_catalog, url_names, usage, web_assets,
};
use std::collections::HashMap;

/// Initial open/closed state of the desktop workspace sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sidebar {
    #[default]
    Open,
    Closed,
}
impl Sidebar {
    pub(crate) fn of(header: &str) -> Self {
        if crate::server::routes::cookie(header, "control_sidebar") == Some("closed") {
            Self::Closed
        } else {
            Self::Open
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Open => "<details class=\"sidebar-toggle\" open>",
            Self::Closed => "<details class=\"sidebar-toggle\">",
        }
    }
}

pub(crate) use control_web::html::{error_page, escape, escape_into, fields};
#[cfg(test)]
pub(crate) fn render(state: &State, view: &str, lens: &str, channel: &str) -> String {
    render_with(state, view, lens, channel, Sidebar::Open)
}
pub(crate) fn render_with(state: &State, view: &str, lens: &str, channel: &str, sidebar: Sidebar) -> String {
    render_with_content(state, view, lens, channel, None, sidebar)
}
pub(crate) fn render_with_content(
    state: &State,
    view: &str,
    lens: &str,
    channel: &str,
    supplied: Option<String>,
    sidebar: Sidebar,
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
    let dms = navigation::SidebarDms::of(state, if view == "session" { channel } else { "" });
    if view == "session" && supplied.is_none() {
        return match chat::Page::of(state, channel) {
            Ok(page) => dm_shell(&page, sidebar, &dms),
            Err(message) => shell_with_heading(view, &navigation::heading(view), &escape(message), sidebar, &dms),
        };
    }
    let content = supplied
        .or_else(|| {
            if view == "monitor" {
                Some(usage::render(state))
            } else if view == "agents" {
                Some(bots::page(state, &graveyard::Query::default()))
            } else {
                state.runtime.render(view, lens)
            }
        })
        .or_else(|| state.collective.render(view, channel))
        .unwrap_or_else(|| match view {
            "models" => providers::Page::of(&state.runtime).render(),
            "providers" => providers::AccountPage::of(&state.runtime, providers::accounts::now()).render(),
            "tools" => tool_catalog::render(state, if channel == "general" { "" } else { channel }),
            "session" => chat::render(state, channel).unwrap_or_else(escape),
            "session-list" | "history" | "artifact-page" | "browser" | "tool-page" => channel.to_owned(),
            "editor" | "knowledge" => knowledge::Page::of(
                &state.documents,
                &state.collective,
                if view == "editor" {
                    knowledge::Request::edit("scratchpad")
                } else {
                    knowledge::Request::default()
                },
            )
            .with_folders(&state.note_folders)
            .render(),
            "knowledge-page" => channel.to_owned(),
            "rooms" => rooms::render(state, channel),
            "lenses" => lens_library::render(
                lens_library::Sources::of(state),
                if lens == "none" { "engineering" } else { lens },
                None,
                None,
                false,
            ),
            "lens-page" => channel.to_owned(),
            "persona-page" => channel.to_owned(),
            "personas" => personas::render(state, "lead", None, None),
            "nodes" => NODES.into(),
            // Unknown views (including the retired Overview) show the Usage page.
            _ => usage::render(state),
        });
    let heading = navigation::heading(view);
    shell_with_heading(view, &heading, &content, sidebar, &dms)
}
/// The page frame around content an internal route already rendered. It reads
/// no state, so such routes need not hold or fake one.
#[cfg(test)]
pub(crate) fn shell(view: &str, content: &str) -> String {
    shell_with(view, content, Sidebar::Open)
}
/// [`shell`] with an explicit initial desktop workspace sidebar state.
#[cfg(test)]
pub(crate) fn shell_with(view: &str, content: &str, sidebar: Sidebar) -> String {
    shell_with_dms(view, content, sidebar, &navigation::SidebarDms::empty())
}
/// [`shell_with`] populated with the live sidebar DMs list.
pub(crate) fn shell_with_dms(view: &str, content: &str, sidebar: Sidebar, dms: &navigation::SidebarDms) -> String {
    shell_with_heading(view, &navigation::heading(view), content, sidebar, dms)
}
/// Single-pass `{{placeholder}}` expansion over a static template so inserted
/// dynamic values (such as a DM titled `{{content}}`) are never re-scanned.
fn expand_template(template: &str, capacity: usize, slots: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(capacity);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}")
            && let Some((_, replacement)) = slots.iter().find(|(key, _)| *key == &after[..end])
        {
            out.push_str(replacement);
            rest = &after[end + 2..];
        } else {
            out.push_str("{{");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}
/// [`shell_with_dms`] with an explicit top-bar breadcrumb heading (for example
/// `DM / Ebony` on `/dm/{id}`).
pub(crate) fn shell_with_heading(
    view: &str,
    heading: &str,
    content: &str,
    sidebar: Sidebar,
    dms: &navigation::SidebarDms,
) -> String {
    shell_with_chrome(view, heading, &chat::discussion_link(view), content, sidebar, dms)
}
/// Renders a viewable DM page inside the shared application shell with its
/// breadcrumb heading and top-right header controls.
pub(crate) fn dm_shell(page: &chat::Page, sidebar: Sidebar, dms: &navigation::SidebarDms) -> String {
    shell_with_chrome(
        "session",
        &navigation::dm_heading(page.title()),
        &page.header_controls(),
        &page.render(),
        sidebar,
        dms,
    )
}
/// [`shell_with_heading`] with explicit top-right header chrome (for example
/// the DM overflow menu and full-height Artifacts/Requests panel toggle).
fn shell_with_chrome(
    view: &str,
    heading: &str,
    header_right: &str,
    content: &str,
    sidebar: Sidebar,
    dms: &navigation::SidebarDms,
) -> String {
    let chat_navigation = matches!(view, "session" | "session-list");
    let template = include_str!("../assets/index.html");
    let frame = match sidebar {
        Sidebar::Open => template.to_owned(),
        Sidebar::Closed => template.replacen(Sidebar::Open.tag(), Sidebar::Closed.tag(), 1),
    }
    .replace(
        "</head>",
        "<link rel='stylesheet' href='/collective.css'><link rel='stylesheet' href='/runtime.css'><link rel='stylesheet' href='/workspace.css'><link rel='stylesheet' href='/navigation.css'></head>",
    );
    let sidebar_new_dm = navigation::new_dm_link(view == "session-list");
    let sidebar_dms = dms.render();
    let sidebar_footer = navigation::sidebar_footer();
    let primary = navigation::primary(view);
    let secondary = navigation::secondary(view);
    let layout_class = if chat_navigation {
        "chat-workspace"
    } else if matches!(view, "knowledge" | "knowledge-page" | "editor") {
        "knowledge-workspace"
    } else if view == "rooms" {
        "rooms-workspace"
    } else if navigation::managed(view) {
        "with-section-nav"
    } else {
        ""
    };
    let capacity = frame.len()
        + header_right.len()
        + 2 * (sidebar_new_dm.len() + sidebar_dms.len() + sidebar_footer.len() + primary.len() + secondary.len())
        + layout_class.len()
        + heading.len()
        + content.len();
    expand_template(
        &frame,
        capacity,
        &[
            ("page_discussion", header_right),
            ("sidebar_new_dm", &sidebar_new_dm),
            ("sidebar_dms", &sidebar_dms),
            ("sidebar_footer", sidebar_footer),
            ("navigation", &primary),
            ("section_navigation", &secondary),
            ("layout_class", layout_class),
            ("page_title", heading),
            ("content", content),
        ],
    )
}
/// Views whose `channel` is trusted, pre-rendered HTML from internal routes only.
pub(crate) const INTERNAL_VIEWS: [&str; 13] = [
    "session-list",
    "history",
    "factory",
    "artifact-page",
    "browser",
    "tool-page",
    "knowledge-page",
    "lens-page",
    "persona-page",
    "integrations-discord",
    "integrations-github",
    "integrations-google",
    "integrations-google-docs",
];
/// `GET /?view=…`: query values are untrusted, so internal HTML-carrying views fall back to Usage.
#[cfg(test)]
pub(crate) fn public_render(state: &State, query: &HashMap<String, String>, lens: &str) -> String {
    public_render_with(state, query, lens, Sidebar::Open)
}
pub(crate) fn public_render_with(
    state: &State,
    query: &HashMap<String, String>,
    lens: &str,
    sidebar: Sidebar,
) -> String {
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
        let dms = navigation::SidebarDms::of(state, "");
        return shell_with_dms(view, &bots::page(state, &graveyard::Query::from(query)), sidebar, &dms);
    }
    render_with(state, view, lens, channel, sidebar)
}
/// `GET /?view=agents`, the Bots page, served by [`BOTS_PAGE`].
pub(crate) struct BotsPage {
    query: graveyard::Query,
    /// A lens the request chose, which the response remembers in a cookie.
    lens: Option<String>,
    sidebar: Sidebar,
}
impl BotsPage {
    pub(crate) fn of(method: &str, path: &str, query: &HashMap<String, String>, sidebar: Sidebar) -> Option<Self> {
        (method == "GET" && path == "/" && query.get("view").is_some_and(|view| view == "agents")).then(|| Self {
            query: graveyard::Query::from(query),
            lens: query.get("lens").cloned(),
            sidebar,
        })
    }
}
pub(crate) const BOTS_PAGE: Read<BotsPage, (bots::Page, String, Sidebar, navigation::SidebarDms)> = Read {
    view: |state, BotsPage { query, lens, sidebar }| {
        let cookie = lens.map_or_else(String::new, |lens| {
            lens_ui::cookie(lens_ui::selected(&state.lens_library, "", Some(&lens)))
        });
        (
            bots::Page::of(state, &query),
            cookie,
            sidebar,
            navigation::SidebarDms::of(state, ""),
        )
    },
    render: |(page, cookie, sidebar, dms)| Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: web_assets::with_client(&shell_with_dms("agents", &page.render(), sidebar, &dms)),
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
    sidebar: Sidebar,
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
                Some("integrations") => Some(runtime::integrations()),
                _ => None,
            },
            sidebar: Sidebar::of(header),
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
        sidebar: Sidebar,
        dms: navigation::SidebarDms,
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
const NODES: &str = "<h2>Nodes</h2><div class='node-grid'><article><span class='node-icon'>⌘</span><h3>control.local</h3><p class='muted'>This machine</p><span class='tag cyan'>local</span></article></div>";
pub(crate) const OPERATOR_PAGES: Read<OperatorPage, Operator> = Read {
    view: |state,
           OperatorPage {
               query,
               lens,
               today,
               now,
               unlocked,
               sidebar,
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
            "integrations" => Content::Fixed(unlocked.unwrap_or_default()),
            _ => Content::Usage {
                page: usage::Page::of(state),
                today,
            },
        };
        Operator::Page {
            view: view.to_owned(),
            content: Box::new(content),
            cookie,
            sidebar,
            dms: navigation::SidebarDms::of(state, ""),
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
        Operator::Page {
            view,
            content,
            cookie,
            sidebar,
            dms,
        } => {
            let client = view == "models" || matches!(content.as_ref(), Content::Knowledge(page) if page.interactive());
            let page = shell_with_dms(&view, &content.render(), sidebar, &dms);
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
#[cfg(test)]
pub(crate) fn public_page(
    state: &State,
    query: &HashMap<String, String>,
    lens: &str,
) -> (String, control_http::Policy) {
    public_page_with(state, query, lens, Sidebar::Open)
}
pub(crate) fn public_page_with(
    state: &State,
    query: &HashMap<String, String>,
    lens: &str,
    sidebar: Sidebar,
) -> (String, control_http::Policy) {
    let page = public_render_with(state, query, lens, sidebar);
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
        "secrets" => Some("/secrets".to_owned()),
        "discord-access" => Some("/discord?tab=dms".to_owned()),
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
            let standing = if p["kind"].as_str() == Some("Web origin") {
                format!("<button name='message' value='/grant allow {id} standing'>Allow standing</button>")
            } else {
                String::new()
            };
            format!(
                "<article class='assistant-message pending-decision' data-transcript-key='grant-{id}'><p class='message-status'>{} request · {}</p><h3>{}</h3><p>Asked for {}. Allowing grants exactly this to that chat.</p><form class='decision-form' method='post' action='/dm/{chat}/messages' target='_top'><button class='primary' name='message' value='/grant allow {id}'>Allow</button>{standing}<button name='message' value='/grant deny {id}'>Deny</button></form></article>",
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
/// Integrations → Google: OAuth client, vault secret, and connection status.
#[cfg(test)]
pub(crate) fn google(view: &GoogleView) -> String {
    google_with(view, Sidebar::Open, &navigation::SidebarDms::empty())
}
pub(crate) fn google_with(view: &GoogleView, sidebar: Sidebar, dms: &navigation::SidebarDms) -> String {
    use crate::node_secrets::Standing;
    let bar_actions = match view.standing {
        Standing::Unavailable => "<span class='tag'>vault unavailable</span>".to_owned(),
        Standing::PerUse => String::new(),
        Standing::Locked => {
            "<span class='tag'>vault locked</span><form class='vault-unlock-form' method='post' action='/google/unlock'><button class='primary'>Unlock</button></form>".to_owned()
        }
        Standing::Unlocked { seconds_left } => format!(
            "<span class='vault-unlocked-badge' role='status'>Unlocked · {} min {} s</span>",
            seconds_left / 60,
            seconds_left % 60
        ),
    };
    let note = if view.note.is_empty() {
        String::new()
    } else {
        format!("<p class='save-confirmation' role='status'>{}</p>", escape(view.note))
    };
    let status_section = match view.connected {
        Some(true) => "<section class='record'><span class='tag cyan'>connected</span><h3>Account</h3><p><a href='/google/documents'>Documents &amp; Sheets →</a></p><form class='actions' method='post' action='/google/disconnect'><button class='secondary'>Disconnect</button></form></section>".to_owned(),
        Some(false) => "<section class='record'><span class='tag'>not connected</span><h3>Account</h3><p class='muted'>Not connected.</p></section>".to_owned(),
        None => "<div class='callout'>Vault unavailable. <a href='/secrets'>Open Vault</a> to initialize or recover.</div>".to_owned(),
    };
    let client = view.client_id.as_deref().map(escape).unwrap_or_default();
    let connect = if view.client_id.is_some() && view.connected.is_some() && view.client_secret {
        "<form class='actions' method='post' action='/google/connect'><button class='primary'>Connect Google</button></form>"
    } else {
        ""
    };
    let secret = if view.client_secret {
        "<p class='muted'>Client secret stored (<code>google-client-secret</code>).</p>"
    } else {
        "<p class='muted'>Client secret needed.</p>"
    };
    let secret_form = if view.connected.is_some() {
        "<form method='post' action='/secrets'><input type='hidden' name='action' value='add'><input type='hidden' name='name' value='google-client-secret'><input type='hidden' name='tier' value='standard'><input type='hidden' name='return' value='google'><label>OAuth client secret<input type='password' name='value' required autocomplete='new-password'></label><label><input type='checkbox' name='replace' value='yes' checked> Replace existing</label><div class='actions'><button class='primary'>Save client secret</button></div></form>"
    } else {
        ""
    };
    let callback = escape(&view.callback);
    let setup_open = if view.connected == Some(true) { "" } else { " open" };
    shell_with_dms(
        "integrations-google",
        &format!(
            "<div class='vault-topbar'><h2>Google Docs &amp; Sheets</h2><div class='vault-bar-actions'>{bar_actions}</div></div>\
             {note}{status_section}\
             <details class='record vault-details'{setup_open}><summary>OAuth setup</summary>\
             <p class='muted'>Redirect URI: <code>{callback}</code></p>\
             <form method='post' action='/google/client'><label>OAuth client ID<input name='client_id' value='{client}' placeholder='….apps.googleusercontent.com' required maxlength='250'></label><div class='actions'><button class='primary'>Save client ID</button></div></form>\
             {secret}{secret_form}{connect}\
             </details>"
        ),
        sidebar,
        dms,
    )
}

pub(crate) fn google_documents_with(
    chats: &[(String, String)],
    sidebar: Sidebar,
    dms: &navigation::SidebarDms,
) -> String {
    let options: String = chats
        .iter()
        .map(|(id, title)| format!("<option value='{}'>{}</option>", escape(id), escape(title)))
        .collect();
    let chat = format!(
        "<label>Conversation<select name='chat_id' required><option value=''>Choose a DM</option>{options}</select></label>"
    );
    shell_with_dms(
        "integrations-google-docs",
        &format!(
            "<h2>Create, read or edit a document</h2><p>Choose the conversation whose document permissions apply. Missing access appears under Permissions → Requests.</p><details open><summary>Google Doc</summary><form method='post' action='/google/document'><input type='hidden' name='kind' value='doc'>{chat}<label>Document URL or id (existing documents)<input name='document'></label><label>Title (create only)<input name='title' maxlength='200'></label><label>Action<select name='action'><option value='create'>Create a document</option><option value='read' selected>Read</option><option value='append'>Append text</option><option value='replace'>Replace matching text</option></select></label><label>Text to add<textarea name='text'></textarea></label><label>Text to find (replace only)<input name='find'></label><button class='primary'>Run Doc operation</button></form></details><details><summary>Google Sheet</summary><form method='post' action='/google/document'><input type='hidden' name='kind' value='sheet'>{chat}<label>Spreadsheet URL or id<input name='document' required></label><label>Range<input name='range' placeholder='Sheet1!A1:C10' required></label><label>Action<select name='action'><option value='read'>Read cells</option><option value='append'>Append rows</option><option value='write'>Overwrite cells</option></select></label><label>Rows (paste cells from a spreadsheet)<textarea name='rows'></textarea></label><p class='muted'>One row per line; tabs separate cells. Values are stored as entered.</p><button class='primary'>Run Sheet operation</button></form></details>"
        ),
        sidebar,
        dms,
    )
}
