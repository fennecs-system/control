//! Global navigation stays independent of the selected chat context.
//! Pure chrome rendering lives in `control_web::navigation`; this module keeps
//! the state-backed DM picker and live sidebar DM list projections.
use control_journal::snapshot::Part;
pub use control_web::navigation::{
    DmSubpage, bots_toolbar, dm_heading, dm_subpage_heading, heading, key_links, managed, new_dm_link, primary,
    secondary, sidebar_footer,
};
#[cfg(test)]
use control_web::navigation::{MANAGE, manage_href};
use std::collections::HashMap;

/// Maximum number of idle/recent root DMs shown in the workspace sidebar when
/// fewer than this many DMs are active or need attention.
const RECENT_LIMIT: usize = 8;

/// Maximum visual indentation depth for nested subagents in the workspace
/// sidebar so titles remain legible in narrow sidebars.
const MAX_SIDEBAR_DEPTH: usize = 4;

/// Live root DMs and their nested subagent trees shown in the left workspace
/// sidebar below the workspace navigation tabs.
///
/// [`SidebarDms::of`] copies raw per-chat metadata out of one state read lock
/// without reading policy files from disk or pre-baking tree topology.
/// [`SidebarDms::render`] authorizes actors off-lock (matching
/// `chat::Waiting::authorized`), rebuilds the authorized conversation forest via
/// `conversations::forest` (filter-before-topology), and then computes rollups,
/// priority order, and default branch expansion.
pub(crate) struct SidebarDms {
    /// Each candidate chat's id, label, and parent id (empty if none).
    texts: crate::texts::Texts,
    candidates: Vec<SidebarDmCandidate>,
}
struct SidebarDmCandidate {
    actor: crate::identity::Actor,
    activity_order: u64,
    raw_attention: bool,
    own_running: bool,
    own_active: bool,
}
struct SidebarDmRow {
    candidate_index: usize,
    depth: usize,
    descendants: usize,
    open: bool,
    own_attention: bool,
    own_running: bool,
    rollup_attention: bool,
    rollup_running: bool,
    current: bool,
}
impl SidebarDms {
    /// Empty projection for stateless routes so they stay 100% lock-free.
    pub(crate) fn empty() -> Self {
        Self {
            texts: crate::texts::Texts::with_capacity(0, 0),
            candidates: Vec::new(),
        }
    }
    pub(crate) fn of(state: &crate::State, active_chat: &str) -> Self {
        let callsigns = crate::callsigns::all(&state.chats);
        let valid: Vec<(usize, &crate::chat::Session)> = state
            .chats
            .iter()
            .enumerate()
            .filter(|(_, chat)| crate::chat::valid_id(&chat.id))
            .map(|(position, chat)| (position, &**chat))
            .collect();
        let chat_to_candidate: HashMap<&str, usize> = valid
            .iter()
            .enumerate()
            .map(|(index, (_, chat))| (chat.id.as_str(), index))
            .collect();
        let mut raw_attention = vec![false; valid.len()];
        let mut own_running = vec![false; valid.len()];
        for run in state.runtime.runs.iter() {
            if run.status.is_active()
                && let Some(chat_id) = run.chat_id.as_deref()
                && let Some(&index) = chat_to_candidate.get(chat_id)
                && run.actor == valid[index].1.actor
            {
                own_running[index] = true;
            }
        }
        for (chat_id, request_actor) in crate::chat::pending_decision_chats(state) {
            if let Some(&index) = chat_to_candidate.get(chat_id)
                && request_actor.is_none_or(|actor| actor == &valid[index].1.actor)
            {
                raw_attention[index] = true;
            }
        }
        let mut keep = vec![false; valid.len()];
        for (index, (_, chat)) in valid.iter().enumerate() {
            let own_active = !active_chat.is_empty() && chat.id == active_chat;
            if !chat.is_ephemeral() || own_running[index] || raw_attention[index] || own_active {
                let mut cur = Some(index);
                for _ in 0..64 {
                    let Some(node) = cur else {
                        break;
                    };
                    if keep[node] {
                        break;
                    }
                    keep[node] = true;
                    cur = valid[node]
                        .1
                        .parent_chat
                        .as_deref()
                        .and_then(|parent| chat_to_candidate.get(parent).copied());
                }
            }
        }
        let kept_count = keep.iter().filter(|&&k| k).count();
        let mut texts = crate::texts::Texts::with_capacity(3 * kept_count, 112 * kept_count);
        let candidates = valid
            .iter()
            .enumerate()
            .filter(|(index, _)| keep[*index])
            .map(|(index, &(position, chat))| {
                let id = chat.id.as_str();
                texts.push(id);
                texts.push(&crate::callsigns::label(chat, callsigns[position]));
                texts.push(chat.parent_chat.as_deref().unwrap_or(""));
                SidebarDmCandidate {
                    actor: chat.actor.clone(),
                    activity_order: chat.activity_order,
                    raw_attention: raw_attention[index],
                    own_running: own_running[index],
                    own_active: !active_chat.is_empty() && id == active_chat,
                }
            })
            .collect();
        Self { texts, candidates }
    }
    /// The projected title for `chat_id` (already derived via `callsigns::all`),
    /// if `chat_id` was present in state.
    pub(crate) fn title(&self, chat_id: &str) -> Option<&str> {
        (0..self.candidates.len())
            .find(|&index| self.texts.get(3 * index) == chat_id)
            .map(|index| self.texts.get(3 * index + 1))
    }
    pub(crate) fn render(&self) -> String {
        let mut html = String::new();
        if self.candidates.is_empty() {
            return html;
        }
        let mut authorize = crate::identity::authorizer();
        let visible: Vec<usize> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| authorize(&candidate.actor, crate::identity::Action::Task).is_ok())
            .map(|(index, _)| index)
            .collect();
        if visible.is_empty() {
            return html;
        }
        let waiting = visible
            .iter()
            .filter(|&&index| self.candidates[index].raw_attention)
            .count();
        if waiting > 0 {
            html.push_str(&format!(
                "<a class='sidebar-waiting' href='/?view=authority&amp;section=requests'><span class='dm-attention-dot' aria-hidden='true'></span>{waiting} waiting on you</a>"
            ));
        }
        let nodes = crate::conversations::forest(
            &visible,
            |&index| self.texts.get(3 * index),
            |&index| {
                let parent = self.texts.get(3 * index + 2);
                (!parent.is_empty()).then_some(parent)
            },
            |&parent, &child| self.candidates[parent].actor == self.candidates[child].actor,
            |&index| self.candidates[index].activity_order,
        );
        let count = nodes.len();
        let own_attention: Vec<bool> = nodes
            .iter()
            .map(|node| self.candidates[visible[node.position]].raw_attention)
            .collect();
        let own_running: Vec<bool> = nodes
            .iter()
            .map(|node| self.candidates[visible[node.position]].own_running)
            .collect();
        let own_active: Vec<bool> = nodes
            .iter()
            .map(|node| self.candidates[visible[node.position]].own_active)
            .collect();
        // `nodes` is pre-order, so every child index is strictly greater than
        // its parent's index. One reverse pass rolls up counts and live status.
        let mut descendants = vec![0usize; count];
        let mut desc_attention = vec![false; count];
        let mut desc_running = vec![false; count];
        let mut desc_active = vec![false; count];
        let mut subtree_active = own_active.clone();
        for index in (0..count).rev() {
            if let Some(parent) = nodes[index].parent {
                descendants[parent] += 1 + descendants[index];
                desc_attention[parent] |= own_attention[index] || desc_attention[index];
                desc_running[parent] |= own_running[index] || desc_running[index];
                desc_active[parent] |= own_active[index] || desc_active[index];
                subtree_active[parent] |= subtree_active[index];
            }
        }
        let root_starts: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.depth == 0)
            .map(|(index, _)| index)
            .collect();
        let active_root = root_starts.iter().position(|&start| subtree_active[start]);
        let mut chosen = Vec::with_capacity(root_starts.len().min(RECENT_LIMIT + 1));
        let mut included = vec![false; root_starts.len()];
        for (root_index, &start) in root_starts.iter().enumerate() {
            if own_attention[start] || desc_attention[start] {
                chosen.push(root_index);
                included[root_index] = true;
            }
        }
        for (root_index, &start) in root_starts.iter().enumerate() {
            if !included[root_index] && (own_running[start] || desc_running[start]) {
                chosen.push(root_index);
                included[root_index] = true;
            }
        }
        let idle_budget = RECENT_LIMIT.saturating_sub(chosen.len());
        let mut filled_idle = 0;
        for (root_index, seen) in included.iter_mut().enumerate() {
            if filled_idle >= idle_budget {
                break;
            }
            if !*seen {
                chosen.push(root_index);
                *seen = true;
                filled_idle += 1;
            }
        }
        if let Some(active) = active_root
            && !included[active]
        {
            if filled_idle > 0 {
                if let Some(last) = chosen.last_mut() {
                    *last = active;
                }
            } else {
                chosen.push(active);
            }
        }
        let more = root_starts.len() > chosen.len();
        let rows: Vec<SidebarDmRow> = chosen
            .iter()
            .flat_map(|&root_index| {
                let start = root_starts[root_index];
                let end = root_starts.get(root_index + 1).copied().unwrap_or(count);
                start..end
            })
            .map(|index| {
                let has_children = descendants[index] > 0;
                SidebarDmRow {
                    candidate_index: visible[nodes[index].position],
                    depth: nodes[index].depth,
                    descendants: descendants[index],
                    open: has_children && (desc_active[index] || desc_attention[index] || desc_running[index]),
                    own_attention: own_attention[index],
                    own_running: own_running[index],
                    rollup_attention: !own_attention[index] && desc_attention[index],
                    rollup_running: !own_running[index] && desc_running[index],
                    current: own_active[index],
                }
            })
            .collect();
        if !rows.is_empty() {
            html.push_str("<ul class='sidebar-dm-list' aria-label='Recent DMs'>");
            let mut branches: Vec<usize> = Vec::new();
            for (position, row) in rows.iter().enumerate() {
                while branches.last().is_some_and(|&depth| depth >= row.depth) {
                    html.push_str("</div></details>");
                    branches.pop();
                }
                if row.depth == 0 {
                    if position > 0 {
                        html.push_str("</li>");
                    }
                    html.push_str("<li>");
                }
                let id = self.texts.get(3 * row.candidate_index);
                let title = crate::escape(self.texts.get(3 * row.candidate_index + 1));
                let current = if row.current { " aria-current='page'" } else { "" };
                let mut link = format!(
                    "<a class='sidebar-dm-link' href='/dm/{id}' title='{title}'{current}><span class='sidebar-dm-title'>{title}</span>"
                );
                let has_indicators = row.own_attention
                    || row.own_running
                    || row.rollup_attention
                    || row.rollup_running
                    || row.descendants > 0;
                if has_indicators {
                    link.push_str("<span class='sidebar-dm-indicators'>");
                    if row.descendants > 0 {
                        let count = row.descendants;
                        let noun = if count == 1 { "subagent" } else { "subagents" };
                        link.push_str(&format!(
                            "<span class='sidebar-dm-count' title='{count} {noun}'>· {count}</span>"
                        ));
                    }
                    if row.own_attention {
                        link.push_str("<span class='dm-attention-dot' title='Needs attention' aria-label='Needs attention'></span>");
                    } else if row.rollup_attention {
                        link.push_str("<span class='dm-attention-dot dm-rollup' title='Subagent needs attention' aria-label='Subagent needs attention'></span>");
                    }
                    if row.own_running {
                        link.push_str("<span class='dm-pixel-spinner' title='Running' aria-hidden='true'></span>");
                    } else if row.rollup_running {
                        link.push_str("<span class='dm-pixel-spinner dm-rollup' title='Subagent running' aria-hidden='true'></span>");
                    }
                    link.push_str("</span>");
                }
                link.push_str("</a>");
                if row.descendants > 0 {
                    let open = if row.open { " open" } else { "" };
                    let child_depth = (row.depth + 1).min(MAX_SIDEBAR_DEPTH);
                    html.push_str(&format!(
                        "<details class='sidebar-dm-branch' data-sidebar-branch='{id}'{open}><summary>{link}</summary><div class='sidebar-dm-children' data-sidebar-depth='{child_depth}'>"
                    ));
                    branches.push(row.depth);
                } else {
                    html.push_str(&link);
                }
            }
            for _ in branches {
                html.push_str("</div></details>");
            }
            html.push_str("</li></ul>");
        }
        if more {
            html.push_str("<a class='sidebar-dms-all' href='/bots/history'>View all DMs</a>");
        }
        html
    }
}
/// Query parameters for `GET /sidebar/dms`.
pub(crate) struct SidebarDmsRequest {
    pub active: String,
}
impl SidebarDmsRequest {
    pub(crate) fn of(query: &HashMap<String, String>) -> Self {
        let active = query
            .get("active")
            .map(String::as_str)
            .filter(|id| crate::chat::valid_id(id))
            .unwrap_or("")
            .to_owned();
        Self { active }
    }
}
/// `GET /sidebar/dms`: live sidebar DMs fragment rendered after the read lock
/// is released.
pub(crate) const SIDEBAR_DMS: crate::Read<SidebarDmsRequest, SidebarDms> = crate::Read {
    view: |state, request| SidebarDms::of(state, &request.active),
    render: |dms| crate::Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: dms.render(),
        extra: String::new(),
        policy: control_http::Policy::Embedded,
    },
};
/// The DM picker: the newest ten threads and the active one's thread. All DMs
/// are on Bots / History (`crate::history_view`). Built from the chat list
/// under the state lock; rendering reads only this.
pub struct Picker {
    /// Each row's id, then its title.
    texts: crate::texts::Texts,
    rows: Vec<Row>,
    /// No DM is open: "+ New DM" is the current page.
    new: bool,
    /// More threads than the picker shows: link to History.
    more: bool,
}
struct Row {
    depth: usize,
    /// The open DM or one of its ancestors; read only for rows with children.
    open: bool,
    current: bool,
}
impl Picker {
    pub fn of(chats: &[Part<crate::chat::Session>], active: &str) -> Self {
        use std::collections::{HashMap, HashSet};
        let entries = crate::conversations::ordered(chats);
        let callsigns = crate::callsigns::all(chats);
        let roots = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.depth == 0)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let range = crate::pagination::window(roots.len(), None, None);
        let start = roots.get(range.start).copied().unwrap_or(entries.len());
        let end = roots.get(range.end).copied().unwrap_or(entries.len());
        let mut selected = entries[start..end].iter().collect::<Vec<_>>();
        let parents: HashMap<_, _> = entries
            .iter()
            .map(|entry| (entry.session.id.as_str(), entry.parent))
            .collect();
        let mut expanded = HashSet::from([active]);
        let mut ancestor = parents.get(active).copied().flatten();
        while let Some(id) = ancestor {
            if !expanded.insert(id) {
                break;
            }
            ancestor = parents.get(id).copied().flatten();
        }
        if let Some(index) = entries.iter().position(|entry| entry.session.id == active) {
            let root = (0..=index).rev().find(|index| entries[*index].depth == 0).unwrap();
            if root < start || root >= end {
                // Keep the active thread reachable without letting it reorder the
                // newest history or exceeding the ten-root picker budget.
                if let Some(last) = selected.iter().rposition(|entry| entry.depth == 0) {
                    selected.truncate(last);
                }
                let root_end = roots.iter().copied().find(|next| *next > root).unwrap_or(entries.len());
                selected.extend(entries[root..root_end].iter());
            }
        }
        let mut texts = crate::texts::Texts::with_capacity(2 * selected.len(), 96 * selected.len());
        let rows = selected
            .iter()
            .enumerate()
            .map(|(position, entry)| {
                let id = entry.session.id.as_str();
                texts.push(id);
                texts.push(&crate::callsigns::label(entry.session, callsigns[entry.position]));
                Row {
                    depth: entry.depth,
                    open: selected.get(position + 1).is_some_and(|next| next.depth > entry.depth)
                        && expanded.contains(id),
                    current: id == active,
                }
            })
            .collect();
        Self {
            texts,
            rows,
            new: active.is_empty(),
            more: roots.len() > crate::pagination::SIZE,
        }
    }
    pub fn render(&self) -> String {
        let current = if self.new { " aria-current='page'" } else { "" };
        let mut links = format!("<a href='/dms?new=1'{current}>+ New DM</a>");
        let mut branches = Vec::new();
        for (position, row) in self.rows.iter().enumerate() {
            let (id, title) = (self.texts.get(2 * position), self.texts.get(2 * position + 1));
            while branches.last().is_some_and(|depth| *depth >= row.depth) {
                links.push_str("</div></details>");
                branches.pop();
            }
            // Keep very deep threads readable without narrowing their row backgrounds.
            let depth = row.depth.min(8);
            let title = crate::escape(title);
            let current = if row.current { " aria-current='page'" } else { "" };
            let link = format!(
                "<a class='conversation-link' href='/dm/{}' title='{title}' data-conversation-depth='{depth}'{current}><span class='conversation-title'>{title}</span></a>",
                id
            );
            if self.rows.get(position + 1).is_some_and(|next| next.depth > row.depth) {
                links.push_str(&format!("<details class='conversation-branch' data-chat-branch='{}'{}><summary data-conversation-depth='{depth}'>{link}</summary><div class='conversation-children'>",id,if row.open {" open"}else{""}));
                branches.push(row.depth);
            } else {
                links.push_str(&link);
            }
        }
        for _ in branches {
            links.push_str("</div></details>");
        }
        let controls = if self.more {
            "<a class='conversation-history-link' href='/bots/history'>All DMs ↗</a>"
        } else {
            ""
        };
        format!(
            "<aside class='section-navigation conversation-navigation'><h2>DMs</h2><nav aria-label='DMs'>{links}</nav>{controls}</aside>"
        )
    }
}
#[cfg(test)]
mod tests;
