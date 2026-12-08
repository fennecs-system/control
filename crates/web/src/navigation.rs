//! Pure global navigation chrome, Manage sidebar, and Bots/Factory/History tabs.
const PRIMARY: &[(&str, &str, &str, &str)] = &[
    ("session", "/dms", "⌁", "DMs"),
    ("agents", "/?view=agents", "⬡", "Bots"),
    ("knowledge", "/knowledge", "▤", "Knowledge"),
    ("rooms", "/?view=rooms", "#", "Rooms"),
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
    MANAGE.iter().any(|(id, _)| *id == view)
}

pub fn primary(view: &str) -> String {
    let current = if managed(view) {
        "manage"
    } else {
        match view {
            "runs" | "history" => "agents",
            "session-list" | "artifact-page" => "session",
            "editor" | "knowledge-page" => "knowledge",
            "lens-page" => "lenses",
            "persona-page" => "personas",
            "browser" | "tool-page" => "tools",
            other => other,
        }
    };
    PRIMARY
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
        .collect()
}

pub fn secondary(view: &str) -> String {
    if !managed(view) {
        return String::new();
    }
    let links: String = MANAGE
        .iter()
        .map(|(id, label)| {
            let selected = if *id == view { " aria-current='page'" } else { "" };
            let href = manage_href(id);
            format!("<a href='{href}'{selected}>{label}</a>")
        })
        .collect();
    format!("<aside class='section-navigation'><h2>Manage</h2><nav aria-label='Manage'>{links}</nav></aside>")
}

pub fn heading(view: &str) -> String {
    if let Some((_, label)) = MANAGE.iter().find(|(id, _)| *id == view) {
        return format!("Manage<span class='slash' aria-hidden='true'>/</span>{label}");
    }
    String::new()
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
