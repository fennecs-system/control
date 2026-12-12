//! The application state every operation borrows from, behind `Store`.
use crate::{
    application, auto_approval, bots, chat, collective, github, knowledge, observe, packages, ports, previews, runtime,
    scores, services, watches, web_access,
};
use control_journal::snapshot::Part;

/// Each field is a `Part` (`runtime` holds its runs as parts): a save encodes
/// and diffs only the fields, room posts, agent notes and runs borrowed
/// mutably since the last one. A clone shares every part: it is what reads see
/// (`Store::read`), and a later change copies only what it touches.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(from = "StateWire")]
pub(crate) struct State {
    pub(crate) ports: Part<Vec<ports::Port>>,
    pub(crate) web_grants: Part<Vec<web_access::Grant>>,
    /// What agents asked the operator for, and what was granted.
    #[serde(skip_serializing_if = "no_grants")]
    pub(crate) grants: Part<crate::grants::Records>,
    pub(crate) services: Part<Vec<services::Service>>,
    pub(crate) github_publications: Part<Vec<github::Publication>>,
    pub(crate) previews: Part<Vec<previews::Preview>>,
    pub(crate) chats: Part<Vec<Part<chat::Session>>>,
    pub(crate) discord_seen: Part<Vec<String>>,
    /// Its runs are parts too; archiving one (`storage::archive`) is a
    /// mutation like any other.
    pub(crate) runtime: Part<runtime::Runtime>,
    pub(crate) collective: Part<collective::Collective>,
    pub(crate) bots: Part<bots::Bots>,
    pub(crate) watches: Part<Vec<watches::Watch>>,
    #[serde(skip_serializing_if = "is_empty")]
    pub(crate) scores: Part<Vec<scores::Probe>>,
    pub(crate) observations: Part<observe::Observations>,
    pub(crate) agent_messages: Part<Vec<application::messages::Sent>>,
    pub(crate) documents: Part<Vec<Part<knowledge::Document>>>,
    #[serde(skip_serializing_if = "is_empty")]
    pub(crate) note_folders: Part<Vec<String>>,
    pub(crate) lens_library: Part<control_context::Library>,
    pub(crate) personas: Part<control_context::persona::Library>,
    pub(crate) packages: Part<Vec<packages::Manifest>>,
    /// Requests the node's policy approved, newest last and bounded.
    #[serde(skip_serializing_if = "is_empty")]
    pub(crate) auto_decisions: Part<Vec<auto_approval::Record>>,
    /// Verified in-process policy bundle and named reusable hook lambdas.
    #[serde(default, skip_serializing_if = "no_hooks")]
    pub(crate) hooks: Part<crate::hooks::Registry>,
    /// Agent-proposed declarative factory blueprints waiting for operator approval.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub(crate) factory_proposals: Part<Vec<crate::factory::Proposal>>,
    /// Durable typed port-graph workflow programs (`crates/program`).
    #[serde(default, skip_serializing_if = "no_programs")]
    pub(crate) programs: Part<crate::programs::Programs>,
}

/// Legacy `saved` flag (historical `bool`) or unix timestamp (`u64`) read
/// during one-way migration of pre-`documents` checkpoints.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum LegacySaved {
    Bool(bool),
    Timestamp(u64),
}

/// Read-only deserialization shape for `State`: accepts legacy top-level
/// `"note"` and `"saved"` keys so pre-`documents` checkpoints migrate into the
/// `"scratchpad"` document on load without ever serializing those fields back.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct StateWire {
    ports: Part<Vec<ports::Port>>,
    web_grants: Part<Vec<web_access::Grant>>,
    grants: Part<crate::grants::Records>,
    services: Part<Vec<services::Service>>,
    github_publications: Part<Vec<github::Publication>>,
    previews: Part<Vec<previews::Preview>>,
    chats: Part<Vec<Part<chat::Session>>>,
    discord_seen: Part<Vec<String>>,
    runtime: Part<runtime::Runtime>,
    collective: Part<collective::Collective>,
    bots: Part<bots::Bots>,
    watches: Part<Vec<watches::Watch>>,
    scores: Part<Vec<scores::Probe>>,
    observations: Part<observe::Observations>,
    agent_messages: Part<Vec<application::messages::Sent>>,
    documents: Part<Vec<Part<knowledge::Document>>>,
    note_folders: Part<Vec<String>>,
    lens_library: Part<control_context::Library>,
    personas: Part<control_context::persona::Library>,
    packages: Part<Vec<packages::Manifest>>,
    auto_decisions: Part<Vec<auto_approval::Record>>,
    hooks: Part<crate::hooks::Registry>,
    factory_proposals: Part<Vec<crate::factory::Proposal>>,
    programs: Part<crate::programs::Programs>,
    note: Option<String>,
    saved: Option<LegacySaved>,
}

impl From<StateWire> for State {
    fn from(wire: StateWire) -> Self {
        let mut documents = wire.documents;
        if let Some(note) = wire.note
            && !note.is_empty()
            && !documents.iter().any(|doc| doc.id == "scratchpad")
        {
            let (revision, saved_at) = match wire.saved {
                Some(LegacySaved::Bool(saved)) => (u64::from(saved), None),
                Some(LegacySaved::Timestamp(ts)) => (u64::from(ts > 0), (ts > 0).then_some(ts)),
                None => (0, None),
            };
            let mut scratchpad = knowledge::Document::scratchpad(note);
            scratchpad.revision = revision;
            scratchpad.saved_at = saved_at;
            documents.insert(0, scratchpad.into());
        }
        Self {
            ports: wire.ports,
            web_grants: wire.web_grants,
            grants: wire.grants,
            services: wire.services,
            github_publications: wire.github_publications,
            previews: wire.previews,
            chats: wire.chats,
            discord_seen: wire.discord_seen,
            runtime: wire.runtime,
            collective: wire.collective,
            bots: wire.bots,
            watches: wire.watches,
            scores: wire.scores,
            observations: wire.observations,
            agent_messages: wire.agent_messages,
            documents,
            note_folders: wire.note_folders,
            lens_library: wire.lens_library,
            personas: wire.personas,
            packages: wire.packages,
            auto_decisions: wire.auto_decisions,
            hooks: wire.hooks,
            factory_proposals: wire.factory_proposals,
            programs: wire.programs,
        }
    }
}
fn is_empty<T>(items: &Part<Vec<T>>) -> bool {
    items.is_empty()
}
fn no_grants(grants: &Part<crate::grants::Records>) -> bool {
    grants.is_empty()
}
fn no_hooks(hooks: &Part<crate::hooks::Registry>) -> bool {
    hooks.is_empty()
}
fn no_programs(programs: &Part<crate::programs::Programs>) -> bool {
    programs.is_empty()
}
impl State {
    pub(crate) fn initial() -> Self {
        Self {
            documents: vec![knowledge::Document::scratchpad(include_str!("../DESIGN.md")).into()].into(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests;
