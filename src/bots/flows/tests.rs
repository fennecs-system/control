use super::*;

fn chat(id: &str) -> ChatId {
    ChatId(id.into())
}
fn bot(id: &str, hears: &[&str]) -> Bot {
    Bot {
        chat: chat(id),
        hears: hears.iter().map(|room| RoomName((*room).into())).collect(),
    }
}
fn message(from: &str, to: &str, at: u64) -> Fact {
    Fact::Message {
        from: chat(from),
        to: chat(to),
        note: false,
        at: Some(UnixSeconds(at)),
    }
}
fn post(from: &str, room: &str, at: u64) -> Fact {
    Fact::Post {
        from: chat(from),
        room: RoomName(room.into()),
        at: Some(UnixSeconds(at)),
    }
}
fn port(owner: &str, name: &str, reach: Reach) -> Fact {
    Fact::Port {
        chat: chat(owner),
        name: PortName(name.into()),
        reach,
        at: None,
    }
}
fn flow(from: Endpoint, to: Endpoint, kind: FlowKind, count: u64, last: Option<u64>) -> Flow {
    Flow {
        from,
        to,
        kind,
        count: Count(count),
        last_seen: last.map(UnixSeconds),
    }
}

#[test]
fn no_bots_or_no_facts_give_empty_flows() {
    assert!(derive(&[], [message("a", "b", 1)]).is_empty());
    assert_eq!(
        derive(&[bot("a", &[])], []),
        vec![BotFlows {
            bot: chat("a"),
            spent: Spent::default(),
            flows: Vec::new(),
        }]
    );
}

#[test]
fn messages_are_counted_per_direction_and_shown_on_both_bots() {
    let flows = derive(
        &[bot("a", &[]), bot("b", &[])],
        [
            message("a", "b", 10),
            message("a", "b", 30),
            message("a", "b", 20),
            message("b", "a", 5),
            message("a", "lead", 7),
            // Between two chats that are not bots: dropped.
            message("lead", "agent", 9),
        ],
    );
    let a_to_b = flow(
        Endpoint::Chat(chat("a")),
        Endpoint::Chat(chat("b")),
        FlowKind::Message,
        3,
        Some(30),
    );
    let b_to_a = flow(
        Endpoint::Chat(chat("b")),
        Endpoint::Chat(chat("a")),
        FlowKind::Message,
        1,
        Some(5),
    );
    let a_to_lead = flow(
        Endpoint::Chat(chat("a")),
        Endpoint::Chat(chat("lead")),
        FlowKind::Message,
        1,
        Some(7),
    );
    assert_eq!(flows[0].flows, vec![a_to_b.clone(), a_to_lead, b_to_a.clone()]);
    assert_eq!(flows[1].flows, vec![a_to_b, b_to_a]);
}

#[test]
fn notes_are_their_own_kind_and_a_self_message_is_listed_once() {
    let flows = derive(
        &[bot("a", &[])],
        [
            Fact::Message {
                from: chat("a"),
                to: chat("lead"),
                note: true,
                at: None,
            },
            message("a", "a", 1),
        ],
    );
    assert_eq!(
        flows[0].flows,
        vec![
            flow(
                Endpoint::Chat(chat("a")),
                Endpoint::Chat(chat("a")),
                FlowKind::Message,
                1,
                Some(1)
            ),
            flow(
                Endpoint::Chat(chat("a")),
                Endpoint::Chat(chat("lead")),
                FlowKind::Note,
                1,
                None
            ),
        ]
    );
}

#[test]
fn a_heard_room_counts_the_posts_of_others() {
    let flows = derive(
        &[bot("a", &["general"]), bot("b", &["quiet"])],
        [
            post("a", "general", 4),
            post("lead", "general", 2),
            post("agent", "general", 3),
            post("agent", "elsewhere", 9),
        ],
    );
    assert_eq!(
        flows[0].flows,
        vec![
            flow(
                Endpoint::Room(RoomName("general".into())),
                Endpoint::Chat(chat("a")),
                FlowKind::Hears,
                2,
                Some(4)
            ),
            flow(
                Endpoint::Chat(chat("a")),
                Endpoint::Room(RoomName("general".into())),
                FlowKind::Post,
                1,
                Some(4)
            ),
        ]
    );
    // A room nobody posted to is still listed: it is where the bot listens.
    assert_eq!(
        flows[1].flows,
        vec![flow(
            Endpoint::Room(RoomName("quiet".into())),
            Endpoint::Chat(chat("b")),
            FlowKind::Hears,
            0,
            None
        )]
    );
}

#[test]
fn ports_and_web_grants_are_classified_by_where_they_reach() {
    let flows = derive(
        &[bot("a", &[]), bot("b", &[])],
        [
            port("a", "game", Reach::Ingress),
            port("a", "api", Reach::Target(Host("example.com".into()))),
            port("a", "api", Reach::Target(Host("example.com".into()))),
            port("a", "local", Reach::Loopback),
            port("b", "route", Reach::Peer(chat("a"))),
            Fact::Web {
                chat: chat("b"),
                host: Host("docs.rs".into()),
                at: Some(UnixSeconds(8)),
            },
        ],
    );
    let ends = |flows: &[Flow]| {
        flows
            .iter()
            .map(|flow| (flow.from.clone(), flow.to.clone(), flow.count.0))
            .collect::<Vec<_>>()
    };
    let (a, b, external) = (
        Endpoint::Chat(chat("a")),
        Endpoint::Chat(chat("b")),
        Endpoint::External(Host("example.com".into())),
    );
    assert_eq!(
        ends(&flows[0].flows),
        vec![
            (a.clone(), external, 2),
            (a.clone(), Endpoint::Operator, 1),
            (b.clone(), a.clone(), 1),
            (Endpoint::Operator, a.clone(), 1),
        ]
    );
    assert_eq!(
        ends(&flows[1].flows),
        vec![(b.clone(), a, 1), (b, Endpoint::External(Host("docs.rs".into())), 1),]
    );
}

#[test]
fn turns_sum_tokens_per_bot_only() {
    let turn = |id: &str, tokens| Fact::Turn {
        chat: chat(id),
        tokens: Tokens(tokens),
    };
    let flows = derive(
        &[bot("a", &[]), bot("b", &[])],
        [turn("a", 100), turn("a", 0), turn("agent", 999), turn("b", 7)],
    );
    assert_eq!(
        flows.iter().map(|bot| bot.spent).collect::<Vec<_>>(),
        vec![
            Spent {
                turns: Count(2),
                tokens: Tokens(100)
            },
            Spent {
                turns: Count(1),
                tokens: Tokens(7)
            },
        ]
    );
}
