//! Authorized, borrowed conversation forest. Linear cycle repair and subtree
//! ordering keeps saved orphan/cyclic links visible without recursion.
use crate::{
    chat::{Session, valid_id},
    identity::{self, Action},
};
use control_journal::snapshot::Part;
use std::collections::HashMap;

pub struct Entry<'a> {
    pub session: &'a Session,
    /// Index of `session` in the chat list, e.g. into `callsigns::all`.
    pub position: usize,
    pub parent: Option<&'a str>,
    pub depth: usize,
}
/// Ordered position of one node in a cycle-repaired conversation forest.
pub(crate) struct Node {
    /// Index of this node in the filtered input slice.
    pub position: usize,
    /// Index of this node's parent in the returned pre-order `Vec<Node>`.
    pub parent: Option<usize>,
    pub depth: usize,
}
/// Builds a cycle-repaired, activity-ordered pre-order forest over already
/// authorized items. Shared by [`ordered`] and off-lock projections such as
/// `navigation::SidebarDms::render_for`.
pub(crate) fn forest<'a, T>(
    items: &'a [T],
    id: impl Fn(&'a T) -> &'a str,
    parent_id: impl Fn(&'a T) -> Option<&'a str>,
    same_actor: impl Fn(&T, &T) -> bool,
    activity_order: impl Fn(&T) -> u64,
) -> Vec<Node> {
    let by_id: HashMap<_, _> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (id(item), index))
        .collect();
    let mut parents: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            parent_id(item)
                .and_then(|parent| by_id.get(parent).copied())
                .filter(|parent| *parent != index && same_actor(&items[*parent], item))
        })
        .collect();
    let mut marks = vec![0u8; items.len()];
    for start in 0..items.len() {
        let mut path = Vec::new();
        let mut cursor = Some(start);
        while let Some(index) = cursor {
            if marks[index] != 0 {
                break;
            }
            marks[index] = 1;
            path.push(index);
            cursor = parents[index];
        }
        if let Some(index) = cursor
            && marks[index] == 1
        {
            parents[index] = None;
        }
        for index in path {
            marks[index] = 2;
        }
    }
    let mut children = vec![Vec::new(); items.len()];
    let mut roots = Vec::new();
    for (index, parent) in parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[*parent].push(index);
        } else {
            roots.push(index);
        }
    }
    // Background child creation/completion must not make an old playtest look
    // like the user's most recent conversation when returning from another page.
    let activity: Vec<_> = items.iter().map(activity_order).collect();
    let key = |index: &usize| std::cmp::Reverse((activity[*index], *index));
    roots.sort_by_key(key);
    for siblings in &mut children {
        siblings.sort_by_key(key);
    }
    let mut stack: Vec<_> = roots.into_iter().rev().map(|index| (index, None, 0)).collect();
    let mut nodes = Vec::with_capacity(items.len());
    while let Some((index, parent, depth)) = stack.pop() {
        let out_index = nodes.len();
        nodes.push(Node {
            position: index,
            parent,
            depth,
        });
        stack.extend(
            children[index]
                .iter()
                .rev()
                .map(|child| (*child, Some(out_index), depth + 1)),
        );
    }
    nodes
}
pub fn ordered(chats: &[Part<Session>]) -> Vec<Entry<'_>> {
    let mut authorize = identity::authorizer();
    let (positions, visible): (Vec<_>, Vec<_>) = chats
        .iter()
        .enumerate()
        .filter(|(_, chat)| valid_id(&chat.id) && authorize(&chat.actor, Action::Task).is_ok())
        .unzip();
    let nodes = forest(
        &visible,
        |chat| chat.id.as_str(),
        |chat| chat.parent_chat.as_deref(),
        |parent, child| parent.actor == child.actor,
        |chat| chat.activity_order,
    );
    nodes
        .iter()
        .map(|node| Entry {
            session: visible[node.position],
            position: positions[node.position],
            parent: node.parent.map(|parent| visible[nodes[parent].position].id.as_str()),
            depth: node.depth,
        })
        .collect()
}

#[cfg(test)]
mod tests;
