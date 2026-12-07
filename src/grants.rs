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
    /// A pinned local model preset to download, launch, and register on loopback.
    LocalModel(crate::inference::DeploySpec),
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
            Self::LocalModel(_) => "Local model",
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
            Self::LocalModel(spec) => {
                let label = crate::inference::find(&spec.preset)
                    .map(|p| p.name.as_str())
                    .unwrap_or(spec.preset.as_str());
                if spec.alias == spec.preset {
                    format!("{label} (port {})", spec.port)
                } else {
                    format!("{label} as {} (port {})", spec.alias, spec.port)
                }
            }
        }
    }
    fn detail(&self) -> String {
        match self {
            Self::Google { mode: Mode::Read, .. } => "read".into(),
            Self::Google {
                mode: Mode::ReadWrite, ..
            } => "read-write".into(),
            Self::LocalModel(spec) => {
                let size = crate::inference::find(&spec.preset)
                    .map(|p| format!("{:.1} GB · ctx {}", p.size_gb(), p.context_tokens))
                    .unwrap_or_else(|| "local preset".into());
                if spec.set_default {
                    format!("{size} · set default")
                } else {
                    size
                }
            }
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
            // Local model deployments are one-shot host actions: a prior approval
            // must not silently short-circuit a retry if the launcher failed.
            (Self::LocalModel(_), _) | (_, Self::LocalModel(_)) => false,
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

/// A follow-up host effect triggered once an operator grant decision is durable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Approved {
    None,
    LocalModel {
        chat: String,
        spec: crate::inference::DeploySpec,
    },
}

/// `/grant allow ID` or `/grant deny ID`, typed (or pressed) by the operator
/// in a chat whose team holds the request.
pub(crate) fn command(
    grants: &mut Records,
    in_scope: impl Fn(&str) -> bool,
    option: &str,
    now: u64,
) -> Result<(&'static str, Approved), &'static str> {
    let (decision, id) = match option.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["allow", id] => (Decision::Allow, *id),
        ["deny", id] => (Decision::Deny, *id),
        _ => return Err("Use /grant allow ID or /grant deny ID."),
    };
    let request = grants
        .decide(
            ByOperator::person(),
            |chat: &Chat| in_scope(&chat.0),
            &RequestId(id.to_owned()),
            decision,
            UnixSeconds(now),
        )
        .map_err(|_| "No pending grant request with that ID in this conversation.")?;
    let approved = match (decision, &request.subject) {
        (Decision::Allow, Access::LocalModel(spec)) => Approved::LocalModel {
            chat: request.chat.0.clone(),
            spec: spec.clone(),
        },
        _ => Approved::None,
    };
    let reply = match (decision, &approved) {
        (Decision::Allow, Approved::LocalModel { .. }) => "Granted. Deploying local model in the background.",
        (Decision::Allow, Approved::None) => "Granted.",
        (Decision::Deny, _) => "Grant request denied.",
    };
    Ok((reply, approved))
}

#[cfg(test)]
mod tests;
