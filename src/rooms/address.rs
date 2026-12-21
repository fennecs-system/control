//! Room addressing is coordination policy, not a supervisor concept. An exact
//! address reuses the existing durable room inbox, cursor and wake machinery.
use crate::{State, chat::Session};
use control_journal::snapshot::Part;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Address<'a> {
    pub channel: &'a str,
    pub thread: Option<&'a str>,
}
impl<'a> Address<'a> {
    pub fn parse(value: &'a str) -> Option<Self> {
        let (channel, thread) = value
            .split_once('/')
            .map_or((value, None), |(channel, thread)| (channel, Some(thread)));
        (super::NAMES.contains(&channel) && thread.is_none_or(crate::chat::valid_id))
            .then_some(Self { channel, thread })
    }
}

/// A new operator task gets a new thread. Selecting an existing thread is an
/// explicit operator choice to collaborate there instead.
pub(crate) fn for_task(room: &str, chat: &str) -> Result<String, &'static str> {
    let address = Address::parse(room).ok_or("Unknown room.")?;
    Ok(if address.thread.is_some() {
        room.to_owned()
    } else {
        format!("{room}/{chat}")
    })
}

/// Bare channels resolve within the same task as explicit worker addresses.
pub(super) fn for_worker(state: &State, chat: &str, room: &str) -> Result<String, &'static str> {
    let requested = Address::parse(room).ok_or("Unknown room. Call control_room_list.")?;
    worker_scope(&state.chats, chat)?.resolve(requested)
}

pub(super) struct WorkerScope<'a> {
    thread: &'a str,
    channel: Option<&'a str>,
}

impl WorkerScope<'_> {
    pub(super) fn resolve(&self, requested: Address<'_>) -> Result<String, &'static str> {
        if requested.thread.is_some_and(|thread| thread != self.thread) {
            return Err("Room belongs to another task thread. Use a channel name in your own thread.");
        }
        Ok(self.listed(requested.channel))
    }

    pub(super) fn listed(&self, channel: &str) -> String {
        format!("{channel}/{}", self.thread)
    }

    pub(super) fn default_room(&self) -> String {
        self.listed(self.channel.unwrap_or("general"))
    }
}

/// Resolve the nearest task thread or the same-actor root. Bare links cannot
/// grant access to a shared channel or hide an ancestor's selected thread.
pub(super) fn worker_scope<'a>(chats: &'a [Part<Session>], chat: &str) -> Result<WorkerScope<'a>, &'static str> {
    let mut session = chats
        .iter()
        .find(|session| session.id == chat)
        .ok_or("Chat lineage is unavailable.")?;
    let actor = &session.actor;
    for _ in 0..64 {
        if let Some(Address {
            channel,
            thread: Some(thread),
        }) = session.room.as_deref().and_then(Address::parse)
        {
            return Ok(WorkerScope {
                thread,
                channel: Some(channel),
            });
        }
        let Some(parent) = session.parent_chat.as_deref() else {
            return Ok(WorkerScope {
                thread: &session.id,
                channel: None,
            });
        };
        session = chats
            .iter()
            .find(|candidate| candidate.id == parent && &candidate.actor == actor)
            .ok_or("Chat lineage is unavailable.")?;
    }
    Err("Chat lineage is too deep or cyclic.")
}

pub(crate) fn team_room(state: &State, chat: &str) -> Option<String> {
    let scope = worker_scope(&state.chats, chat).ok()?;
    Some(scope.listed(scope.channel?))
}

pub(crate) fn default_room(chats: &[Part<Session>], chat: &str) -> Option<String> {
    Some(worker_scope(chats, chat).ok()?.default_room())
}

pub(crate) fn names(state: &State) -> Vec<String> {
    let mut names = super::NAMES.map(str::to_owned).to_vec();
    for room in state
        .chats
        .iter()
        .rev()
        .filter_map(|chat| chat.room.as_deref())
        .chain(state.collective.posts.iter().rev().map(|post| post.room.as_str()))
    {
        if Address::parse(room).is_some() && !names.iter().any(|name| name == room) {
            names.push(room.to_owned());
        }
    }
    names
}

pub(super) fn label(state: &State, room: &str) -> String {
    let Some(address) = Address::parse(room) else {
        return room.to_owned();
    };
    match address.thread {
        Some(thread) => {
            let title = crate::callsigns::name_or_id(&state.chats, thread);
            format!("#{} · {title}", address.channel)
        }
        None => format!("#{}", address.channel),
    }
}
