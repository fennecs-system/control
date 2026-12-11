//! Operator-gated vault unlock requests for agents and MCP callers.
//!
//! Agents never receive secret bytes or vault management tools. When a brokered
//! integration (such as GitHub or Google) needs the node's vault unlocked, an
//! agent may stage an [`Access::VaultUnlock`] grant on its chat. The existing
//! `pending_grants` pipeline surfaces it to Web, TUI, and Discord, and operator
//! approval triggers the Standard vault unlock off the state lock via
//! [`Effects::unlock_vault`]. Guarded requests never open a reusable session.
use crate::grants::{Access, VAULT_REASON_MAX_CHARS, VaultTier, sanitize_vault_reason, validate_vault_secret};
use crate::node_secrets::{NodeSecrets, Standing};
use crate::store::Store;
use crate::tool_registry::{Answer, AttemptCall, AttemptTools};
use control_grants::{Asked, Chat, RequestId, UnixSeconds};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

pub(crate) const OPERATOR_TOOL: &str = "control_vault_request_unlock";
pub(crate) const WORKER_TOOL: &str = "control_vault_request_unlock";

/// Pluggable host vault unlocker so production runs Touch ID / Secure Enclave
/// off the state lock while tests inject deterministic outcomes without hardware.
pub(crate) trait Unlocker: Send + Sync {
    fn unlock(&self, secrets: &NodeSecrets) -> Result<(), control_secrets::Error>;
}

pub(crate) struct HostUnlocker;

impl Unlocker for HostUnlocker {
    fn unlock(&self, secrets: &NodeSecrets) -> Result<(), control_secrets::Error> {
        crate::secrets_cli::with_factor(|factor| {
            secrets.unlock(factor, || control_secrets::UnixSeconds(crate::config::unix_seconds()))
        })
    }
}

/// Runs an approved Standard vault unlock completely off the state lock, then
/// appends a durable Control notice to the originating chat and wakes live UIs.
pub(crate) fn unlock_and_report(store: &Store, unlocker: &dyn Unlocker, chat_id: &str, _secret: Option<&str>) {
    let outcome = match unlocker.unlock(store.integrations().secrets()) {
        Ok(()) => "Standard vault tier unlocked.".to_owned(),
        Err(error) => format!("Standard vault unlock failed: {error}. Unlock directly at /secrets."),
    };
    let staged = store.staged(|state, stage| {
        let Some(index) = state.chats.iter().position(|chat| chat.id == chat_id) else {
            return;
        };
        state.chats[index]
            .messages
            .push(crate::chat::Message::notice(outcome.clone(), None));
        state.chats[index].revision = state.chats[index].revision.saturating_add(1);
        if stage.save(state).is_err() {
            state.chats[index].messages.pop();
            state.chats[index].revision = state.chats[index].revision.saturating_sub(1);
        }
    });
    if let Ok(staged) = staged {
        let _ = staged.wait();
    }
    crate::live_updates::notify();
}

