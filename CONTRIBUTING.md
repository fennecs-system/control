# Working on Control

Keep `main` ready for someone to clone, build and use. Make changes on a short-lived
feature branch, run the relevant local checks before pushing, and open a pull
request. The maintainer merges after its Rust checks pass; coding agents do not
merge pull requests. Deploy the merged revision when requested. Fix a failing
main build before starting another feature.

After a successful deployment and health checks, follow the cleanup rule in
[AGENTS.md](AGENTS.md): remove obsolete clean worktrees, verified merged branches
and their old scratch files. Preserve unrelated or unmerged work and current
diagnostics. Do not perform this cleanup before deployment succeeds.

```sh
git switch main
git pull --ff-only
git switch -c feature/short-description
```

Use the tools pinned by `flake.lock`:

The Nix environment also supplies the wasm-bindgen CLI matching `web/Cargo.lock`,
so Trunk uses the installed tool instead of downloading a GitHub release archive.
Keep that CLI version aligned when updating the web lockfile.

`hosting/dev-env.sh` is a cached `nix develop`: it evaluates the dev shell once
into the gitignored `.nix/` (kept as a GC root) and reuses it until `flake.nix` or
`flake.lock` changes, so later shells start without contacting the Nix daemon.
`hosting/dev-env.sh -- CMD` runs one command; `CONTROL_DEV_REFRESH=1` rebuilds;
with direnv, `direnv allow` loads it through `.envrc`.

```sh
nix develop    # or: hosting/dev-env.sh
cargo fmt --all --check
cargo fmt --check --manifest-path web/Cargo.toml
cargo fmt --check --manifest-path tools/code-metrics/Cargo.toml
rustfmt --check tools/*/main.rs
cargo test --locked --workspace
cargo test --locked --manifest-path web/Cargo.toml
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --no-default-features --lib --bin control
cargo clippy --locked --no-default-features --lib --bin control -- -D warnings
cargo clippy --locked --manifest-path web/Cargo.toml --all-targets -- -D warnings
cd web
trunk build --release --locked
cd ..
cargo build --release --locked --bins
```

Formatting follows `rustfmt.toml` (width 120, edition 2024); run `cargo fmt --all`,
the two `--manifest-path` variants and `rustfmt tools/*/main.rs` to fix it. The
one-off reformat is listed in `.git-blame-ignore-revs`; to skip it in blame, run
`git config blame.ignoreRevsFile .git-blame-ignore-revs` once.

Tests never use the operator's node. In test builds (`cfg(test)`, and the
`control-config` `test-isolation` feature that the root crate's self
dev-dependency and each client crate's dev-dependencies turn on for every
`cargo test` build) `config::directory` and
`config::state_directory` ignore XDG and HOME: they use `CONTROL_CONFIG_DIR` and
`CONTROL_STATE_DIR` when set, and otherwise a per-process directory under the
system temporary directory (`config::test_root`). They panic rather than return
`~/.config/control`, `~/.local/state/control` or their XDG equivalents, even when
named explicitly. Every node path (state files, Discord files, image pins,
credentials) derives from these two helpers; Codex credentials resolve only
`CONTROL_CODEX_AUTH_FILE` or the test root in tests. New path helpers must do the
same, and the guard tests in `crates/config/src/tests.rs` and `src/worker/tests.rs`
should list them. Setting both variables to scratch directories when running
tests remains good practice, especially for ignored live checks.

Tests run on parallel threads of one process. Name scratch directories, container
names and labels with `test_support::scratch` or `test_support::unique` (pid plus
a process-wide stamp), never the pid or the clock alone, and key any
process-wide test registry by such a unique id.

Keep substantial unit-test suites beside their implementation: `file.rs` uses
`#[cfg(test)] mod tests;` to load `file/tests.rs`. They retain private access and
the same module paths. Keep short usage/contract documentation near the API and
point to the adjacent tests for complete examples. Use top-level `tests/` for
integration tests that need public interfaces or a separate process. Splitting
source files helps navigation/context; it does not itself create a compilation
boundary or remove test code from production (the cfg already does that).
Existing suites follow this layout throughout the repository, including shared
standalone tools. Crate entry points and shared `#[path]` modules use explicit
paths where needed; keep those paths relative to their declaring source file.

