//! What agents may be granted, and the operator's decisions on it. The
//! records and their rules live in `control-grants`; this names the
//! subjects the core interprets, validates pending/approve/deny/withdraw
//! transitions through the unified `control_core::gate::Gate` state machine,
//! and adapts the requests to the views every client reads (`pending_grants`)
//! and the `/grant allow|deny ID` command.
use control_core::gate::{
    DecisionKind, Gate, GateActor, GateError, GateRegistry, GateResource, GateStatus, INITIAL_REVISION, Lineage,
};
use control_google::{FileId, Mode};
use control_grants::{ByOperator, Chat, Decision, Grants, Request, RequestId, Status, Subject, UnixSeconds};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

/// Maximum length of an operator-facing vault unlock reason.
pub(crate) const VAULT_REASON_MAX_CHARS: usize = 160;

/// Vault access tier that an agent may ask the operator to unlock.
/// `Everyday` is intentionally absent: everyday secrets are already open while
/// Control runs and never require an unlock prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VaultTier {
    Standard,
    Guarded,
}

impl VaultTier {
    pub(crate) fn parse(raw: &str) -> Result<Self, &'static str> {
        match raw.trim() {
            "standard" => Ok(Self::Standard),
            "guarded" => Ok(Self::Guarded),
            "everyday" => Err("Everyday secrets do not require a vault unlock; use 'standard' or 'guarded'."),
            _ => Err("Vault unlock tier must be 'standard' or 'guarded'."),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Guarded => "guarded",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Guarded => "Guarded",
        }
    }
}

/// Validates an optional vault secret name via [`control_secrets::SecretName`].
pub(crate) fn validate_vault_secret(raw: &str) -> Result<String, String> {
    control_secrets::SecretName::try_from(raw)
        .map(|name| name.as_str().to_owned())
        .map_err(|error| error.to_string())
}

/// Normalizes a vault unlock reason into a single control-character-free line
/// bounded to `1..=VAULT_REASON_MAX_CHARS` characters.
pub(crate) fn sanitize_vault_reason(raw: &str) -> Result<String, &'static str> {
    let cleaned = normalize_single_line(raw);
    if cleaned.is_empty() {
        return Err("Vault unlock reason must be a non-empty string (1..=160 characters).");
    }
    if cleaned.chars().count() > VAULT_REASON_MAX_CHARS {
        return Err("Vault unlock reason must be at most 160 characters.");
    }
    Ok(cleaned)
}

fn normalize_single_line(raw: &str) -> String {
    let sanitized: String = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    sanitized.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bounded_detail(raw: &str) -> String {
    normalize_single_line(raw)
        .chars()
        .take(VAULT_REASON_MAX_CHARS)
        .collect()
}

fn deserialize_optional_vault_secret<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    raw.map(|name| validate_vault_secret(&name).map_err(serde::de::Error::custom))
        .transpose()
}

fn deserialize_vault_reason<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    sanitize_vault_reason(&raw).map_err(serde::de::Error::custom)
}