/// Operator MCP tool schema (`control.vault.request_unlock`).
pub(crate) fn operator_definition() -> Value {
    json!({
        "name": OPERATOR_TOOL,
        "description": concat!(
            "Request the operator to unlock the node's secrets vault (Standard session or Guarded per-use ",
            "acknowledgement) for a brokered integration without ever exposing secret bytes. Returns ",
            "already_unlocked immediately when Standard is already open; otherwise notifies the operator ",
            "in Web, TUI, and Discord."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "tier": {
                    "type": "string",
                    "enum": ["standard", "guarded"],
                    "default": "standard",
                    "description": "Vault tier to request ('standard' or 'guarded'; 'everyday' needs no unlock)."
                },
                "secret": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 64,
                    "description": "Optional validated secret name identifying why unlock is needed (never exposes secret values)."
                },
                "reason": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": VAULT_REASON_MAX_CHARS,
                    "description": "Short single-line reason explaining why the brokered action needs the vault unlocked."
                },
                "chat_id": {
                    "type": "string",
                    "description": "Optional Control chat ID to raise the request in (default: the Decisions DM)."
                }
            },
            "required": ["reason"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

/// Worker MCP tool schema (`control_vault_request_unlock`). Workers cannot pick
/// another chat: the host always binds the request to the calling attempt's chat.
fn worker_definition() -> Value {
    json!({
        "name": WORKER_TOOL,
        "description": concat!(
            "Ask the operator to unlock the node's secrets vault (Standard session or Guarded one-shot ",
            "acknowledgement) so a brokered integration such as GitHub or Google can proceed. Never reads ",
            "or returns secret values. Surfaces in Web, TUI, and Discord and returns immediately."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "tier": {
                    "type": "string",
                    "enum": ["standard", "guarded"],
                    "default": "standard",
                    "description": "Vault tier to request ('standard' or 'guarded'; 'everyday' needs no unlock)."
                },
                "secret": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 64,
                    "description": "Optional validated secret name identifying why unlock is needed."
                },
                "reason": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": VAULT_REASON_MAX_CHARS,
                    "description": "Short single-line reason explaining why the brokered action needs the vault unlocked."
                }
            },
            "required": ["reason"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

/// Operator MCP entry point (`control.vault.request_unlock`).
pub(crate) fn request_operator(store: &Store, args: &Value) -> io::Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        tier: Option<String>,
        #[serde(default)]
        secret: Option<String>,
        reason: String,
        #[serde(default)]
        chat_id: Option<String>,
    }
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| {
        io::Error::other(
            "Expected reason (1..=160 chars), optional tier ('standard'|'guarded'), optional secret name, and optional chat_id; never a secret value.",
        )
    })?;
    let tier = VaultTier::parse(input.tier.as_deref().unwrap_or("standard")).map_err(io::Error::other)?;
    let secret = input
        .secret
        .as_deref()
        .map(validate_vault_secret)
        .transpose()
        .map_err(io::Error::other)?;
    let reason = sanitize_vault_reason(&input.reason).map_err(io::Error::other)?;
    request_unlock(
        store,
        input.chat_id.as_deref(),
        tier,
        secret,
        reason,
        crate::config::unix_seconds(),
    )
}

/// Worker MCP tool family (`control_vault_request_unlock`).
pub struct Tools;

const NAMES: &[&str] = &[WORKER_TOOL];

impl AttemptTools for Tools {
    fn names(&self) -> &'static [&'static str] {
        NAMES
    }

    fn definitions(&self) -> Vec<Value> {
        vec![worker_definition()]
    }

    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer {
        match name {
            WORKER_TOOL => worker_request(cx, args).into(),
            _ => Err(io::Error::other("Unknown vault tool.")).into(),
        }
    }
}

fn worker_request(cx: &AttemptCall<'_>, args: &Value) -> io::Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        tier: Option<String>,
        #[serde(default)]
        secret: Option<String>,
        reason: String,
    }
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| {
        io::Error::other(
            "Expected reason (1..=160 chars), optional tier ('standard'|'guarded'), and optional secret name; never a secret value.",
        )
    })?;
    let tier = VaultTier::parse(input.tier.as_deref().unwrap_or("standard")).map_err(io::Error::other)?;
    let secret = input
        .secret
        .as_deref()
        .map(validate_vault_secret)
        .transpose()
        .map_err(io::Error::other)?;
    let reason = sanitize_vault_reason(&input.reason).map_err(io::Error::other)?;
    let chat_id = cx
        .host
        .0
        .read(|state| state.runtime.runs.get(cx.attempt.run)?.chat_id.clone())
        .map_err(|_| io::Error::other("State unavailable"))?
        .ok_or_else(|| io::Error::other("Vault unlock requests must come from a chat."))?;
    request_unlock(cx.host.0, Some(&chat_id), tier, secret, reason, cx.now.0)
}