CI runs those checks on Linux for pull requests and pushes to `main`; macOS is
checked locally before merge, and a change to `docs/`, `README.md`,
`CONTRIBUTING.md` or `AGENTS.md` alone does not run CI (`DESIGN.md` is compiled into the binary, so it does).
The default `standard` feature bundles all clients. The only other distribution
is the API-only server (`--no-default-features`). Keep client dependencies out of its
normal dependency graph and verify a release build without browser assets.
The shared MCP client remains available to the server without terminal code.
It needs no provider credentials and makes no model calls. The ignored browser,
container and authenticated model checks are explicit local checks; run the ones
relevant to changes in those boundaries. Report what was tested and any remaining
limits in the pull request. Keep credentials and personal node configuration
outside the checkout.

Linux CI runs standard checks, headless checks and both release builds in parallel.
Both release jobs smoke-test their own binary. Only the standard release restores
or builds browser assets. The required check passes when all four jobs succeed.
A failure cancels outstanding work in the matrix.

CI caches the Nix store and evaluation data, Cargo downloads, Trunk tools,
compiled targets and the finished WASM bundle. Each job reuses a target snapshot
keyed by runner, toolchain, manifests and lockfiles. Source-only changes reuse
that snapshot without uploading another copy. After dependency changes Cargo
can reuse compatible outputs from the same job and toolchain. Cargo still checks
freshness. CI disables debug symbols and incremental compilation to limit size.

Linux Trunk tools use a dedicated XDG cache under the runner's temporary directory,
which is included in the downloads cache. This avoids depending on permissions of
a restored home-cache parent. macOS retains its native Library/Caches location.

Only an exact bundle cache hit skips Trunk. Its key covers the UI sources,
configuration, lockfile, shared context crate, Nix environment and workflow; a
backend-only change can reuse the UI. There is no fallback for finished bundles.
Nix caches have one immutable key per environment rather than per source commit;
they retain flake inputs as well as tool outputs without garbage collecting the
inputs before upload. The first run fills caches; later runs still rebuild any
changed Rust code. GitHub can evict caches when the repository quota is reached.

The current workflow does not build Docker images, so Docker/BuildKit layer
caching would add no benefit here. If image jobs are added, cache their Nix store
derivations (the images are declared in Nix). Compiler caches such as sccache are
another option if timings show target-cache transfers cost more than they save;
avoid duplicating both caches without measuring. A shared Cachix/FlakeHub binary
cache can also share Nix outputs outside GitHub, but needs separate configuration.

Dependabot checks action pins and both Cargo workspaces weekly, grouping version
updates by ecosystem to reduce redundant CI runs. Security updates have separate
groups when Dependabot security updates are enabled in repository settings.
Action versions stay pinned to release commits; Dependabot can update those pins.

Require the `Rust (ubuntu-latest)` check on `main` in GitHub
branch rules, along with pull requests, no force pushes and no branch deletion.
Branch rules are repository settings; the workflow file does not enable them.
Keep review requirements practical for the current maintainers while preserving
the CI gate.

The separate [codebase metrics](docs/CODE-METRICS.md) workflow reports source size,
complexity hotspots and clone candidates against the base revision. It is advisory;
do not make it a size/complexity merge gate. Changes to its standalone Rust tool
should run its locked tests and strict Clippy with
`--manifest-path tools/code-metrics/Cargo.toml`, plus a real snapshot comparison.

## Coupling report

`examples/coupling` is an advisory report of the coupling that is still being
removed from core logic, counted in non-test source: functions taking the whole
`State` or `Store`, thread spawns outside the spawner, `thread::sleep`, mutable
global statics, ambient clock calls, `fs`/`Command` use outside the I/O edge
modules, `engine::isolation()` calls, HTML outside the page modules,
`Backend::<provider>` branches outside the backend module and HTTP handlers that
write their own reply. The matching is textual, so the counts are proxies; the
table says what each one matches. It never fails a build and no counts are
committed.

```sh
cargo run --quiet --example coupling                 # table for this checkout
cargo run --quiet --example coupling -- BASE HEAD    # only the metrics that changed
```

`BASE` is a source tree or a saved table; `HEAD` is a source tree. A change prints
lines such as `coupling: fn_state 460 -> 463 (+3)` and a summary. A rise is a hint
to pass the capability in, or return data or effects for the edge to run, instead.
`tests/coupling_report.rs` only checks the matchers.
