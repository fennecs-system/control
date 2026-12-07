use control_journal::snapshot::Part;
use control_web::collective as view;
use std::collections::HashMap;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Collective {
    /// Each field is a part (but the one counter), and each post: a room
    /// post re-encodes only itself.
    pub posts: Vec<Part<crate::rooms::Post>>,
    pub room_watches: Part<Vec<crate::rooms::Watch>>,
    pub(crate) proposals: Part<Vec<Knowledge>>,
    requests: Part<Vec<Request>>,
    pub notice: Part<String>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub(crate) claims: Part<Vec<Part<crate::rooms::claims::Claim>>>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) claim_seq: u64,
}
fn is_empty<T>(items: &Part<Vec<T>>) -> bool {
    items.is_empty()
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
crate::application::status_text::status_enum! {
    /// A knowledge proposal's review state, saved as its lowercase name.
    pub(crate) enum ProposalStatus {
        Pending = "pending",
        Accepted = "accepted",
        Rejected = "rejected",
    }
}
impl ProposalStatus {
    /// An operator's review outcome, as opposed to a state a review starts from.
    pub fn is_decision(&self) -> bool {
        match self {
            Self::Accepted | Self::Rejected => true,
            Self::Pending | Self::Unrecognised(_) => false,
        }
    }
    /// Not rejected: the claim still blocks a duplicate.
    pub fn is_standing(&self) -> bool {
        match self {
            Self::Rejected => false,
            Self::Pending | Self::Accepted | Self::Unrecognised(_) => true,
        }
    }
}
crate::application::status_text::status_enum! {
    /// An authority request's state, saved as its lowercase name.
    enum RequestStatus {
        Pending = "pending",
        Approved = "approved",
        Denied = "denied",
    }
}
impl RequestStatus {
    /// An operator's decision, as opposed to a state a decision starts from.
    fn is_decision(&self) -> bool {
        match self {
            Self::Approved | Self::Denied => true,
            Self::Pending | Self::Unrecognised(_) => false,
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Knowledge {
    pub claim: String,
    pub evidence: String,
    pub scope: String,
    pub validity: String,
    pub status: ProposalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::knowledge_tools::Source>,
    /// The note accepting this proposal writes; none for a claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<crate::knowledge::NoteChange>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Request {
    capability: String,
    resource: String,
    purpose: String,
    authority: String,
    status: RequestStatus,
}

fn value(f: &HashMap<String, String>, key: &str) -> String {
    f.get(key).map(|s| s.trim().to_owned()).unwrap_or_default()
}
impl Collective {
    pub fn action(&mut self, path: &str, f: &HashMap<String, String>) -> &'static str {
        // Only through a mutable borrow when there is a notice to clear: any
        // borrow forgets the notice's saved encoding.
        if !self.notice.is_empty() {
            self.notice.clear();
        }
        match path {
            "/room" => {
                let text = value(f, "message");
                let channel = value(f, "channel");
                if !text.is_empty() && text.chars().count() <= 2000 && crate::rooms::valid(&channel) {
                    self.posts.push(
                        crate::rooms::Post {
                            room: channel,
                            text,
                            chat: None,
                            run: None,
                            key: String::new(),
                            delivery: crate::rooms::Delivery::Notify,
                        }
                        .into(),
                    );
                }
                match value(f, "channel").as_str() {
                    "research" => "/?view=rooms&channel=research",
                    "engineering" => "/?view=rooms&channel=engineering",
                    _ => "/?view=rooms",
                }
            }
            "/propose" => {
                let claim = value(f, "claim");
                let evidence = value(f, "evidence");
                let scope = value(f, "scope");
                let validity = value(f, "validity");
                if claim.is_empty()
                    || claim.chars().count() > 280
                    || evidence.is_empty()
                    || evidence.chars().count() > 1000
                    || scope.is_empty()
                    || scope.chars().count() > 300
                    || validity.is_empty()
                    || validity.chars().count() > 300
                    || self.proposals.len() >= crate::knowledge_tools::MAX_PROPOSALS
                {
                    *self.notice =
                        "A proposal needs a claim of at most 280 characters, evidence, scope, and a recheck condition."
                            .into();
                } else if self
                    .proposals
                    .iter()
                    .any(|p| p.status.is_standing() && p.claim.to_lowercase() == claim.to_lowercase())
                {
                    *self.notice = "That claim already exists. Review the existing record instead.".into();
                } else {
                    self.proposals.push(Knowledge {
                        claim,
                        evidence,
                        scope,
                        validity,
                        status: ProposalStatus::Pending,
                        source: None,
                        note: None,
                    });
                }
                "/?view=knowledge"
            }
            "/review" => {
                let decision = ProposalStatus::parse(&value(f, "decision"));
                if let Some(p) = value(f, "id")
                    .parse::<usize>()
                    .ok()
                    .and_then(|id| self.proposals.get_mut(id))
                    && p.status == ProposalStatus::Pending
                    && decision.is_decision()
                {
                    p.status = decision;
                }
                "/?view=knowledge"
            }
            "/request" => {
                let capability = value(f, "capability");
                let resource = value(f, "resource");
                let purpose = value(f, "purpose");
                let authority = value(f, "authority");
                if ["network.read", "environment.package", "tool.access"].contains(&capability.as_str())
                    && ["human", "judge"].contains(&authority.as_str())
                    && !resource.is_empty()
                    && !purpose.is_empty()
                {
                    self.requests.push(Request {
                        capability,
                        resource,
                        purpose,
                        authority,
                        status: RequestStatus::Pending,
                    });
                }
                "/?view=authority"
            }
            "/decide" => {
                let decision = RequestStatus::parse(&value(f, "decision"));
                if let Some(r) = value(f, "id")
                    .parse::<usize>()
                    .ok()
                    .and_then(|id| self.requests.get_mut(id))
                    && r.status == RequestStatus::Pending
                    && decision.is_decision()
                {
                    r.status = decision;
                }
                "/?view=authority"
            }
            _ => "/",
        }
    }
    pub fn render(&self, view: &str, _channel: &str) -> Option<String> {
        self.page(view).map(|page| page.render())
    }
    /// The Knowledge review or Access requests page, copied out of state so
    /// it renders in `control_web::collective` after the state lock is released.
    fn page(&self, view_name: &str) -> Option<Page> {
        match view_name {
            "knowledge-review" => Some(self.review()),
            "authority" => Some(self.access()),
            _ => None,
        }
    }
    pub(crate) fn review(&self) -> Page {
        Page(view::Page {
            kind: view::Kind::Review(
                self.proposals
                    .iter()
                    .map(|p| view::ReviewEntry {
                        claim: p.claim.clone(),
                        evidence: p.evidence.clone(),
                        scope: p.scope.clone(),
                        validity: p.validity.clone(),
                        status: p.status.as_str().to_owned(),
                        pending: p.status == ProposalStatus::Pending,
                        source: p.source.as_ref().map(|s| (s.chat.clone(), s.run.clone())),
                        note_preview_html: p.note.as_ref().map(|n| crate::knowledge_tools::note_preview(&n.body)),
                    })
                    .collect(),
            ),
            notice: (*self.notice).clone(),
        })
    }
    pub(crate) fn access(&self) -> Page {
        Page(view::Page {
            kind: view::Kind::Access(
                self.requests
                    .iter()
                    .map(|r| view::AccessEntry {
                        capability: r.capability.clone(),
                        resource: r.resource.clone(),
                        purpose: r.purpose.clone(),
                        authority: r.authority.clone(),
                        status: r.status.as_str().to_owned(),
                        pending: r.status == RequestStatus::Pending,
                    })
                    .collect(),
            ),
            notice: (*self.notice).clone(),
        })
    }
}
/// A Collective page projection rendered by `control_web::collective`.
pub(crate) struct Page(view::Page);
impl Page {
    pub(crate) fn render(&self) -> String {
        self.0.render()
    }
}

#[cfg(test)]
mod tests;