/// Shared staging logic for both operator MCP and worker MCP unlock requests.
pub(crate) fn request_unlock(
    store: &Store,
    explicit_chat: Option<&str>,
    tier: VaultTier,
    secret: Option<String>,
    reason: String,
    now: u64,
) -> io::Result<Value> {
    match store
        .integrations()
        .secrets()
        .standing(control_secrets::UnixSeconds(now))
    {
        Standing::Unavailable => {
            return Err(io::Error::other(
                "This Control node has no secrets vault initialized. Initialize one with `control secrets init` or at /secrets.",
            ));
        }
        Standing::Unlocked { seconds_left } if tier == VaultTier::Standard => {
            return Ok(json!({
                "status": "already_unlocked",
                "tier": tier.as_str(),
                "seconds_left": seconds_left,
                "message": "Standard vault tier is already unlocked.",
            }));
        }
        Standing::PerUse if tier == VaultTier::Standard => {
            return Ok(json!({
                "status": "already_unlocked",
                "tier": tier.as_str(),
                "message": "Standard vault tier is already available on this node without a hardware unlock.",
            }));
        }
        Standing::Locked | Standing::Unlocked { .. } | Standing::PerUse => {}
    }

    let staged = store
        .staged(|state, stage| {
            let chats_before = state.chats.len();
            let chat_id = match explicit_chat {
                Some(id) => {
                    if !state.chats.iter().any(|chat| chat.id == id) {
                        return Err(io::Error::other("Unknown Control chat."));
                    }
                    id.to_owned()
                }
                None => crate::design::open_desk(state).map_err(io::Error::other)?,
            };
            let chat = Chat(chat_id.clone());
            // Deduplicate against an already-pending unlock request for the same
            // `(tier, secret)` in this chat so a retrying agent cannot spam Discord.
            if let Some(existing) = state.grants.pending(&chat).find(|request| {
                matches!(
                    &request.subject,
                    Access::VaultUnlock {
                        tier: existing_tier,
                        secret: existing_secret,
                        ..
                    } if *existing_tier == tier && *existing_secret == secret
                )
            }) {
                let request_id = existing.id.0.clone();
                return Ok(requested_payload(tier, secret.as_deref(), &chat_id, &request_id, true));
            }
            let grants_before = state.grants.clone();
            let id = RequestId(format!("grant-{:x}", crate::ids::stamp()));
            let access = Access::VaultUnlock {
                tier,
                secret: secret.clone(),
                reason,
            };
            let asked = state
                .grants
                .ask(&chat, access, id, UnixSeconds(now))
                .map_err(|refusal| io::Error::other(refusal.to_string()))?;
            if let Asked::Requested(_) = &asked
                && stage.save(state).is_err()
            {
                state.grants = grants_before;
                state.chats.truncate(chats_before);
                return Err(io::Error::other("Could not save vault unlock request."));
            }
            match asked {
                Asked::Requested(id) => Ok(requested_payload(tier, secret.as_deref(), &chat_id, &id.0, false)),
                Asked::AlreadyPending(id) => Ok(requested_payload(tier, secret.as_deref(), &chat_id, &id.0, true)),
                Asked::Granted => Err(io::Error::other("Vault unlock requests cannot be pre-granted.")),
            }
        })
        .map_err(|_| io::Error::other("State unavailable"))?;
    let (result, saved) = staged.kept();
    saved.map_err(|_| io::Error::other("Could not persist vault unlock request."))?;
    result
}

fn requested_payload(
    tier: VaultTier,
    secret: Option<&str>,
    chat_id: &str,
    request_id: &str,
    already_pending: bool,
) -> Value {
    let mut payload = json!({
        "status": "requested",
        "requested": true,
        "already_pending": already_pending,
        "request_id": request_id,
        "chat_id": chat_id,
        "tier": tier.as_str(),
        "message": format!(
            "Requested {} vault unlock (request {}). The operator has been notified in Control (Web, TUI, and Discord). Carry on and retry once unlocked.",
            tier.label(),
            request_id
        ),
    });
    if let Some(secret) = secret {
        payload["secret"] = json!(secret);
    }
    payload
}

#[cfg(test)]
mod tests;
