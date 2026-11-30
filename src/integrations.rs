//! The server's integrations with the outside world: in-memory state each
//! one keeps for the life of the process. Never persisted and never under
//! the state lock. The server owns one value; the edge that dispatches a
//! call hands the integration it needs to the code that uses it.
use crate::toolbox::search::Searcher;

pub(crate) struct Integrations {
    search: Searcher,
    google: crate::google_connect::Connection,
}
impl Integrations {
    pub(crate) fn new() -> Self {
        Self {
            search: Searcher::default(),
            google: crate::google_connect::Connection::detected(),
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
    /// What is connected, for the tools a turn lists.
    pub(crate) fn connected(&self) -> control_context::Connected {
        control_context::Connected {
            google: self.google.connected(),
        }
    }
}
