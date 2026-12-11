# Chat MCP

`control mcp --chat` lets an external agent drive Control's chats the way the
operator does. That agent might be Claude Code or the Codex CLI. With it, and
with the TUI or Discord for decisions, the whole operator loop runs without a
browser:

1. Open a DM.
2. Set its model and genes.
3. Request folders.
4. Send the prompt.
5. Watch progress.
6. See pending requests.
7. Cancel the run.
8. Stop its services.

It is a sibling of the read-only bridge (`control mcp`, see [Claude](CLAUDE.md)).
It uses the same stdio transport and the same operator connection, but serves
only chat tools.

## Register it with Claude Code

Start Control (`control serve`, then `control open` once), then:

```sh
claude mcp add --transport stdio control-chat -- /absolute/path/to/control mcp --chat
```

Reload Claude Code. The tools appear as `mcp__control-chat__chat_send` and so on.
Set `CONTROL_ADDR` in the server's environment if it doesn't listen on the
default `127.0.0.1:8080`.

## Tools

Read tools have `readOnlyHint: true`.

| Tool | Kind | What it does |
| --- | --- | --- |
| `control_chats_list` | read | Lists chats, most recent first. Shows each chat's status, mode, parent and any pending folder request. Takes `limit` and `roots_only`. |
| `control_chat_read` | read | Shows recent messages, replies and the latest activity events of each turn, as plain text. Page back with `before`. Set the page size with `limit` (at most 20), the events per turn with `activity` and the clipping with `max_chars`. A result is capped at 48 KiB. |
| `control_chat_team` | read | Lists the chat and every agent chat spawned from it, with status, plus the live services they own. |
| `control_chat_requests` | read | Lists everything the task waits on the operator for: design questions, bot and port requests, notices, folder requests and knowledge proposals. Each line has its ID and the chat to decide it in. |
| `control_chat_create` | write | Creates a DM. Takes an optional `title`, `model` (as `/model` accepts), `genes` (lens IDs) and `persona`. Returns the chat ID. |
| `control_chat_schedule` | write, opt-in | Creates a dedicated DM for a recurring task. Takes a stable `key`, `title`, `objective`, `every_minutes` (1–1440), optional `context` and optional `genes`. Returns the chat ID. |
| `control_chat_schedule_manage` | write | Takes a scheduled chat `id` and `action` (`status`, `pause`, `resume` or `stop`). Resuming requires the same opt-in as creating. |
| `control_chat_send` | write | Sends a plain-text prompt as the local operator. |
| `control_chat_model` | write | Selects the model for future turns (`/model`). With no model, it lists the choices. |
| `control_chat_genes` | write | Sets the genes for future messages. An empty list clears them. |
| `control_chat_open` | write | Requests host folders, as an agent's folder request does. The request waits for the operator. |
| `control_chat_cancel` | write | Cancels the current turn, or `run_id`. With `all: true` it cancels the whole task tree and its bots (`/cancel all`). |
| `control_chat_stop_services` | write | Stops the chat's live services. `team: true` includes its spawned chats; `service_id` stops one. |
| `control_design_ask` | write | The same decision tool Control's agents use: `question`, 2–4 `options`, optional zero-based `recommended`, plus an optional chat `id`. Returns the question ID. See [Asking the operator](#asking-the-operator). |
| `control_design_withdraw` | write | Withdraws a pending question this caller asked: `question_id`, optional `reason` (up to 200 characters). See [Asking the operator](#asking-the-operator). |
| `control_chat_decide` | write, opt-in | Decides a listed request, for the kinds enabled in Manage → Permissions. Only listed when at least one kind is enabled. |
| `control_knowledge_list` | read | Lists notes as `folder/name` paths, defaulting to `type/name`, with title, description, revision, last save and link counts. Pages use `offset`/`limit` (up to 200); `type` filters metadata and `folder` includes descendants. |
| `control_knowledge_folders` | read | Lists virtual folders, including empty folders and parents. |
| `control_knowledge_folder_create` | write | Creates a virtual folder from `path`, such as `Projects/Control`. |
| `control_knowledge_move` | write | Moves a saved note using the `id` returned by `control_knowledge_list`, its current `revision`, and `folder`. An empty folder restores type grouping. |
| `control_knowledge_read` | read | Reads a note by `name` or `id`, or an admitted claim: properties and Markdown body, 4,000 characters per call (`offset` continues). |
| `control_knowledge_search` | read | Ranked full-text search over note titles, descriptions, bodies and admitted claims; every word must appear. At most 10 results with snippets. |
| `control_knowledge_lookup` | read | A note by exact name (`name`, `name.md`, `type/name`) with its `[[links]]` (unresolved ones marked), backlinks and pending proposals. |
| `control_knowledge_proposals` | read | This caller's proposals, newest first, with the operator's decision. |
| `control_knowledge_propose` | write | Proposes a note or a revision-checked update: `name`, `body`, optional `description`, `type` and `folder`, `reason`, optional operator `chat`. Omit `folder` on updates to keep its current group. See [Knowledge](#knowledge). |

A typical run:

1. `control_chat_create {title, model, genes}`
2. `control_chat_open {id, paths}`
3. `control_chat_send {id, message}`
4. Call `control_chat_read` / `control_chat_team` until the run is done, and `control_chat_requests` when it waits.
5. `control_chat_cancel {id, all: true}` and `control_chat_stop_services {id, team: true}`

A chat holds one pending folder request at a time. Without folder approvals,
`control_chat_open` takes one path, and the operator approves it before the next. With
folder approvals enabled, `control_chat_open` requests and approves each path in turn.

## Recurring tasks

Enable **Persistent bots** in Manage → Permissions for
the chat MCP bridge to start recurring work. Use `control_chat_schedule` with a stable
key such as `daily-report`, an objective describing one occurrence, and any
standing context such as a destination document link or report format.
`every_minutes: 1440` gives a 24-hour interval. The first run queues as
soon as the schedule is saved. Later runs reuse the same DM and workspace,
with the usual tool permissions and approval prompts. A retry with the same key and
settings returns the existing chat, including after restart or stop.

The schedule follows the bot supervisor's queue, cooldown and turn budget.
Control combines missed intervals into one pending occurrence after resume
or restart. Pause retains queued work. Stop cancels future callbacks
and lets any running turn finish. To create a new schedule after stopping one,
use a new key. The authenticated operator endpoint and native CLI expose
these operations as `control.chat.schedule` and `control.chat.schedule.manage`.

## Knowledge

Folders are virtual groups. In the web explorer, **New folder** creates an empty
group and `/` separates nested groups. Each folder has a **New note** link; saved
notes offer **Move to folder**, and the editor also has a Folder field. Moving a
note preserves its ID, name, text and `[[name]]` links. Note names remain unique
across folders. Folder operations grant no host filesystem access.

The ordinary MCP bridge and native CLI expose the same operator operations as
`control.knowledge.folders`, `control.knowledge.folder.create` and
`control.knowledge.move`, for example:

```sh
control tool control.knowledge.folder.create '{"path":"Projects/Control"}'
control tool control.knowledge.folders '{}'
```

Workers can propose a note in a folder; admitting its content still requires
the existing knowledge review. Workers cannot directly create empty folders or
move accepted notes.

The knowledge tools read and propose Control's notes (Knowledge in the web UI)
through the operator endpoint's `control.knowledge.*` tools, the same functions
workers reach as `control_knowledge_*`. A note's `description` and `type` are
its front matter; `[[name]]` links connect notes. `control_knowledge_propose` only
records a pending proposal: it appears in Knowledge → Review and as a request in
the chosen DM (the Decisions DM by default), so the TUI, Discord and
`control_chat_requests` show it like a question. Nothing is written until the operator
accepts it there, or through `control_chat_decide` when Manage → Permissions enables
knowledge decisions. Accepting an update whose note changed since the proposal is
refused. `control_knowledge_proposals` shows each decision.

## How it works

Every call goes to the running server's operator MCP endpoint (`/mcp`) over
loopback, through the `Hive` client the TUI uses. The server runs its own
application functions. Calls that change state run under its state lock:

- `control.chat.create`, `.send`, `.lenses`, `.rename` and `.persona`;
- `control.chat.schedule` and `.schedule.manage`;
- `control.project.request`;
- `control.chat.ask` (`control_design_ask` for a caller with no run) and
  `control.chat.withdraw` (`control_design_withdraw`);
- `control.services.stop`.

Read-only calls (`control.chat.read`, `control.chats.list`,
`control.requests.list`, `control.services.list`) copy what they answer under
the lock and finish after it: they encode the reply there, and requests and
services also authorize a Discord actor there (its policy is read from disk).

`control.services.stop` makes the same stop transition as the services page.

Folder and port decisions use the same confirmed forms as the TUI. Bot and
question decisions are the chat's own `/bot allow|deny` and `/answer` commands.
Knowledge decisions post the Knowledge → Review form.
Model selection and cancellation are `/model` and `/cancel`. The bridge builds
these commands from validated single-word arguments.

The bridge never opens state files, so it is safe to use alongside the web UI,
TUI and Discord.

## Requests and notifications

An MCP caller may *raise* folder requests (`control_chat_open`). Its runs' agents raise
port, bot and folder requests, design questions and knowledge proposals
(`control_knowledge_propose`) as usual. Every kind appears
in `control.requests.list`, and so in the same places:

- `control_chat_requests`;
- Manage → Permissions;
- the DM's Requests drawer and the TUI;
- the Discord adapter's notifications.

The Discord notifications cover questions, bots, ports, notices, folder
requests and knowledge proposals. Turn on forwarding in Manage → Integrations to get them.

You answer questions, bots and ports by Discord reply, and accept or reject
knowledge proposals the same way (`allow`/`accept` or `deny`/`reject`). A
proposal is decided by the same review as Knowledge → Review, so a decision on
one already reviewed is refused; the proposing agent never waits on it. Folder requests open the
DM instead: approve them in Control, where the exact path is shown. Discord
settings saved before folder requests were forwarded still forward them along
with ports, and knowledge proposals along with questions.

## Asking the operator

`control_design_ask` is the decision tool Control's agents already use; the
chat MCP offers it under the same name and arguments, so there is one way to ask.
Asked from outside a run, it is an ordinary design question (`control.chat.ask` on the server), so it shows up in the same
places as an agent's question: `control_chat_requests`, the DM's Requests drawer,
Manage → Permissions, the TUI and the Discord notifications.

- **Where it lives.** Without `id`, the question goes to your **Decisions** DM.
  That DM is a top-level operator DM named `Decisions`. It's created on the first
  question and reused after that, and it can hold several questions at once.
  With `id`, the question goes in that DM instead. The DM must be yours, in chat
  mode and idle (nothing queued, running or waiting). Otherwise it
  refuses, so a question never pauses or queues behind a turn.
- **Answering.** Answer it the usual way: a Discord reply, the buttons in
  Control, or `/answer QUESTION_ID CHOICE` in the web UI or TUI. You can also
  type plain text in that DM, which answers its oldest question. No agent run
  waits on the question, so answering only records the answer. Nothing resumes,
  and a cancelled question can't be retried as a turn.
- **Reading the answer.** While it waits, `control_chat_requests` lists it. The answer is
  appended to the DM it was asked in, as "Decision recorded for QUESTION_ID", so
  `control_chat_read` on that DM shows it.
- **Limits.** At most 8 operator-side questions can wait at once. Each also counts
  toward the 32 pending tasks.
- **Withdrawing.** When a question becomes moot or is settled elsewhere,
  `control_design_withdraw` with its ID (and an optional short reason) withdraws
  it. It leaves every pending list, its Discord message stops offering actions,
  and the DM keeps it in history as withdrawn, with who withdrew it and why. You
  can withdraw only questions you asked here. An agent's question can be
  withdrawn here only when question decisions are enabled in Manage →
  Permissions; its paused task then ends like `/cancel` and never resumes on its
  own. Nothing expires by itself: request lists show how long each question has
  been open, and a restarted Discord bridge sends one "N decisions still open"
  line instead of announcing them again.

Asking never approves anything. It's only a question to you, and
`control_chat_send` still refuses plain text to a DM that's waiting on a question.

## Safety model

**Who it acts as.** The bridge authenticates with the node's local operator
credential (the private `operator-session` file, or `CONTROL_OPERATOR_FILE`), the
same way as the TUI and `control mcp`. Anything the operator starts on this host
with read access to that file acts as the operator. Only register it in a
harness you'd let type into your DMs. The credential is sent only as a loopback
cookie. It never appears in tool input or output, URLs or logs. The server
accepts only loopback HTTP origins.

**Decisions are off by default.** By default the bridge can't approve or deny
anything:

- folder access (`/open` grants host paths);
- ports;
- bots;
- design questions;
- knowledge proposals.

`control_chat_send` refuses these before contacting the server:

- any message that starts with `/` (so no `/open`, `/bot`, `/answer`,
  `/improve`, `/spawn`, room or memory commands);
- chats in improve mode;
- chats waiting on a design question, because plain text would answer it.

**Manage → Permissions** (`permissions.json` in the node configuration
directory, outside the checkout) can let the bridge decide some kinds,
one switch per kind:

- folder;
- port;
- bot;
- question;
- knowledge.

The bridge rereads the file on every call.

The risk is that an agent with a kind enabled can approve its own run's
requests. That includes opening host folders to a task, if folder is enabled.
This switch is a policy for the bridge, not a security boundary: anything that
holds the operator credential could post the same forms itself.

The same page lists every pending request with a link to its DM. It also has
the node's [automatic approval](PORTS.md#automatic-approval) policy, which is
strict by default, and a view of what is running now.

**What it can always do.** It can start model turns, which use the operator's
model quota. It can cancel runs and stop services in any operator chat. These
are the operator's own powers in a DM, and need no approval in the UI either.

## Control's own agents

Manage → Permissions also has a switch, off by default, that lets Control's
agents use the chat tools. An example is driving a test DM in an improvement
loop. When it's on, workers get one tool, `control_chat {tool, arguments}`. It
runs the same chat tools (`src/mcp_chat.rs`) in process, scoped to the agent's
own task:

- It reads only its own chat and the chats spawned below it.
- It writes only to those descendants, never to its own chat or its parents.
  `control_chat_create` makes a child of its chat, up to 32 chats per task.
- It sends only plain text, `/model` and `/cancel`.
- It never gets `control_chat_open` or `control_chat_decide`, whatever the bridge's settings.
  Agents keep `control_project_request` for folders.
- Judges can't use it.

When the switch is off, the tool isn't listed and calls are refused.

Agents never receive the operator credential. The tool runs inside the server
and checks the calling attempt like other worker tools.
