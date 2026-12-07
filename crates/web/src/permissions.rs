//! Pure HTML renderer for Manage → Permissions.
use crate::html::escape;

pub const PATH: &str = "/manage/permissions";
pub const BACK: &str = "/?view=authority";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Requests,
    Automation,
    Agents,
    Activity,
}
impl Tab {
    pub fn of(value: Option<&String>) -> Self {
        match value.map(String::as_str) {
            Some("automation") => Self::Automation,
            Some("agents") => Self::Agents,
            Some("activity") => Self::Activity,
            _ => Self::Requests,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Automation => "automation",
            Self::Agents => "agents",
            Self::Activity => "activity",
        }
    }
}

pub fn layout(tab: Tab, permissions: String, access: String) -> String {
    let tabs = [
        (Tab::Requests, "Requests"),
        (Tab::Automation, "Automatic approvals"),
        (Tab::Agents, "Agent access"),
        (Tab::Activity, "Activity"),
    ]
    .into_iter()
    .map(|(item, label)| {
        format!(
            "<a href='{BACK}&amp;section={}'{}>{label}</a>",
            item.id(),
            if item == tab { " aria-current='page'" } else { "" }
        )
    })
    .collect::<String>();
    format!(
        "<div class='authority-page' data-tab='{}'><h2>Permissions</h2><nav class='authority-tabs' aria-label='Permissions'>{tabs}</nav>{permissions}<details class='authority-requests legacy-access'><summary>Recorded access requests · preview</summary>{access}</details></div>",
        tab.id()
    )
}

fn check(name: &str, label: &str, on: bool) -> String {
    format!(
        "<label><input type='checkbox' name='{name}' value='yes'{}> {label}</label>",
        if on { " checked" } else { "" }
    )
}

fn radio(name: &str, value: &str, label: &str, on: bool) -> String {
    format!(
        "<label><input type='radio' name='{name}' value='{value}'{}> {label}</label>",
        if on { " checked" } else { "" }
    )
}

fn kind_mode(name: &str, label: &str, auto: bool) -> String {
    format!(
        "<label>{label}<select name='{name}'><option value='auto'{}>Auto within the rules</option><option value='ask'{}>Always ask</option></select></label>",
        if auto { " selected" } else { "" },
        if !auto { " selected" } else { "" }
    )
}

pub struct FormData {
    pub tab: Tab,
    pub auto_mode: bool,
    pub auto_port: bool,
    pub auto_bot: bool,
    pub auto_notices: bool,
    pub standing_targets: Vec<String>,
    pub principals: Vec<(String, String, bool)>,
    pub mcp_kinds: Vec<(&'static str, &'static str, bool)>,
    pub agent_chat_tools: bool,
}

pub fn render_form(data: &FormData) -> String {
    let strict = data
        .principals
        .iter()
        .map(|(key, label, on)| check(&format!("strict_{key}"), &escape(label), *on))
        .collect::<String>();
    let auto = format!(
        "<fieldset class='authority-automation'><legend>Automatic approval</legend>{}{}\
        <p class='muted'>Strict: every port and bot request waits for you. Auto: routine requests inside a task's scope are approved at once by the rules below, recorded with the policy as decider and shown under Auto-approved recently; anything else still asks.</p>\
        {}{}<p class='muted'>Folder access (host files) and anything involving credentials always ask; there is no automatic option.</p>\
        <details class='permission-details'><summary>Network rules and exceptions</summary><label>Standing egress targets (host:port, one per line)<textarea name='standing_targets' rows='3' placeholder='127.0.0.1:25565'>{}</textarea></label>\
        <p class='muted'>Without a listed target, ports are automatic only for public host names on 80 or 443, routes between the task's own services and ingress above 1024 on host loopback. Loopback, private-network and link-local targets always ask unless listed here.</p>\
        </details><details class='permission-details'><summary>Notices and people who always need approval</summary>{}<p class='muted'>Rate-limited FYI notices through your messaging channels; no action needed.</p>\
        <p class='muted'>Always ask for tasks of:</p>{strict}</details></fieldset>",
        radio("auto_mode", "strict", "Strict (everything asks)", !data.auto_mode),
        radio(
            "auto_mode",
            "auto",
            "Auto (routine requests within scope)",
            data.auto_mode
        ),
        kind_mode("auto_port", "Network ports", data.auto_port),
        kind_mode("auto_bot", "Persistent bots", data.auto_bot),
        escape(&data.standing_targets.join("\n")),
        check(
            "auto_notices",
            "Send a notice for each automatic decision",
            data.auto_notices
        )
    );
    let kinds = data
        .mcp_kinds
        .iter()
        .map(|(kind, label, on)| check(&format!("mcp_{kind}"), label, *on))
        .collect::<String>();
    format!(
        "<div class='authority-settings'><p class='muted'>Requests ask by default. Automatic approvals control which routine requests can proceed; agent access controls who may act.</p>\
        <form class='decision-form permissions' method='post' action='{PATH}'><input type='hidden' name='section' value='{}'>{auto}\
        <div class='authority-agents'><fieldset><legend>External agents using chat MCP</legend>{kinds}\
        <p class='muted'>An external agent with these on can approve its own run's requests. It already acts as you, so this is a policy for the bridge, not a security boundary.</p></fieldset>\
        <fieldset><legend>Control agents</legend>{}\
        <p class='muted'>Agents see and change only their own task, never decide requests and spend your model quota.</p></fieldset>\
        </div><button>Save settings</button></form></div>",
        data.tab.id(),
        check(
            "agent_chat_tools",
            "Agents may use the chat tools (control_chat) to drive DMs in their own task",
            data.agent_chat_tools
        )
    )
}

pub struct PendingCard<'a> {
    pub kind: &'a str,
    pub heading: &'a str,
    pub body: &'a str,
    pub chat_id: &'a str,
    pub chat_title: &'a str,
}

pub fn render_activity_and_waiting(running_html: &str, cards: &[PendingCard<'_>]) -> String {
    let mut html = format!("<section class='authority-activity'>{running_html}</section>");
    let mut items = String::new();
    for card in cards {
        let body = if card.body.is_empty() {
            String::new()
        } else {
            format!("<p>{}</p>", escape(card.body))
        };
        items.push_str(&format!(
            "<article class='record'><span class='tag'>{}</span><h3>{}</h3>{body}<p class='muted'><a href='/dm/{}'>{} ↗</a></p></article>",
            card.kind,
            escape(card.heading),
            escape(card.chat_id),
            escape(card.chat_title),
        ));
    }
    html.push_str("<section class='authority-requests'><h3 class='form-title'>Waiting on you</h3><p class='muted'>Open a DM to review and answer its requests.</p>");
    html.push_str(if items.is_empty() {
        "<div class='empty'>No pending requests.</div>"
    } else {
        &items
    });
    html.push_str("</section>");
    html
}
