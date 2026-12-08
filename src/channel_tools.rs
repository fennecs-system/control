//! Worker-scoped bound-channel listing (`control_channels_list`) and outbound
//! posting (`control_channel_post`).
//!
//! Authorization is strictly fail-closed:
//! - Only non-judge workers (`Member` and `Lead`, never read-only `Judge`s) may
//!   call these tools.
//! - Targets must be known adapters with an explicit binding in `channels.json`
//!   where `settings.allows_outbound(channel_id)` is true.
//! - Bindings pinned to `chat_id = Some(bound)` are reachable only by that chat
//!   or descendants whose `team_root` equals `bound`.
//! - Unlinked broadcast bindings (`chat_id = None`, e.g. `post_only` `#feed`)
//!   are reachable by any authorized non-judge worker on the node.
//! - Delivery queues through the shared `control_protocol::channel::enqueue_outbound`
//!   path and never touches credentials or holds the state lock during I/O.
use crate::State;
use crate::chat::Lineage;
use control_protocol::channel::{
    ADAPTERS, ChannelBinding, MAX_OUTBOUND_MESSAGE_CHARS, OutboundPost, Settings, all_settings, enqueue_outbound,
    known_adapter, settings, validate_outbound_message,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Worker tool schemas, offered only while at least one outbound channel
/// binding exists (`control_context::Integration::Channels`).
pub(crate) fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "control_channels_list",
            "description": concat!(
                "List explicitly bound outbound external channels this chat is authorized to post to ",
                "(adapter, channel_id, label, mode, chat_id). Never exposes credentials or unbound channels."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "adapter": {"type": "string", "minLength": 1, "maxLength": 64}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_channel_post",
            "description": concat!(
                "Queue an outbound message to an explicitly bound external channel this chat is authorized ",
                "to post to. Unbound channels and channels pinned to another chat fail closed. Adapter ",
                "defaults to \"discord\"."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "adapter": {"type": "string", "minLength": 1, "maxLength": 64, "default": "discord"},
                    "channel_id": {"type": "string", "minLength": 1, "maxLength": 64},
                    "message": {"type": "string", "minLength": 1, "maxLength": MAX_OUTBOUND_MESSAGE_CHARS}
                },
                "required": ["channel_id", "message"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}
        }),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListInput {
    #[serde(default)]
    adapter: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostInput {
    #[serde(default)]
    adapter: Option<String>,
    channel_id: String,
    message: String,
}

/// Pure scope predicate shared by both `control_channels_list` and
/// `control_channel_post` (and revalidated at adapter delivery time).
pub(crate) fn authorized_for_chat(binding: &ChannelBinding, worker_chat_id: &str, worker_team_root: &str) -> bool {
    binding.permits_chat(Some(worker_chat_id), Some(worker_team_root))
}

/// Owned plan built under the state lock for `control_channels_list`.
pub(crate) struct ListPlan {
    adapter: Option<String>,
    chat_id: String,
    team_root: String,
}

/// Owned plan built under the state lock for `control_channel_post`.
pub(crate) struct PostPlan {
    adapter: String,
    channel_id: String,
    message: String,
    chat_id: String,
    team_root: String,
    post_id: String,
    now: u64,
}

pub(crate) fn prepare_list(
    state: &State,
    chat_id: Option<&str>,
    judge: bool,
    arguments: &Value,
) -> Result<ListPlan, &'static str> {
    if judge {
        return Err("Read-only judges cannot list or post to external channels.");
    }
    let chat_id = chat_id.ok_or("A chat is required.")?;
    let input: ListInput = serde_json::from_value(if arguments.is_null() {
        json!({})
    } else {
        arguments.clone()
    })
    .map_err(|_| "Expected an optional adapter name; unknown fields are not accepted.")?;
    let adapter = match input.adapter {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || !known_adapter(trimmed) {
                return Err("Unknown messaging adapter.");
            }
            Some(trimmed.to_owned())
        }
    };
    let team_root = Lineage::of(&state.chats).team_root(chat_id).to_owned();
    Ok(ListPlan {
        adapter,
        chat_id: chat_id.to_owned(),
        team_root,
    })
}

pub(crate) fn execute_list(plan: ListPlan) -> Result<Value, &'static str> {
    execute_list_with(plan, all_settings)
}

