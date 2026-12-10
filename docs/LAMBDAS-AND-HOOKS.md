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

Bounds: code up to 32 KiB, JSON input up to 256 KiB, timeout 1–60 s (default
15 s), stdout 64 KiB, stderr 16 KiB. Defaults keep throwaway tasks small, while
per-call `memory_mb` may request up to the node cap (default 4,096 MiB) within
an aggregate in-flight RAM pool (default 8 GiB, max 8 concurrent lambdas) that
releases immediately on exit. Node settings in `~/.config/control/` override
these ceilings:

| Node setting | Default | Range | Meaning |
| --- | --- | --- | --- |
| `lambda-memory-gib` | 8 | 1–4096 | Aggregate in-flight RAM pool across concurrent lambdas. |
| `lambda-max-memory-mib` | 4096 | 256–65536 | Per-lambda hard memory cap (clamped to `lambda-memory-gib`). |
| `lambda-max-concurrent` | 8 | 1–64 | Concurrent lambda execution ceiling. |

- **Operator MCP:** `control.lambda.run`
- **Worker MCP (deferred; judges allowed):** `control_lambda_run`
- **CLI:**

```sh
control lambda run --runtime sh --code 'cat' --input '{"x":1}'
control lambda run --runtime python --code @transform.py --input @payload.json --timeout 15
```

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

- **Operator MCP:** `control.policy.get`, `control.policy.set`

## Tier B: named lambdas and per-chat turn hooks

Named lambdas (up to 64 per node) are stored in node state and can be bound to
any chat's `pre_turn` and/or `post_turn` hook. Hooks run strictly outside the
state lock via the offline lambda runner and record their outcome in turn
activity.

```sh
control hooks list
control hooks set-lambda route-hint --runtime sh --code @pre.sh --description "Attach routing note"
control hooks bind CHAT_ID --pre route-hint --post score-turn
control hooks bind CHAT_ID --pre none
control hooks remove-lambda route-hint
```

- **Operator MCP:** `control.hooks.list`, `control.hooks.lambda.set`,
  `control.chat.hooks`

### `pre_turn` JSON contract

Input on stdin:

```json
{
  "chat_id": "c-...",
  "run_id": "r-...",
  "attempt_index": 1,
  "objective": "...",
  "current_model": "codex:gpt-6.1-sol",
  "lenses": ["engineering"],
  "is_bot": false,
  "retry_count": 0
}
```

Optional JSON decision on stdout:

```json
{
  "model": "claude:sonnet",
  "note": "Short context note prepended to this turn (max 4,000 chars).",
  "skip_reason": null
}
```

Setting `skip_reason` cancels the turn before calling a model. Setting `model`
overrides the attempt target through normal provider admission checks.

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
