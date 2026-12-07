//! Bounded knowledge projections and checkpointed proposals. Only the operator
//! review surface can admit a proposal; a worker never edits accepted records.
//! Names, links, backlinks and search come from `control-knowledge`; this
//! module turns tool arguments into its inputs and its answers into JSON.
use crate::runtime::RunStatus;
use crate::{
    State,
    collective::{Knowledge, ProposalStatus},
    identity::{self, Actor},
    knowledge::{Base, NoteChange},
};
use control_knowledge::{Entry, Index, Kind, Name, Note, Query, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;

pub(crate) const MAX_PROPOSALS: usize = 256;
// Folder prefixes plus Unicode-normalized note names must round-trip from listings.
const NOTE_LOOKUP_CHARS: usize = 512;
#[derive(Clone, Serialize, Deserialize)]
pub struct Source {
    pub actor: Actor,
    pub chat: String,
    pub run: Option<String>,
    pub attempt: Option<String>,
    pub nonce: String,
    pub lenses: Vec<control_context::LensVersion>,
    pub documents: Vec<(String, u64)>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    claim: String,
    evidence: String,
    scope: String,
    validity: String,
    chat: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteProposal {
    note: NoteFields,
    reason: String,
    base_revision: Option<u64>,
    chat: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatNoteProposal {
    name: String,
    body: String,
    description: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    folder: Option<String>,
    reason: String,
    base_revision: Option<u64>,
    chat: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteFields {
    name: String,
    body: String,
    description: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    folder: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    id: Option<String>,
    name: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(rename = "type")]
    kind: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
    folder: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposals {
    status: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

/// The knowledge tools, one name each.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Search,
    Read,
    Lookup,
    List,
    Proposals,
    Propose,
    Folders,
    CreateFolder,
    Move,
}
impl Tool {
    /// Dotted operator names and worker spellings.
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "control.knowledge.search" | "control_knowledge_search" => Self::Search,
            "control.knowledge.read" | "control_knowledge_read" => Self::Read,
            "control.knowledge.lookup" | "control_knowledge_lookup" => Self::Lookup,
            "control.knowledge.list" => Self::List,
            "control.knowledge.proposals" => Self::Proposals,
            "control.knowledge.propose" | "control_knowledge_propose" => Self::Propose,
            "control.knowledge.folders" => Self::Folders,
            "control.knowledge.folder.create" => Self::CreateFolder,
            "control.knowledge.move" => Self::Move,
            _ => return None,
        })
    }
    /// Offered to workers as well as the operator.
    fn worker(self) -> bool {
        match self {
            Self::Search | Self::Read | Self::Lookup | Self::Propose => true,
            Self::List | Self::Proposals | Self::Folders | Self::CreateFolder | Self::Move => false,
        }
    }
}

const TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "control.knowledge.search",
            "description": concat!(
                "Search admitted claims and notes, best match first: every word must appear in the title, ",
                "description or body. Workers see their captured lens documents; ordinary notes are not verified ",
                "facts. At most 10 results, each with a snippet."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 200},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 10}
                },
                "required": ["query"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "control.knowledge.read",
            "description": concat!(
                "Read an admitted claim or note by search result ID, or a note by name. Text is paged in Unicode ",
                "characters, at most 4000 per call. Notes are not verified facts."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "maxLength": 200},
                    "name": {"type": "string", "maxLength": NOTE_LOOKUP_CHARS},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 4000}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "control.knowledge.lookup",
            "description": concat!(
                "Find a note by exact name (name, name.md, type/name or document:ID) with its [[links]] (unresolved ",
                "ones marked) and backlinks: the notes that link to it, even before it exists."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string", "minLength": 1, "maxLength": NOTE_LOOKUP_CHARS}},
                "required": ["name"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "control.knowledge.list",
            "description": "List notes by virtual folder/name (defaulting to type/name), with title, type, description, revision, saved time and link counts. Optional folder includes descendants. Pages hold up to 200 notes, plus pending proposals.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "type": {"type": "string", "enum": ["user", "feedback", "project", "reference", "none"]},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                    "folder": {"type": "string", "maxLength": 240}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "control.knowledge.proposals",
            "description": "List the local operator caller's knowledge proposals, newest first, with the operator's decision (pending, accepted or rejected).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["pending", "accepted", "rejected"]},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "control.knowledge.propose",
            "description": concat!(
                "Propose knowledge for operator review: either one verified claim (claim, evidence, scope, validity) ",
                "or a note (nested note or flat name/body, Markdown with [[name]] links, optional description, type and folder; reason; ",
                "base_revision to update an existing note, which must be current). Pending until the operator reviews ",
                "it; returns at once, so carry on. Nothing is written until the operator accepts, and an accepted ",
                "update of a note that changed meanwhile is refused. Local MCP callers may name their own local ",
                "operator chat ID (default: the Decisions DM); workers use their bound chat."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "claim": {"type": "string", "minLength": 1, "maxLength": 280},
                    "evidence": {"type": "string", "minLength": 1, "maxLength": 1000},
                    "scope": {"type": "string", "minLength": 1, "maxLength": 300},
                    "validity": {"type": "string", "minLength": 1, "maxLength": 300},
                    "name": {"type": "string", "minLength": 1, "maxLength": 80},
                    "body": {"type": "string", "maxLength": crate::knowledge::BODY_CHARS},
                    "description": {"type": "string", "maxLength": 300},
                    "type": {"type": "string", "enum": TYPES},
                    "folder": {"type": "string", "maxLength": 240},
                    "note": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "minLength": 1, "maxLength": 80},
                            "body": {"type": "string", "maxLength": crate::knowledge::BODY_CHARS},
                            "description": {"type": "string", "maxLength": 300},
                            "type": {"type": "string", "enum": TYPES},
                            "folder": {"type": "string", "maxLength": 240, "description": "Virtual folder path; empty returns to type grouping. Omit on update to preserve the folder."}
                        },
                        "required": ["name", "body"],
                        "additionalProperties": false
                    },
                    "reason": {"type": "string", "minLength": 1, "maxLength": 1000},
                    "base_revision": {"type": "integer", "minimum": 1},
                    "chat": {"type": "string", "maxLength": 128}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false}
        }),
        json!({"name":"control.knowledge.folders","description":"List virtual note folders, including empty folders and ancestor paths. Does not expose host directories.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true}}),
        json!({"name":"control.knowledge.folder.create","description":"Create a virtual note folder, including missing parent groups. Does not create host directories or grant file access.","inputSchema":{"type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":240}},"required":["path"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false}}),
        json!({"name":"control.knowledge.move","description":"Move a saved note to a virtual folder using its exact revision. Its ID, title, body and links stay intact. Empty folder returns to type grouping.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"revision":{"type":"integer","minimum":1},"folder":{"type":"string","maxLength":240}},"required":["id","revision","folder"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false}}),
    ]
}
/// The definitions a worker is offered.
pub(crate) fn schema(name: &str) -> Value {
    definitions()
        .into_iter()
        .find(|definition| definition["name"] == name)
        .expect("known knowledge tool")["inputSchema"]
        .clone()
}
pub fn worker_definitions() -> Vec<Value> {
    definitions()
        .into_iter()
        .filter(|d| d["name"].as_str().and_then(Tool::of).is_some_and(Tool::worker))
        .collect()
}
/// The knowledge tools that only read.
pub fn reads(name: &str) -> bool {
    Tool::of(name).is_some_and(|tool| {
        matches!(
            tool,
            Tool::Search | Tool::Read | Tool::Lookup | Tool::List | Tool::Proposals
        )
    })
}
pub fn known(name: &str) -> bool {
    Tool::of(name).is_some()
}

/// A note or claim a caller can read.
struct Record<'a> {
    id: String,
    title: &'a str,
    body: &'a str,
    revision: Option<u64>,
    saved_at: Option<u64>,
    admitted: bool,
    folder: Option<&'a str>,
}
impl Record<'_> {
    fn entry(&self) -> Entry<'_> {
        Entry {
            title: self.title,
            body: self.body,
        }
    }
}
/// The notes a caller reads: a run's captured documents, or else the current ones.
fn notes<'a>(
    documents: &'a [control_journal::snapshot::Part<crate::knowledge::Document>],
    run: Option<&'a crate::runtime::Run>,
) -> Vec<Record<'a>> {
    let captured = run
        .and_then(|run| run.context.as_ref())
        .into_iter()
        .flat_map(|context| context.documents.iter())
        .map(|doc| Record {
            id: format!("document:{}", doc.id),
            title: &doc.title,
            body: &doc.body,
            revision: Some(doc.revision),
            saved_at: None,
            admitted: false,
            folder: None,
        });
    let local = documents.iter().filter(move |_| run.is_none()).map(|doc| Record {
        id: format!("document:{}", doc.id),
        title: &doc.title,
        body: &doc.body,
        revision: Some(doc.revision),
        saved_at: doc.saved_at,
        admitted: false,
        folder: doc.folder.as_deref(),
    });
    captured.chain(local).collect()
}
/// Accepted claims; note proposals live on as the notes they wrote.
fn claims(proposals: &[Knowledge]) -> impl Iterator<Item = Record<'_>> {
    proposals
        .iter()
        .enumerate()
        .filter(|(_, p)| p.status == ProposalStatus::Accepted && p.note.is_none())
        .map(|(index, p)| Record {
            id: format!("claim:{index}"),
            title: &p.claim,
            body: &p.claim,
            revision: None,
            saved_at: None,
            admitted: true,
            folder: None,
        })
}
fn clipped(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
/// A note's tree path: its type as the folder, then its name.
fn path(kind: Option<Kind>, name: &Name) -> String {
    format!("{}/{}", kind.map_or("notes", Kind::as_str), name.as_str())
}
/// The fields every note answer carries.
fn summary(record: &Record<'_>) -> Value {
    let note = Note::parse(record.body);
    let name = Name::of(record.title);
    json!({
        "id": record.id,
        "name": name.as_ref().map(Name::as_str),
        "title": clipped(record.title, 280),
        "path": name.as_ref().map(|n| record.folder.map_or_else(|| path(note.kind, n), |folder| format!("{folder}/{}", n.as_str()))),
        "type": note.kind.map(Kind::as_str),
        "description": note.description.map(|d| clipped(d, 300)),
        "revision": record.revision,
        "updated": record.saved_at,
    })
}
/// The note a lookup names: `name`, `name.md`, `type/name` or `document:ID`.
fn find<'a>(notes: &'a [Record<'a>], index: &Index, text: &str) -> Result<(Name, Option<usize>), &'static str> {
    if text.starts_with("document:") {
        let at = notes.iter().position(|n| n.id == text).ok_or("Note not found")?;
        return Ok((Name::of(notes[at].title).ok_or("Note not found")?, Some(at)));
    }
    let name = Name::of(text.rsplit('/').next().unwrap_or(text)).ok_or("Name a note")?;
    let at = index.find(&name).filter(|&at| {
        text.rsplit_once('/').is_none_or(|(folder, _)| {
            folder
                == notes[at]
                    .folder
                    .unwrap_or_else(|| crate::knowledge::folders::kind_path(Note::parse(notes[at].body).kind))
        })
    });
    Ok((name, at))
}
fn page(
    offset: Option<usize>,
    limit: Option<usize>,
    default: usize,
    max: usize,
) -> Result<(usize, usize), &'static str> {
    let limit = limit.unwrap_or(default);
    (1..=max)
        .contains(&limit)
        .then_some((offset.unwrap_or(0), limit))
        .ok_or("Use a limit within the tool's range")
}
/// Proposals `chat` (a run's) or else the local operator made, newest first.
fn own<'a>(proposals: &'a [Knowledge], chat: Option<&'a str>) -> impl Iterator<Item = (usize, &'a Knowledge)> + 'a {
    proposals.iter().enumerate().rev().filter(move |(_, p)| {
        p.source.as_ref().is_some_and(|s| match chat {
            Some(chat) => s.chat == chat && s.run.is_some(),
            None => s.actor == Actor::LocalOperator && s.run.is_none(),
        })
    })
}
fn proposal_json(index: usize, p: &Knowledge) -> Value {
    let mut value = json!({
        "id": format!("claim:{index}"),
        "status": p.status,
        "kind": if p.note.is_some() { "note" } else { "claim" },
        "title": p.claim,
        "chat": p.source.as_ref().map(|s| &s.chat),
    });
    match &p.note {
        Some(note) => {
            value["reason"] = json!(p.evidence);
            value["name"] = json!(Name::of(&note.title).as_ref().map(Name::as_str));
            if let Some(folder) = &note.folder {
                value["folder"] = json!(folder);
            }
            value["base_revision"] = json!(match &note.base {
                Base::New => None,
                Base::Revision { revision, .. } => Some(revision),
            });
        }
        None => value["evidence"] = json!(p.evidence),
    }
    value
}
pub fn read(
    documents: &[control_journal::snapshot::Part<crate::knowledge::Document>],
    proposals: &[Knowledge],
    run: Option<&crate::runtime::Run>,
    name: &str,
    args: &Value,
) -> Result<Value, &'static str> {
    let tool = Tool::of(name)
        .filter(|tool| *tool != Tool::Propose)
        .ok_or("Unknown knowledge read tool")?;
    let notes = notes(documents, run);
    let index = || Index::of(&notes.iter().map(Record::entry).collect::<Vec<_>>());
    match tool {
        Tool::Search => {
            let input: Search =
                serde_json::from_value(args.clone()).map_err(|_| "Expected query and optional limit")?;
            let limit = input.limit.unwrap_or(10);
            if !(1..=10).contains(&limit) {
                return Err("Use a query of 1–200 characters and limit of 1–10");
            }
            let query = Query::parse(&input.query).map_err(|e| e.message())?;
            let claimed: Vec<_> = claims(proposals).collect();
            let all: Vec<&Record<'_>> = notes.iter().chain(&claimed).collect();
            let entries: Vec<_> = all.iter().map(|r| r.entry()).collect();
            let results = control_knowledge::search::search(&entries, &query, limit)
                .into_iter()
                .map(|hit| {
                    let record = all[hit.index];
                    json!({"id":record.id,"title":clipped(record.title, 280),"excerpt":hit.snippet,"score":hit.score,
                        "revision":record.revision,"admitted":record.admitted})
                })
                .collect::<Vec<_>>();
            Ok(json!({"results":results}))
        }
        Tool::Read => {
            let input: Read =
                serde_json::from_value(args.clone()).map_err(|_| "Expected id or name and optional offset/limit")?;
            let offset = input.offset.unwrap_or(0);
            let limit = input.limit.unwrap_or(4000);
            if (input.id.is_none() && input.name.is_none())
                || input.id.as_ref().is_some_and(|id| id.chars().count() > 200)
                || input
                    .name
                    .as_ref()
                    .is_some_and(|name| name.chars().count() > NOTE_LOOKUP_CHARS)
                || offset > 32000
                || !(1..=4000).contains(&limit)
            {
                return Err("Use an ID or name, character offset up to 32000 and limit of 1–4000");
            }
            let claimed: Vec<_> = claims(proposals).collect();
            let record = match (&input.id, &input.name) {
                (Some(id), None) => notes.iter().chain(&claimed).find(|record| &record.id == id),
                (None, Some(name)) => find(&notes, &index(), name)?.1.map(|at| &notes[at]),
                _ => return Err("Use either id or name"),
            }
            .ok_or("Knowledge entry not found in this context")?;
            let mut chars = record.body.chars().skip(offset);
            let body = chars.by_ref().take(limit).collect::<String>();
            let next = chars.next().map(|_| offset + body.chars().count());
            let mut result = json!({"id":record.id,"title":clipped(record.title, 280),"body":body,"revision":record.revision,"admitted":record.admitted,"next_offset":next});
            if !record.admitted {
                let summary = summary(record);
                for key in ["name", "path", "type", "description", "updated"] {
                    result[key] = summary[key].clone();
                }
            }
            if let Some(index) = record.id.strip_prefix("claim:").and_then(|id| id.parse::<usize>().ok()) {
                let proposal = &proposals[index];
                result["evidence"] = json!(clipped(&proposal.evidence, 1000));
                result["scope"] = json!(clipped(&proposal.scope, 300));
                result["validity"] = json!(clipped(&proposal.validity, 300));
                result["source"]=json!(proposal.source.as_ref().map(|source|json!({"actor":source.actor,"chat":source.chat,"run":source.run,"attempt":source.attempt,"lens_count":source.lenses.len(),"document_count":source.documents.len()})));
            }
            Ok(result)
        }
        Tool::Lookup => {
            let input: Lookup = serde_json::from_value(args.clone()).map_err(|_| "Expected name")?;
            if input.name.chars().count() > NOTE_LOOKUP_CHARS {
                return Err("Use a note name or folder-qualified path of at most 512 characters");
            }
            let index = index();
            let (name, at) = find(&notes, &index, &input.name)?;
            let note = |i: usize| json!({"id":notes[i].id,"name":Name::of(notes[i].title).as_ref().map(Name::as_str)});
            let links = at.map_or_else(Vec::new, |at| {
                index
                    .links(at)
                    .iter()
                    .map(|target| match target {
                        Target::Entry(to) => note(*to),
                        Target::Unresolved(missing) => json!({"id":null,"name":missing.as_str()}),
                    })
                    .collect()
            });
            let pending = proposals
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.status == ProposalStatus::Pending
                        && p.note
                            .as_ref()
                            .is_some_and(|n| Name::of(&n.title).as_ref() == Some(&name))
                })
                .map(|(i, _)| format!("claim:{i}"))
                .collect::<Vec<_>>();
            Ok(json!({
                "name": name.as_str(),
                "found": at.map(|at| summary(&notes[at])),
                "links": links,
                "backlinks": index.linking_to(&name).map(note).collect::<Vec<_>>(),
                "pending_proposals": pending,
            }))
        }
        Tool::List => {
            let input: List =
                serde_json::from_value(args.clone()).map_err(|_| "Expected optional type, offset and limit")?;
            let (offset, limit) = page(input.offset, input.limit, 50, 200)?;
            let wanted = match input.kind.as_deref() {
                None => None,
                Some("none") => Some(None),
                Some(kind) => Some(Some(Kind::parse(kind).ok_or("Unknown note type")?)),
            };
            let index = index();
            let folder = input
                .folder
                .as_deref()
                .map(crate::knowledge::folders::selected)
                .transpose()?
                .flatten();
            let mut rows: Vec<(String, Value)> = notes
                .iter()
                .enumerate()
                .filter(|(_, r)| wanted.is_none_or(|kind| Note::parse(r.body).kind == kind))
                .filter(|(_, record)| {
                    folder.as_ref().is_none_or(|folder| {
                        let path = record
                            .folder
                            .unwrap_or_else(|| crate::knowledge::folders::kind_path(Note::parse(record.body).kind));
                        path == folder || path.starts_with(&format!("{folder}/"))
                    })
                })
                .map(|(i, record)| {
                    let mut row = summary(record);
                    row["links"] = json!(index.links(i).len());
                    row["unresolved"] = json!(
                        index
                            .links(i)
                            .iter()
                            .filter_map(|t| match t {
                                Target::Unresolved(n) => Some(n.as_str()),
                                Target::Entry(_) => None,
                            })
                            .collect::<Vec<_>>()
                    );
                    row["backlinks"] = json!(index.backlinks(i).count());
                    (row["path"].as_str().unwrap_or("").to_owned(), row)
                })
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            let total = rows.len();
            let entries: Vec<Value> = rows.into_iter().skip(offset).take(limit).map(|(_, row)| row).collect();
            let next = (offset + entries.len() < total).then_some(offset + entries.len());
            let pending = proposals
                .iter()
                .enumerate()
                .filter(|(_, p)| p.status == ProposalStatus::Pending && p.note.is_some())
                .map(|(i, p)| proposal_json(i, p))
                .collect::<Vec<_>>();
            Ok(json!({"total":total,"offset":offset,"next_offset":next,"entries":entries,"pending":pending}))
        }
        Tool::Proposals => {
            let input: Proposals =
                serde_json::from_value(args.clone()).map_err(|_| "Expected optional status, offset and limit")?;
            let (offset, limit) = page(input.offset, input.limit, 20, 50)?;
            let status = input.status.as_deref().map(ProposalStatus::parse);
            let chat = run.and_then(|run| run.chat_id.as_deref());
            let mine: Vec<_> = own(proposals, chat)
                .filter(|(_, p)| status.as_ref().is_none_or(|s| &p.status == s))
                .collect();
            let total = mine.len();
            let shown = mine
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(i, p)| proposal_json(i, p))
                .collect::<Vec<_>>();
            Ok(json!({"total":total,"offset":offset,"proposals":shown}))
        }
        Tool::Propose | Tool::Folders | Tool::CreateFolder | Tool::Move => Err("Unknown knowledge read tool"),
    }
}