/// Something an agent asks the operator for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Access {
    /// One Google document or spreadsheet, read or read-write.
    Google { file: FileId, mode: Mode },
    /// A pinned local model preset to download, launch, and register on loopback.
    LocalModel(crate::inference::DeploySpec),
    /// A one-shot request asking the operator to unlock the node's vault for
    /// brokered tools. Holds only tier, optional validated secret name, and a
    /// bounded reason — never secret bytes.
    VaultUnlock {
        tier: VaultTier,
        #[serde(default, deserialize_with = "deserialize_optional_vault_secret")]
        secret: Option<String>,
        #[serde(deserialize_with = "deserialize_vault_reason")]
        reason: String,
    },
    /// One public HTTP(S) origin approved for read-only web fetch.
    WebOrigin { origin: crate::web_access::Origin },
    /// Explicit non-privileged host GPU device grant for container services
    /// (canonical IDs such as `nvidia:0` or `drm:renderD128`).
    Gpu { devices: Vec<String> },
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
            Self::VaultUnlock {
                tier: VaultTier::Standard,
                ..
            } => "Vault unlock (standard)",
            Self::VaultUnlock {
                tier: VaultTier::Guarded,
                ..
            } => "Vault unlock (guarded)",
            Self::WebOrigin { .. } => "Web origin",
            Self::Gpu { .. } => "GPU device",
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
            Self::VaultUnlock { secret: Some(name), .. } => name.clone(),
            Self::VaultUnlock { tier, secret: None, .. } => format!("{} tier", tier.label()),
            Self::WebOrigin { origin } => origin.as_str().to_owned(),
            Self::Gpu { devices } => devices.join(", "),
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
            Self::VaultUnlock { reason, .. } => bounded_detail(reason),
            Self::WebOrigin { .. } => "read-only web fetch".into(),
            Self::Gpu { .. } => "non-privileged container GPU grant".into(),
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
            (Self::WebOrigin { origin: a }, Self::WebOrigin { origin: b }) => a == b,
            (Self::Gpu { devices: want }, Self::Gpu { devices: granted }) => {
                !want.is_empty() && want.iter().all(|device| granted.contains(device))
            }
            // Local model deployments and vault unlock prompts are explicit
            // one-shot host actions: a prior approval never silently covers a
            // future request.
            _ => false,
        }
    }
}

impl Access {
    /// Projects this grant subject onto a typed [`GateResource`].
    pub(crate) fn gate_resource(&self) -> GateResource {
        match self {
            Self::Google {
                file: FileId::Document(id),
                mode,
            } => GateResource::Grant {
                capability: format!("google_doc:{}", mode_slug(*mode)),
                target: id.as_str().to_owned(),
            },
            Self::Google {
                file: FileId::Spreadsheet(id),
                mode,
            } => GateResource::Grant {
                capability: format!("google_sheet:{}", mode_slug(*mode)),
                target: id.as_str().to_owned(),
            },
            Self::LocalModel(spec) => GateResource::Grant {
                capability: "local_model:deploy".to_owned(),
                target: format!("{}:{}:{}", spec.preset, spec.alias, spec.port),
            },
            Self::VaultUnlock { tier, secret, .. } => GateResource::VaultUnlock {
                tier: tier.as_str().to_owned(),
                secret: secret.clone(),
            },
            Self::WebOrigin { origin } => GateResource::Grant {
                capability: "web_origin:read".to_owned(),
                target: origin.as_str().to_owned(),
            },
            Self::Gpu { devices } => GateResource::Grant {
                capability: "service:gpu".to_owned(),
                target: devices.join(","),
            },
        }
    }
}

fn mode_slug(mode: Mode) -> &'static str {
    match mode {
        Mode::Read => "read",
        Mode::ReadWrite => "read_write",
    }
}

pub(crate) type Records = Grants<Access>;

/// Projects a persisted grant request onto the unified [`Gate`] state machine.
pub(crate) fn to_gate(request: &Request<Access>, root_chat_id: impl Into<String>) -> Gate {
    let mut gate = Gate::open(
        request.id.0.as_str(),
        request.subject.gate_resource(),
        Lineage::new(root_chat_id, request.chat.0.as_str(), None),
        format!(
            "{} · {} · {}",
            request.subject.kind(),
            request.subject.subject(),
            request.subject.detail()
        ),
        request.asked.0,
        None,
    );
    gate.status = match request.status {
        Status::Pending => GateStatus::Pending,
        Status::Approved => GateStatus::Approved,
        Status::Denied => GateStatus::Denied,
    };
    gate
}

/// Builds a deterministic [`GateRegistry`] of pending grant requests for chats `in_scope`.
pub(crate) fn pending_gates(grants: &Records, in_scope: impl Fn(&str) -> bool) -> GateRegistry {
    let mut registry = GateRegistry::new();
    for request in grants.waiting().filter(|request| in_scope(&request.chat.0)) {
        registry.insert(to_gate(request, request.chat.0.as_str()));
    }
    registry
}

