# overtick

`ARCHITECTURE.md` is the only design document. The code decides anything it does
not; no other file is a source of truth.

Reading costs more than writing: prefer deleting to adding, a type or name to a
sentence, one place for a fact to two, and short reports to long ones.

## Boundaries

- **One rule, one place**: every Screeps constant and rule lives once in
  `overtick-types`, `overtick-rules`, or `overtick-engine`. A second copy in a
  runtime, SDK, or test helper is a bug even when it agrees today.
- **Zero `unsafe` in core crates**: `overtick-types`, `overtick-rules`,
  `overtick-wire`, `overtick-pathfinder`, and `overtick-engine` forbid
  `unsafe_code`.
- **No panics in engine code**: `unwrap_used` and `expect_used` are denied in
  non-test code; handle invalid input via `ErrorCode` or explicit `Result`.
- **Determinism**: no wall-clock reads, no unseeded RNG, and no iteration over
  `HashMap`/`HashSet` whose order can leak into state, `Outbox`, or `EventLog`.
- **Dependency direction (`ARCHITECTURE.md` §1)**: keep `overtick-types`,
  `overtick-rules`, and `overtick-wire` lightweight and
  `wasm32-unknown-unknown`-clean.
- **Latest dependency versions**: when adding a crate in `Cargo.toml`, check
  `cargo info <crate>` and declare the latest release that is at least 7 days old at
  its leftmost non-zero SemVer component (e.g. `1`, `0.23`, `0.4`).

## Writing prose

- Code says *what*; comments say only *why* (engine quirk, official parity
  reason, rejected alternative), 1–2 lines. Default: no comment.
- Paraphrase test: hide the code and read the comment; if it restates the code,
  delete it.
- Only `ARCHITECTURE.md`, `AGENTS.md`, `README.md`, and `CHANGELOG.md` live at
  root unless asked.
- What the owner of a server or of a JavaScript bot has to change goes in `CHANGELOG.md`
  with the change; for Rust bots and `overtick-blackbox` it is
  `overtick-sdk/CHANGELOG.md`, for simulators `overtick-engine/CHANGELOG.md`.

## Verification & Gates

`./scripts/check.sh` must pass before a change of code ships. It needs Nix
(with flakes) and rustup (with a nightly toolchain), and enforces:
1. Nightly `rustfmt --check` matching `rustfmt.toml`.
2. `cargo clippy --workspace --all-targets -- -D warnings`.
3. `cargo clippy` on the `wasm32-unknown-unknown` crates (see the script).
4. `rustqual` complexity and duplication checks.
5. `scripts/api-check.sh`: a break in a published API needs a version bump.
6. `cargo nextest run --workspace` (including `@screeps/engine` differential tests), and
   the doc tests.
7. `scripts/template-check.sh`: `template/` builds and plays as the project it becomes. It is
   generated from `main` but takes the released SDK, so what it uses of a new API needs a
   release of the SDK.

Every new engine mechanic must include a differential test against `oracle/`
matching official `@screeps/engine` behavior.

## Version control

Where `.jj/` exists, all mutations go through `jj` (always pass `--no-pager`, and
`-m` in non-interactive shells) and git is read-only. A plain git clone uses git.

### Shipping a change

Bots and servers of others run on this code: nothing reaches `main` unreviewed.
`BASE` is this repository's newest `main`, so fetch first: `origin/main`, or in a
fork `upstream/main` (`main@origin`, `main@upstream` in jj). `REV` is the change
to ship.

1. Review the whole diff with your harness's `/code-review`, or with a fresh agent
   if it has none, against this file and against the issue. Resolve every finding:
   fix it, or say in the report why not.
   - jj: `jj diff --from 'fork_point(BASE | REV)' --to REV`
   - git: `git diff BASE...HEAD`, all committed
2. One change per issue: a conventional-commit subject, a `Fixes #<n>` where there
   is an issue, and the line `Reviewed: code-review (<harness>/<model>)`. Review
   again what you edit later.
3. Ship. The gate runs `check.sh`, so do not run it just before.
   - With jj and push access: check that all of `jj log -r 'BASE..REV'` ships, then
     `jj ship [-r REV]` (`scripts/ship.sh` has the alias to set).
   - Else: rebase onto `BASE`, run `./scripts/gate.sh BASE` (its name in git), open
     a pull request. No agent to review with? Leave the `Reviewed` line out; a
     maintainer reviews.
4. Merging a pull request: `./scripts/pr.sh <n>` shows the diff to review and the
   command that then runs the gate on it, merged with `main`. That one prints the
   command to squash it, which needs your own `Reviewed` line. CI is one more look,
   not a condition.
5. Release (tag, crates.io) only when asked, and only the line that changed
   (`ARCHITECTURE.md` §1). `./scripts/release-notes.sh TAG` must pass on the local tag
   before it is pushed; the tags of the SDK and its engine need each other, so push both
   at once. Publish with `--locked` and `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`:
   `.cargo/config.toml` refuses our own crates too while they are new.