/// A proposal's contents, validated once.
enum Proposed {
    Claim(Proposal),
    Note(NoteChange, String),
}
impl Proposed {
    fn parse(
        documents: &[control_journal::snapshot::Part<crate::knowledge::Document>],
        args: &Value,
    ) -> Result<(Self, Option<String>), &'static str> {
        if args.get("note").is_some() || args.get("name").is_some() || args.get("body").is_some() {
            let input: NoteProposal = if args.get("note").is_some() {
                serde_json::from_value(args.clone())
                    .map_err(|_| "Expected note, reason and optional base_revision/chat")?
            } else {
                let flat: FlatNoteProposal = serde_json::from_value(args.clone()).map_err(
                    |_| "Expected name, body, reason and optional description/type/folder/base_revision/chat",
                )?;
                NoteProposal {
                    note: NoteFields {
                        name: flat.name,
                        body: flat.body,
                        description: flat.description,
                        kind: flat.kind,
                        folder: flat.folder,
                    },
                    reason: flat.reason,
                    base_revision: flat.base_revision,
                    chat: flat.chat,
                }
            };
            let reason = checked(input.reason, 1000).ok_or("Give a reason of 1–1000 characters")?;
            let kind = input
                .note
                .kind
                .as_deref()
                .map(|k| Kind::parse(k).ok_or("type is user, feedback, project or reference"))
                .transpose()?;
            let description = input.note.description.filter(|d| !d.trim().is_empty());
            if description.as_ref().is_some_and(|d| d.chars().count() > 300) {
                return Err("Keep a description within 300 characters");
            }
            let body = if description.is_none() && kind.is_none() {
                input.note.body
            } else if Note::parse(&input.note.body).front_matter {
                return Err("Give description and type in the body's front matter or as fields, not both");
            } else {
                control_knowledge::note::compose(description.as_deref(), kind, &input.note.body)
            };
            let mut change = crate::knowledge::plan_note(documents, &input.note.name, body, input.base_revision)?;
            if let Some(folder) = input.note.folder {
                change.folder = crate::knowledge::folders::selected(&folder)?;
            }
            return Ok((Self::Note(change, reason), input.chat));
        }
        let mut input: Proposal =
            serde_json::from_value(args.clone()).map_err(|_| "Expected claim, evidence, scope and validity")?;
        for (text, limit) in [
            (&mut input.claim, 280),
            (&mut input.evidence, 1000),
            (&mut input.scope, 300),
            (&mut input.validity, 300),
        ] {
            *text = checked(std::mem::take(text), limit)
                .ok_or("Keep claim/evidence/scope/recheck within 280/1000/300/300 characters")?;
        }
        let chat = input.chat.take();
        Ok((Self::Claim(input), chat))
    }
    /// The proposal as the review surfaces show it.
    fn into_knowledge(self, source: Source) -> Knowledge {
        let (claim, evidence, scope, validity, note) = match self {
            Self::Claim(p) => (p.claim, p.evidence, p.scope, p.validity, None),
            Self::Note(change, reason) => {
                let parsed = Note::parse(&change.body);
                let name = Name::of(&change.title)
                    .map(|n| n.as_str().to_owned())
                    .unwrap_or_default();
                let claim = match &change.base {
                    Base::New => format!("New note {name}"),
                    Base::Revision { revision, .. } => {
                        format!("Update note {name} (revision {revision})")
                    }
                };
                let scope = format!(
                    "{}{}",
                    parsed.kind.map_or("note", Kind::as_str),
                    parsed
                        .description
                        .map(|d| format!(" · {}", clipped(d, 280)))
                        .unwrap_or_default()
                );
                let validity = "Accepting writes the note; refused if it changed since.".to_owned();
                (clipped(&claim, 280), reason, scope, validity, Some(change))
            }
        };
        Knowledge {
            claim,
            evidence,
            scope,
            validity,
            status: ProposalStatus::Pending,
            source: Some(source),
            note,
        }
    }
}
fn checked(text: String, limit: usize) -> Option<String> {
    let text = text.trim().to_owned();
    (!text.is_empty()
        && text.chars().count() <= limit
        && !text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')))
    .then_some(text)
}
fn same(a: &Knowledge, b: &Knowledge) -> bool {
    a.claim == b.claim && a.evidence == b.evidence && a.scope == b.scope && a.validity == b.validity && a.note == b.note
}
fn propose(
    state: &mut State,
    proposed: Proposed,
    source: Source,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<Value, &'static str> {
    let chat = source.chat.clone();
    let existing = state.collective.proposals.iter().enumerate().find(|(_, p)| {
        p.source.as_ref().is_some_and(|s| {
            s.run == source.run && s.attempt == source.attempt && s.chat == source.chat && s.nonce == source.nonce
        })
    });
    let candidate = proposed.into_knowledge(source);
    if let Some((index, previous)) = existing {
        if !same(previous, &candidate) {
            return Err("Request identity already used for another proposal");
        }
        return Ok(
            json!({"id":format!("claim:{index}"),"status":previous.status,"chat":chat,"review":"/knowledge?mode=review"}),
        );
    }
    if state.collective.proposals.len() >= MAX_PROPOSALS {
        return Err("Knowledge proposal capacity reached; operator maintenance required");
    }
    let duplicate = state
        .collective
        .proposals
        .iter()
        .any(|p| match (&p.note, &candidate.note) {
            (None, None) => p.status.is_standing() && p.claim.eq_ignore_ascii_case(&candidate.claim),
            (Some(old), Some(new)) => {
                p.status == ProposalStatus::Pending
                    && old.base == new.base
                    && Name::of(&old.title) == Name::of(&new.title)
            }
            (Some(_), None) | (None, Some(_)) => false,
        });
    if duplicate {
        return Err(if candidate.note.is_some() {
            "A proposal for this note and revision is already pending; see knowledge_proposals"
        } else {
            "That claim already exists; review the existing entry"
        });
    }
    let index = state.collective.proposals.len();
    state.collective.proposals.push(candidate);
    if save(state).is_err() {
        state.collective.proposals.pop();
        return Err("Could not save knowledge proposal");
    }
    Ok(json!({"id":format!("claim:{index}"),"status":"pending","chat":chat,"review":"/knowledge?mode=review"}))
}
pub fn worker(
    state: &mut State,
    run_id: &str,
    name: &str,
    args: &Value,
    nonce: &str,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<Value, &'static str> {
    let run = state
        .runtime
        .runs
        .get(run_id)
        .filter(|run| run.status == RunStatus::Running)
        .ok_or("Run is not active")?;
    identity::authorize(&run.actor, run.action)?;
    let tool = Tool::of(name)
        .filter(|tool| tool.worker())
        .ok_or("Unknown knowledge tool")?;
    if crate::delegation::is_judge(run) && tool == Tool::Propose {
        return Err("Judges may only read knowledge");
    }
    if tool != Tool::Propose {
        return read(&state.documents, &state.collective.proposals, Some(run), name, args);
    }
    if nonce.is_empty() || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("Missing or invalid request identity");
    }
    let context = run.context.as_ref();
    let source = Source {
        actor: run.actor.clone(),
        chat: run.chat_id.clone().ok_or("Run has no chat")?,
        run: Some(run.id().as_str().to_owned()),
        attempt: Some(
            run.attempts
                .last()
                .and_then(|attempt| attempt.workspace_id.clone())
                .ok_or("Run has no active attempt")?,
        ),
        nonce: nonce.into(),
        lenses: context.map(|c| c.lenses.clone()).unwrap_or_default(),
        documents: context
            .into_iter()
            .flat_map(|c| c.documents.iter().map(|d| (d.id.clone(), d.revision)))
            .collect(),
    };
    let (proposed, chat) = Proposed::parse(&state.documents, args)?;
    if chat.is_some_and(|chat| chat != source.chat) {
        return Err("Proposal chat must match the caller");
    }
    propose(state, proposed, source, save)
}
/// The operator endpoint's knowledge tools. A proposal names a local operator
/// chat, or else lands in the Decisions DM.
pub fn local(
    state: &mut State,
    name: &str,
    args: &Value,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<Value, &'static str> {
    match Tool::of(name) {
        Some(Tool::Folders) => {
            return Ok(json!({"folders":crate::knowledge::folders::paths(&state.documents, &state.note_folders)}));
        }
        Some(Tool::CreateFolder | Tool::Move) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Create {
                path: String,
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Move {
                id: String,
                revision: u64,
                folder: String,
            }
            let edit = if Tool::of(name) == Some(Tool::CreateFolder) {
                let input: Create =
                    serde_json::from_value(args.clone()).map_err(|_| "Expected a virtual folder path")?;
                crate::knowledge::folders::Edit::Create { path: input.path }
            } else {
                let input: Move =
                    serde_json::from_value(args.clone()).map_err(|_| "Expected note id, revision and folder")?;
                crate::knowledge::folders::Edit::Move {
                    id: input.id.strip_prefix("document:").unwrap_or(&input.id).to_owned(),
                    revision: input.revision,
                    folder: Some(input.folder),
                }
            };
            let path = crate::knowledge::folders::commit(state, edit, save)?;
            return Ok(json!({"folder":path}));
        }
        _ => {}
    }
    if Tool::of(name) != Some(Tool::Propose) {
        return read(&state.documents, &state.collective.proposals, None, name, args);
    }
    let (proposed, chat) = Proposed::parse(&state.documents, args)?;
    let chat = match chat {
        Some(chat) => state
            .chats
            .iter()
            .find(|session| session.id == chat && session.actor == Actor::LocalOperator)
            .map(|session| session.id.clone())
            .ok_or("Local operator chat not found")?,
        None => crate::design::open_desk(state)?,
    };
    let bytes = serde_json::to_vec(args).map_err(|_| "Invalid proposal")?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let nonce = digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    let source = Source {
        actor: Actor::LocalOperator,
        chat,
        run: None,
        attempt: None,
        nonce,
        lenses: Vec::new(),
        documents: Vec::new(),
    };
    propose(state, proposed, source, save)
}

