# Repository workflow

Use a feature branch for changes and conventional commit messages
(`feat(scope): ...`, `refactor(scope): ...`, `fix(scope): ...`, `docs(scope): ...`).
Run the relevant local checks before pushing and report their results in the pull
request. Agents may merge a PR through Control's vault-backed GitHub merge tool
only after all of the following gates pass:
- All relevant local checks pass (`fmt`, strict `clippy -D warnings`, workspace
  tests, and `--no-default-features` check).
- A Control Codex review subagent has reviewed the PR for zero unnecessary
  duplication, adherence to functional design, core driving philosophy, the
  roadmap, and (for UI changes) [docs/UI-STYLE-BIBLE.md](docs/UI-STYLE-BIBLE.md),
  strong typing, lifted effects, and avoiding boxing future work in.
- Significant runtime, state, or hot-path changes pass `control-perf` flamegraph
  and latency/lock-hold regression checks against `main`.

Keep `main` buildable; fix a failed main check before starting another feature.
After a significant chunk of merges lands on `main`, pull and redeploy the local
Control node and trigger the macOS preview workflow (`.github/workflows/macos-preview.yml`,
`publish=true`) through Control's vault-backed dispatch tool. See
[CONTRIBUTING.md](CONTRIBUTING.md) for the local validation commands and check scope.

Only after the merged application has redeployed successfully and health checks
pass, clean up obsolete clean worktrees, verified merged branches and scratch files
from that work, then prune stale refs. Check branch tips before deleting them.
Preserve dirty worktrees, unmerged work, active resources, credentials, required
helpers and current verification/deployment logs. If deployment fails, retain the
worktrees and artifacts needed to diagnose or recover it.

Application code is Rust/WASM. Nix builds environments and tools; shell is for
setup infrastructure. Do not introduce authored JavaScript or Python.
Non-Rust third-party tooling is allowed only inside tool/agent containers;
Control and authored integrations remain Rust/Haskell/Lean/WASM/Nix. An upstream
container dependency does not authorize a host Node service or JavaScript adapter.
Agent-generated programs outside this repository may use other languages inside
explicitly granted tool containers. Keep task-specific servers, game adapters
and their configuration out of Control's maintained source; provide generic
resource, transport and tool capabilities instead.

Personal node configuration and credentials belong outside the checkout under
the configured home-directory roots. Never read or print credential contents.
Preserve unrelated user changes when staging and committing.
