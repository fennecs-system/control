//! `GET /dm/{id}/previews/list`: the DM page's Preview drawer reads the
//! chat's container previews as `control_context::preview_view` data, copied
//! from the published state snapshot. It starts, stops and proxies nothing;
//! the existing preview proxy serves each preview at its own origin.
use crate::Read;
use crate::artifacts::pane::{json, refused};
use control_context::preview_view::Listing;

/// A Preview drawer read, its chat id checked before locking.
pub(crate) struct Request {
    chat: String,
}
impl Request {
    pub(crate) fn of(method: &str, path: &str) -> Option<Self> {
        let chat = path
            .strip_prefix("/dm/")
            .filter(|_| method == "GET")?
            .strip_suffix("/previews/list")?;
        crate::chat::valid_id(chat).then(|| Self { chat: chat.to_owned() })
    }
}

/// The chat's previews, for its actor to see.
pub(crate) type Located = Result<crate::identity::Unchecked<Listing>, &'static str>;

pub(crate) const PANE: Read<Request, Located, Vec<u8>> = Read {
    view: |state, Request { chat }| {
        let owner = state.chats.iter().find(|c| c.id == chat).ok_or("Chat not found")?;
        Ok(crate::identity::Unchecked::new(
            owner.actor.clone(),
            Listing {
                endpoints: super::endpoints(&state.previews, &chat),
                documents: owner.document_previews.clone(),
            },
        ))
    },
    render: |located| {
        located
            .and_then(|endpoints| endpoints.check(crate::identity::authorize))
            .and_then(|listing| json(&listing))
            .unwrap_or_else(refused)
    },
};

#[cfg(test)]
mod tests;
