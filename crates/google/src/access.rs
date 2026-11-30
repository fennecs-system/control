//! The operator's allowlist and the one check every operation passes.
use crate::{FileId, Op};
use std::fmt;

/// What the operator allowed for one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Read,
    ReadWrite,
}
impl Mode {
    pub fn permits(self, needed: Self) -> bool {
        match (self, needed) {
            (Self::ReadWrite, _) | (Self::Read, Self::Read) => true,
            (Self::Read, Self::ReadWrite) => false,
        }
    }
}

/// One allowlisted file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    pub file: FileId,
    pub mode: Mode,
}

/// The files one chat may use; nothing else is reachable through Control.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy(pub Vec<Allowed>);

/// Why an operation is refused. Nothing is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotAllowed(FileId),
    ReadOnly(FileId),
}
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAllowed(file) => write!(
                f,
                "Google refused: {file} is not allowed for this chat. Ask the operator to allow it."
            ),
            Self::ReadOnly(file) => write!(
                f,
                "Google refused: {file} is allowed read-only. Ask the operator for read-write access."
            ),
        }
    }
}
impl std::error::Error for Refusal {}

/// An operation the policy allows. Only [`authorize`] makes one, and the
/// executor takes nothing else, so an unchecked operation cannot be sent.
///
/// ```compile_fail
/// let doc = control_google::DocumentId::try_from("1AbCdEfGhIjKlMnOp").unwrap();
/// let _ = control_google::Authorized(control_google::Op::ReadDoc(doc));
/// ```
#[derive(Debug, PartialEq)]
pub struct Authorized(Op);
impl Authorized {
    pub fn op(&self) -> &Op {
        &self.0
    }
}

/// `op` if the policy allows its file in a mode that covers it.
pub fn authorize(policy: &Policy, op: Op) -> Result<Authorized, Refusal> {
    let file = op.file();
    match policy.0.iter().find(|allowed| allowed.file == file) {
        None => Err(Refusal::NotAllowed(file)),
        Some(allowed) if !allowed.mode.permits(op.needs()) => Err(Refusal::ReadOnly(file)),
        Some(_) => Ok(Authorized(op)),
    }
}
