use control_journal::snapshot::Part;
use control_web::collective as view;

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
    pub(crate) enum RequestStatus {
        Pending = "pending",
        Approved = "approved",
        Denied = "denied",
    }
}
impl RequestStatus {
    /// An operator's decision, as opposed to a state a decision starts from.
    pub(crate) fn is_decision(&self) -> bool {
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

impl Collective {
    fn clear_notice(&mut self) {
        // Only through a mutable borrow when there is a notice to clear: any
        // borrow forgets the notice's saved encoding.
        if !self.notice.is_empty() {
            self.notice.clear();
        }
    }
    pub fn post_room(&mut self, channel: &str, message: &str) -> bool {
        self.clear_notice();
        let text = message.trim();
        let channel = channel.trim();
        if !text.is_empty() && text.chars().count() <= 2000 && crate::rooms::valid(channel) {
            self.posts.push(
                crate::rooms::Post {
                    room: channel.to_owned(),
                    text: text.to_owned(),
                    chat: None,
                    run: None,
                    key: String::new(),
                    delivery: crate::rooms::Delivery::Notify,
                }
                .into(),
            );
            true
        } else {
            false
        }
    }
    pub fn propose_claim(&mut self, claim: &str, evidence: &str, scope: &str, validity: &str) -> bool {
        self.clear_notice();
        let claim = claim.trim().to_owned();
        let evidence = evidence.trim().to_owned();
        let scope = scope.trim().to_owned();
        let validity = validity.trim().to_owned();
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
                "A proposal needs a claim of at most 280 characters, evidence, scope, and a recheck condition.".into();
            false
        } else if self
            .proposals
            .iter()
            .any(|p| p.status.is_standing() && p.claim.to_lowercase() == claim.to_lowercase())
        {
            *self.notice = "That claim already exists. Review the existing record instead.".into();
            false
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
            true
        }
    }
    pub(crate) fn review_proposal(&mut self, id: Option<usize>, decision: ProposalStatus) -> bool {
        self.clear_notice();
        if let Some(p) = id.and_then(|id| self.proposals.get_mut(id))
            && p.status == ProposalStatus::Pending
            && decision.is_decision()
        {
            p.status = decision;
            true
        } else {
            false
        }
    }
    pub fn request_access(&mut self, capability: &str, resource: &str, purpose: &str, authority: &str) -> bool {
        self.clear_notice();
        let capability = capability.trim();
        let resource = resource.trim();
        let purpose = purpose.trim();
        let authority = authority.trim();
        if ["network.read", "environment.package", "tool.access"].contains(&capability)
            && ["human", "judge"].contains(&authority)
            && !resource.is_empty()
            && !purpose.is_empty()
        {
            self.requests.push(Request {
                capability: capability.to_owned(),
                resource: resource.to_owned(),
                purpose: purpose.to_owned(),
                authority: authority.to_owned(),
                status: RequestStatus::Pending,
            });
            true
        } else {
            false
        }
    }
    pub(crate) fn decide_access(&mut self, id: Option<usize>, decision: RequestStatus) -> bool {
        self.clear_notice();
        if let Some(r) = id.and_then(|id| self.requests.get_mut(id))
            && r.status == RequestStatus::Pending
            && decision.is_decision()
        {
            r.status = decision;
            true
        } else {
            false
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
