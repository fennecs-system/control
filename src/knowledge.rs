//! Local documents and explicit links. Writing does not confer evidence-review status.
use crate::{State, escape};
use control_knowledge::{Entry, Index, Name, Target};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub body: String,
    pub revision: u64,
    pub saved_at: Option<u64>,
}
pub fn migrate(state: &mut State) -> bool {
    if !state.note.is_empty() && !state.documents.iter().any(|d| d.id == "scratchpad") {
        state.documents.insert(
            0,
            Document {
                id: "scratchpad".into(),
                title: "Scratchpad.md".into(),
                body: (*state.note).clone(),
                revision: u64::from(*state.saved),
                saved_at: None,
            },
        );
        return true;
    }
    false
}
use crate::config::unix_seconds as now;
/// The core's view of documents.
pub(crate) fn entries(documents: &[Document]) -> Vec<Entry<'_>> {
    documents
        .iter()
        .map(|d| Entry {
            title: &d.title,
            body: &d.body,
        })
        .collect()
}
/// The longest note body, in characters.
pub(crate) const BODY_CHARS: usize = 32000;
/// A note's file name: 1–80 characters ending in `.md`, without path or link
/// punctuation.
fn file_name(title: &str) -> Result<(String, Name), &'static str> {
    let title = title.trim();
    let named = if title.to_lowercase().ends_with(".md") {
        title.to_owned()
    } else {
        format!("{title}.md")
    };
    match Name::of(title) {
        Some(name)
            if named.chars().count() <= 80
                && !title
                    .chars()
                    .any(|c| c.is_control() || ['/', '\\', '[', ']', '|', '#', '?', '&'].contains(&c)) =>
        {
            Ok((named, name))
        }
        _ => Err("Use a note name of 1–80 characters, without paths or link punctuation."),
    }
}
fn named<'a>(documents: &'a [Document], name: &Name) -> Option<(usize, &'a Document)> {
    documents
        .iter()
        .enumerate()
        .find(|(_, d)| Name::of(&d.title).as_ref() == Some(name))
}

/// A note a proposal would write, checked when proposed and again when the
/// operator accepts it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteChange {
    /// The file name, ending in `.md`.
    pub title: String,
    pub body: String,
    pub base: Base,
}
/// What a note proposal replaces.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Base {
    /// No note has this name.
    New,
    /// This revision of the document with this id.
    Revision { document: String, revision: u64 },
}
/// Why accepting a note proposal is refused.
pub(crate) const NOTE_STALE: &str =
    "The note changed since this proposal; reject it and propose again from the current revision.";
