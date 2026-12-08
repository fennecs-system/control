//! Local documents and explicit links. Writing does not confer evidence-review status.
use crate::{State, escape};
use control_journal::snapshot::Part;
use control_knowledge::{
    Entry, Index, Kind, Name, Note, Query, Target,
    graph::Node,
    markdown::{Block, Inline},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub body: String,
    pub revision: u64,
    pub saved_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}
impl Document {
    pub(crate) fn scratchpad(body: impl Into<String>) -> Self {
        Self {
            id: "scratchpad".into(),
            title: "Scratchpad.md".into(),
            body: body.into(),
            revision: 0,
            saved_at: None,
            folder: None,
        }
    }
}
use crate::config::unix_seconds as now;
pub(crate) mod folders;
/// The core's view of documents.
pub(crate) fn entries(documents: &[Part<Document>]) -> Vec<Entry<'_>> {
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
fn named<'a>(documents: &'a [Part<Document>], name: &Name) -> Option<(usize, &'a Document)> {
    documents
        .iter()
        .enumerate()
        .find(|(_, d)| Name::of(&d.title).as_ref() == Some(name))
        .map(|(i, d)| (i, &**d))
}

/// A note a proposal would write, checked when proposed and again when the
/// operator accepts it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteChange {
    /// The file name, ending in `.md`.
    pub title: String,
    pub body: String,
    pub base: Base,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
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
    documents: &[Part<Document>],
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
    let folder = named(documents, &name).and_then(|(_, doc)| doc.folder.clone());
    Ok(NoteChange {
        title,
        body,
        base,
        folder,
    })
}
/// The document accepting `change` writes, and the position it replaces;
/// refused with [`NOTE_STALE`] when the note moved on since the proposal.
pub(crate) fn admit_note(
    documents: &[Part<Document>],
    change: &NoteChange,
    new_id: String,
    now: u64,
) -> Result<(Option<usize>, Document), &'static str> {
    let (title, name) = file_name(&change.title)?;
    let folder = change.folder.as_deref().map(folders::selected).transpose()?.flatten();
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
            folder,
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
    let folder = fields
        .get("folder")
        .map(|value| folders::selected(value))
        .transpose()?
        .unwrap_or_else(|| old.as_ref().and_then(|(_, doc)| doc.folder.clone()));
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
        folder,
    };
    let old_folders = state.note_folders.clone();
    *state.note_folders = folders::remember(&state.note_folders, doc.folder.as_deref());
    if let Some(index) = previous {
        state.documents[index] = doc.into();
    } else {
        state.documents.push(doc.into());
    }
    if persist(state).is_err() {
        state.note_folders = old_folders;
        state.documents.truncate(count);
        if let Some((i, doc)) = old {
            state.documents[i] = doc;
        }
        return Err("Could not save to disk. Your text is below; retry when storage is available.");
    }
    Ok(new_id)
}
fn editor(
    doc: Option<&Document>,
    submitted: Option<&HashMap<String, String>>,
    default_folder: &str,
    paths: &[String],
) -> String {
    let field = |name: &str, default: &str| {
        submitted
            .and_then(|f| f.get(name))
            .map_or_else(|| default.to_owned(), Clone::clone)
    };
    let id = field("id", doc.map_or("", |d| d.id.as_str()));
    let title = field("title", doc.map_or("", |d| d.title.as_str()));
    let body = field("body", doc.map_or("", |d| d.body.as_str()));
    let revision = field("revision", &doc.map_or(0, |d| d.revision).to_string());
    let folder = field(
        "folder",
        doc.and_then(|doc| doc.folder.as_deref()).unwrap_or(default_folder),
    );
    let picker = folders::picker(&folder, paths);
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
        "<form class='note-editor' method='post' action='/knowledge/save'><input type='hidden' name='id' value='{}'><input type='hidden' name='revision' value='{}'><div class='note-toolbar'><label class='note-name'>Name<input name='title' required maxlength='80' value='{}' placeholder='Untitled.md'></label>{picker}<button class='primary'>Save changes ↗</button></div><p class='note-status'>{}</p><label class='note-body-label'>Markdown · connect notes with [[note name]]<textarea class='editor' name='body' maxlength='32000' rows='22' aria-label='Note text'>{}</textarea></label></form>",
        escape(&id),
        escape(&revision),
        escape(&title),
        escape(&status),
        escape(&body)
    )
}
/// Graph nodes drawn at most; the rest stay in the explorer.
const GRAPH_NODES: usize = 150;
const GRAPH_WIDTH: f64 = 1000.0;
const GRAPH_HEIGHT: f64 = 640.0;
/// Explorer search results at most.
const SEARCH_RESULTS: usize = 50;

