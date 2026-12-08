//! Pure HTML renderers for Knowledge Review and Access Requests pages.
//! Takes owned view structs only — zero `State` or `Collective` dependency.
use crate::html::escape;

pub struct Page {
    pub kind: Kind,
    pub notice: String,
}

pub enum Kind {
    Review(Vec<ReviewEntry>),
    Access(Vec<AccessEntry>),
}

pub struct ReviewEntry {
    pub claim: String,
    pub evidence: String,
    pub scope: String,
    pub validity: String,
    pub status: String,
    pub pending: bool,
    pub source: Option<(String, Option<String>)>,
    /// Pre-rendered HTML preview of the proposed note body, when present.
    pub note_preview_html: Option<String>,
}

pub struct AccessEntry {
    pub capability: String,
    pub resource: String,
    pub purpose: String,
    pub authority: String,
    pub status: String,
    pub pending: bool,
}

fn input(name: &str, label: &str, limit: usize) -> String {
    format!("<label>{label}<input name='{name}' required maxlength='{limit}'></label>")
}

fn heading(title: &str, description: &str) -> String {
    format!("<h2>{title}</h2><p class='muted'>{description}</p>")
}

fn render_proposal(id: usize, p: &ReviewEntry) -> String {
    let mut h = format!(
        "<article class='record' id='proposal-{id}'><span class='tag'>{}</span><h3>{}</h3><dl><dt>{}</dt><dd>{}</dd><dt>Scope</dt><dd>{}</dd><dt>Recheck when</dt><dd>{}</dd></dl>",
        escape(&p.status),
        escape(&p.claim),
        if p.note_preview_html.is_some() {
            "Reason"
        } else {
            "Evidence"
        },
        escape(&p.evidence),
        escape(&p.scope),
        escape(&p.validity),
    );
    if let Some(preview) = &p.note_preview_html {
        h.push_str(preview);
    }
    if let Some((chat, run)) = &p.source {
        h.push_str(&format!(
            "<p class='muted'>From <a href='/dm/{}'>chat</a> · run {}</p>",
            escape(chat),
            escape(run.as_deref().unwrap_or("local operator"))
        ));
    }
    if p.pending {
        h.push_str(&format!(
            "<form method='post' action='/review' class='actions'><input type='hidden' name='id' value='{id}'><button class='primary' name='decision' value='accepted'>Accept entry</button><button name='decision' value='rejected'>Reject</button></form>"
        ));
    }
    h.push_str("</article>");
    h
}

impl Page {
    pub fn render(&self) -> String {
        let mut html = match &self.kind {
            Kind::Review(proposals) => {
                let mut h = heading("Pending review", "Check the evidence before accepting a claim.");
                let (pending, reviewed): (Vec<_>, Vec<_>) = proposals.iter().enumerate().partition(|(_, p)| p.pending);
                if pending.is_empty() {
                    h.push_str("<div class='empty'>No pending entries to review.</div>");
                } else {
                    for (id, p) in pending {
                        h.push_str(&render_proposal(id, p));
                    }
                }
                if !reviewed.is_empty() {
                    h.push_str(&format!(
                        "<details class='record reviewed-history'><summary>Reviewed ({})</summary>",
                        reviewed.len()
                    ));
                    for (id, p) in reviewed {
                        h.push_str(&render_proposal(id, p));
                    }
                    h.push_str("</details>");
                }
                h.push_str("<h3 class='form-title'>New entry</h3><form method='post' action='/propose'>");
                h.push_str(&input("claim", "Claim · up to 280 characters", 280));
                h.push_str(&input("evidence", "Evidence or source", 1000));
                h.push_str(&input("scope", "Scope", 300));
                h.push_str(&input("validity", "Recheck when", 300));
                h.push_str("<button class='primary'>Submit for review ↗</button></form>");
                h
            }
            Kind::Access(requests) => {
                let mut h = heading(
                    "Access requests",
                    "Preview only: decisions are recorded but do not grant access or run tools.",
                );
                if requests.is_empty() {
                    h.push_str("<div class='empty'>No pending requests.</div>");
                }
                for (id, r) in requests.iter().enumerate() {
                    h.push_str(&format!(
                        "<article class='record'><span class='tag'>{}</span><h3>{}</h3><dl><dt>Resource</dt><dd>{}</dd><dt>Purpose</dt><dd>{}</dd><dt>Route</dt><dd>{} {}</dd></dl>",
                        escape(&r.status),
                        escape(&r.capability),
                        escape(&r.resource),
                        escape(&r.purpose),
                        escape(&r.authority),
                        if r.authority == "judge" { "· manual review" } else { "· local operator" },
                    ));
                    if r.pending {
                        h.push_str(&format!(
                            "<form method='post' action='/decide' class='actions'><input type='hidden' name='id' value='{id}'><button class='primary' name='decision' value='approved'>Record approval</button><button name='decision' value='denied'>Deny</button></form>"
                        ));
                    }
                    h.push_str("</article>");
                }
                h.push_str("<h3 class='form-title'>New request</h3><form method='post' action='/request'><label>Capability<select name='capability'><option>network.read</option><option>environment.package</option><option>tool.access</option></select></label>");
                h.push_str(&input("resource", "Domain, package, or tool", 300));
                h.push_str(&input("purpose", "Why is it needed?", 500));
                h.push_str("<label>Reviewer<select name='authority'><option value='human'>Human operator</option><option value='judge'>Judge · not connected</option></select></label><button class='primary'>Submit request ↗</button></form>");
                h
            }
        };
        if !self.notice.is_empty() {
            html = format!(
                "<div class='callout' role='status'>{}</div>{html}",
                escape(&self.notice)
            );
        }
        html
    }
}

#[cfg(test)]
mod tests;
