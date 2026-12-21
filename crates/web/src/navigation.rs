//! Pure global navigation chrome, Manage sidebar, and Bots/Factory/History tabs.
const OPERATOR: &[(&str, &str, &str, &str)] = &[
    ("knowledge", "/knowledge", "▤", "Knowledge"),
    ("tools", "/?view=tools", "⊞", "Tools"),
    ("lenses", "/dna", "◈", "DNA"),
    ("personas", "/personas", "◇", "Personas"),
    ("monitor", "/?view=monitor", "▥", "Usage"),
    ("manage", "/?view=manage", "⚙", "Manage"),
];
pub const MANAGE: &[(&str, &str)] = &[
    ("nodes", "Nodes"),
    ("authority", "Permissions"),
    ("models", "Models"),
    ("providers", "Providers"),
    ("integrations", "Integrations"),
    ("secrets", "Vault"),
];

pub fn manage_href(id: &str) -> String {
    if id == "secrets" {
        "/secrets".to_owned()
    } else {
        format!("/?view={id}")
    }
}

pub fn managed(view: &str) -> bool {
    manage_section(view).is_some()
}

fn manage_section(view: &str) -> Option<&'static str> {
    match view {
        "integrations-discord" | "integrations-github" | "integrations-google" | "integrations-google-docs" => {
            Some("integrations")
        }
        _ => MANAGE.iter().find(|(id, _)| *id == view).map(|(id, _)| *id),
    }
}

pub fn new_dm_link(current: bool) -> String {
    let selected = if current { " aria-current='page'" } else { "" };
    format!(
        "<a class='sidebar-new-dm' href='/dms?new=1'{selected}><svg width='14' height='14' viewBox='0 0 16 16' fill='none' aria-hidden='true'><path d='M8 3v10M3 8h10' stroke='currentColor' stroke-width='1.5' stroke-linecap='round'/></svg><span>New DM</span></a>"
    )
}

pub fn primary(view: &str) -> String {
    let current = |selected| if selected { " aria-current='page'" } else { "" };
    format!(
        "<a href='/?view=agents'{}><span aria-hidden='true'>⬡</span><span>Bots</span></a>\
         <a href='/bots/factory'{}><span aria-hidden='true'>⊞</span><span>Factory</span></a>\
         <div class='sidebar-recents'>Recents<a href='/?view=rooms'{}>Rooms ›</a></div>",
        current(matches!(view, "agents" | "runs" | "history")),
        current(view == "factory"),
        current(view == "rooms"),
    )
}

pub fn sidebar_footer(view: &str) -> String {
    let current = if managed(view) {
        "manage"
    } else {
        match view {
            "editor" | "knowledge-page" | "knowledge-review" => "knowledge",
            "lens-page" => "lenses",
            "persona-page" => "personas",
            "browser" | "tool-page" => "tools",
            other => other,
        }
    };
    let open = if OPERATOR.iter().any(|(id, ..)| *id == current) {
        " open"
    } else {
        ""
    };
    let links: String = OPERATOR
        .iter()
        .map(|(id, href, icon, label)| {
            let selected = if *id == current {
                if *id == "manage" {
                    " aria-current='location'"
                } else {
                    " aria-current='page'"
                }
            } else {
                ""
            };
            format!("<a href='{href}'{selected}><span aria-hidden='true'>{icon}</span><span>{label}</span></a>")
        })
        .collect();
    format!(
        "<div class=\"sidebar-bottom\"><details{open}>\
         <summary class=\"profile\"><span class=\"avatar\">OP</span>Operator<span aria-hidden='true'>⚙</span></summary>\
         <nav class=\"workspace-navigation\" aria-label='Operator'>{links}</nav></details>\
         <a class=\"node-link\" href=\"/?view=nodes\"><span class=\"node-indicator\" aria-hidden=\"true\"></span>Local</a></div>"
    )
}

pub fn secondary(view: &str) -> String {
    let Some(section) = manage_section(view) else {
        return String::new();
    };
    let links: String = MANAGE
        .iter()
        .map(|(id, label)| {
            let selected = if *id == view {
                " aria-current='page'"
            } else if *id == section {
                " aria-current='location'"
            } else {
                ""
            };
            let href = manage_href(id);
            format!("<a href='{href}'{selected}>{label}</a>")
        })
        .collect();
    format!("<aside class='section-navigation'><h2>Manage</h2><nav aria-label='Manage'>{links}</nav></aside>")
}

