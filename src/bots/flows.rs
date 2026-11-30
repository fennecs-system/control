//! How each bot is connected, as data: the chats it messages and hears from,
//! the rooms it posts to and hears, its ports, its web grants and the tokens
//! its turns spent. [`derive`] is pure over [`Fact`]s and knows nothing of
//! state, pages or protocols; adapters (`super::connections` for the Bots
//! page) read the facts and present the result.
//!
//! Cost is the adapter's choice of facts: the Bots page reads every source
//! through a bound (see `super::connections`), and `derive` is linear in the
//! facts it is given.
use crate::design::UnixSeconds;
use control_bot::ChatId;
use std::collections::{BTreeMap, HashMap};

/// A room's address.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RoomName(pub(crate) String);
/// A port's name, as its service requested it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PortName(pub(crate) String);
/// A host outside the node: a port's target or a web grant's origin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Host(pub(crate) String);
/// Model tokens, input plus output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Tokens(pub(crate) u64);
/// How many times a flow was seen within the windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Count(pub(crate) u64);

/// One end of a flow.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Endpoint {
    /// A bot or any other chat (a lead, an agent).
    Chat(ChatId),
    Room(RoomName),
    External(Host),
    /// The operator's own machine: an ingress port's local address, or an
    /// egress port to the host's loopback.
    Operator,
}
/// What travels along a flow.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum FlowKind {
    Message,
    /// An observer's evidence note.
    Note,
    Post,
    /// A room a bot wakes on; its count is the posts others made there.
    Hears,
    Port(PortName),
    Web,
}
/// Where a port reaches, from its owner's side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The operator's machine reaches the service.
    Ingress,
    /// The service reaches a host outside the node.
    Target(Host),
    /// The service reaches another chat's ingress port.
    Peer(ChatId),
    /// The service reaches the operator's machine.
    Loopback,
}
impl Reach {
    /// The flow's ends for a port owned by `chat`.
    fn ends(self, chat: ChatId) -> (Endpoint, Endpoint) {
        match self {
            Self::Ingress => (Endpoint::Operator, Endpoint::Chat(chat)),
            Self::Target(host) => (Endpoint::Chat(chat), Endpoint::External(host)),
            Self::Peer(peer) => (Endpoint::Chat(chat), Endpoint::Chat(peer)),
            Self::Loopback => (Endpoint::Chat(chat), Endpoint::Operator),
        }
    }
}
/// One observation the flows are counted from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fact {
    /// An agent message from the sending turn's chat.
    Message {
        from: ChatId,
        to: ChatId,
        note: bool,
        at: Option<UnixSeconds>,
    },
    /// An agent's room post.
    Post {
        from: ChatId,
        room: RoomName,
        at: Option<UnixSeconds>,
    },
    /// An approved port (`at`: its approval).
    Port {
        chat: ChatId,
        name: PortName,
        reach: Reach,
        at: Option<UnixSeconds>,
    },
    /// A web grant to an origin.
    Web {
        chat: ChatId,
        host: Host,
        at: Option<UnixSeconds>,
    },
    /// A turn of a chat and the tokens it spent.
    Turn { chat: ChatId, tokens: Tokens },
}
/// A bot and the rooms it wakes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bot {
    pub(crate) chat: ChatId,
    pub(crate) hears: Vec<RoomName>,
}
/// Flows with the same ends and kind, counted together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Flow {
    pub(crate) from: Endpoint,
    pub(crate) to: Endpoint,
    pub(crate) kind: FlowKind,
    pub(crate) count: Count,
    pub(crate) last_seen: Option<UnixSeconds>,
}
/// What a bot's turns spent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Spent {
    pub(crate) turns: Count,
    pub(crate) tokens: Tokens,
}
/// One bot's flows, busiest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BotFlows {
    pub(crate) bot: ChatId,
    pub(crate) spent: Spent,
    pub(crate) flows: Vec<Flow>,
}

#[derive(Clone, Copy, Default)]
struct Tally {
    count: Count,
    last: Option<UnixSeconds>,
}
impl Tally {
    fn add(&mut self, at: Option<UnixSeconds>) {
        self.count.0 = self.count.0.saturating_add(1);
        self.last = self.last.max(at);
    }
}
type Link = (Endpoint, Endpoint, FlowKind);

