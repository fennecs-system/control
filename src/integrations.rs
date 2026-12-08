//! The server's integrations with the outside world: in-memory state each
//! one keeps for the life of the process. Never persisted and never under
//! the state lock. The server owns one value; the edge that dispatches a
//! call hands the integration it needs to the code that uses it.
use crate::node_secrets::NodeSecrets;
use crate::toolbox::search::Searcher;

pub(crate) struct Integrations {
    search: Searcher,
    google: crate::google_connect::Connection,
    secrets: NodeSecrets,
    provider_sign_ins: crate::provider_sign_in::SignIns,
}
impl Integrations {
    pub(crate) fn new() -> Self {
        Self::from_secrets(NodeSecrets::node())
    }
    #[cfg(test)]
    pub(crate) fn with_secrets(secrets: NodeSecrets) -> Self {
        Self::from_secrets(secrets)
    }
    fn from_secrets(secrets: NodeSecrets) -> Self {
        Self {
            search: Searcher::default(),
            google: crate::google_connect::Connection::detected(&secrets),
            secrets,
            provider_sign_ins: Default::default(),
        }
    }
    /// Web search's limits and answer cache.
    pub(crate) fn search(&self) -> &Searcher {
        &self.search
    }
    /// Google sign-ins the operator has open.
    pub(crate) fn google(&self) -> &crate::google_connect::Connection {
        &self.google
    }
    /// The node's secrets vault as this process holds it.
    pub(crate) fn secrets(&self) -> &NodeSecrets {
        &self.secrets
    }
    pub(crate) fn provider_sign_ins(&self) -> &crate::provider_sign_in::SignIns {
        &self.provider_sign_ins
    }
    /// What is connected, for the tools a turn lists.
    pub(crate) fn connected(&self) -> control_context::Connected {
        control_context::Connected {
            google: self.google.connected(),
            vault: self.secrets.store().is_some(),
            channels: control_protocol::channel::has_outbound_bindings(),
        }
    }
}
