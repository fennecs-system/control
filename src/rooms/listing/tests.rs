use super::*;
use crate::State;
use std::{hint::black_box, time::Instant};

/// Reproduce the previous projection with one lineage lookup and two scans
/// per channel. Both projections use the same input and JSON reply.
fn previous(state: &State, chat: &str) -> Value {
    let attached = address::default_room(&state.chats, chat);
    let rooms = NAMES.map(|channel| {
        let room = address::for_worker(state, chat, channel).unwrap();
        json!({"channel":channel,"room":room,
            "posts":state.collective.posts.iter().filter(|p| p.room == room).count(),
            "chats":state.chats.iter().filter(|c| c.room.as_deref() == Some(room.as_str())).count()})
    });
    json!({"attached":attached,"rooms":rooms})
}

fn fixture(chat_count: usize, post_count: usize) -> (State, String) {
    let mut state = State::default();
    for index in 0..chat_count {
        let id = crate::chat::create(&mut state);
        let room = NAMES[index % NAMES.len()];
        state.chats.iter_mut().find(|chat| chat.id == id).unwrap().room = Some(format!("{room}/{id}"));
    }
    let chat = state.chats.last().unwrap().id.clone();
    for index in 0..post_count {
        let room = NAMES[index % NAMES.len()];
        let thread = if index % 4 == 0 {
            &chat
        } else {
            &state.chats[index % chat_count].id
        };
        state.collective.posts.push(
            Post {
                room: format!("{room}/{thread}"),
                text: "synthetic post".into(),
                chat: None,
                run: None,
                key: index.to_string(),
                delivery: super::super::Delivery::Record,
            }
            .into(),
        );
    }
    (state, chat)
}

fn current(state: &State, chat: &str) -> RoomList {
    list(
        &state.chats,
        &state.collective.posts,
        chat,
        address::default_room(&state.chats, chat),
    )
    .unwrap()
}

#[test]
fn room_counts_stay_scoped_to_the_workers_rooms() {
    let (mut state, chat) = fixture(5, 50);
    assert_eq!(current(&state, &chat).value(), previous(&state, &chat));
    state.chats.last_mut().unwrap().room = Some("general".into());
    assert_eq!(current(&state, &chat).value(), previous(&state, &chat));
}

#[test]
#[ignore = "synthetic release room-list benchmark; no live state, network or credentials"]
fn room_list_profile() {
    for (chats, posts) in [(10, 100), (1000, 20_000)] {
        let (state, chat) = fixture(chats, posts);
        assert_eq!(current(&state, &chat).value(), previous(&state, &chat));
        let mut baseline = Vec::new();
        let mut projection = Vec::new();
        let measure = |old: bool| {
            let start = Instant::now();
            for _ in 0..200 {
                let (state, chat) = (black_box(&state), black_box(chat.as_str()));
                black_box(if old {
                    previous(state, chat)
                } else {
                    current(state, chat).value()
                });
            }
            start.elapsed().as_nanos() / 200
        };
        for round in 0..11 {
            let (before, after) = if round % 2 == 0 {
                (measure(true), measure(false))
            } else {
                let after = measure(false);
                (measure(true), after)
            };
            if round > 0 {
                baseline.push(before);
                projection.push(after);
            }
        }
        baseline.sort_unstable();
        projection.sort_unstable();
        println!(
            "{}",
            json!({"chats":chats,"posts":posts,"previous_ns":baseline,"projection_ns":projection})
        );
    }
}