pub(crate) fn execute_list_with(
    plan: ListPlan,
    load_all: impl FnOnce() -> BTreeMap<String, Settings>,
) -> Result<Value, &'static str> {
    let all = load_all();
    let mut channels = Vec::new();
    for (name, _) in ADAPTERS {
        if plan.adapter.as_deref().is_some_and(|want| want != *name) {
            continue;
        }
        let Some(settings) = all.get(*name) else {
            continue;
        };
        for binding in &settings.bindings {
            if !settings.allows_outbound(&binding.channel_id) {
                continue;
            }
            if !authorized_for_chat(binding, &plan.chat_id, &plan.team_root) {
                continue;
            }
            channels.push(json!({
                "adapter": *name,
                "channel_id": binding.channel_id,
                "label": binding.label,
                "mode": binding.mode.as_str(),
                "chat_id": binding.chat_id,
            }));
        }
    }
    Ok(json!({
        "count": channels.len(),
        "channels": channels,
    }))
}

/// Caller identity and clock context for `prepare_post`.
pub(crate) struct PostContext<'a> {
    pub run_id: &'a str,
    pub generation: Option<&'a str>,
    pub nonce: Option<&'a str>,
    pub chat_id: Option<&'a str>,
    pub judge: bool,
    pub now: u64,
}

pub(crate) fn prepare_post(state: &State, cx: PostContext<'_>, arguments: &Value) -> Result<PostPlan, &'static str> {
    if cx.judge {
        return Err("Read-only judges cannot post to external channels.");
    }
    let chat_id = cx.chat_id.ok_or("A chat is required.")?;
    let input: PostInput = serde_json::from_value(arguments.clone())
        .map_err(|_| "Expected channel_id, message, and optional adapter; unknown fields are not accepted.")?;
    let adapter = match input.adapter.as_deref() {
        None => "discord",
        Some(raw) => raw.trim(),
    };
    if !known_adapter(adapter) {
        return Err("Unknown messaging adapter.");
    }
    let channel_id = input.channel_id.trim();
    if !ChannelBinding::valid_channel_id(channel_id) {
        return Err("Use a non-empty channel ID of 1–64 ASCII letters, digits, '-' or '_'.");
    }
    let message = validate_outbound_message(&input.message)?;
    let team_root = Lineage::of(&state.chats).team_root(chat_id).to_owned();
    let post_id = match cx.nonce.filter(|s| !s.is_empty()) {
        Some(nonce) => format!(
            "post-{}",
            crate::bots::digest_id(&[cx.run_id, cx.generation.unwrap_or(""), nonce])
        ),
        None => format!("post-{}", crate::ids::stamp()),
    };
    Ok(PostPlan {
        adapter: adapter.to_owned(),
        channel_id: channel_id.to_owned(),
        message,
        chat_id: chat_id.to_owned(),
        team_root,
        post_id,
        now: cx.now,
    })
}

pub(crate) fn execute_post(plan: PostPlan) -> Result<Value, &'static str> {
    execute_post_with(plan, settings, enqueue_outbound)
}

pub(crate) fn execute_post_with(
    plan: PostPlan,
    load: impl FnOnce(&str) -> Settings,
    enqueue: impl FnOnce(&str, &OutboundPost) -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    if !known_adapter(&plan.adapter) {
        return Err("Unknown messaging adapter.");
    }
    let settings = load(&plan.adapter);
    if !settings.allows_outbound(&plan.channel_id) {
        return Err("Channel is not explicitly bound for outbound posting.");
    }
    let Some(binding) = settings.binding(&plan.channel_id) else {
        return Err("Channel is not explicitly bound for outbound posting.");
    };
    if !authorized_for_chat(binding, &plan.chat_id, &plan.team_root) {
        return Err("This chat is not authorized to post to that bound channel.");
    }
    let post = OutboundPost {
        id: plan.post_id.clone(),
        channel_id: plan.channel_id.clone(),
        message: plan.message,
        chat_id: Some(plan.chat_id),
        team_root: Some(plan.team_root),
        created_at: plan.now,
    };
    enqueue(&plan.adapter, &post)?;
    Ok(json!({
        "ok": true,
        "queued": true,
        "post_id": post.id,
        "adapter": plan.adapter,
        "channel_id": post.channel_id,
        "label": binding.label,
        "mode": binding.mode.as_str(),
    }))
}

#[cfg(test)]
mod tests;
