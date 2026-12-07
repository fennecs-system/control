//! Manage → Permissions: the automation opt-ins in `permissions.json`
//! (`crate::permissions`), the automatic approval policy, what is running
//! now with recent automatic decisions, and every request waiting on the
//! operator. The decisions themselves stay in each DM, where the exact
//! request is shown.
use crate::permissions::{self, AutoApproval, KindMode, Mode};
use crate::server::routes::Response;
use control_protocol::operator;
pub(crate) use control_web::permissions::{BACK, PATH, Tab, layout};

/// The opt-ins form, what is running, recent automatic decisions and the node's pending requests.
pub(crate) fn render(state: &crate::State) -> String {
    format!(
        "{}{}",
        form(),
        Page::of(state, crate::design::UnixSeconds::now()).render()
    )
}
/// The opt-ins form. It reads `permissions.json` and the Discord access
/// policy, and no state, so the server renders it before the state lock.
pub(crate) fn form() -> String {
    form_for(Tab::Requests)
}
pub(crate) fn form_for(tab: Tab) -> String {
    let current = permissions::read();
    form_with(&current, tab)
}
fn form_with(current: &permissions::Permissions, tab: Tab) -> String {
    let policy = &current.auto_approval;
    let mut principals = vec![(
        "local".to_owned(),
        "Local operator (this host, TUI, chat MCP)".to_owned(),
        policy.strict.iter().any(|s| s == "local"),
    )];
    if let Ok(access) = control_identity::Policy::load() {
        principals.extend(access.principals.iter().filter_map(|p| {
            p.user_id.map(|id| {
                let key = format!("discord:{id}");
                let on = policy.strict.contains(&key);
                (key, format!("Discord · {}", p.label), on)
            })
        }));
    }
    for key in &policy.strict {
        if !principals.iter().any(|(listed, _, _)| listed == key) {
            principals.push((key.clone(), key.clone(), true));
        }
    }
    let mcp_kinds = [
        ("folder", "Folder access (/open: host paths)"),
        ("port", "Network ports"),
        ("bot", "Persistent bots"),
        ("question", "Design questions"),
        ("knowledge", "Knowledge proposals"),
    ]
    .into_iter()
    .map(|(kind, label)| (kind, label, current.mcp_approvals.allows(kind)))
    .collect();
    control_web::permissions::render_form(&control_web::permissions::FormData {
        tab,
        auto_mode: policy.mode == Mode::Auto,
        auto_port: policy.port == KindMode::Auto,
        auto_bot: policy.bot == KindMode::Auto,
        auto_notices: policy.notices,
        standing_targets: policy.standing_targets.clone(),
        principals,
        mcp_kinds,
        agent_chat_tools: current.agent_chat_tools,
    })
}
/// The page below the form, copied out of state so it renders after the
/// state lock is released.
pub(crate) struct Page {
    running: crate::auto_approval::Overview,
    /// `control.requests.list`'s groups, authorized when rendered.
    waiting: crate::chat::Waiting,
}
impl Page {
    /// Waiting questions' ages count from `now`.
    pub(crate) fn of(state: &crate::State, now: crate::design::UnixSeconds) -> Self {
        Self {
            running: crate::auto_approval::Overview::of(state),
            waiting: crate::chat::Waiting::of(state, now),
        }
    }
    /// Reads the Discord policy files when a waiting group's chat has a
    /// Discord actor, so it runs after the state lock.
    pub(crate) fn render(self) -> String {
        let running_html = self.running.render();
        let authorized = self.waiting.authorized();
        let mut cards = Vec::new();
        for group in authorized.as_array().into_iter().flatten() {
            let chat = group["chat_id"].as_str().unwrap_or("");
            let title = group["title"].as_str().unwrap_or(chat);
            for pending in operator::pending(group) {
                cards.push((
                    pending.kind.as_str(),
                    pending.heading.into_owned(),
                    pending.body.to_owned(),
                    chat.to_owned(),
                    title.to_owned(),
                ));
            }
        }
        let borrowed: Vec<_> = cards
            .iter()
            .map(
                |(kind, heading, body, chat_id, chat_title)| control_web::permissions::PendingCard {
                    kind,
                    heading,
                    body,
                    chat_id,
                    chat_title,
                },
            )
            .collect();
        control_web::permissions::render_activity_and_waiting(&running_html, &borrowed)
    }
}

/// `POST /manage/permissions` from the form above.
pub(crate) fn http(method: &str, path: &str, body: &[u8]) -> Option<Response> {
    if path != PATH {
        return None;
    }
    let fields = crate::fields(&String::from_utf8_lossy(body));
    let back = format!("{BACK}&section={}", Tab::of(fields.get("section")).id());
    let result = if method == "POST" {
        permissions::save(&update(&fields))
    } else {
        Err("Use POST")
    };
    Some(match result {
        Ok(()) => Response::built(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: {back}\r\n"),
            control_http::Policy::Page,
        ),
        Err(error) => Response::built(
            "400 Bad Request",
            "text/html; charset=utf-8",
            crate::error_page(error, &back).as_bytes(),
            "",
            control_http::Policy::Page,
        ),
    })
}
/// The whole form is submitted, so an absent box is off and an absent
/// choice is the strict one.
fn update(fields: &std::collections::HashMap<String, String>) -> permissions::Permissions {
    let on = |name: &str| fields.get(name).is_some_and(|value| value == "yes");
    let kind = |name: &str| {
        if fields.get(name).is_some_and(|value| value == "auto") {
            KindMode::Auto
        } else {
            KindMode::Ask
        }
    };
    let auto_approval = if fields.contains_key("auto_mode") {
        AutoApproval {
            mode: if fields.get("auto_mode").is_some_and(|value| value == "auto") {
                Mode::Auto
            } else {
                Mode::Strict
            },
            port: kind("auto_port"),
            bot: kind("auto_bot"),
            standing_targets: fields
                .get("standing_targets")
                .map(|text| {
                    text.lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            strict: {
                let mut keys = fields
                    .iter()
                    .filter(|(_, value)| *value == "yes")
                    .filter_map(|(name, _)| name.strip_prefix("strict_").map(str::to_owned))
                    .collect::<Vec<_>>();
                keys.sort();
                keys
            },
            notices: on("auto_notices"),
        }
    } else {
        AutoApproval::default()
    };
    let mut permissions = permissions::Permissions {
        agent_chat_tools: on("agent_chat_tools"),
        auto_approval,
        ..Default::default()
    };
    for kind in permissions::Approvals::KINDS {
        permissions.mcp_approvals.set(kind, on(&format!("mcp_{kind}")));
    }
    permissions
}

#[cfg(test)]
mod tests;