/// The change proposing `body` as note `title` would make: a new note when
/// `base` is `None`, else an update of that revision, which must be current.
pub(crate) fn plan_note(
    documents: &[Document],
    title: &str,
    body: String,
    base: Option<u64>,
) -> Result<NoteChange, &'static str> {
    let (title, name) = file_name(title)?;
    if body.chars().count() > BODY_CHARS {
        return Err("Keep a note within 32,000 characters.");
    }
    let base = match (named(documents, &name), base) {
        (None, None) => Base::New,
        (Some((_, doc)), Some(revision)) if doc.revision == revision => Base::Revision {
            document: doc.id.clone(),
            revision,
        },
        (Some(_), None) => {
            return Err(
                "A note with that name exists; pass its current revision as base_revision to propose an update.",
            );
        }
        (Some(_), Some(_)) => return Err("base_revision is not the note's current revision; read it again."),
        (None, Some(_)) => return Err("No note has that name; omit base_revision to propose a new one."),
    };
    Ok(NoteChange { title, body, base })
}
/// The document accepting `change` writes, and the position it replaces;
/// refused with [`NOTE_STALE`] when the note moved on since the proposal.
pub(crate) fn admit_note(
    documents: &[Document],
    change: &NoteChange,
    new_id: String,
    now: u64,
) -> Result<(Option<usize>, Document), &'static str> {
    let (title, name) = file_name(&change.title)?;
    let existing = named(documents, &name);
    let (position, id, revision) = match (&change.base, existing) {
        (Base::New, None) => (None, new_id, 1),
        (Base::Revision { document, revision }, Some((at, doc)))
            if &doc.id == document && doc.revision == *revision =>
        {
            (Some(at), doc.id.clone(), revision.saturating_add(1))
        }
        (Base::New | Base::Revision { .. }, _) => return Err(NOTE_STALE),
    };
    Ok((
        position,
        Document {
            id,
            title,
            body: change.body.clone(),
            revision,
            saved_at: Some(now),
        },
    ))
}
fn save_with(
    state: &mut State,
    fields: &HashMap<String, String>,
    persist: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<String, &'static str> {
    let id = fields.get("id").map(String::as_str).unwrap_or("");
    let body = fields.get("body").map(String::as_str).unwrap_or("");
    let (title, name) = file_name(fields.get("title").map(String::as_str).unwrap_or(""))?;
    if body.chars().count() > BODY_CHARS {
        return Err("Keep a note within 32,000 characters.");
    }
    if named(&state.documents, &name).is_some_and(|(_, d)| d.id != id) {
        return Err("A note with that name already exists.");
    }
    let count = state.documents.len();
    let previous = if id.is_empty() {
        None
    } else {
        Some(
            state
                .documents
                .iter()
                .position(|d| d.id == id)
                .ok_or("Note not found.")?,
        )
    };
    if let Some(index) = previous
        && fields.get("revision").and_then(|r| r.parse::<u64>().ok()) != Some(state.documents[index].revision)
    {
        return Err(
            "This note changed in another tab. Your text is below; open the current note before merging your changes.",
        );
    }
    let old = previous.map(|i| (i, state.documents[i].clone()));
    let new_id = if id.is_empty() {
        format!(
            "note-{:x}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            count
        )
    } else {
        id.to_owned()
    };
    let doc = Document {
        id: new_id.clone(),
        title,
        body: body.into(),
        revision: old.as_ref().map_or(1, |(_, d)| d.revision.saturating_add(1)),
        saved_at: Some(now()),
    };
    if let Some(index) = previous {
        state.documents[index] = doc;
    } else {
        state.documents.push(doc);
    }
    if persist(state).is_err() {
        state.documents.truncate(count);
        if let Some((i, doc)) = old {
            state.documents[i] = doc;
        }
        return Err("Could not save to disk. Your text is below; retry when storage is available.");
    }
    Ok(new_id)
}
fn editor(doc: Option<&Document>, submitted: Option<&HashMap<String, String>>) -> String {
    let field = |name: &str, default: &str| {
        submitted
            .and_then(|f| f.get(name))
            .map_or_else(|| default.to_owned(), Clone::clone)
    };
    let id = field("id", doc.map_or("", |d| d.id.as_str()));
    let title = field("title", doc.map_or("", |d| d.title.as_str()));
    let body = field("body", doc.map_or("", |d| d.body.as_str()));
    let revision = field("revision", &doc.map_or(0, |d| d.revision).to_string());
    let status = doc
        .map(|d| {
            if let Some(stamp) = d.saved_at {
                format!(
                    "Last saved · revision {} · {} {:02}:{:02}:{:02} UTC",
                    d.revision,
                    crate::usage::day_label(stamp),
                    stamp / 3600 % 24,
                    stamp / 60 % 60,
                    stamp % 60
                )
            } else if d.revision > 0 {
                "Previously saved draft · imported intact".into()
            } else {
                "Draft · save to keep your changes".into()
            }
        })
        .unwrap_or_else(|| "New note".into());
    format!(
        "<form class='note-editor' method='post' action='/knowledge/save'><input type='hidden' name='id' value='{}'><input type='hidden' name='revision' value='{}'><div class='note-toolbar'><label class='note-name'>Name<input name='title' required maxlength='80' value='{}' placeholder='Untitled.md'></label><button class='primary'>Save changes ↗</button></div><p class='note-status'>{}</p><label class='note-body-label'>Markdown · connect notes with [[note name]]<textarea class='editor' name='body' maxlength='32000' rows='22' aria-label='Note text'>{}</textarea></label></form>",
        escape(&id),
        escape(&revision),
        escape(&title),
        escape(&status),
        escape(&body)
    )
}
fn graph(docs: &[Document]) -> String {
    if docs.is_empty() {
        return "<div class='empty'>Create a note to begin.</div>".into();
    }
    // A deterministic SVG keeps the graph keyboard accessible and works without scripts.
    let height = (docs.len().div_ceil(5) * 120 + 200).max(420);
    let positions: Vec<(f64, f64)> = if docs.len() <= 12 {
        (0..docs.len())
            .map(|i| {
                let angle = i as f64 * std::f64::consts::TAU / docs.len() as f64;
                (400.0 + 250.0 * angle.cos(), height as f64 / 2.0 + 140.0 * angle.sin())
            })
            .collect()
    } else {
        (0..docs.len())
            .map(|i| (100.0 + (i % 5) as f64 * 150.0, 100.0 + (i / 5) as f64 * 120.0))
            .collect()
    };
    let mut html = format!(
        "<p class='muted graph-hint'>Connections come from [[note links]]. Select a node to edit it.</p><svg class='knowledge-graph' viewBox='0 0 800 {height}' role='img' aria-label='Knowledge connections'>"
    );
    for (from, to) in Index::of(&entries(docs)).edges() {
        let (x, y) = positions[from];
        let (xx, yy) = positions[to];
        html.push_str(&format!("<line x1='{x}' y1='{y}' x2='{xx}' y2='{yy}'/>"));
    }
    for (i, doc) in docs.iter().enumerate() {
        let (x, y) = positions[i];
        let label: String = doc.title.chars().take(22).collect();
        html.push_str(&format!("<a href='/knowledge?doc={}' aria-label='Open {}'><title>{}</title><circle cx='{x}' cy='{y}' r='9'/><text x='{x}' y='{}' text-anchor='middle'>{}</text></a>",escape(&doc.id),escape(&doc.title),escape(&doc.title),y+30.0,escape(&label)));
    }
    html.push_str("</svg>");
    html
}
pub fn render(
    documents: &[Document],
    collective: &crate::collective::Collective,
    selection: &str,
    saved: Option<u64>,
) -> String {
    Page::of(documents, collective, selection, saved).render()
}
/// A Knowledge page, copied out of state so it renders after the state lock.
pub(crate) struct Page {
    documents: Vec<Document>,
    /// A document id, or a mode: `graph`, `review` or `new`.
    selection: String,
    /// The revision a save just confirmed.
    saved: Option<u64>,
    /// The review page, when that is the selection.
    review: Option<crate::collective::Page>,
}
impl Page {
    pub(crate) fn of(
        documents: &[Document],
        collective: &crate::collective::Collective,
        selection: &str,
        saved: Option<u64>,
    ) -> Self {
        Self {
            documents: documents.to_vec(),
            selection: selection.to_owned(),
            saved,
            review: (selection == "review").then(|| collective.review()),
        }
    }
    pub(crate) fn render(&self) -> String {
        let (documents, selection, saved) = (self.documents.as_slice(), self.selection.as_str(), self.saved);
        let doc = documents.iter().find(|d| d.id == selection).or_else(|| {
            if ["", "general"].contains(&selection) {
                documents.first()
            } else {
                None
            }
        });
        let mut html = String::from(
            "<div class='section-heading knowledge-heading'><h2>Knowledge</h2><a class='primary add-note' href='/knowledge?mode=new' aria-label='Create a note'>＋ <span>New note</span></a></div><div class='tabs knowledge-tabs'><a href='/knowledge'>Documents</a><a href='/knowledge?mode=graph'>Graph</a><a href='/knowledge?mode=review'>Review</a></div><div class='knowledge-workspace'><aside class='note-files' aria-label='Notes'><span class='eyebrow'>DOCUMENTS</span>",
        );
        for note in documents {
            html.push_str(&format!(
                "<a href='/knowledge?doc={}'{}><span>▤</span> {}</a>",
                escape(&note.id),
                if doc.is_some_and(|d| d.id == note.id) {
                    " aria-current='page'"
                } else {
                    ""
                },
                escape(&note.title)
            ));
        }
        if documents.is_empty() {
            html.push_str("<p class='muted'>No notes yet.</p>");
        }
        html.push_str("</aside><section class='knowledge-content'>");
        if selection == "graph" {
            html.push_str(&graph(documents));
        } else if selection == "review" {
            html.push_str(
                &self
                    .review
                    .as_ref()
                    .map(crate::collective::Page::render)
                    .unwrap_or_default(),
            );
        } else if selection == "new" || doc.is_some() || documents.is_empty() {
            if let Some(doc) = doc
                && saved == Some(doc.revision)
            {
                html.push_str(&format!(
                    "<div id='saved' class='save-confirmation' role='status'>✓ Saved {} · revision {}</div>",
                    escape(&doc.title),
                    doc.revision
                ));
            }
            html.push_str(&editor(doc, None));
            if let Some(at) = doc.and_then(|doc| documents.iter().position(|d| d.id == doc.id)) {
                let index = Index::of(&entries(documents));
                let outgoing = index.links(at);
                let incoming: Vec<_> = index.backlinks(at).map(|i| &documents[i]).collect();
                if !outgoing.is_empty() || !incoming.is_empty() {
                    html.push_str("<div class='note-connections'><h3>Connections</h3>");
                    for target in outgoing {
                        match target {
                            Target::Entry(to) => html.push_str(&format!(
                                "<a href='/knowledge?doc={}'>↗ {}</a>",
                                escape(&documents[*to].id),
                                escape(&documents[*to].title)
                            )),
                            Target::Unresolved(name) => html.push_str(&format!(
                                "<span class='muted'>Unresolved · {}</span>",
                                escape(name.as_str())
                            )),
                        }
                    }
                    for note in incoming {
                        html.push_str(&format!(
                            "<a href='/knowledge?doc={}'>↙ Linked from {}</a>",
                            escape(&note.id),
                            escape(&note.title)
                        ));
                    }
                    html.push_str("</div>");
                }
            }
        } else {
            html.push_str("<div class='empty'>Note not found. Choose one from the list.</div>");
        }
        html.push_str("</section></div>");
        let active = match selection {
            "graph" => "/knowledge?mode=graph",
            "review" => "/knowledge?mode=review",
            _ => "/knowledge",
        };
        html.replace(
            &format!("<a href='{active}'>"),
            &format!("<a href='{active}' aria-current='page'>"),
        )
    }
}
/// `GET /knowledge`: a note, the graph, the review or a new note.
pub(crate) struct Request {
    selection: String,
    saved: Option<u64>,
}
impl From<&HashMap<String, String>> for Request {
    fn from(query: &HashMap<String, String>) -> Self {
        Self {
            selection: query
                .get("doc")
                .or_else(|| query.get("mode"))
                .cloned()
                .unwrap_or_default(),
            saved: query.get("saved").and_then(|s| s.parse().ok()),
        }
    }
}
pub(crate) const PAGE: crate::Read<Request, Page> = crate::Read {
    view: |state, Request { selection, saved }| Page::of(&state.documents, &state.collective, &selection, saved),
    render: |page| crate::Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: crate::shell("knowledge-page", &page.render()),
        extra: String::new(),
        policy: control_http::Policy::Page,
    },
};
pub fn handle(
    stream: &mut impl Write,
    state: &mut State,
    mut save: impl crate::store::Save,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: &[u8],
) -> bool {
    if ["/propose", "/review"].contains(&path) && method == "POST" {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let result = crate::knowledge_tools::review_action(state, path, &fields, now(), |state| save.save(state));
        let status = |error: &str| {
            if [crate::knowledge_tools::STALE, NOTE_STALE].contains(&error) {
                "409 Conflict"
            } else {
                "500 Internal Server Error"
            }
        };
        // Request replies (`Hive::review_knowledge`) read the outcome as JSON.
        if fields.get("response").is_some_and(|r| r == "json") {
            let (status, value) = match result {
                Ok(()) => ("200 OK", serde_json::json!({"ok":true})),
                Err(error) => (status(error), serde_json::json!({"error":error})),
            };
            let _ = control_http::respond(
                stream,
                status,
                "application/json",
                value.to_string().as_bytes(),
                "",
                control_http::Policy::Page,
            );
            return true;
        }
        let _ = match result {
            Ok(()) => control_http::respond(
                stream,
                "303 See Other",
                "text/html; charset=utf-8",
                b"",
                "Location: /knowledge?mode=review\r\n",
                control_http::Policy::Page,
            ),
            Err(message) => control_http::respond(
                stream,
                status(message),
                "text/html; charset=utf-8",
                crate::error_page(message, "/knowledge?mode=review").as_bytes(),
                "",
                control_http::Policy::Page,
            ),
        };
        return true;
    }
    if path == "/knowledge" && method == "GET" {
        // The server serves this before taking the lock; a caller holding
        // state gets the same bytes.
        let _ = PAGE.reply(state, Request::from(query)).write(stream);
        return true;
    }
    if ["/knowledge/save", "/save"].contains(&path) && method == "POST" {
        let mut fields = crate::fields(&String::from_utf8_lossy(body));
        if path == "/save" {
            migrate(state);
            let Some(doc) = state.documents.iter().find(|d| d.id == "scratchpad") else {
                let _ = control_http::respond(
                    stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    b"No draft to save.",
                    "",
                    control_http::Policy::Page,
                );
                return true;
            };
            fields.insert("id".into(), doc.id.clone());
            fields.insert("title".into(), doc.title.clone());
            fields.insert(
                "revision".into(),
                if doc.revision <= 1 {
                    doc.revision.to_string()
                } else {
                    "legacy-form".into()
                },
            );
            fields.insert("body".into(), fields.get("note").cloned().unwrap_or_default());
        }
        match save_with(state, &fields, |state| save.save(state)) {
            Ok(id) => {
                let revision = state.documents.iter().find(|d| d.id == id).unwrap().revision;
                let _ = control_http::respond(
                    stream,
                    "303 See Other",
                    "text/html; charset=utf-8",
                    b"",
                    &format!("Location: /knowledge?doc={id}&saved={revision}#saved\r\n"),
                    control_http::Policy::Page,
                );
            }
            Err(message) => {
                let content = format!(
                    "<h2>Save needs attention</h2><p class='save-error' role='alert'>{}</p><a href='/knowledge'>Open current notes ↗</a>{}",
                    escape(message),
                    editor(None, Some(&fields))
                );
                let _ = control_http::respond(
                    stream,
                    "409 Conflict",
                    "text/html; charset=utf-8",
                    crate::shell("knowledge-page", &content).as_bytes(),
                    "",
                    control_http::Policy::Page,
                );
            }
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests;
