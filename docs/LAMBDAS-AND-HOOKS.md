# Lambdas, dynamic services and hooks

Control separates long-lived stateful containers from short one-shot code and
per-turn control hooks:

- **Dynamic services** run small persistent containers with zero reservation
  against the node's service memory/CPU pool.
- **Ephemeral lambdas** run one-shot offline snippets with JSON stdin/stdout
  and zero persistent reservation.
- **Tier A verified policies** verify a loop-free policy bundle (`PolicyBundle`)
  against static safety invariants before admission and evaluate provider
  routing and effort selection in-process before each turn.
- **Tier B turn hooks** bind named ephemeral lambdas to a chat's `pre_turn`
  and `post_turn` lifecycle points.

## Dynamic services

`control_service_start` accepts `reservation`:

| `reservation` | Budget weight | Hard container cap | Default for |
| --- | --- | --- | --- |
| `reserved` | 100% RAM and CPU | Selected `shape` or image default | `small`, `medium`, `large`, omitted `shape` |
| `spot` | 25% RAM (min 64 MiB), 0 CPU | Selected `shape` or image default | `tiny` |
| `dynamic` | 0 RAM, 0 CPU | `tiny` only (256 MiB, 1 CPU) | Explicit opt-in |

Dynamic services are capped at 16 concurrent live containers per node. They keep
the same container isolation and `/workspace` volume rules as other services; see
[persistent tools](PERSISTENT-TOOLS.md#compute).

## Ephemeral lambdas

An ephemeral lambda runs a bounded snippet in a throwaway container (`--rm`)
with a read-only root filesystem, no network, `uid/gid 65532`, no credentials
and no host mounts. JSON `input` is passed on stdin; stdout is returned as text
and also parsed into `json` when valid JSON.

| Runtime | Worker profile | Min / default memory | PIDs | `/tmp` tmpfs |
| --- | --- | --- | --- | --- |
| `sh` | Lite, Full | 32 MiB / 128 MiB | 32 | 32 MiB (`noexec`) |
| `python` | Full | 32 MiB / 128 MiB | 32 | 32 MiB (`noexec`) |
| `node` | Full | 32 MiB / 128 MiB | 32 | 32 MiB (`noexec`) |
| `rust` | Lite, Full | 256 MiB / 512 MiB | 64 | 96 MiB (`exec`) |

Bounds: code up to 32 KiB, JSON input up to 256 KiB, stdout 64 KiB, stderr
16 KiB. Defaults keep throwaway tasks small (timeout default 15 s, node cap
60 s; memory default 128 MiB script / 512 MiB rust, node cap 12,288 MiB within
a 16 GiB aggregate in-flight RAM pool and 8 concurrent lambdas that release
immediately on exit). There is no arbitrary compile-time memory or timeout
ceiling — node settings in `~/.config/control/` configure the host's limits:

| Node setting | Default | Minimum | Meaning |
| --- | --- | --- | --- |
| `lambda-memory-gib` | 16 | 1 | Aggregate in-flight RAM pool (GiB) across concurrent lambdas. |
| `lambda-max-memory-mib` | 12288 | 256 | Per-lambda hard memory cap in MiB (clamped to `lambda-memory-gib`). |
| `lambda-max-timeout-seconds` | 60 | 1 | Per-lambda wall-clock timeout cap in seconds. |
| `lambda-max-concurrent` | 8 | 1 | Concurrent lambda execution ceiling. |

- **Operator & Worker MCP (deferred for workers; judges allowed):** `control_lambda_run`
- **CLI:**

```sh
control lambda run --runtime sh --code 'cat' --input '{"x":1}'
control lambda run --runtime python --code @transform.py --input @payload.json --timeout 15
control lambda run --list-named
control lambda run --named ocr-ingest --input @doc.json
```

### Host-brokered lambda networking (vault-free containers)

Lambda containers always stay `--network none` with zero credentials and no
host network interface. When a lambda needs outbound HTTP(S) (for example,
news ingest or calling an OCR API):

1. The operator registers a named lambda with an explicit allowlist of public
   HTTP(S) origins (`allowed_origins`) and optional host-injected vault auth
   headers (`secret_headers`):

```sh
control hooks set-lambda ocr-ingest \
  --runtime python --code @ocr.py \
  --allow-origin https://api.mistral.ai \
  --secret-header 'https://api.mistral.ai|Authorization=mistral-api-key|Bearer '
```

2. Models can list registered named lambdas (`control_lambda_run {"list_named": true}`,
   returning only `name`, `runtime`, `description`, and `allowed_origins` — never
   source code or vault secret references) and invoke them by name
   (`control_lambda_run {"named": "ocr-ingest", "input": {...}}`). Inline worker
   lambdas may also pass `origins` limited strictly to public origins already
   approved for that chat via `WebOrigin` grants (with zero secret headers).
3. Inside the container, a single pre-created regular file `$CONTROL_HTTP_REQ_FILE`
   (`/run/control-http/req.json`, writable under kernel `RLIMIT_FSIZE`, with the
   parent `/run/control-http` directory on the `--read-only` rootfs so no new
   files, symlinks, or unlinked files can be created on the host) and
   `$CONTROL_HTTP_RES_DIR` (`/run/control-http/res`, read-only) are mounted when
   origins are configured, and `$CONTROL_HTTP_ORIGINS` lists the allowed origins.
   The lambda overwrites `$CONTROL_HTTP_REQ_FILE` with one newline-terminated
   JSON line:
   `{"id":"1","method":"POST","url":"https://api.mistral.ai/v1/ocr","headers":{...},"body":"..."}\n`
   (or `"body_base64"` for binary uploads) and reads
   `$CONTROL_HTTP_RES_DIR/res-<id>.json`:
   `{"ok":true,"status":200,"headers":{...},"body":"...","body_base64":null,"truncated":false}`.
4. The host broker enforces public unicast DNS resolution (blocking loopback,
   RFC1918 LAN, link-local metadata, and private IPv6), validates every redirect
   hop against `allowed_origins`, injects bound vault headers strictly on exact
   origin matches (stripping them on cross-origin redirects), and caps calls at
   16 requests per run (1 MiB request body / 2 MiB response body), writing at
   most one limit-reached error response and aborting the container if exceeded.

- **Workflow IR (`control-program`):** `NodeKind::Lambda` embeds the same
  runtime, timeout and memory bounds inside typed port-graph workflows alongside
  `Turn` and `Ganglion` nodes.

## Tier A: verified harness policies

A `PolicyBundle` (`crates/policy`) is a pure, loop-free expression AST covering
five harness decisions: `should_compact`, `compact_action`, `choose_effort`,
`choose_provider`, and `stop_check`.

Before a policy activates, `verify_bundle` checks five safety invariants against
configured `SafetyBounds`:

1. `NoContextOverflow` (`no_context_overflow`) — when
   `context_used_pct >= hard_overflow_pct`, `should_compact` must return `true`.
2. `NoCompactionThrash` (`no_compaction_thrash`) — when
   `turns_since_compact < min_compact_cooldown` and
   `context_used_pct < hard_overflow_pct`, `should_compact` must return `false`.
3. `PreservePinnedEvidence` (`preserve_pinned_evidence`) — every
   `compact_action` output must keep at least `min_pinned_turns` recent turns
   (`NoOp` preserves all).
4. `OperatorBudgetCeiling` (`operator_budget_ceiling`) — when
   `budget_remaining_pct <= low_budget_pct`, `choose_effort` must not return
   `High`.
5. `BoundedStopRefusals` (`bounded_stop_refusals`) — when
   `consecutive_stop_refusals >= max_stop_refusals`, `stop_check` must return
   `AllowStop`.

If any invariant fails, admission fails closed and returns the concrete
counterexample assignment.

Live pre-turn runtime dispatch currently evaluates `choose_provider` and
`choose_effort` (`should_compact`, `compact_action`, and `stop_check` are
verified at admission and stored in the bundle, without active runtime callers
yet):

- `choose_provider`: `Prefer(selector)` (a `backend:model` selector string),
  `Fallback`, `LowestLatency` (ranked from committed attempt durations), and
  `CheapestAvailable` (ranked by model cost tier and weighted billed tokens),
  admitted through standard provider readiness checks.
- `choose_effort`: `Low`, `Medium`, or `High`, applied to local-agent step
  budgets and turn effort guidance.

Commands and MCP tools:

```sh
control policy show
control policy set policy.json [--bounds bounds.json]
control policy clear
```

- **Operator MCP:** `control_policy_get`, `control_policy_set`

## Tier B: named lambdas and per-chat / node-default turn hooks

Named lambdas (up to 64 per node) are stored in node state and can be bound to
any chat's `pre_turn` and/or `post_turn` hook, or configured as node-wide
defaults that apply whenever a chat does not set its own hook. Hooks run
strictly outside the state lock via the offline lambda runner and record their
outcome in turn activity.

```sh
control hooks list
control hooks set-lambda route-hint --runtime sh --code @pre.sh --description "Attach routing note"
control hooks defaults --pre route-hint --signal-room engineering
control hooks bind CHAT_ID --pre route-hint --post score-turn
control hooks bind CHAT_ID --pre none
control hooks remove-lambda route-hint
```

- **Operator MCP:** `control_hooks_list`, `control_hooks_lambda_set`,
  `control_hooks_defaults`, `control_chat_hooks`
- **Worker MCP (deferred; judges allowed):** `control_usage_stats` (read-only
  windowed token/cost snapshot: scoped to the caller's own team for ordinary
  workers, or node-wide for an approved `antibody` observer so a quota/price
  watcher can inspect node burn and post JSON routing hints to `signal_room`).

### `pre_turn` JSON contract

Input on stdin:

```json
{
  "chat_id": "c-...",
  "run_id": "r-...",
  "attempt_index": 1,
  "objective": "...",
  "current_model": "codex:gpt-6.1-sol",
  "role": "judge",
  "persona": "acceptance",
  "parent_model": "codex:gpt-6.1-sol",
  "team_models": [
    {"chat_id": "c-lead", "relation": "parent", "role": "lead", "model": "codex:gpt-6.1-sol", "active": false},
    {"chat_id": "c-worker", "relation": "sibling", "role": "worker", "model": "codex:gpt-6.1-sol", "active": true}
  ],
  "lenses": ["engineering"],
  "is_bot": false,
  "retry_count": 0,
  "unix_seconds": 1760000000,
  "local_hour": 14,
  "local_minute": 30,
  "available_models": [
    {"backend": "codex", "account": "default", "model": "gpt-6.1-sol", "cooling": false, "default": true, "agent_usable": true}
  ],
  "usage": {
    "unknown": false,
    "window_1h_tokens": {"codex": 12000, "codex+default": 12000},
    "window_24h_tokens": {"codex": 48000, "codex+default": 48000}
  },
  "signals": [
    {"room": "engineering", "author": "quota-watcher", "text": "{\"prefer\":\"claude:sonnet\"}", "json": {"prefer": "claude:sonnet"}}
  ]
}
```

Optional JSON decision on stdout:

```json
{
  "model": "claude:sonnet",
  "note": "Short context note prepended to this turn (max 4,000 chars).",
  "skip_reason": null,
  "defer_seconds": null,
  "defer_reason": null
}
```

- Setting `model` overrides the attempt target through normal provider admission
  checks (supporting `backend:model` or `backend+account:model`).
- Setting `defer_seconds` (1–86,400 s, optional `defer_reason`) holds the run
  back in `Queued` until the hold expires without consuming a run slot or
  blocking other chats.
- Setting `skip_reason` cancels the turn before calling a model.
- Scheduled bots (`control_chat_schedule`) also accept optional `window_start`
  and `window_end` (`HH:MM`, daytime or overnight) so timer-only wakes outside
  the active window settle without spending a model slot.

### `post_turn` JSON contract

Input on stdin:

```json
{
  "chat_id": "c-...",
  "run_id": "r-...",
  "ok": true,
  "status": "completed",
  "elapsed_ms": 4200,
  "model": "codex:gpt-6.1-sol",
  "reply_preview": "...",
  "input_tokens": 12000,
  "cached_input_tokens": 9500,
  "output_tokens": 450
}
```

Optional JSON decision on stdout:

```json
{
  "metrics": {"score": 1.0},
  "note": "Optional summary note recorded with the turn activity."
}
```

`metrics` accepts up to 32 finite numeric entries per turn.

## Declarative factory blueprints (`control apply` / `control_factory_propose`)

Operators can apply a full factory — named lambdas (including `allowed_origins` and
operator-only `secret_headers`), Tier A `policy` / `policy_bounds`, node `defaults`,
rooms, and scheduled bots (`every_minutes` or `daily_at`, `window_start`/`window_end`,
`model`, `pre_turn`/`post_turn`) — idempotently in one atomic operation:

```sh
control apply factory.json --dry-run
control apply factory.json
```

Workers can validate a blueprint (`dry_run: true`) or submit one for explicit operator
approval via `control_factory_propose` (refusing `secret_headers` outright). Pending
proposals appear in `control_gates_list` (`kind: "factory"`) and apply atomically only
when approved via `control gate decide factory ID allow` (`control_gate_decide`).