/// What the main area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Graph,
    Read,
    Edit,
    Review,
    New,
    Folder,
}
/// `GET /knowledge`: the selected note, the main view, the explorer search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    doc: Option<String>,
    view: View,
    query: String,
    saved: Option<u64>,
    folder: String,
}
impl Default for Request {
    fn default() -> Self {
        Self {
            doc: None,
            view: View::Graph,
            query: String::new(),
            saved: None,
            folder: String::new(),
        }
    }
}
impl Request {
    /// One note in the editor, as the legacy draft view opens it.
    pub(crate) fn edit(doc: &str) -> Self {
        Self {
            doc: Some(doc.to_owned()),
            view: View::Edit,
            ..Self::default()
        }
    }
}
impl From<&HashMap<String, String>> for Request {
    fn from(query: &HashMap<String, String>) -> Self {
        let doc = query.get("doc").filter(|d| !d.is_empty()).cloned();
        let saved = query.get("saved").and_then(|s| s.parse().ok());
        let view = match (query.get("mode").map(String::as_str), &doc, saved) {
            (Some("review"), ..) => View::Review,
            (Some("new"), ..) => View::New,
            (Some("folder"), ..) => View::Folder,
            (Some("graph"), ..) => View::Graph,
            (Some("edit"), Some(_), _) | (_, Some(_), Some(_)) => View::Edit,
            (_, Some(_), None) => View::Read,
            (_, None, _) => View::Graph,
        };
        Self {
            doc,
            view,
            query: query.get("q").map(|q| q.trim().to_owned()).unwrap_or_default(),
            saved,
            folder: query.get("folder").cloned().unwrap_or_default(),
        }
    }
}
/// A pending note proposal, as the explorer marks it.
struct Pending {
    index: usize,
    name: Name,
    update: bool,
    folder: String,
}
/// A Knowledge page, copied out of state so it renders after the state lock.
pub(crate) struct Page {
    documents: Vec<Part<Document>>,
    request: Request,
    /// The review page, when that is the view.
    review: Option<crate::collective::Page>,
    pending: Vec<Pending>,
    /// Pending proposals of any kind, for the Review count.
    waiting: usize,
    folders: Vec<String>,
}
fn link(doc: &Document, view: &str) -> String {
    format!("/knowledge?doc={}{view}", escape(&doc.id))
}
impl Page {
    pub(crate) fn interactive(&self) -> bool {
        self.request.view == View::Graph && !self.documents.is_empty()
    }
    pub(crate) fn of(
        documents: &[Part<Document>],
        collective: &crate::collective::Collective,
        request: Request,
    ) -> Self {
        let pending: Vec<Pending> = collective
            .proposals
            .iter()
            .enumerate()
            .filter(|(_, p)| p.status == crate::collective::ProposalStatus::Pending)
            .filter_map(|(index, p)| {
                let note = p.note.as_ref()?;
                Some(Pending {
                    index,
                    name: Name::of(&note.title)?,
                    update: note.base != Base::New,
                    folder: note
                        .folder
                        .clone()
                        .unwrap_or_else(|| folders::kind_path(Note::parse(&note.body).kind).to_owned()),
                })
            })
            .collect();
        let explicit: Vec<String> = pending.iter().map(|p: &Pending| p.folder.clone()).collect();
        let folders = folders::paths(documents, &explicit);
        Self {
            documents: documents.to_vec(),
            folders,
            review: (request.view == View::Review).then(|| collective.review()),
            waiting: collective
                .proposals
                .iter()
                .filter(|p| p.status == crate::collective::ProposalStatus::Pending)
                .count(),
            request,
            pending,
        }
    }
    pub(crate) fn with_folders(mut self, explicit: &[String]) -> Self {
        self.folders.extend(explicit.iter().cloned());
        self.folders = folders::paths(&self.documents, &self.folders);
        self
    }
    pub(crate) fn render(&self) -> String {
        let documents = self.documents.as_slice();
        let entries = entries(documents);
        let index = Index::of(&entries);
        let selected = self
            .request
            .doc
            .as_ref()
            .and_then(|id| documents.iter().position(|d| &d.id == id));
        let main = match self.request.view {
            View::Graph => graph(documents, &index, selected),
            View::Review => format!(
                "<div class='vault-pad'>{}</div>",
                self.review
                    .as_ref()
                    .map(crate::collective::Page::render)
                    .unwrap_or_default()
            ),
            View::New => format!("<div class='vault-pad'>{}</div>", editor(None, None, &self.request.folder, &self.folders)),
            View::Folder => format!("<div class='vault-pad'><h2>New folder</h2><form class='folder-editor' method='post' action='/knowledge/folders/new'><label>Folder path<input name='folder' maxlength='240' value='{}' placeholder='Projects/Control' required></label><p class='muted'>Use / for nested groups. Folders organize notes inside Control.</p><button class='primary'>Create folder</button></form></div>", escape(&self.request.folder)),
            View::Read | View::Edit => match selected {
                Some(at) => self.note(documents, &index, at),
                None => "<div class='vault-pad'><div class='empty'>Note not found. Choose one from the explorer.</div></div>".into(),
            },
        };
        format!(
            "<div class='vault'>{}<section class='vault-main'>{}{main}</section></div>",
            self.explorer(documents, &entries, selected),
            self.bar(documents, selected)
        )
    }
    /// The left pane: search, views and the notes by type.
    fn explorer(&self, documents: &[Part<Document>], entries: &[Entry<'_>], selected: Option<usize>) -> String {
        let query = &self.request.query;
        let hits = Query::parse(query)
            .ok()
            .map(|q| control_knowledge::search::search(entries, &q, SEARCH_RESULTS));
        let snippet = |at: usize| {
            hits.as_ref()
                .and_then(|hits| hits.iter().find(|h| h.index == at))
                .map(|h| format!("<small>{}</small>", escape(&h.snippet)))
        };
        let shown = |at: usize| hits.as_ref().is_none_or(|hits| hits.iter().any(|hit| hit.index == at));
        let current = |view: View| {
            if self.request.view == view {
                " aria-current='page'"
            } else {
                ""
            }
        };
        let mut html = format!(
            "<aside class='vault-explorer' aria-label='Notes'><div class='knowledge-heading'><h2>Knowledge</h2><div class='knowledge-create'><a class='add-note' href='/knowledge?mode=folder' aria-label='Create a folder' title='New folder'><svg width='18' height='18' viewBox='0 0 20 20' aria-hidden='true'><path d='M2 5H8L10 8H18V17H2ZM7 12H13M10 9V15' fill='none' stroke='currentColor' stroke-width='1.4'/></svg></a><a class='add-note' href='/knowledge?mode=new' aria-label='Create a note' title='New note'>+</a></div></div><form class='vault-search' method='get' action='/knowledge' role='search'><input type='search' name='q' value='{}' maxlength='200' placeholder='Search notes' aria-label='Search notes'></form><div class='vault-views'><a href='/knowledge?mode=graph'{}>◎ Graph</a><a href='/knowledge?mode=review'{}>✓ Review{}</a></div>",
            escape(query),
            current(View::Graph),
            current(View::Review),
            if self.waiting > 0 {
                format!(" <span class='count'>{}</span>", self.waiting)
            } else {
                String::new()
            }
        );
        if let Some(hits) = &hits {
            html.push_str(&format!(
                "<p class='vault-found'>{} {} for “{}” · <a href='/knowledge'>clear</a></p>",
                hits.len(),
                if hits.len() == 1 { "note" } else { "notes" },
                escape(query)
            ));
        } else if !query.is_empty() {
            html.push_str("<p class='vault-found'>Use 1–8 words, at most 200 characters.</p>");
        }
        let mut grouped = documents.iter().enumerate().filter(|(at, _)| shown(*at)).fold(
            BTreeMap::<&str, Vec<(usize, &Document)>>::new(),
            |mut groups, (at, doc)| {
                groups.entry(folders::path(doc)).or_default().push((at, doc));
                groups
            },
        );
        let counts = grouped
            .iter()
            .flat_map(|(path, notes)| {
                control_knowledge::Folder::of(path).into_iter().flat_map(move |folder| {
                    folder
                        .ancestors()
                        .map(|path| (path.to_owned(), notes.len()))
                        .collect::<Vec<_>>()
                })
            })
            .fold(BTreeMap::<String, usize>::new(), |mut counts, (path, count)| {
                *counts.entry(path).or_default() += count;
                counts
            });
        let expanded: HashSet<String> = selected
            .map(|at| folders::path(&documents[at]))
            .or_else(|| (!self.request.folder.is_empty()).then_some(self.request.folder.as_str()))
            .and_then(control_knowledge::Folder::of)
            .map(|folder| folder.ancestors().map(str::to_owned).collect())
            .unwrap_or_default();
        let mut open = 0;
        for folder in &self.folders {
            let depth = folder.matches('/').count();
            if hits.is_some() && !counts.contains_key(folder) {
                continue;
            }
            while open > depth {
                html.push_str("</details>");
                open -= 1;
            }
            let mut notes = grouped.remove(folder.as_str()).unwrap_or_default();
            notes.sort_by_key(|(_, d)| d.title.to_lowercase());
            let proposed: Vec<&Pending> = self
                .pending
                .iter()
                .filter(|p| !p.update && hits.is_none() && p.folder == *folder)
                .collect();
            let name = folder.rsplit('/').next().unwrap_or(folder);
            let name = if depth == 0 {
                Kind::parse(name).map_or_else(
                    || {
                        if name == "notes" {
                            "Notes".to_owned()
                        } else {
                            name.to_owned()
                        }
                    },
                    |kind| label(kind).to_owned(),
                )
            } else {
                name.to_owned()
            };
            let open_attr = if hits.is_some() || expanded.contains(folder) {
                " open"
            } else {
                ""
            };
            html.push_str(&format!(
                "<details class='vault-folder'{open_attr}><summary>{} <small>{}</small><a class='folder-add' href='{}' aria-label='Create a note in {}' title='New note in this folder'>+</a></summary>",
                escape(&name), counts.get(folder).copied().unwrap_or_default(), escape(&folders::link("new", folder)), escape(folder)
            ));
            open += 1;
            for (at, doc) in notes {
                let name = Name::of(&doc.title);
                let marked = self.pending.iter().any(|p| p.update && Some(&p.name) == name.as_ref());
                html.push_str(&format!(
                    "<a href='{}'{}{}><span class='file'>{}</span>{}{}</a>",
                    link(doc, ""),
                    if selected == Some(at) {
                        " aria-current='page'"
                    } else {
                        ""
                    },
                    Note::parse(&doc.body)
                        .description
                        .map(|d| format!(" title='{}'", escape(d)))
                        .unwrap_or_default(),
                    escape(doc.title.strip_suffix(".md").unwrap_or(&doc.title)),
                    if marked {
                        "<span class='pending-mark' title='Update proposed'>●</span>"
                    } else {
                        ""
                    },
                    snippet(at).unwrap_or_default()
                ));
            }
            for p in proposed {
                html.push_str(&format!(
                    "<a class='proposed' href='/knowledge?mode=review#proposal-{}'><span class='file'>{}</span><span class='pending-mark'>proposed</span></a>",
                    p.index,
                    escape(p.name.as_str())
                ));
            }
        }
        while open > 0 {
            html.push_str("</details>");
            open -= 1;
        }
        if documents.is_empty() && self.pending.is_empty() {
            html.push_str("<p class='muted'>No notes yet.</p>");
        }
        html.push_str("<p class='vault-foot'>Each DM keeps its own Memory Tree: open a <a href='/dms'>DM</a> → Memory.</p></aside>");
        html
    }
    /// The main area's path and view toggle.
    fn bar(&self, documents: &[Part<Document>], selected: Option<usize>) -> String {
        let doc = selected.map(|at| &documents[at]);
        let crumbs = match (self.request.view, doc) {
            (View::Review, _) => "Review".to_owned(),
            (View::New, _) => "New note".to_owned(),
            (View::Folder, _) => "New folder".to_owned(),
            (_, Some(doc)) => format!(
                "{} / <b>{}</b>",
                escape(folders::path(doc)),
                escape(doc.title.strip_suffix(".md").unwrap_or(&doc.title))
            ),
            (_, None) => format!("Graph · {} notes", documents.len()),
        };
        let toggle = doc.map_or_else(String::new, |doc| {
            [
                (View::Graph, "Graph", "&mode=graph"),
                (View::Read, "Note", ""),
                (View::Edit, "Edit", "&mode=edit"),
            ]
            .iter()
            .map(|(view, name, query)| {
                format!(
                    "<a href='{}'{}>{name}</a>",
                    link(doc, query),
                    if self.request.view == *view {
                        " aria-current='page'"
                    } else {
                        ""
                    }
                )
            })
            .collect::<String>()
        });
        let zoom = if self.request.view == View::Graph {
            "<div class='canvas-controls' data-canvas-controls='knowledge-graph' role='group' aria-label='Graph zoom' hidden></div>"
        } else {
            ""
        };
        format!(
            "<div class='vault-bar'><span class='crumbs'>{crumbs}</span><nav class='vault-toggle' aria-label='View'>{toggle}</nav>{zoom}</div>"
        )
    }
    /// A note read or edited, beside its links.
    fn note(&self, documents: &[Part<Document>], index: &Index, at: usize) -> String {
        let doc = &documents[at];
        let main = if self.request.view == View::Edit {
            let saved = (self.request.saved == Some(doc.revision)).then(|| {
                format!(
                    "<div id='saved' class='save-confirmation' role='status'>✓ Saved {} · revision {}</div>",
                    escape(&doc.title),
                    doc.revision
                )
            });
            format!(
                "{}{}",
                saved.unwrap_or_default(),
                editor(Some(doc), None, "", &self.folders)
            )
        } else {
            format!(
                "{}<details class='note-move'><summary>Move to folder</summary><form method='post' action='/knowledge/move'><input type='hidden' name='id' value='{}'><input type='hidden' name='revision' value='{}'>{}<button class='primary'>Move note</button></form></details>",
                read(documents, index, doc),
                escape(&doc.id),
                doc.revision,
                folders::picker(doc.folder.as_deref().unwrap_or(""), &self.folders)
            )
        };
        format!(
            "<div class='note-pane'><div class='note-main'>{main}</div>{}</div>",
            self.links(documents, index, at)
        )
    }
    /// The selected note's outgoing links, backlinks and pending proposals.
    fn links(&self, documents: &[Part<Document>], index: &Index, at: usize) -> String {
        let outgoing: String = index
            .links(at)
            .iter()
            .map(|target| match target {
                Target::Entry(to) => format!(
                    "<a href='{}'>↗ {}</a>",
                    link(&documents[*to], ""),
                    escape(&documents[*to].title)
                ),
                Target::Unresolved(name) => {
                    format!(
                        "<span class='unresolved' title='No note has this name yet'>◌ {}</span>",
                        escape(name.as_str())
                    )
                }
            })
            .collect();
        let incoming: String = index
            .backlinks(at)
            .map(|from| {
                format!(
                    "<a href='{}'>↙ {}</a>",
                    link(&documents[from], ""),
                    escape(&documents[from].title)
                )
            })
            .collect();
        let name = Name::of(&documents[at].title);
        let pending: String = self
            .pending
            .iter()
            .filter(|p| Some(&p.name) == name.as_ref())
            .map(|p| {
                format!(
                    "<a href='/knowledge?mode=review#proposal-{}'>● Update proposed · review</a>",
                    p.index
                )
            })
            .collect();
        let section = |title: &str, body: String| {
            if body.is_empty() {
                format!("<h3>{title}</h3><p class='muted'>None</p>")
            } else {
                format!("<h3>{title}</h3>{body}")
            }
        };
        format!(
            "<aside class='note-links' aria-label='Links'>{}{}{}</aside>",
            section("Links", outgoing),
            section("Backlinks", incoming),
            if pending.is_empty() {
                String::new()
            } else {
                format!("<h3>Pending</h3>{pending}")
            }
        )
    }
}
fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::User => "User",
        Kind::Feedback => "Feedback",
        Kind::Project => "Project",
        Kind::Reference => "Reference",
    }
}
/// A note's rendered reading view.
fn read(documents: &[Part<Document>], index: &Index, doc: &Document) -> String {
    let note = Note::parse(&doc.body);
    let saved = doc
        .saved_at
        .map(|stamp| format!(" · saved {}", crate::usage::day_label(stamp)))
        .unwrap_or_default();
    let props = format!(
        "<p class='note-props'>{}{}<span>revision {}{saved}</span></p>",
        note.kind
            .map(|k| format!("<span class='tag'>{}</span>", k.as_str()))
            .unwrap_or_default(),
        note.description
            .map(|d| format!("<span class='description'>{}</span>", escape(d)))
            .unwrap_or_default(),
        doc.revision
    );
    let body: String = control_knowledge::markdown::blocks(note.content)
        .iter()
        .map(|block| render_block(documents, index, block))
        .collect();
    format!(
        "<article class='note-view'><h1 class='note-title'>{}</h1>{props}<div class='note-body'>{}</div></article>",
        escape(doc.title.strip_suffix(".md").unwrap_or(&doc.title)),
        if body.is_empty() {
            "<p class='muted'>Empty note.</p>".to_owned()
        } else {
            body
        }
    )
}
fn render_block(documents: &[Part<Document>], index: &Index, block: &Block) -> String {
    let spans = |inlines: &[Inline]| render_inline(documents, index, inlines);
    match block {
        Block::Heading(level, text) => {
            let tag = (level + 1).min(6);
            format!("<h{tag}>{}</h{tag}>", spans(text))
        }
        Block::Paragraph(text) => format!("<p>{}</p>", spans(text)),
        Block::Item(depth, text) => format!("<p class='md-item d{}'>{}</p>", depth.min(&3), spans(text)),
        Block::Quote(text) => format!("<blockquote>{}</blockquote>", spans(text)),
        Block::Code(code) => format!("<pre><code>{}</code></pre>", escape(code)),
        Block::Rule => "<hr>".into(),
    }
}
fn render_inline(documents: &[Part<Document>], index: &Index, inlines: &[Inline]) -> String {
    inlines
        .iter()
        .map(|inline| match inline {
            Inline::Text(text) => escape(text),
            Inline::Code(code) => format!("<code>{}</code>", escape(code)),
            Inline::Strong(text) => format!("<strong>{}</strong>", escape(text)),
            Inline::Link(name, label) => match index.find(name) {
                Some(at) => format!(
                    "<a class='wikilink' href='{}'>{}</a>",
                    link(&documents[at], ""),
                    escape(label)
                ),
                None => format!(
                    "<span class='wikilink unresolved' title='No note has this name yet'>{}</span>",
                    escape(label)
                ),
            },
        })
        .collect()
}
/// The whole graph, the selected note and its neighbours highlighted.
fn graph(documents: &[Part<Document>], index: &Index, selected: Option<usize>) -> String {
    if documents.is_empty() {
        return "<div class='vault-pad'><div class='empty'>Create a note to begin. Connect notes with [[note name]].</div></div>".into();
    }
    let drawing = control_knowledge::graph::draw(index, GRAPH_NODES);
    let at = |p: &control_knowledge::graph::Point| (p.x * GRAPH_WIDTH, p.y * GRAPH_HEIGHT);
    let focus = selected.and_then(|s| drawing.nodes.iter().position(|(n, _)| *n == Node::Entry(s)));
    let near =
        |i: usize| focus.is_some_and(|f| drawing.edges.iter().any(|&(a, b)| (a, b) == (f, i) || (a, b) == (i, f)));
    let degree = |i: usize| drawing.edges.iter().filter(|&&(a, b)| a == i || b == i).count();
    let edges: String = drawing
        .edges
        .iter()
        .map(|&(a, b)| {
            let ((x1, y1), (x2, y2)) = (at(&drawing.nodes[a].1), at(&drawing.nodes[b].1));
            let class = if focus.is_some_and(|f| f == a || f == b) {
                " class='lit'"
            } else {
                ""
            };
            format!("<line{class} x1='{x1:.1}' y1='{y1:.1}' x2='{x2:.1}' y2='{y2:.1}'/>")
        })
        .collect();
    let nodes: String = drawing
        .nodes
        .iter()
        .enumerate()
        .map(|(i, (node, point))| {
            let (x, y) = at(point);
            let r = 5.0 + 1.5 * degree(i).min(8) as f64;
            match node {
                Node::Entry(e) => {
                    let doc = &documents[*e];
                    let name = doc.title.strip_suffix(".md").unwrap_or(&doc.title);
                    let class = if focus == Some(i) {
                        " class='selected'"
                    } else if near(i) {
                        " class='near'"
                    } else {
                        ""
                    };
                    format!(
                        "<a href='{}'{class}><title>{}</title><circle cx='{x:.1}' cy='{y:.1}' r='{r:.1}'/><text x='{x:.1}' y='{:.1}'>{}</text></a>",
                        link(doc, ""),
                        escape(&Note::parse(&doc.body).description.map_or_else(|| name.to_owned(), |d| format!("{name} — {d}"))),
                        y + r + 14.0,
                        escape(&name.chars().take(28).collect::<String>())
                    )
                }
                Node::Ghost(name) => format!(
                    "<g class='ghost'><title>{} · no note yet</title><circle cx='{x:.1}' cy='{y:.1}' r='4.5'/><text x='{x:.1}' y='{:.1}'>{}</text></g>",
                    escape(name.as_str()),
                    y + 18.0,
                    escape(&name.as_str().chars().take(28).collect::<String>())
                ),
            }
        })
        .collect();
    let ghosts = drawing
        .nodes
        .iter()
        .filter(|(n, _)| matches!(n, Node::Ghost(_)))
        .count();
    let hidden = if drawing.hidden > 0 {
        format!(
            " · the {GRAPH_NODES} most linked are drawn; {} more are in the explorer",
            drawing.hidden
        )
    } else {
        String::new()
    };
    format!(
        "<div class='graph-frame' id='knowledge-graph' data-canvas='center' data-canvas-grid role='region' aria-label='Knowledge graph canvas' tabindex='0'><svg class='knowledge-graph' viewBox='0 0 {GRAPH_WIDTH} {GRAPH_HEIGHT}' role='img' aria-label='Knowledge graph'><g class='edges'>{edges}</g><g class='nodes'>{nodes}</g></svg></div><p class='graph-hint'>{} notes · {} links · {ghosts} unresolved{hidden}. Select a note to read it. Drag to pan; scroll or pinch to zoom.</p>",
        documents.len(),
        drawing.edges.len()
    )
}
#[cfg(test)]
pub(crate) fn render(
    documents: &[Part<Document>],
    collective: &crate::collective::Collective,
    request: Request,
) -> String {
    Page::of(documents, collective, request).render()
}
pub(crate) const PAGE: crate::Read<(Request, crate::Sidebar), (Page, crate::Sidebar, crate::navigation::SidebarDms)> =
    crate::Read {
        view: |state, (request, sidebar)| {
            (
                Page::of(&state.documents, &state.collective, request).with_folders(&state.note_folders),
                sidebar,
                crate::navigation::SidebarDms::of(state, ""),
            )
        },
        render: |(page, sidebar, dms)| {
            let body = crate::shell_with_dms("knowledge-page", &page.render(), sidebar, &dms);
            let (body, policy) = if page.interactive() {
                (crate::web_assets::with_client(&body), control_http::Policy::Client)
            } else {
                (body, control_http::Policy::Page)
            };
            crate::Reply {
                status: "200 OK",
                mime: "text/html; charset=utf-8",
                body,
                extra: String::new(),
                policy,
            }
        },
    };
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle(
    state: &mut State,
    mut save: impl crate::store::Save,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: &[u8],
    sidebar: crate::Sidebar,
) -> Option<crate::server::routes::Response> {
    use crate::server::routes::Response;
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
            return Some(Response::built(
                status,
                "application/json",
                value.to_string().as_bytes(),
                "",
                control_http::Policy::Page,
            ));
        }
        let response = match result {
            Ok(()) => Response::built(
                "303 See Other",
                "text/html; charset=utf-8",
                b"",
                "Location: /knowledge?mode=review\r\n",
                control_http::Policy::Page,
            ),
            Err(message) => Response::built(
                status(message),
                "text/html; charset=utf-8",
                crate::error_page(message, "/knowledge?mode=review").as_bytes(),
                "",
                control_http::Policy::Page,
            ),
        };
        return Some(response);
    }
    if path == "/knowledge" && method == "GET" {
        // The server serves this before taking the lock; a caller holding
        // state gets the same bytes.
        return Some(PAGE.reply(state, (Request::from(query), sidebar)).into_response());
    }
    if method == "POST" && ["/knowledge/folders/new", "/knowledge/move"].contains(&path) {
        let fields = crate::fields(&String::from_utf8_lossy(body));
        let edit = if path == "/knowledge/folders/new" {
            Ok(folders::Edit::Create {
                path: fields.get("folder").cloned().unwrap_or_default(),
            })
        } else {
            fields
                .get("revision")
                .and_then(|value| value.parse().ok())
                .ok_or("Read the note's current revision before moving it.")
                .map(|revision| folders::Edit::Move {
                    id: fields.get("id").cloned().unwrap_or_default(),
                    revision,
                    folder: Some(fields.get("folder").cloned().unwrap_or_default()),
                })
        };
        let result = edit.and_then(|edit| folders::commit(state, edit, |state| save.save(state)));
        let response = match result {
            Ok(folder) => {
                let location = if path == "/knowledge/move" {
                    format!("/knowledge?doc={}", escape(fields.get("id").map_or("", String::as_str)))
                } else {
                    folders::link("new", &folder)
                };
                Response::built(
                    "303 See Other",
                    "text/html; charset=utf-8",
                    b"",
                    &format!("Location: {location}\r\n"),
                    control_http::Policy::Page,
                )
            }
            Err(error) => Response::built(
                "409 Conflict",
                "text/html; charset=utf-8",
                crate::error_page(error, "/knowledge").as_bytes(),
                "",
                control_http::Policy::Page,
            ),
        };
        return Some(response);
    }
    if ["/knowledge/save", "/save"].contains(&path) && method == "POST" {
        let mut fields = crate::fields(&String::from_utf8_lossy(body));
        if path == "/save" {
            let Some(doc) = state.documents.iter().find(|d| d.id == "scratchpad") else {
                return Some(Response::built(
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    b"No draft to save.",
                    "",
                    control_http::Policy::Page,
                ));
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
        let response = match save_with(state, &fields, |state| save.save(state)) {
            Ok(id) => {
                let revision = state.documents.iter().find(|d| d.id == id).unwrap().revision;
                Response::built(
                    "303 See Other",
                    "text/html; charset=utf-8",
                    b"",
                    &format!("Location: /knowledge?doc={id}&saved={revision}#saved\r\n"),
                    control_http::Policy::Page,
                )
            }
            Err(message) => {
                let content = format!(
                    "<h2>Save needs attention</h2><p class='save-error' role='alert'>{}</p><a href='/knowledge'>Open current notes ↗</a>{}",
                    escape(message),
                    editor(
                        None,
                        Some(&fields),
                        "",
                        &folders::paths(&state.documents, &state.note_folders)
                    )
                );
                let dms = crate::navigation::SidebarDms::of(state, "");
                Response::built(
                    "409 Conflict",
                    "text/html; charset=utf-8",
                    crate::shell_with_dms("knowledge-page", &content, sidebar, &dms).as_bytes(),
                    "",
                    control_http::Policy::Page,
                )
            }
        };
        return Some(response);
    }
    None
}

#[cfg(test)]
mod tests;
