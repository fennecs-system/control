# Architectural & Codebase Review: `control/`

> **Scope:** Full review of `/Users/fennecs/control` (~81k prod LOC in root `src/`, ~30k prod LOC across 31 workspace crates, ~3.3k LOC in `web/`, ~153k total LOC in `src/` including tests) evaluated against your target vision:
> 1. **Pi-dev / tinygrad-inspired harness** — minimal, sharp, composable core with high-leverage primitives
> 2. **Self-improving factory / bot harness**
> 3. **Externally drivable by a model** — CLI & MCP primitives as first-class control plane
> 4. **AI-native Kubernetes + hive-mind orchestrator** — controlling many agents cleanly
> 5. **AI-native interfaces** — knowledge graph, chat rooms, Memory Tree

---

## Executive Verdict

**Control has two sharply different architectures living side by side in the same repository:**

1. **The extracted leaf crates (`crates/*`, ~30k prod LOC)** are *genuinely pi-dev / tinygrad caliber*. Crates like `control-bot`, `control-core`, `control-effect`, `control-comonad`, `control-isolation`, `control-agent`, `control-local`, `control-mcp`, `control-inject`, `control-secrets`, and `control-knowledge` are remarkably disciplined: pure data, explicit effects, minimal dependencies, zero async-runtime sprawl, strong security invariants, and thoughtful low-level engineering (prefix-cache-aware context shrinking in `control-local`, copy-on-write structural JSON diffing in `control-journal`, OTP-style cursor/generation supervision in `control-bot`).
2. **The root crate (`src/`, ~81k prod LOC across ~105 top-level modules)** is a **monolithic gravity well** that contradicts the core/app separation you want. Only **3.3% of `src/` (`src/application/`, 2,672 LOC)** sits on the clean typed-transition boundary. **42 production files** in `src/` generate HTML strings directly, and **16 of the largest domain files** (led by [bots.rs](file:///Users/fennecs/control/src/bots.rs) at 3,046 LOC, [chat.rs](file:///Users/fennecs/control/src/chat.rs) at 1,978 LOC, [projects.rs](file:///Users/fennecs/control/src/projects.rs) at 1,763 LOC, and [ports.rs](file:///Users/fennecs/control/src/ports.rs) at 1,756 LOC) interleave `&mut State` mutations, rollback boilerplate, HTTP form parsing, and inline HTML formatting in the same modules.

**The biggest strategic gap relative to your vision:**
Control is currently **HTML-form-first, MCP-second**, rather than **Control-Plane-API-first (MCP/CLI) with a thin UI on top**. Even Control's own clients (`control-client`, `control-tui`, `control mcp --chat`) have to submit simulated HTML form POSTs and synthesize `/slash` command strings because the operator MCP surface is incomplete and split across three different tool namespaces.

---

## 1. Core vs. App Separation

### What Works Exceptionally Well
- **Clean leaf-crate discipline** enforced by `tests/crate_boundaries.rs` ([CRATE-BOUNDARIES.md](file:///Users/fennecs/control/docs/CRATE-BOUNDARIES.md)).
- **Pure supervisor & effect seams:** [supervisor.rs](file:///Users/fennecs/control/crates/bot/src/supervisor.rs) (`control-bot`, 862 prod LOC) is a textbook pure state machine — generic over `Info`, idempotent `TurnId`s, cursor watermarks, bounded pending queues with overflow signals, deferred/urgent/direct priority semantics, and `next_deadline` scheduling.
- **Clean backend abstraction:** [crates/agent](file:///Users/fennecs/control/crates/agent/src/lib.rs) + [crates/isolation](file:///Users/fennecs/control/crates/isolation/src/lib.rs) decouple all 5 backends (`codex`, `claude`, `grok`, `antigravity`, `local`) from `State` and Docker CLI details.
- **Strong security model:** `control-secrets` (X-Wing post-quantum envelope + macOS Secure Enclave tiers), `control-inject` (credential-injecting relay so models never see keys), and zero-trust worker isolation are far ahead of almost every agent harness in the wild.

### Where the Separation Breaks Down

```mermaid
flowchart LR
    subgraph PureCore["Pure Leaf Crates (~30k prod LOC)"]
        Core["control-core (537)"]
        Bot["control-bot (862)"]
        Effect["control-effect (776)"]
        Know["control-knowledge (726)"]
        Local["control-local (1,949)"]
        Iso["control-isolation (2,022)"]
    end

    subgraph RootMonolith["Root Crate src/ (81k prod LOC, 105 modules)"]
        App["src/application/ (2,672 LOC = 3.3%)"]
        GodModules["Domain + Persistence + Auth + HTTP Forms + Inline HTML\n(bots.rs 3k, chat.rs 2k, worker.rs 1.8k, projects.rs 1.8k,\nports.rs 1.8k, services/ 5k, knowledge*.rs 2k)"]
        State["Global State struct (25 Part<T> fields)\nbehind 1 Store Mutex"]
    end

    subgraph Transports["Fragmented Surfaces"]
        HTML["56+ Server-Rendered HTML Routes"]
        OpMCP["/mcp Operator Endpoint (~54 dotted tools)"]
        ChatMCP["control mcp --chat (25 renamed wrappers\n+ HTML form POSTs + /slash synthesis)"]
        WorkerMCP["Worker MCP (~70+ underscore tools)"]
        CLI["src/cli.rs (ad-hoc if-chain)"]
    end

    PureCore --> GodModules
    App --> State
    GodModules --> State
    HTML --> GodModules
    OpMCP --> GodModules
    ChatMCP --> OpMCP
    ChatMCP --> HTML
    WorkerMCP --> GodModules
```

1. **Domain logic and SSR HTML are fused across the root crate.**
   - 16 large modules mutate `&mut State` *and* construct `<form>`/`<div>`/`<table>` HTML strings in the same file ([bots.rs](file:///Users/fennecs/control/src/bots.rs), [chat.rs](file:///Users/fennecs/control/src/chat.rs), [projects.rs](file:///Users/fennecs/control/src/projects.rs), [ports.rs](file:///Users/fennecs/control/src/ports.rs), [knowledge.rs](file:///Users/fennecs/control/src/knowledge.rs), [github.rs](file:///Users/fennecs/control/src/github.rs), [design.rs](file:///Users/fennecs/control/src/design.rs), [previews.rs](file:///Users/fennecs/control/src/previews.rs), [rooms/claims.rs](file:///Users/fennecs/control/src/rooms/claims.rs), [web_access.rs](file:///Users/fennecs/control/src/web_access.rs), [rooms.rs](file:///Users/fennecs/control/src/rooms.rs), [lens_library.rs](file:///Users/fennecs/control/src/lens_library.rs), [personas.rs](file:///Users/fennecs/control/src/personas.rs), [collective.rs](file:///Users/fennecs/control/src/collective.rs)).
   - Look at [collective.rs](file:///Users/fennecs/control/src/collective.rs#L89-L200): the domain struct `Collective` literally has an `action(&mut self, path: &str, f: &HashMap<String, String>) -> &'static str` method that parses HTTP form fields and returns redirect URLs like `"/?view=rooms&channel=research"`!
   - Meanwhile, [web/src/main.rs](file:///Users/fennecs/control/web/src/main.rs) (3.3k LOC) is only a progressive-enhancement layer (composer autocomplete, drawer, canvas) over server-rendered HTML. That's actually a clean zero-JS-framework choice, *except* the server-side HTML layer was never separated from the application core (`control-web` is still unextracted).

2. **`src/application/` is an island, not the gatekeeper.**
   - `Store` ([store.rs](file:///Users/fennecs/control/src/store.rs)) was designed to abstract state ownership, and `Store::commit` + `application::effects::Effects` is a great pattern — **but `Store::commit` is only called 3 times in the entire production codebase**, while `Store::write` (57 call sites) and `Store::staged` (45 call sites) still expose raw `&mut State` directly to feature modules.
   - Rollback logic is re-implemented ad-hoc in half a dozen different ways (`chat::Checkpoint`, `RunStatusCheckpoint`, `state.chats[index] = previous`, transaction guards in `agent_message.rs` and `rooms/notifications/driver.rs`).

3. **Legacy residue is still sitting in `State` and `pages.rs`.**
   - [state.rs](file:///Users/fennecs/control/src/state.rs#L44-L47) still carries legacy top-level fields (`messages: Part<Vec<String>>`, `agents: Part<Vec<Part<String>>>`, `note: Part<String>`, `saved: Part<bool>`).
   - [pages.rs](file:///Users/fennecs/control/src/pages.rs#L105) still contains dead `"EXECUTION / SIMULATED"` demo-agent HTML rendering (shadowed by line 92's `if view == "agents"`).
   - [collective.rs](file:///Users/fennecs/control/src/collective.rs#L13) still carries legacy `requests: Part<Vec<Request>>` alongside the real request system (`grants`, `ports`, `bots`, `design`, `projects`, `proposals`).

4. **Inverted dependency leak with `control-client`.**
   - As noted in [CRATE-BOUNDARIES.md](file:///Users/fennecs/control/docs/CRATE-BOUNDARIES.md#L199-L208), the server imports `control-client` for shared types (`channel::Settings`, `operator::Kind`, `operator::pending`), and `src/mcp_chat.rs` serves double duty as both an external stdio client and an in-process worker tool (`control_chat`).

---

## 2. External Model Drivability (CLI & MCP Primitives)

Your goal: *"I want the entire thing to be able to also be driven externally by a model — so most things should be exposed via CLI / MCP primitives."*

Right now, **an external model can drive the basic chat loop, but cannot actually administer or orchestrate Control as a full platform**.

### Finding A: Three Fragmented MCP Dialects + HTML Form Backdoors
Control currently maintains **four overlapping tool/action surfaces**:
1. **Operator `/mcp` endpoint** ([tool_registry.rs](file:///Users/fennecs/control/src/tool_registry.rs), [tool_policy.rs](file:///Users/fennecs/control/crates/context/src/tool_policy.rs)): ~54 tools with dotted names (`control.chat.send`, `control.knowledge.read`) + a few underscored ones (`control_github_read`, `control_google_doc`).
2. **`control mcp` stdio bridge** ([mcp_stdio.rs](file:///Users/fennecs/control/src/mcp_stdio.rs)): exposes only `Bridge::Read | Local | Forward` (hiding almost all chat/room writes).
3. **`control mcp --chat` stdio bridge** ([mcp_chat.rs](file:///Users/fennecs/control/src/mcp_chat.rs)): defines **25 completely renamed wrapper tools** (`chat_send`, `chats_list`, `knowledge_read`, `chat_decide`, `chat_goal`, `chat_model`) that translate calls into `/mcp` tools, **synthesize `/slash` strings** (`/model`, `/cancel`, `/bot allow|deny`, `/answer`, `/goal`), AND **submit HTML form POSTs** (`approve_project`, `dismiss_project`, `decide_port`, `review_knowledge` via [crates/client/src/lib.rs](file:///Users/fennecs/control/crates/client/src/lib.rs#L148-L160))!
4. **Worker MCP** ([worker_tools/table.rs](file:///Users/fennecs/control/src/worker_tools/table.rs)): ~70+ tools with underscore names (`control_room_claim`, `control_bot_status`, `control_service_start`, `control_watch_start`, `control_agent_spawn`).

> [!IMPORTANT]
> **Smell test:** The fact that `control-client` and `mcp_chat.rs` have to post URL-encoded HTML forms (`/ports`, `/dm/{id}/project`, `/review`) and construct slash commands (`/cancel`, `/model`, `/answer`) proves that **the operator MCP surface is not yet the canonical API of Control**.

### Finding B: Major Capabilities Missing from Operator MCP & CLI
Compare what the web UI (`src/server/routes.rs`, 56+ routes) can do vs. what an external model can do via MCP or CLI:

| Domain | Web UI (HTML forms) | Operator `/mcp` | `control mcp --chat` | CLI (`src/cli.rs`) |
| --- | --- | --- | --- | --- |
| **Chats (create/send/read/rename/lenses/persona)** | Full | Full | Partial (no `chat_rename`, no `chat_persona` change after create) | Only via raw `control tool NAME JSON` |
| **Bots (list/status/approve/deny/pause/resume/stop/budget)** | Full | **Missing** (only `chat.schedule*`) | Via `/bot` string synthesis | Missing |
| **Rooms (list/read/post/claims/plans/watches)** | Full | Only list/read/post (**no claims, plans, watches**) | **Missing entirely** | Only raw `control tool` |
| **Services (list/start/exec/logs/stop/delete)** | Full | Only `list` & `stop` | Only `stop` & team list | Missing |
| **Ports & Web Grants & Auto-Approval Policy** | Full | **Missing** | Only `chat_decide` (HTML form hack) | Missing |
| **Lenses (DNA) & Personas (create/edit/delete/version)** | Full | **Read-only** | **Missing** | Missing |
| **Knowledge (edit/save/review/delete/graph export)** | Full | Propose/move/folder only (**no direct edit, no review, no graph JSON**) | Same + `chat_decide` HTML hack | Only raw `control tool` |
| **Runs / Execution Limits / Models / Usage / Graveyard** | Full | Only `run.scores` & `intel.brief` (**no run list/inspect/retry/cancel, no usage, no limits**) | Only `chat_cancel` (via `/cancel`) | `models`, `accounts` only |
| **Approvals / Decisions** | Full | **Missing** (no `control.request.decide`!) | Opt-in `chat_decide` via HTML forms | Missing |
| **Self-Improvement (`/improve`, diff, publish PR)** | Full | `chat.create(improve)` + `github_*` | Explicitly blocked in `chat_send` | `github` config only |

### Finding C: CLI Ergonomics (`src/cli.rs`)
- [cli.rs](file:///Users/fennecs/control/src/cli.rs) is a 186-line manual `if args.get(1).is_some_and(...)` chain.
- Adding `control tool NAME JSON` (lines 53–71) was a *great* move for generality — it instantly turns every `/mcp` tool into a CLI command.
- **What's missing for AI-native CLI drivability:**
  1. `control tools` / `control tool --list` / `control tool --schema NAME` so an external agent can discover every primitive and its JSON schema from the shell in one command.
  2. Consistent `--json` output across *all* CLI commands (`doctor`, `accounts`, `models`, `secrets`, etc.) and clean exit codes.
  3. Making **every** operator mutation a typed `/mcp` tool (or unified command bus) so `control tool <op> <json>`, `/mcp`, `control mcp --chat`, `control tui`, and the web UI all invoke the **exact same typed application operation** — zero HTML form hacks, zero slash-command synthesis.
  4. Consolidating `control mcp` and `control mcp --chat` into **one parameterized MCP server** with capability scopes (e.g., `control mcp --scope read|chat|operator|all` or profile flags), eliminating the 1,026-line translation/renaming layer in `mcp_chat.rs` where possible (or keeping only bounded text-formatting wrappers over the same canonical tool names).

---

## 3. Efficiency & Performance Audit

### What Is Already Impressively Engineered
- **Structural Copy-on-Write JSON Diffing (`control-journal` `Part<T>` / `Tree`):** [parts.rs](file:///Users/fennecs/control/crates/journal/src/snapshot/parts.rs) invalidates cached serialized byte trees automatically on `DerefMut` — zero dirty-flag bugs, O(changed parts) serialization & patch diffing, verified byte-for-byte in debug builds ([storage.rs](file:///Users/fennecs/control/src/storage.rs#L434-L460)).
- **Leader-batched group commit (`control_journal::writer::Writer`) + Lock-free Snapshot Reads (`Store::read`):** Readers clone an `Arc<State>` snapshot sharing every `Part` and render outside the lock; `Store::commit` stages saves and waits for `fsync` *after* dropping the mutex.
- **Chunked CoW Run Ledger (`Shelf`) + FxHash Index:** [ledger.rs](file:///Users/fennecs/control/src/application/runs/ledger.rs) keeps hot runs in 64-run chunks and older runs in 1024-run segments, giving O(1) lookup by ID without cloning the whole run list.
- **Prefix-cache-aware Local Tool Loop:** [tool_loop.rs](file:///Users/fennecs/control/crates/local/src/tool_loop.rs#L27-L60) keeps prompts strictly append-only below 50% context budget and shrinks in aligned batches to preserve KV prefix caches on llama.cpp / vLLM.
- **Release codegen tuning:** `codegen-units = 1` in [Cargo.toml](file:///Users/fennecs/control/Cargo.toml#L91-L92) backed by measured latency variance data.

### Real Efficiency Bottlenecks & Bugs Found

1. **HIGH — Reconcile Starvation Under Load ([src/worker.rs:174-200](file:///Users/fennecs/control/src/worker.rs#L174-L200))**
   In the dispatcher loop:
   ```rust
   if workers.handles.len() >= s.runtime.execution.max_parallel_runs.min(crate::scheduler::MAX_PARALLEL) {
       return Pass::Idle;
   }
   let reconciles: [Reconcile; 4] = [
       |s, stage| crate::delegation::reconcile(s, |s| stage.save(s)),
       |s, stage| crate::rooms::reconcile(s, |s| stage.save(s)),
       |s, stage| crate::spawning::reconcile(s, |s| stage.save(s)),
       crate::bots::reconcile_staged,
   ];
   ```
   When all parallel worker slots are occupied (default `max_parallel_runs = 3` — trivial to hit in a hive!), the dispatcher returns `Pass::Idle` **before** running any of the 4 reconcilers. Room wake cursors, spawn-batch completion receipts, delegation callbacks, claim abandonment, and advisor/antibody pathology detection are completely frozen until a worker thread finishes! Those reconcilers should run independently of whether a launch slot is currently free (only `next_in(s)` + launch needs an available slot).

2. **HIGH — Disk I/O Inside the Global `State` Write Lock ([src/worker.rs:175](file:///Users/fennecs/control/src/worker.rs#L175) & [src/providers/accounts.rs:162-175](file:///Users/fennecs/control/src/providers/accounts.rs#L162-L175))**
   `providers::accounts::refresh(&mut s.runtime)` executes `std::fs::metadata` (and `read()` on change) **while holding the exclusive `State` mutex** on every triggered dispatch pass. Checking file mtime and parsing `accounts.json` should happen outside the lock, swapping the parsed `Store` in only when changed.

3. **HIGH — Most Mutations Still Block the Global Lock on `fsync` / Rollback**
   - Only **3 sites** use `Store::commit` (lock → apply → stage → unlock → wait for fsync).
   - **57 sites** call `Store::write` and **45 sites** call `Store::staged`. Many worker tools and operator endpoints still hold the mutex across full validation, serialization, and/or legacy `save` paths.
   - Worse, **every `Store::lock()` immediately invalidates `published` (`self.published().take()` in [store.rs:183](file:///Users/fennecs/control/src/store.rs#L183))**, even if the writer is a no-op tick (like the 2-second dispatcher reconcile pass that touches `accounts::refresh` and `history::emit`). Under active swarm load with 2s reconcile ticks + activity updates, readers constantly miss the published snapshot cache and re-acquire the state lock to republish `Arc<State>`.

4. **MEDIUM — Coarse `Part<Vec<T>>` Granularity Forces Full-Vec CoW Copies & Re-Encoding**
   In [state.rs](file:///Users/fennecs/control/src/state.rs#L14-L48):
   - `chats` is `Part<Vec<Part<chat::Session>>>` (good — per-chat granularity) and `collective.posts` is `Vec<Part<Post>>` (good — per-post granularity).
   - **However**, `documents` (`Part<Vec<Document>>`), `collective.claims` (`Part<Vec<Claim>>`), `collective.proposals` (`Part<Vec<Knowledge>>`), `services` (`Part<Vec<Service>>`), `watches` (`Part<Vec<Watch>>`), `bots` (`Part<Bots>`), and `agent_messages` (`Part<Vec<Sent>>`) are **monolithic `Part<Vec<...>>` or `Part<Struct>`**!
   - Mutating *one* bot cursor, *one* claim revision, or *one* knowledge note invalidates the entire `Part`, triggering a full CoW clone of the whole `Vec` (if a reader holds a snapshot) AND full JSON re-serialization + diffing of every document/bot/claim in that field. For a growing knowledge graph (hundreds of notes up to 32KB each) or a large hive (50+ bots + hundreds of claims), this turns small updates into multi-megabyte re-encodes under the write lock.

5. **MEDIUM — O(N²) Knowledge Index & Per-Request Force Layout ([crates/knowledge/src/lib.rs:42-77](file:///Users/fennecs/control/crates/knowledge/src/lib.rs#L42-L77), [graph.rs:38-152](file:///Users/fennecs/control/crates/knowledge/src/graph.rs#L38-L152))**
   - `Index::of` resolves every `[[link]]` by doing a linear scan `names.iter().position(...)` across all notes (`O(N * total_links)`), and `Index::backlinks` linearly scans all entries' links (`O(N * avg_links)` per node), making `graph::draw`'s degree calculation `O(N²)` *before* layout even starts! Replacing `position` with a `HashMap<&Name, usize>` and precomputing `backlinks: Vec<Vec<usize>>` is ~20 lines of code and turns this into `O(N + E)`.
   - `graph::layout` runs 200 iterations of `O(V²)` Fruchterman-Reingold on every `GET /knowledge` render (re-parsing all note Markdown frontmatter + links + running 200 iterations from scratch) with no revision-keyed memoization.
   - Similarly, `state.chats.iter().find(|c| c.id == id)` and `state.runtime.runs.iter().filter(...)` linear scans appear across `spawning.rs`, `personas.rs`, `scheduler.rs`, and `bots/lifecycle.rs` (e.g., scanning all runs including archived ones in `spawning.rs:134-150` and `personas.rs:103-109`).

6. **MEDIUM — Blocking Thread-per-Request HTTP Server Without Keep-Alive ([src/server/socket.rs](file:///Users/fennecs/control/src/server/socket.rs))**
   - `MAX_HANDLERS = 32` ([socket.rs:14](file:///Users/fennecs/control/src/server/socket.rs#L14)) spawns a brand-new OS thread per TCP connection and closes it after one request (no HTTP/1.1 keep-alive pooling).
   - SSE `/events` streams (`live_updates`, up to 16) each hold one of those 32 threads permanently! With just 4 open browser tabs + 2 TUIs + Discord bridge + an external MCP client + 10 concurrent worker tool callbacks, you can bump into the 32-handler ceiling and start returning `503 Service Unavailable`.
   - Also: `read_until` ([socket.rs:196-201](file:///Users/fennecs/control/src/server/socket.rs#L196-L201)) rescans the entire buffer from byte 0 with `d.windows(4).any(|w| w == b"\r\n\r\n")` on every `read()` chunk (minor for small headers, quadratic on trickled 64KB headers).

7. **LOW/MEDIUM — 200ms Polling in Dispatcher & 2s Polling Everywhere**
   - `control-bot` exposes `Supervisor::next_deadline()` specifically so drivers can sleep until the exact next timer/cooldown — yet [worker.rs:319](file:///Users/fennecs/control/src/worker.rs#L319) polls every 200ms (`awakened.recv_timeout(200ms)`) and forces a full reconcile pass every 2 seconds, even on a completely idle node.

---

## 4. Product & Vision Critique: Pi-Dev / Tinygrad + AI-Native Kube + Hive Mind

This is the most important part of the review. Technically, Control is already an impressive feat of Rust engineering. Product-wise and conceptually, **it is at an inflection point where complexity can either crystallize into a legendary composable harness or ossify under its own weight.**

### A. The Pi-Dev / Tinygrad Test: Conceptual Compression
Tinygrad's magic isn't "few lines of code for its own sake" — it's **a tiny orthogonal set of primitives that compose into everything**. Pi-dev's magic is **an ultra-sharp minimal core loop + tiny tool surface + extensions that live *outside* the core**.

Right now, Control has **~28 top-level domain nouns** wired directly into the server core:
> DM, Chat, Run, Attempt, Turn, Bot, Persona, Gene (Lens), Standing, Behaviour, Room, Post, Claim, Plan, Watch, Service, Port, Grant, Preview, Package, Document, Proposal, Folder, Score Probe, Observation, Memory Tree, Antibody, Advisor, Judge, Intel Brief, Goal, Schedule, Design Question.

Look at how many of these are **special cases of the same 6 fundamental primitives**:

| Proposed Core Primitive ("AI-Native Kube") | Consolidates Today's Overlapping Concepts |
| --- | --- |
| **1. `Actor` / `Agent` (Pod)** | Chat/DM + Bot + Persona + Standing + Lead/Worker/Advisor/Antibody/Judge. An Agent is simply: `(identity, spec: {model, genes, tools, subscriptions, budget, restart_policy}, workspace_ref, status)`. |
| **2. `Run` / `Turn` (Job / Execution)** | Run + Attempt + Continuation + Delegation + Spawn Batch + Handoff. A bounded, durable, generation-fenced execution unit with `input_context`, `tool_calls`, `checkpoint_out`, `usage`. |
| **3. `Resource` (Workload / Sidecar / Volume)** | Persistent Service + Workspace/Project + Preview + Port Relay + Browser Session + Vault Secret Ref. Uniform lifecycle (`Requested → Active → Stopped`), uniform lease/ownership, uniform admission budget. |
| **4. `Channel` / `Bus` (Messaging + Shared State)** | Rooms + Direct Peer Messages + Watch Event Streams + Lifecycle Facts + Pathology Signals. A typed append-only topic stream with cursor watermarks and salience filters. |
| **5. `Gate` / `Request` (Admission & Human-in-the-Loop)** | Design Questions + Folder Requests + Port Approvals + Bot Approvals + Knowledge Proposals + Capability Grants + Package Imports. **One** typed request/decision state machine with policy auto-approval, escalation routing (Worker → Lead → Operator), expiry, and audit log! |
| **6. `Graph` (Unified Memory & Knowledge)** | Knowledge Notes (`[[links]]`) + Claims + Work Plans (DAG) + Memory Tree summaries + Lenses/Procedures/Personas. Everything versioned, linkable, searchable, and queryable via one graph interface. |

**Why this matters:**
- Today, `chat_requests` / `control.requests.list` has to stitch together **6 separate request systems** (design questions, bot requests, port requests, folder requests, notices, knowledge proposals), each with its own storage field, its own approval route, its own Discord formatting, and its own rollback code. Unifying them into one **`Gate`** primitive would delete thousands of lines across `bots.rs`, `ports.rs`, `projects.rs`, `design.rs`, `knowledge_tools.rs`, `grants.rs`, and `permissions_page.rs` — and instantly give you E1 (escalation to lead) and uniform MCP `control.gate.decide` for *every* approval kind!
- Similarly, **19 tuning knobs** in [scheduler.rs](file:///Users/fennecs/control/src/scheduler.rs#L12-L67) (`pathology_churn_commands`, `advisor_bottleneck_members`, `steering_exec_calls`, `bot_recovery_continues`, etc.) are hardcoded heuristics baked into `src/bots/lifecycle.rs` (1,488 LOC!) and `src/bots/pathology.rs` (379 LOC). In a pi-dev / tinygrad design, those heuristics should be **composable policies / observer scripts / packages** sitting *above* the core, not 2,000 lines of hardcoded domain rules compiled into the core bot supervisor adapter!

### B. The "AI-Native Kube" & Hive-Mind Feel
You already have *huge* pieces of an AI-native Kubernetes here — more than almost any open-source harness:
- **Reconciliation loop** (`worker.rs` + `control-bot` + `control-core` generation fencing)
- **Desired vs. Observed state** (`control-isolation::Observed`, `lifecycle::owners`, `services` restart policies)
- **Durable workspaces + immutable artifact checkpoints** (outliving ephemeral model containers)
- **Layered control** (Cortex / Ganglia / Immune / Intel — a genuinely original and compelling model!)
- **Rooms + Claims + DAG Plans** (giving agents shared coordination primitives instead of unstructured group-chat chaos)

**What holds back the "hive mind" feel today:**
1. **Hard ceiling of 32 pending tasks (`MAX_PENDING = 32`) & 32 parallel runs (`MAX_PARALLEL = 32`), default 3** ([scheduler.rs:193](file:///Users/fennecs/control/src/scheduler.rs#L193)). Even a modest hive (1 lead + 10 workers + 2 advisors + 1 antibody + 3 scheduled bots) constantly hits the 32 pending task cap (note that even operator design questions count toward the 32 pending tasks!).
2. **No declarative Topology / Spec ("Swarm Manifest"):** In Kubernetes, you don't click 14 web forms to stand up a 10-agent team — you declare a manifest (`apply`) specifying roles, personas, subscriptions, room bindings, services, and budgets, and the controller reconciles it. In Control today, standing up a hive requires imperatively creating a DM, picking genes, approving bots, spawning workers, requesting folders, approving ports, and setting goals one-by-one. A declarative **`SwarmSpec` / `TeamSpec`** applied via CLI/MCP (`control apply team.toml` or `control.team.apply`) would transform the hive-mind experience overnight.
3. **No first-class Broadcast / Collective Steering primitive:** Controlling *many* agents at once requires steering individual DMs or posting to a room and hoping bots have `/listen` enabled and aren't budget-exhausted or parked. A hive mind needs first-class **fleet operations** via CLI/MCP/UI:
   - `swarm.status` (one dense structured projection of all active agents, what claim each holds, what each is blocked on, token burn rate, and last observation)
   - `swarm.steer` (broadcast a goal/constraint update to a whole team or label selector like `role=worker`)
   - `swarm.pause` / `swarm.resume` / `swarm.drain` (graceful finish-current-turn without killing work)
4. **Heavyweight Container Per Turn vs. Lightweight Native Loop:**
   - Currently, Codex/Claude/Grok/Antigravity spawn a full CLI container *per turn* (with canary/isolation probes before every turn!), while `control-local` runs Control's own clean native tool loop (`control_local::tool_loop`) with **no agent container overhead** (only isolated tool containers when workspace commands run).
   - **Key insight:** Extending `control_local::tool_loop` to also speak hosted APIs (Anthropic Messages, OpenAI Responses, Gemini) — roadmap **M1** — is a *massive* multiplier for both pi-dev simplicity AND hive-mind scale. Instead of juggling 4 brittle vendor CLI containers with 17 documented behavioral discrepancies ([CRATE-BOUNDARIES.md](file:///Users/fennecs/control/docs/CRATE-BOUNDARIES.md#L160-L178)), Control's own native loop becomes the **one unified harness** across local and frontier models, with instant turn startup, exact per-step token/cost accounting, true parallel tool execution, and sub-second hive responsiveness!

### C. Self-Improving Factory Loop
You already have strong building blocks: `/improve` isolated source snapshots, offline Rust/WASM build images, read-only Judge reviews, draft GitHub PR broker, versioned Lenses/Personas/Tool Packages, and Knowledge Proposals.

**What's missing to make it truly self-improving (safely):**
1. **Closed-loop Evaluation Primitive (`eval` / benchmark harness):** Your roadmap explicitly calls for paired trials before claiming improvements, yet there is no built-in `control eval` / `control.eval.run` primitive that replays a fixed fixture/scenario against two lenses, personas, models, or Control revisions and emits a structured scorecard diff (milestones, turns, tokens, pathologies, latency). (You have a sibling repo `control-lens-scorecard` — pulling a minimal generic `eval` contract into Control's CLI/MCP surface would let the factory measure its own proposals!)
2. **Procedure / Lens / Persona Proposals:** Agents can currently propose Knowledge notes (`control_knowledge_propose`), but **cannot propose edits to Lenses, Personas, or Tool Packages** through the same reviewed gate. Making Lenses/Personas first-class versioned nodes in the Knowledge Graph immediately unlocks L2 self-improvement with zero new review machinery!
3. **Bootstrap External Loop:** Because `control mcp --chat` currently forbids `improve`-mode chats ([CHAT-MCP.md](file:///Users/fennecs/control/docs/CHAT-MCP.md#L240)), an external orchestrator model cannot easily drive a full `/improve` → build → judge → PR review cycle via MCP without dropping down to raw `control.chat.*` calls.

### D. Knowledge Graph & Chat Rooms (AI-Native Interfaces)
- **Chat Rooms (`src/rooms/`) are actually one of the strongest parts of Control!** Rooms aren't just chat transcripts — they already combine append-only posts, **Claims** (work leases with `working | blocked | done | abandoned | released` states and `blocked_on` dependency edges), **DAG Plans** (`control_room_plan` + A* search in `graph_search.rs`), and durable notification cursors. That is *genuinely* AI-native coordination.
- **Where Rooms fall short:**
  - Rooms are barely exposed to external operator MCP (`list`/`read`/`post` only — no claim board read/manage, no plan read, no subscribe/stream) and completely absent from `control mcp --chat`.
  - No structured **thread/topic filtering** or **semantic/FTS search over room history** for agents joining mid-task.
- **Knowledge Graph (`crates/knowledge` + `src/knowledge*.rs`) is still early Obsidian-lite:**
  - Today it's flat Markdown notes + `[[wikilinks]]` + virtual folders + simple all-words substring/TF scorer + a 200-iteration SVG force layout.
  - **To make it a truly AI-native Knowledge Graph for a hive mind:**
    1. **Typed edges & typed nodes:** Support structured frontmatter edges (e.g., `supersedes`, `depends_on`, `contradicts`, `verified_by`, `applies_to`) alongside `[[links]]`, so agents can traverse *why* two notes connect, not just that they do.
    2. **Graph query primitives in MCP/CLI:** Add `knowledge.neighbors(id, depth=2)`, `knowledge.subgraph(topic)`, `knowledge.orphans()`, `knowledge.stale()` (notes whose `validity` condition or referenced source commit changed), and `knowledge.graph()` returning JSON nodes/edges — right now the graph only exists as server-rendered HTML/SVG!
    3. **Unify Knowledge, Lenses, Personas, and Memory Tree:** Right now, Lenses (`state.lens_library`), Personas (`state.personas`), Knowledge (`state.documents`), Admitted Claims (`state.collective.proposals`), and Memory Tree summaries (`compaction::tree`) are **5 separate silos**. A note with `type: procedure` or `type: lens` or `type: persona` *is* knowledge! Unifying storage & linking lets the graph actually connect memories → lessons → procedures → personas → active room claims.

---

## 5. Prioritized Refactor & Evolution Roadmap

If you want to push Control decisively toward **pi-dev/tinygrad core + AI-native Kube + full MCP/CLI drivability**, here is the highest-leverage sequence (ordered by impact-to-effort ratio):

### Phase 1: Quick Wins & Efficiency Fixes (1–2 weeks)
1. **Fix reconcile starvation in [src/worker.rs:181-199](file:///Users/fennecs/control/src/worker.rs#L181-L199):** Decouple the 4 reconcilers (`delegation`, `rooms`, `spawning`, `bots`) from the `workers.handles.len() >= max_parallel_runs` early return. Move `providers::accounts::refresh` file `stat`/read *outside* the `State` write lock.
2. **Drive dispatcher sleep from `Supervisor::next_deadline()`** instead of a blind 200ms poll + 2s forced write-lock tick (which constantly invalidates `Store::published`).
3. **Optimize `control-knowledge` ([crates/knowledge/src/lib.rs](file:///Users/fennecs/control/crates/knowledge/src/lib.rs)):** Replace O(N²) linear name/backlink lookups with `HashMap` + precomputed reverse adjacency list; memoize `graph::draw` by document-list revision.
4. **Finer `Part` granularity in `State`:** Change `documents`, `collective.claims`, and `services` from `Part<Vec<T>>` to `Part<Vec<Part<T>>>` (matching `chats`), so editing one note/claim/service doesn't CoW-copy or re-encode the entire collection.
5. **Delete dead legacy state/UI code:** Remove unreachable simulated-agent rendering in [pages.rs:105](file:///Users/fennecs/control/src/pages.rs#L105) and plan removal/migration of legacy `State` fields (`agents`, `messages`, `note`, `saved`, `collective.requests`).

### Phase 2: One Canonical Control-Plane API (MCP + CLI First)
6. **Eliminate HTML-form-only mutations:** Promote every remaining operator action into typed application commands exposed on `/mcp`:
   - `control.gate.list` / `control.gate.decide` (replacing `decide_port`, `approve_project`, `review_knowledge`, `/bot allow|deny`, `/answer` HTML/slash hacks)
   - `control.bot.*` (list, status, pause, resume, stop, budget)
   - `control.room.claims` / `control.room.plan` / `control.room.claim.release`
   - `control.knowledge.graph` / `control.knowledge.neighbors` / `control.knowledge.save` / `control.knowledge.review`
   - `control.lens.save` / `control.persona.save`
   - `control.runs.list` / `control.run.read` / `control.run.cancel` / `control.run.retry` / `control.usage.read`
   - `control.limits.read` / `control.limits.set`
7. **Unify `control mcp` and `control mcp --chat`:** Replace the two diverging stdio bridges with one scoped `control mcp --scope <read|chat|operator>` over the same canonical tool names, keeping optional compact formatting as a view parameter rather than a parallel tool taxonomy.
8. **Upgrade `control` CLI:** Add `control tool --list` / `control tool --schema <name>` and thin subcommand aliases (`control status`, `control swarm`, `control chat`, `control room`, `control knowledge`, `control gate`) backed directly by `control-client::Hive`, all supporting `--json`.

### Phase 3: Break Up the `src/` Monolith (Core vs. App Separation)
9. **Extract `control-web` (SSR HTML + form adapters):** Move the ~42 HTML-rendering modules out of `src/` into a dedicated crate that depends *only* on typed application queries/commands — never `&mut State` directly. This single split will cut `src/` nearly in half and enforce the core/app boundary at compile time.
10. **Split `src/bots.rs` (3,046 LOC) & `src/bots/lifecycle.rs` (1,488 LOC):** Separate core bot supervision wiring (`src/application/bots.rs`) from observer/pathology heuristics (move `lifecycle.rs` + `pathology.rs` into a pure, independently testable `control-observer` crate or packageable analyzer).
11. **Consolidate `Gate` (unified request/approval engine):** Unify design questions, folder requests, port approvals, bot approvals, knowledge proposals, and grants behind one generic state machine with pluggable auto-approval policy and escalation routing.
12. **Upgrade HTTP transport (`src/server/socket.rs`):** Move SSE `/events` off the 32-request handler pool (or adopt HTTP/1.1 keep-alive + separate bounded connection/SSE handling) so browser tabs and live clients never starve MCP/worker traffic.

### Phase 4: True Hive Mind & Native Harness Core
13. **Make `control-local::tool_loop` the universal native harness (Hosted APIs + Local):** Add thin HTTP API transports for Anthropic / OpenAI / Gemini behind `control_local::tool_loop` + `control-inject`. This lets you run 20–50 lightweight hive agents concurrently without spinning up heavy CLI containers per turn, while keeping `control-isolation` for actual untrusted workspace commands/services.
14. **Declarative Swarm Manifests (`control apply` / `control.swarm.apply`):** Define a team (lead + workers + advisors + antibodies + rooms + services + genes + budgets) as one declarative document reconciled by Control, plus fleet commands (`swarm.status`, `swarm.steer`, `swarm.drain`).
15. **Unify Knowledge Graph + Lenses + Personas + Eval:** Allow agents to propose lens/persona/procedure revisions via the Knowledge Graph and verify them with a built-in `control eval` paired-trial runner.

---

## Summary Scorecard

| Dimension | Rating | Notes |
| --- | --- | --- |
| **Security & Isolation** | **9 / 10** | Best-in-class: X-Wing vault, key-injecting relay, Nix pinned read-only workers, strict capability fencing. |
| **Pure Leaf Crates (`crates/*`)** | **8.5 / 10** | Very close to tinygrad/pi-dev ideals: small, pure, minimal-dep, well-tested. |
| **Storage & Low-Level Craft** | **8 / 10** | CoW `Part<T>` diffing, chunked `Shelf` ledger, prefix-cache-aware compaction are standout designs; a few coarse `Part<Vec<_>>` & lock-held I/O spots remain. |
| **Core / App Separation** | **4.5 / 10** | `src/` (81k prod LOC) is heavily entangled with SSR HTML and raw `&mut State`; only 3.3% is in `src/application/`. |
| **External Model Drivability (CLI/MCP)** | **5 / 10** | Chat loop works via `mcp --chat`, but fragmented across 4 surfaces with major operator/orchestrator gaps and HTML-form workarounds. |
| **AI-Native Kube / Hive Mind** | **6.5 / 10** | Strong primitives (rooms, claims, watches, services, bots, personas), but constrained by 32-task cap, reconcile starvation under full slots, no declarative swarm spec, and per-turn CLI container weight. |
| **Knowledge Graph & Rooms** | **6.5 / 10** | Rooms + Claims + Plans are genuinely innovative; Knowledge Graph needs typed edges, graph query MCP tools, O(N) indexing, and unification with Lenses/Personas. |

---

## 6. Review of In-Progress Branch: `feat/desktop-setup-and-inference-presets`

**Worktree:** `/private/tmp/control-desktop-inference` (`d5ec019`, 7 commits ahead of `main`, 45 files, +1,667 / -188 lines; clean working tree).

### What Is Strong
- **Supply-chain-grade zero-host-Nix bootstrap:** [macos-builder.nix](file:///private/tmp/control-desktop-inference/hosting/macos-builder.nix), [macos-builder-image.sh](file:///private/tmp/control-desktop-inference/hosting/macos-builder-image.sh), and [macos-setup-workers.sh](file:///private/tmp/control-desktop-inference/hosting/macos-setup-workers.sh) rebuild pinned `nixos/nix@sha256:2fbc...` (`2.36.0`) into a Git-free ARM64 seed (`builder.tar.xz`), verify SHA-256 before `docker load`, run inside an isolated temporary Docker network with `--cap-drop ALL --cap-add DAC_OVERRIDE --security-opt no-new-privileges`, and cache `/nix` in a Docker volume.
- **Thoughtful macOS packaging:** [macos-dmg.sh](file:///private/tmp/control-desktop-inference/hosting/macos-dmg.sh) checks Darwin `libiconv` linkage (`otool -L` / `nm -um`), ad-hoc signs and verifies the bundle, and [macos-node-env.sh](file:///private/tmp/control-desktop-inference/hosting/macos-node-env.sh) properly augments Finder's stripped `PATH` for OrbStack, Docker Desktop, and Homebrew.
- **Zero-lock setup progress route & web provider onboarding:** [src/desktop_setup.rs](file:///private/tmp/control-desktop-inference/src/desktop_setup.rs) (58 LOC) is completely decoupled from `State`, and [src/provider_sign_in.rs](file:///private/tmp/control-desktop-inference/src/provider_sign_in.rs) brings Codex device sign-in + API key entry (`Zeroizing` bytes) directly into the web UI.
- **Verified local model presets:** [inference-presets.tsv](file:///private/tmp/control-desktop-inference/hosting/inference-presets.tsv) + [inference.sh](file:///private/tmp/control-desktop-inference/hosting/inference.sh) pin Hugging Face commits, byte sizes, SHA-256 checksums, context lengths, and dedicated ports (`8081`–`8083`).

### Concrete Bugs & UX Gaps Found on This Branch
1. **Local model presets still require host Nix + a Git checkout ([src/providers.rs](file:///private/tmp/control-desktop-inference/src/providers.rs)):**
   `local_model_setup` renders `nix run .#inference -- --preset <id>` with the note *"Run the command from the Control checkout... It requires Nix"*. For the exact Docker/OrbStack-only DMG users this branch is built for, the presets are **unusable**. Either ship a signed `llama-server` + `Resources/inference` helper inside `Control.app` (Apple Silicon Metal cannot run inside Docker) or detect the desktop bundle (`desktop == true`) and gate/adapt the UI accordingly.
2. **Stale `.launcher-lock` permanent deadlock ([hosting/macos-launch.sh:85-93](file:///private/tmp/control-desktop-inference/hosting/macos-launch.sh#L85-L93)):**
   `mkdir "$lock"` has no PID/liveness check. If setup is killed (`SIGKILL`) or the Mac reboots mid-build, `.launcher-lock` remains on disk forever and subsequent Finder launches permanently display `"Control is already starting."` (or bounce to a stuck `/desktop-setup` page). Write the launcher PID into the lock dir (or use `flock`/PID-check) and reclaim stale locks safely.
3. **`Set Up + CLI` fails if `Control.app` isn't in `/Applications` ([hosting/macos-install-cli.command:13-20](file:///private/tmp/control-desktop-inference/hosting/macos-install-cli.command#L13-L20)):**
   If a user launches `Control.app` from `~/Applications`, `Downloads`, or the mounted DMG and selects `"Set Up + CLI"`, `macos-install-cli.command` hardcodes `app=/Applications/Control.app/Contents` and fails at the end of setup. Either check/warn before starting or resolve the bundle path when invoked from `macos-launch.sh`.
4. **First-run build time & black-box progress ([hosting/macos-setup-workers.sh:56-99](file:///private/tmp/control-desktop-inference/hosting/macos-setup-workers.sh#L56-L99), [assets/desktop-setup.html](file:///private/tmp/control-desktop-inference/assets/desktop-setup.html)):**
   - First launch builds **all 3 images sequentially** (`worker`, `build`, `claude`) with `--max-jobs 1 --cores 2` before the user can even reach the UI. Building only `worker` (or letting the user pick their provider / building `build` and `claude` lazily or in the background) would slash time-to-first-chat.
   - `/desktop-setup` only shows 4 coarse states (`starting-docker`, `building`, `ready`, `failed`) with no current-image indicator (`1/3: worker`), no progress output, and on failure tells a Finder user to dig out `launcher.log` manually instead of showing a bounded tail of the last error lines + a Retry action.
   - `store_volume="control-nix-arm64-${builder_id#sha256:}"` leaks multi-GB Docker volumes across builder upgrades with no cleanup path.
5. **Architectural pattern drift:**
   - [src/provider_sign_in.rs](file:///private/tmp/control-desktop-inference/src/provider_sign_in.rs#L104-L125) returns HTML embedded inside JSON (`[phase, active, html]`) and adds more HTML-form-only endpoints (`/providers/sign-in`, `/providers/api-key`, `action=text-add`) without corresponding `/mcp` or `control tool` primitives for checking runtime/image readiness or managing local model presets.
6. **Worktree housekeeping (`/Users/fennecs/control-wt` & `/private/tmp`):**
   There are 8 older worktrees in `/Users/fennecs/control-wt` (`perf-*`, `cheap-handoff-base`, `secret-tiers`, `vault-unlock`), ~20 benchmark/test `.log`/`.err` files from Nov 22–25, and 3 prunable worktrees in `/private/tmp/`. Per `AGENTS.md`, once merged/verified these can be pruned cleanly.

---

## 7. Product Direction Synthesis: Dots, Warp Factories, Bitter Lesson Memory & Factorio Bots

These four inspirations reinforce each other and map cleanly onto Control's functional core without bloating its primitives:

### A. Pre-emptive "Dots" (HN 50768834) on `control-bot`
OpenAI's "Dot" showed the power of an always-on, persistent single-session agent with background compute that proactively pursues an interest and surfaces verified discoveries — and also showed the failure mode (agenda drift and unsolicited spam).
- **Control's advantage:** `control-bot::Supervisor`, `control-isolation` (real Rust/solver/Nix compute), Score Probes, and Antibodies already solve the governance half.
- **Two clean core primitives to add:**
  1. **Opportunistic / Pre-emptible Priority Lane:** Let background Dots run *only* on spare slots/budget and **pre-empt cleanly** (checkpoint-and-yield) when an interactive operator turn or urgent signal arrives.
  2. **Threshold-Gated Discovery Surfacing:** Pair a Dot with a Score Probe / Goal predicate so it stays silent across idle background cycles and only fires an operator notice/Gate when a verifiable metric crosses a threshold (e.g., `bound > 630` or benchmark speedup > 10%).

### B. Warp Factories (`warp.dev/factories`) — Declarative Factories-as-Code
- Adopt **Factories-as-Code** (`factory.toml` / `control apply`) as a thin declarative layer over existing `Persona`, `Lens`, `Room`, `Bot`, `Service`, and `Budget` primitives — versioned in Git and applied via CLI/MCP.
- Pair it with first-class **Throughput & Eval Scorecards** (`control eval` + per-factory ROI metrics: milestones/hr, tokens/milestone, intervention count).

### C. Hatchery's *"The Bitter Lesson for Agent Memory"* vs. Control's Knowledge & Comonad
- **Where it DOES apply (episodic/session memory):** Be skeptical of heavy pre-baked summarization and sleep-time `/dream` compression (roadmap M2) — open-loop lossy compression throws away context that stronger models can search directly. Control's `control-journal` is *already* Layer 1 (immutable event log), and `control-comonad` (`Space`/`Store`/`lens::cut`) fits Layer 3 (on-demand materialized views at focus). What's missing is **Layer 2: fast full-text + structured search directly over raw journals, room posts, claims, and tool outputs** (`control_history_search`).
- **Where it does NOT undercut Control (curated institutional knowledge):** Control's Obsidian-like `control-knowledge` is **explicit, human+agent-authored, operator-admitted shared truth & procedures** — not heuristic episodic extraction. Keep it fast (O(N) index + FTS + graph queries) and human-readable, while letting episodic recall lean on raw-log search rather than complex compaction heuristics.

### D. Factorio-Style Bots Page (Pure Rust/WASM Factory Canvas)
Transform `/?view=agents` from a static list into a live **Factory View** rendered on the existing Rust/WASM canvas (`web/src/canvas.rs`) backed by one canonical MCP/JSON projection (`control.factory.graph` + SSE `/events`):
- **Machines (Nodes):** Bots/Personas/Dots/Services showing live status (running / input-starved on gate or claim / jammed on pathology / sleeping) + throughput badge.
- **Belts (Directed Edges):** Rooms, Claims, Watches, and Peer Streams showing queue depth and backpressure.
- **Circuit Network (Signal Wires):** Observations, Score Probes, Pathology Facts, and Escalation Gates.
- **Power Grid / Satisfaction Bar:** Live slot utilization (`3/3`), account quota/cooldowns, local Metal GPU slots, and token burn rate — making bottlenecks and brownouts immediately visible.
- **Blueprints:** Export any live team topology as a reusable `factory.toml` blueprint, or stamp one onto the canvas via UI, CLI, or conversational prompt (*"Hey Control, deploy a local Inkling model and wire it to an overnight discovery Dot"*).