/// Each bot's flows, in `bots` order. Facts that touch no bot are dropped,
/// except room posts, which count towards what each bot in that room hears.
pub(crate) fn derive(bots: &[Bot], facts: impl IntoIterator<Item = Fact>) -> Vec<BotFlows> {
    let index: HashMap<&ChatId, usize> = bots.iter().enumerate().map(|(at, bot)| (&bot.chat, at)).collect();
    let touches = |link: &Link| [&link.0, &link.1].into_iter().any(|end| bot_of(&index, end).is_some());
    let mut links: BTreeMap<Link, Tally> = BTreeMap::new();
    let mut rooms: HashMap<RoomName, Tally> = HashMap::new();
    let mut spent = vec![Spent::default(); bots.len()];
    for fact in facts {
        let (link, at) = match fact {
            Fact::Message { from, to, note, at } => (
                (
                    Endpoint::Chat(from),
                    Endpoint::Chat(to),
                    if note { FlowKind::Note } else { FlowKind::Message },
                ),
                at,
            ),
            Fact::Post { from, room, at } => {
                rooms.entry(room.clone()).or_default().add(at);
                ((Endpoint::Chat(from), Endpoint::Room(room), FlowKind::Post), at)
            }
            Fact::Port { chat, name, reach, at } => {
                let (from, to) = reach.ends(chat);
                ((from, to, FlowKind::Port(name)), at)
            }
            Fact::Web { chat, host, at } => ((Endpoint::Chat(chat), Endpoint::External(host), FlowKind::Web), at),
            Fact::Turn { chat, tokens } => {
                if let Some(&at) = index.get(&chat) {
                    let spent = &mut spent[at];
                    spent.turns.0 = spent.turns.0.saturating_add(1);
                    spent.tokens.0 = spent.tokens.0.saturating_add(tokens.0);
                }
                continue;
            }
        };
        if touches(&link) {
            links.entry(link).or_default().add(at);
        }
    }
    // A room a bot hears counts the posts others made there.
    for bot in bots {
        for room in &bot.hears {
            let all = rooms.get(room).copied().unwrap_or_default();
            let own = links
                .get(&(
                    Endpoint::Chat(bot.chat.clone()),
                    Endpoint::Room(room.clone()),
                    FlowKind::Post,
                ))
                .map_or(0, |tally| tally.count.0);
            links.insert(
                (
                    Endpoint::Room(room.clone()),
                    Endpoint::Chat(bot.chat.clone()),
                    FlowKind::Hears,
                ),
                Tally {
                    count: Count(all.count.0.saturating_sub(own)),
                    last: all.last,
                },
            );
        }
    }
    let mut flows: Vec<Vec<Flow>> = vec![Vec::new(); bots.len()];
    for ((from, to, kind), tally) in links {
        let ends = [bot_of(&index, &from), bot_of(&index, &to)];
        let flow = Flow {
            from,
            to,
            kind,
            count: tally.count,
            last_seen: tally.last,
        };
        match ends {
            [Some(a), Some(b)] if a != b => {
                flows[a].push(flow.clone());
                flows[b].push(flow);
            }
            [Some(at), _] | [None, Some(at)] => flows[at].push(flow),
            [None, None] => {}
        }
    }
    bots.iter()
        .zip(spent)
        .zip(flows)
        .map(|((bot, spent), mut flows)| {
            // Stable, so equal counts keep the links' order.
            flows.sort_by_key(|flow| std::cmp::Reverse(flow.count));
            BotFlows {
                bot: bot.chat.clone(),
                spent,
                flows,
            }
        })
        .collect()
}
fn bot_of(index: &HashMap<&ChatId, usize>, end: &Endpoint) -> Option<usize> {
    match end {
        Endpoint::Chat(chat) => index.get(chat).copied(),
        Endpoint::Room(_) | Endpoint::External(_) | Endpoint::Operator => None,
    }
}

#[cfg(test)]
mod tests;