/// Pending worker proposals from `chat` and the chats spawned below it, as
/// operator requests (`pending_knowledge`). Decided only through [`review_action`].
pub(crate) fn pending_json(proposals: &[Knowledge], lineage: crate::chat::Lineage<'_>, chat: &str) -> Vec<Value> {
    proposals.iter().enumerate().filter(|(_, p)| p.status == ProposalStatus::Pending)
        .filter_map(|(index, p)| p.source.as_ref().filter(|s| lineage.within(&s.chat, chat)).map(|s| (index, p, s)))
        .map(|(index, p, s)| {
            let mut value = json!({"claim_id":format!("claim:{index}"),"chat_id":s.chat,"claim":p.claim,"evidence":p.evidence,"scope":p.scope,"validity":p.validity,
                "summary":format!("{}\nEvidence: {}\nScope: {}\nRecheck when: {}", p.claim, p.evidence, p.scope, p.validity)});
            if let Some(note) = &p.note {
                value["note_body"] = json!(clipped(&note.body, 4000));
                if let Some(folder) = &note.folder { value["note_folder"] = json!(folder); }
            }
            value
        })
        .collect()
}
/// Chats with a pending proposal, for the node-wide request view.
pub(crate) fn pending_chats(proposals: &[Knowledge]) -> impl Iterator<Item = &str> {
    proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Pending)
        .filter_map(|p| p.source.as_ref().map(|s| s.chat.as_str()))
}
/// The proposed note's text, folded, for a review surface.
pub(crate) fn note_preview(body: &str) -> String {
    format!(
        "<details class='note-proposal'><summary>Proposed note</summary><pre>{}</pre></details>",
        crate::escape(body)
    )
}
/// The in-chat request panel: the same `/review` form as Knowledge → Review.
pub(crate) fn pending_panel(pending: &[Value]) -> String {
    pending.iter().map(|p| {
        let text = |key: &str| crate::escape(p[key].as_str().unwrap_or(""));
        let note = p["note_body"].as_str().map(note_preview).unwrap_or_default();
        format!("<article class='assistant-message pending-decision'><p class='message-status'>Knowledge proposal · <a target='_top' href='/knowledge?mode=review'>Review ↗</a></p><h3>{}</h3><dl><dt>Evidence</dt><dd>{}</dd><dt>Scope</dt><dd>{}</dd><dt>Recheck when</dt><dd>{}</dd></dl>{note}<form class='actions' method='post' action='/review' target='_top'><input type='hidden' name='id' value='{}'><button class='primary' name='decision' value='accepted'>Accept entry</button><button name='decision' value='rejected'>Reject</button></form></article>",
            text("claim"), text("evidence"), text("scope"), text("validity"), text("claim_id").trim_start_matches("claim:"))
    }).collect()
}

