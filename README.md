# Control

A local harness for agents, tools and knowledge, written in Rust, WASM and Nix.
Chat in the web UI, terminal UI or Discord; run Codex, Claude, Grok, Antigravity
or local models in isolated containers and keep their work between turns.

## Install

- **macOS (Apple Silicon, macOS 14+):** Download the ad hoc signed preview DMG
  and checksum from [Releases](https://github.com/fennecs-system/control/releases).
  It includes Control, the web UI, the TUI and Docker worker setup instructions.
- **NixOS:** See the [NixOS deployment guide](docs/NIXOS.md).
- **From source:** Requires Nix with flakes, Git, a Linux container engine, and
  an `aarch64-linux` Nix builder on Apple Silicon (`nix run .#builder` starts
  one; see [setup](docs/setup.md)).

```sh
git clone https://github.com/fennecs-system/control.git
cd control
nix build           # ./result/bin/control with embedded web UI
nix run .#setup     # build, load and pin the worker image; initialize config
```

Sign in to a provider (Codex is the default), verify the setup and start Control:

```sh
nix run .#codex -- -c 'cli_auth_credentials_store="file"' login
./result/bin/control doctor
./result/bin/control serve
```

Open the web UI (`./result/bin/control open`) or terminal UI
(`./result/bin/control tui`) in another terminal.

Configuration lives in `~/.config/control/`; chats, runs and outputs live in
`~/.local/state/control/`. Rerunning `nix run .#setup` preserves both.
See [setup](docs/setup.md) for background services and state resets.

**Worker profiles:** The default **lite** image includes Rust tools. Pass
`-- --full` to `nix run .#setup` to add Nix, Node/npm, a headless JDK, Python
and curl inside credential-free workspace tools, services and lambdas. See
[worker profiles](docs/WORKER-PROFILES.md).

## Backends and MCP

| Backend | Setup | Login | Chat selector |
| --- | --- | --- | --- |
| Codex (default) | `nix run .#setup` | `control codex login --account NAME` | `/model codex:MODEL` |
| [Claude](docs/CLAUDE.md) | `nix run .#setup -- --claude` | `control claude login` | `/model claude:MODEL` |
| [Grok Build](docs/GROK.md) | `nix run .#setup -- --grok` | `control grok login` | `/model grok:MODEL` |
| [Antigravity](docs/ANTIGRAVITY.md) | `nix run .#setup -- --antigravity` | `control antigravity login` | `/model antigravity:MODEL` |
| [Local models](docs/LOCAL-MODELS.md) | `nix run .#inference` | Configured endpoint | `/model local:NAME` |

Use your own model access according to your provider's terms.

**MCP server and tool reference:** Register Control's stdio MCP server with
Claude Code or Codex CLI while `control serve` is running:

```sh
claude mcp add --transport stdio control -- "$PWD/result/bin/control" mcp
nix run .#codex -- mcp add control -- "$PWD/result/bin/control" mcp
```

Use `control mcp --chat` for the operator [chat and knowledge bridge](docs/CHAT-MCP.md).
Every compiled-in operator, worker and chat-bridge tool schema is published on
GitHub Pages at the [MCP tool reference](https://fennecs-system.github.io/control/tools.html)
(machine-readable [JSON spec](https://fennecs-system.github.io/control/tools.json)),
built in CI by [`tools/pages`](tools/pages) from the pinned tool catalogue.
From the CLI, `control tool --list` and `control tool --schema NAME` query the
running node directly.

Add `--browser` to setup for offline Firefox capture and `--solver` for HiGHS,
Z3 and CP-SAT ([solvers](docs/SOLVERS.md)). Add `--build-environment` for
offline Rust/WASM checks in `/improve` ([GitHub integration](docs/GITHUB.md)).

## Commands

Run `./result/bin/control <command>` (global flags `--server ORIGIN`, `--allow-lan`):

| Command | Purpose |
| --- | --- |
| `serve` | Start the local web and MCP server (default `127.0.0.1:8080`). |
| `open` / `open --link` | Open an authenticated web session, or print a one-use login link. |
| `tui` | Terminal chat (`--resume ID`, `/help`, Ctrl+Q quits). [Details →](docs/TERMINAL.md) |
| `doctor` | Check local prerequisites and container isolation without calling a model. |
| `status` / `usage` | JSON node snapshot, or token/attempt telemetry by provider, model, account and chat. |
| `tool NAME [JSON]` | Call any operator MCP tool (`--list [--json]`, `--schema NAME`). |
| `mcp` / `mcp --chat` | Serve stdio MCP bridge (read-only + local tools, or [chat bridge](docs/CHAT-MCP.md)). |
| `lambda run ...` | Run an offline one-shot `sh`, `python`, `node` or `rust` snippet with JSON stdin/stdout. |
| `policy show\|set\|clear` | Inspect or install a verified in-process harness policy (`crates/policy`). |
| `hooks list\|set-lambda\|bind` | Manage named hook lambdas and per-chat `pre_turn`/`post_turn` bindings. |
| `gate` / `bots` / `rooms` / `runs` | Inspect or decide operator gates, bots, room threads and runs. |
| `knowledge` / `limits` / `channels` | Query/save knowledge notes and graph, adjust scheduling limits, manage channel bindings. |
| `secrets` / `github` / `accounts` | Manage encrypted vault entries, GitHub bindings/PRs/workflows, and provider accounts. |
| `apply FILE [--dry-run]` | Plan or apply a declarative room/bot blueprint. |
| `discord --enable` | Run the Discord DM and bound-channel bridge. [Setup →](docs/setup.md#discord) |
| `config init\|path` / `--help` | Initialize or locate config, or list all commands and flags. |

Chat `/` commands work on the web, in the TUI and in authorized Discord DMs
(20,000-character limit on web/TUI/MCP; 2,000-character limit on Discord/rooms):

| Command | Purpose |
| --- | --- |
| `/open PATH\|URL\|--new NAME` | Request a local folder, public/authorized GitHub repo, or empty Git repo at `/workspace/<name>`. [Workspaces →](docs/WORKSPACES.md) |
| `/model BACKEND:MODEL` | Select the model for future turns. |
| `/steer TEXT` / `/btw QUESTION` | Queue direction for the next turn, or ask in a linked side chat. |
| `/spawn TASK` / `/listen [off]` | Start a linked agent chat, or toggle room-triggered turns. |
| `/services [stop ID\|all]` | List or stop services in this DM's task tree; `/workspace` is kept. |
| `/cancel [RUN\|all]` | Stop the active/queued turn, one run, or the task tree and its bots. |
| `/rename NAME` | Name this DM (up to 32 characters) instead of using its callsign. |
| `/answer ID TEXT` / `/port allow\|deny ID` | Decide pending design questions or port requests from chat. |
| `/improve [off]` | Enter or leave architect-only Control self-improvement mode. |

## Capabilities

- **DMs and artifacts.** Persistent one-to-one chats with live command activity
  and read-only artifact inspection.
- **Bots and delegation.** Queue, cancel, retry, schedule, or spawn parallel
  workers and read-only judges ([delegation](docs/DELEGATION.md)). Approved bots
  resume on room/watch events while services stay up.
- **DNA and personas.** Reusable genes bundle knowledge, instructions and tool
  descriptions without granting permissions ([lenses](docs/LENSES.md)). Versioned
  [personas](docs/PERSONAS.md) combine purpose (`SOUL.md`), DNA, standing,
  default model and behaviours (`lead`, `worker`, `advisor`, `antibody`, `judge`).
- **Services and dynamic tier.** Persistent offline Nix containers with
  `/workspace` volumes, [scoped TCP ports](docs/PORTS.md), [watches](docs/WATCHES.md)
  and admission tiers (`reserved`, `spot`, `dynamic`; [persistent tools](docs/PERSISTENT-TOOLS.md)).
- **Lambdas, verified policies and turn hooks.** One-shot offline lambdas
  (`control_lambda_run`), statically verified policy bundles
  (`control_policy_get` / `control_policy_set`, driving live provider routing
  and effort), and per-chat `pre_turn`/`post_turn` lambda hooks
  (`control_hooks_list`, `control_hooks_lambda_set`, `control_chat_hooks`).
  [Reference →](docs/LAMBDAS-AND-HOOKS.md)
- **Knowledge and rooms.** Markdown notes with `[[links]]`, typed graph queries
  and [reviewed proposals](docs/KNOWLEDGE-TOOLS.md); task threads, claims and
  [room notifications](docs/ROOM-NOTIFICATIONS.md).
- **Approvals and vault.** Host-enforced gates for folders, ports, bots,
  knowledge, grants and design questions; encrypted secret vault outside the
  checkout.
- **Built-in tools.** Web search, [approved web fetch and offline Firefox capture](docs/WEB-ACCESS.md),
  Rust playground and [microbenchmarks](docs/PERFORMANCE.md), [solvers](docs/SOLVERS.md),
  [planning tools](docs/PLANNING-TOOLS.md), local-model compaction and
  [bounded generation](docs/LOCAL-MODELS.md).
- **Usage and Improve.** Provider-reported token accounting per person, model,
  day and run (unknown values marked unknown). `/improve` edits an isolated
  snapshot separate from the running node.

This is an early local preview. Hosted API adapters, live federation, artifact
editing and hard live-workspace disk quotas are not implemented yet. See
[about Control](docs/about.md), [architecture](docs/ARCHITECTURE.md),
[roadmap](docs/SWARM-ROADMAP.md) and [CONTRIBUTING.md](CONTRIBUTING.md).
