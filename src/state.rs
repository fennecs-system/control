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
#[serde(default)]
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
