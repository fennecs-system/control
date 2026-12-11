# Shared knowledge

These tools read and propose knowledge. The operator bridge and HTTP MCP use the
dotted names; workers use the underscore aliases of the first four. The chat MCP
adapter's `knowledge_*` tools ([CHAT-MCP.md](CHAT-MCP.md#knowledge)) call the
dotted ones.

| Tool | Purpose |
| --- | --- |
| `control.knowledge.search` | Up to 10 matches, best first, each with a snippet. Every whitespace-separated query word (1–200 characters, at most 8 words, case-insensitive, any order) must appear in the title, description or body. A word in the title scores 10, in the description 4, each body occurrence 1 (up to 5); a title equal to the query adds 20. Ties keep document/claim order. |
| `control.knowledge.read` | Read a search result by ID, or a note by `name`, in pages of at most 4,000 Unicode characters (offset up to 32,000). Notes also carry their path, type and description. |
| `control.knowledge.lookup` | A note by exact name (`name`, `name.md`, `type/name` or `document:ID`), its `[[links]]` with unresolved ones marked, its backlinks (even before the note exists) and pending proposals for it. |
| `control.knowledge.list` | Operator only. Notes sorted by `type/name` path with title, type, description, revision, last save and link counts, in pages of up to 200, plus pending note proposals. |
| `control.knowledge.proposals` | Operator only. The local operator caller's proposals, newest first, with their status. |
| `control.knowledge.propose` | Submit one verified, reusable claim, or a note, for operator review. Returns at once. |

## Notes

A note is a document: a name (its file name, 1–80 characters, `.md` added), a
Markdown body and a revision. Front matter at the top of the body (a `---` line,
`key: value` lines, a `---` line) gives its `description` and `type`: `user`,
`feedback`, `project` or `reference`; any other type, or none, files it under
`notes`. `[[name]]`, `[[name|label]]` and `[[name#heading]]` link notes; a link to
a name no note has yet is unresolved and shown as such.

Names, front matter, links, backlinks, search and the graph layout are pure
functions in `control-knowledge`; these tools, the Knowledge page and the chat
adapter all call them. Search keeps no index: one query costs a scan of every
readable title, description and body for each word.

## What a worker can read

A worker reads the document revisions its lenses captured when its run was
prepared. Later note or lens edits do not reach a running attempt. Operator MCP
calls read current documents. All authorized workers can read claims the local
operator has admitted. Documents are notes, not verified facts; a claim's scope
describes where it applies and grants no authority.

## Proposals

A claim proposal has a claim (280 characters), evidence (1,000), scope (300) and
a recheck condition (`validity`, 300). A note proposal has `note` (`name`,
`body` up to 32,000 characters, optional `description` and `type`, which become
front matter), a `reason` (1,000) and, to update an existing note,
`base_revision`: the revision the proposer read. A new note must not exist yet; an
update must name the current revision. One pending proposal per note and base
revision is allowed. Control records the actor, chat, attempt, request identity
and captured lens/document revisions; the worker cannot set or change that
provenance. A retry with the same request identity returns the same result;
changed contents are rejected. A node retains at most 256 proposals. A failed
checkpoint rolls the proposal back.

On the operator bridge, `chat` names a local operator chat; without it the
proposal waits in the operator's Decisions DM. The actor is the local operator.
Judges can read knowledge but cannot propose. Inactive or stale worker mailboxes
cannot propose.

## Review

Pending proposals appear under **Knowledge → Review** and, like a design
question, as an operator request: in `control_chat_requests`, the DM's Requests drawer,
Manage → Permissions, the TUI and Discord notifications. The proposing agent
never waits: proposing returns at once and its turn carries on. Only an
authenticated local operator can accept or reject a proposal: on the Review page,
with `/knowledge accept|reject claim:N` in the TUI, by replying accept or reject on
Discord, or with the chat MCP's `control_chat_decide` when Manage → Permissions enables
knowledge decisions (off by default). Every surface posts the same Review form,
so they share one state, and a decision on a proposal that is no longer pending
is refused. Admitting a claim does not touch documents. Accepting a note
proposal writes its note, and is refused (the proposal stays pending) when the
note changed since it was proposed; a failed review checkpoint restores the
pending state and the documents. Accepted claims keep their evidence, scope,
recheck condition and compact provenance. Evidence is for the reviewer; the tool
does not verify it. No background model calls occur.