/// Validates a pending grant decision (`Approve`, `Deny`, or `Withdraw`) and
/// actor authority through the unified [`Gate`] state machine.
pub(crate) fn validate_decision(
    grants: &Records,
    in_scope: impl Fn(&str) -> bool,
    id: &str,
    actor: GateActor,
    decision: DecisionKind,
    now: u64,
) -> Result<Gate, GateError> {
    let request = grants
        .waiting()
        .find(|request| request.id.0 == id && in_scope(&request.chat.0))
        .ok_or(GateError::NotFound)?;
    let mut gate = to_gate(request, request.chat.0.as_str());
    gate.decide(INITIAL_REVISION, actor, decision, now, None)?;
    Ok(gate)
}

/// The pending requests of the chats `in_scope`, as every client reads them.
pub(crate) fn pending_json(grants: &Records, in_scope: impl Fn(&str) -> bool) -> Vec<Value> {
    let registry = pending_gates(grants, &in_scope);
    registry
        .pending_for_operator()
        .into_iter()
        .filter_map(|gate| {
            let request = grants.waiting().find(|request| request.id.0 == gate.id.as_str())?;
            Some(json!({
                "request_id": gate.id.as_str(),
                "chat_id": gate.lineage.requester_chat_id,
                "kind": request.subject.kind(),
                "subject": request.subject.subject(),
                "detail": request.subject.detail(),
                "asked": gate.created_at_unix,
            }))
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
    VaultUnlock {
        chat: String,
        secret: Option<String>,
    },
    WebOrigin {
        chat: String,
        origin: crate::web_access::Origin,
    },
    Gpu {
        chat: String,
        devices: Vec<String>,
    },
}

/// `/grant allow ID` or `/grant deny ID`, typed (or pressed) by the operator
/// in a chat whose team holds the request.
/// Typed operator grant decision shared by `/grant allow|deny ID` and
/// `control.gate.decide` (`kind=grant`).
pub(crate) fn decide(
    grants: &mut Records,
    in_scope: impl Fn(&str) -> bool,
    id: &str,
    allow: bool,
    now: u64,
) -> Result<(&'static str, Approved), &'static str> {
    let gate_decision = if allow {
        DecisionKind::Approve
    } else {
        DecisionKind::Deny
    };
    let gate = validate_decision(grants, &in_scope, id, GateActor::Operator, gate_decision, now)
        .map_err(|_| "No pending grant request with that ID in this conversation.")?;
    let decision = match gate.status {
        GateStatus::Approved => Decision::Allow,
        GateStatus::Denied => Decision::Deny,
        _ => return Err("No pending grant request with that ID in this conversation."),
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
        (
            Decision::Allow,
            Access::VaultUnlock {
                tier: VaultTier::Standard,
                secret,
                ..
            },
        ) => Approved::VaultUnlock {
            chat: request.chat.0.clone(),
            secret: secret.clone(),
        },
        (Decision::Allow, Access::WebOrigin { origin }) => Approved::WebOrigin {
            chat: request.chat.0.clone(),
            origin: origin.clone(),
        },
        (Decision::Allow, Access::Gpu { devices }) => Approved::Gpu {
            chat: request.chat.0.clone(),
            devices: devices.clone(),
        },
        _ => Approved::None,
    };
    let reply = match (decision, &request.subject, &approved) {
        (Decision::Allow, _, Approved::LocalModel { .. }) => "Granted. Deploying local model in the background.",
        (Decision::Allow, _, Approved::VaultUnlock { .. }) => "Granted. Unlocking Standard vault tier...",
        (Decision::Allow, _, Approved::WebOrigin { .. }) => "Granted. Origin approved for read-only web fetch.",
        (Decision::Allow, _, Approved::Gpu { .. }) => "Granted. GPU device access approved for this chat.",
        (
            Decision::Allow,
            Access::VaultUnlock {
                tier: VaultTier::Guarded,
                ..
            },
            Approved::None,
        ) => {
            "Guarded approval acknowledged for one-shot brokered action; hardware Touch ID is still required at execution time."
        }
        (Decision::Allow, _, Approved::None) => "Granted.",
        (Decision::Deny, _, _) => "Grant request denied.",
    };
    Ok((reply, approved))
}

#[cfg(test)]
mod tests;
