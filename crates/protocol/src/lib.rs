//! Shared client-server protocol types: operator request projections and
//! decision parsers, chat navigation helpers, and channel settings.
//!
//! Leaf crate: depends on no client transport (`control-client`) and never on
//! the server (`control`), so both server modules and frontends share one
//! source of truth without inverted dependencies.
pub mod channel;
pub mod chats;
pub mod lan;
pub mod operator;

pub use operator::PortDecision;
