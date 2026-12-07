//! Operator decisions executed through [`Hive`]; pure request views and
//! command parsing live in `control_protocol::operator`.
use super::Hive;
use serde_json::json;
use std::io;

pub use control_protocol::operator::{
    COMMANDS, Command, FOLDER_USAGE, Kind, Pending, PortDecision, age, knowledge, named, pending, port, reply,
};

/// Carry out `command` in `chat` through the operator interface.
pub fn execute(hive: &mut Hive, chat: &str, command: &Command) -> io::Result<()> {
    match command {
        Command::Send(message) => hive
            .tool("control.chat.send", json!({"id":chat,"message":message}))
            .map(drop),
        Command::Port { id, decision, loopback } => hive.decide_port(chat, id, *decision, *loopback),
        Command::Knowledge { id, accept } => hive.review_knowledge(id, *accept),
    }
}