/// Why a review of a proposal that is not pending (or an invalid decision) is refused.
pub(crate) const STALE: &str = "That proposal is no longer pending; see Knowledge → Review.";
/// Typed operator proposal review shared by Knowledge → Review (`/review`)
/// and `control.gate.decide` (`kind=knowledge`).
pub(crate) fn review_proposal(
    state: &mut State,
    index: usize,
    decision: ProposalStatus,
    now: u64,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<(), &'static str> {
    let proposal = state
        .collective
        .proposals
        .get(index)
        .filter(|p| p.status == ProposalStatus::Pending);
    let Some(proposal) = proposal.filter(|_| decision.is_decision()) else {
        return Err(STALE);
    };
    let write = if let (Some(change), ProposalStatus::Accepted) = (&proposal.note, &decision) {
        let id = format!("note-p{index}");
        Some(crate::knowledge::admit_note(&state.documents, change, id, now)?)
    } else {
        None
    };
    let old_status = proposal.status.clone();
    let notice = state.collective.notice.clone();
    let notes = state.documents.len();
    let old_folders = state.note_folders.clone();
    if let Some((_, document)) = &write {
        *state.note_folders = crate::knowledge::folders::remember(&state.note_folders, document.folder.as_deref());
    }
    let replaced = match write {
        Some((Some(at), doc)) => Some((at, std::mem::replace(&mut state.documents[at], doc.into()))),
        Some((None, doc)) => {
            state.documents.push(doc.into());
            None
        }
        None => None,
    };
    state.collective.review_proposal(Some(index), decision);
    if save(state).is_err() {
        state.note_folders = old_folders;
        state.collective.proposals[index].status = old_status;
        state.documents.truncate(notes);
        if let Some((at, doc)) = replaced {
            state.documents[at] = doc;
        }
        state.collective.notice = notice;
        return Err("Could not persist the knowledge change");
    }
    Ok(())
}

/// Local web admission is checkpointed separately from ordinary chat mutations.
/// Knowledge → Review and request replies both decide here; a proposal that is
/// no longer pending is refused. Accepting a note proposal writes its note,
/// unless the note changed since ([`crate::knowledge::NOTE_STALE`]); `now`
/// stamps it.
pub fn review_action(
    state: &mut State,
    path: &str,
    fields: &std::collections::HashMap<String, String>,
    now: u64,
    save: impl FnOnce(&mut State) -> io::Result<()>,
) -> Result<(), &'static str> {
    let field = |key: &str| fields.get(key).map(String::as_str).unwrap_or("");
    if path == "/review" {
        let Some(index) = field("id").trim().parse::<usize>().ok() else {
            return Err(STALE);
        };
        let decision = ProposalStatus::parse(field("decision").trim());
        return review_proposal(state, index, decision, now, save);
    }
    let count = state.collective.proposals.len();
    let notice = state.collective.notice.clone();
    if path == "/propose" {
        state
            .collective
            .propose_claim(field("claim"), field("evidence"), field("scope"), field("validity"));
    }
    if save(state).is_err() {
        state.collective.proposals.truncate(count);
        state.collective.notice = notice;
        return Err("Could not persist the knowledge change");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
