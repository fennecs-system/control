//! What agents may be granted, and the operator's decisions on it. The
//! records and their rules live in `control-grants`; this names the
//! subjects the core interprets and adapts the requests to the views every
//! client reads (`pending_grants`) and the `/grant allow|deny ID` command.
use control_google::{FileId, Mode};
use control_grants::{ByOperator, Chat, Decision, Grants, RequestId, Subject, UnixSeconds};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Something an agent asks the operator for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Access {
    /// One Google document or spreadsheet, read or read-write.
    Google { file: FileId, mode: Mode },
}
impl Subject for Access {
    fn kind(&self) -> &'static str {
        match self {
            Self::Google {
                file: FileId::Document(_),
                ..
            } => "Google Doc",
            Self::Google {
                file: FileId::Spreadsheet(_),
                ..
            } => "Google Sheet",
        }
    }
    fn subject(&self) -> String {
        match self {
            Self::Google {
                file: FileId::Document(id),
                ..
            } => id.as_str().to_owned(),
            Self::Google {
                file: FileId::Spreadsheet(id),
                ..
            } => id.as_str().to_owned(),
        }
    }
    fn detail(&self) -> String {
        match self {
            Self::Google { mode: Mode::Read, .. } => "read".into(),
            Self::Google {
                mode: Mode::ReadWrite, ..
            } => "read-write".into(),
        }
    }
    fn covered_by(&self, granted: &Self) -> bool {
        match (self, granted) {
            (
                Self::Google { file, mode },
                Self::Google {
                    file: has,
                    mode: allowed,
                },
            ) => file == has && allowed.permits(*mode),
        }
    }
}

pub(crate) type Records = Grants<Access>;

/// The pending requests of the chats `in_scope`, as every client reads them.
pub(crate) fn pending_json(grants: &Records, in_scope: impl Fn(&str) -> bool) -> Vec<Value> {
    grants
        .waiting()
        .filter(|request| in_scope(&request.chat.0))
        .map(|request| {
            json!({
                "request_id": request.id.0,
                "chat_id": request.chat.0,
                "kind": request.subject.kind(),
                "subject": request.subject.subject(),
                "detail": request.subject.detail(),
                "asked": request.asked.0,
            })
        })
        .collect()
}

/// `/grant allow ID` or `/grant deny ID`, typed (or pressed) by the operator
/// in a chat whose team holds the request.
pub(crate) fn command(
    grants: &mut Records,
    in_scope: impl Fn(&str) -> bool,
    option: &str,
    now: u64,
) -> Result<&'static str, &'static str> {
    let (decision, id) = match option.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["allow", id] => (Decision::Allow, *id),
        ["deny", id] => (Decision::Deny, *id),
        _ => return Err("Use /grant allow ID or /grant deny ID."),
    };
    grants
        .decide(
            ByOperator::person(),
            |chat: &Chat| in_scope(&chat.0),
            &RequestId(id.to_owned()),
            decision,
            UnixSeconds(now),
        )
        .map_err(|_| "No pending grant request with that ID in this conversation.")?;
    Ok(match decision {
        Decision::Allow => "Granted.",
        Decision::Deny => "Grant request denied.",
    })
}

#[cfg(test)]
mod tests;
