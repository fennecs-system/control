//! An owned room-list projection. Its caller can release state before encoding.
use super::{NAMES, Post, address};
use crate::{chat::Session, runtime::Run};
use control_journal::snapshot::Part;
use serde::Serialize;
use serde_json::{Value, json};

pub(crate) struct RoomList {
    attached: Option<String>,
    rooms: [RoomCount; NAMES.len()],
}

#[derive(Serialize)]
struct RoomCount {
    channel: &'static str,
    room: String,
    posts: usize,
    chats: usize,
}

impl RoomList {
    pub(crate) fn value(self) -> Value {
        json!({"attached": self.attached, "rooms": self.rooms})
    }
}

/// The dispatcher has already authenticated the run. Check that its room
/// authority still belongs to the actor it was admitted for.
pub(crate) fn worker_list(chats: &[Part<Session>], posts: &[Part<Post>], run: &Run) -> Result<RoomList, &'static str> {
    let chat = chats
        .iter()
        .find(|chat| Some(chat.id.as_str()) == run.chat_id.as_deref())
        .ok_or("Chat not found.")?;
    if chat.actor != run.actor {
        return Err("Room actor does not match this chat.");
    }
    list(chats, posts, &chat.id, address::default_room(chats, &chat.id))
}

pub(super) fn list(
    chats: &[Part<Session>],
    posts: &[Part<Post>],
    chat: &str,
    attached: Option<String>,
) -> Result<RoomList, &'static str> {
    let scope = address::worker_scope(chats, chat)?;
    let mut rooms = NAMES.map(|channel| RoomCount {
        channel,
        room: scope.listed(channel, true),
        posts: 0,
        chats: 0,
    });
    for post in posts {
        if let Some(count) = rooms.iter_mut().find(|count| count.room == post.room) {
            count.posts += 1;
        }
    }
    for name in chats.iter().filter_map(|chat| chat.room.as_deref()) {
        if let Some(count) = rooms.iter_mut().find(|count| count.room == name) {
            count.chats += 1;
        }
    }
    Ok(RoomList { attached, rooms })
}

#[cfg(test)]
mod tests;