fn crumb_link(href: &str, label: &str, class: Option<&str>) -> String {
    let class = class.map(|name| format!(" class='{name}'")).unwrap_or_default();
    format!(
        "<a{class} href='{}'>{}</a><span class='slash' aria-hidden='true'>/</span>",
        crate::html::escape(href),
        crate::html::escape(label)
    )
}

fn crumbs(parents: &[(&str, &str)], current: &str) -> String {
    let mut html = String::new();
    for (href, label) in parents {
        html.push_str(&crumb_link(href, label, None));
    }
    html.push_str(&format!("<span>{}</span>", crate::html::escape(current)));
    html
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmSubpage {
    Artifacts,
    Memory,
    Context,
    Stats,
}

impl DmSubpage {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Artifacts => "Artifacts",
            Self::Memory => "Memory Tree",
            Self::Context => "Context",
            Self::Stats => "Stats",
        }
    }
}

pub fn dm_heading(title: &str) -> String {
    crumbs(&[("/dms", "DM")], title)
}

pub fn dm_subpage_heading(chat_id: &str, title: &str, section: DmSubpage) -> String {
    format!(
        "{}{}<span>{}</span>",
        crumb_link("/dms", "DM", None),
        crumb_link(&control_url_names::dm(chat_id), title, Some("header-context-dm")),
        crate::html::escape(section.label())
    )
}

pub fn heading(view: &str) -> String {
    if let Some((_, label)) = MANAGE.iter().find(|(id, _)| *id == view) {
        return crumbs(&[("/?view=manage", "Manage")], label);
    }
    match view {
        "integrations-discord" => crumbs(
            &[("/?view=manage", "Manage"), ("/?view=integrations", "Integrations")],
            "Discord",
        ),
        "integrations-github" => crumbs(
            &[("/?view=manage", "Manage"), ("/?view=integrations", "Integrations")],
            "GitHub",
        ),
        "integrations-google" => crumbs(
            &[("/?view=manage", "Manage"), ("/?view=integrations", "Integrations")],
            "Google",
        ),
        "integrations-google-docs" => crumbs(
            &[
                ("/?view=manage", "Manage"),
                ("/?view=integrations", "Integrations"),
                ("/google", "Google"),
            ],
            "Documents",
        ),
        "factory" => crumbs(&[("/?view=agents", "Bots")], "Factory"),
        "history" | "runs" => crumbs(&[("/?view=agents", "Bots")], "History"),
        "session" => crumbs(&[], "DM"),
        "session-list" => dm_heading("New DM"),
        "artifact-page" => crumbs(&[("/dms", "DM")], "Artifacts"),
        "agents" => crumbs(&[], "Bots"),
        "knowledge" | "knowledge-page" | "editor" => crumbs(&[], "Knowledge"),
        "knowledge-review" => crumbs(&[("/knowledge", "Knowledge")], "Review"),
        "rooms" => crumbs(&[], "Rooms"),
        "tools" | "tool-page" => crumbs(&[], "Tools"),
        "browser" => crumbs(&[("/?view=tools", "Tools")], "Browser"),
        "lenses" | "lens-page" => crumbs(&[], "DNA"),
        "personas" | "persona-page" => crumbs(&[], "Personas"),
        "monitor" => crumbs(&[], "Usage"),
        _ => String::new(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BotsTab {
    Live,
    Factory,
    History,
}

/// Tabs between the live Bots page, the Factory floor and the History sub-page.
pub fn bots_tabs_for(tab: BotsTab) -> String {
    let current = |selected| if selected { " aria-current='page'" } else { "" };
    format!(
        "<nav class='tabs' aria-label='Bots'><a href='/?view=agents'{}>Live</a><a href='/bots/factory'{}>Factory</a><a href='/bots/history'{}>History</a></nav>",
        current(tab == BotsTab::Live),
        current(tab == BotsTab::Factory),
        current(tab == BotsTab::History),
    )
}

/// The one toolbar row above the Bots, Factory and History pages.
pub fn bots_toolbar(history: bool, search: &str, controls: &str) -> String {
    bots_toolbar_tab(if history { BotsTab::History } else { BotsTab::Live }, search, controls)
}

pub fn bots_toolbar_tab(tab: BotsTab, search: &str, controls: &str) -> String {
    format!(
        "<div class='bots-toolbar'>{}{search}{controls}</div>",
        bots_tabs_for(tab)
    )
}
