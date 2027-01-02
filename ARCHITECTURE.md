# Architecture

`overtick` is a Rust development environment for Screeps bots, built on a
deterministic, strongly-typed engine.
It serves three targets from one `ScreepsBot` trait and one `.wasm` artifact:
a microsecond-level headless simulator for Native Rust bots, a multi-user
private server (Wasmtime for Rust bots, V8 for JS bots), and the official live
Screeps server via `overtick-sdk/bridge.js` (zero `wasm-bindgen`).

## 1. Crate Layout (flat workspace root)

- `overtick-types` — Shared strongly-typed primitives, constants, views,
  intents, `ErrorCode`, memory/segment validation, and pure rule arithmetic.
  `wasm32`-compatible.
- `overtick-pathfinder` — Pure Rust `PathFinder` matching official semantics.
  `wasm32`-compatible.
- `overtick-screeps` — `overtick-pathfinder` behind the `screeps::pathfinder`
  API, for existing `screeps-game-api` bots. `wasm32`-compatible.
- `overtick-rules` — Shared `wasm32`-clean synchronous intent validation rules
  used by both `overtick-engine` and `overtick-sdk` (`local-validate` feature).
- `overtick-wire` — Compact linear-memory binary ABI (`TickFrame`, lazy
  revision-cached channels, batched `TickBatch` / `IntentRefusal`, `host_ext`).
  `wasm32`-compatible.
- `overtick-engine` — Pure in-memory deterministic kernel: parallel Room Phase,
  sorted-`Outbox` Global Phase, pluggable `RuleMod` and `CpuMeter`.
- `overtick-sdk` — Split-borrow Rust Bot SDK (`WorldView` / `TickOut`)
  compiling the same bot code to Native (zero-copy `&WorldSnapshot` +
  `IntentSink`) and `wasm32` (`overtick-wire` guest ABI).
- `overtick-runtime-wasm` — Wasmtime sandbox (thread CPU time + epoch timeout,
  vision-isolated `overtick-wire` snapshots and channels).
- `overtick-runtime-v8` — `rusty_v8` isolate for JS bots: `shim.js` is our own
  build of the official game objects over the shared validation. `serve` runs
  each bot in a process of its own, locked with seccomp on Linux, and checks what
  it sends as it does the calls of a `.wasm` bot.
- `overtick-sdk/bridge.js` — Zero-`wasm-bindgen` Official Screeps JS runtime
  hosting unified `overtick-wire` `.wasm` bots directly on V8.
- `overtick-server` — Official HTTP/SockJS client protocol, on-demand JSON room
  diffs for observed rooms only, ACID `redb` per-room snapshots (dirty rooms only).
- `overtick-blackbox` — `compio`/`compio-ws`/`cyper` 24/7 Screeps WebSocket
  blackbox collector, WAL + ZSTD Parquet archive, timeline inspector,
  one-tick world `export`, room and map pictures (`render`), and Wasmtime
  single/two-wasm wire replayer (`replay` / `diff`).
- `overtick` — Top-level CLI (`sim` / `bench` / `serve` / `admin`).
- `template/` — What `cargo generate` makes a bot project from: a one-room bot, its
  test, and `cargo deploy`. Not in the workspace; `scripts/template-check.sh` checks it.
- `oracle/` — Node `@screeps/engine` differential testing harness.

Dependency direction flows strictly downward: `overtick-types` sits at the root
with zero engine or runtime dependencies; `overtick-rules`, `overtick-wire`,
and `overtick-pathfinder` depend only on `overtick-types`; `overtick-screeps`
adds only `screeps-game-api` and its JS glue to `overtick-pathfinder`; `overtick-engine`
depends only on those core crates; `overtick-sdk`, runtimes, and server depend
downward, never the reverse.

What outside code may lean on, by reader:

- **Bots** use `overtick-sdk` alone. Its root names and `types`, `pathfinder`,
  `rules` and `host` are the whole promise; `types` lists each game type by
  name, so an addition to `overtick-types` is not published by accident.
- **Simulators and rigs** add `overtick-engine` and the SDK's `native` feature.
  These may change, with the replacement named in the changelog.
- Every other crate, and the SDK's hidden `wire` and `wasm_abi`, is internal.

Three lines of versions, so that each reader sees only releases that matter:

- **SDK**: `overtick-sdk`, `-types`, `-rules`, `-wire` and `-pathfinder`, tagged
  `overtick-sdk-v*`. Before 1.0 a break raises the minor version;
  `scripts/api-check.sh` compares with the last tag.
- **Engine**: `overtick-engine`, tagged `overtick-engine-v*`, by the same rule. Both
  need the same `overtick-types`, so a release of the SDK releases the engine too. The
  engine goes alone if nothing below it changed; if it broke, the SDK follows, whose
  requirement is the only one without `=`.
- **Server**: `overtick`, `overtick-server` and the two runtimes, tagged `v*`. The
  major version says that an owner or the players have to act, the minor one that
  something is new. The Rust API of these crates follows no such rule.

What breaks raises the version, and its `=` requirements, in the commit that
breaks. A server takes bots of any SDK with its `WIRE_MAGIC`: a change that an
older bot or server cannot read needs a new one, and a major version of the server.

## 2. Core Data Model

- **Typed SoA/table layout per room**: `RoomState` stores entities in typed
  tables (`creeps`, `power_creeps`, `structures`, `sites`, `sources`,
  `minerals`, `deposits`, `resources`, `tombstones`, `ruins`, `nukes`).
- **`Room` wraps `RoomState`** in the engine: `World.rooms` holds `Room`, which
  adds the action log and NPC path memory. A field no bot may see goes there;
  snapshots, the SDK and `RuleMod` get the inner `RoomState`.
- **Compact primitives**:
  - `Pos(u16)` packs `x: 0..50`, `y: 0..50`.
  - `RoomName { wx: i16, wy: i16 }` holds signed world coordinates.
  - `Terrain([u8; 625])` packs 2 bits/tile (plain / wall / swamp).
  - `Store` uses a compact sparse sorted representation (`SmallVec`) with
    explicit capacity mode (general vs per-resource).
  - `Effects` live in a sparse side-table (`BTreeMap<ObjId, SmallVec<[Effect; 2]>>`),
    zero bytes per unaffected object.
- **Single source of truth for validation**:
  `validate_intent(&RoomState, time, user, &Intent, &ctx)` is shared
  by Native, Wasmtime guest/host, and V8 bridges.
- **Extension points**: `trait RuleMod` hooks into tick phases; custom Season
  resources/objects stay isolated behind mod-only variants.

## 3. Deterministic Parallel Tick Pipeline

1. **Room Phase** (parallel across active rooms via `rayon`):
   - Gather user intents + NPC (SK / Invader / Core) intents.
   - Prune per-creep conflicting intents by official priority rules.
   - Accumulate combat damage and healing against start-of-tick state (creeps
     execute their current-tick intents before dying at end-of-tick).
   - Resolve economy, construction, spawning, towers, links, labs, factories,
     and power.
   - Resolve movement and pull graphs (swaps, cycles, fatigue, exit tiles into
     `Outbox`).
   - Finalize deaths into tombstones/ruins, decay, effect countdowns, and
     `RoomEvent` logs.
2. **Global Phase** (single-threaded sync point):
   - Drain per-room `Outbox`es sorted by `RoomName` for bit-exact determinism
     independent of thread scheduling.
   - Process inter-room transfers, terminal/market, nukes, GCL/GPL, room
     activation/sleep, and seeded-PRNG cron jobs.

## 4. CPU Metering

- **Intent cost**: deterministic `0.2 CPU` per accepted intent in the shared
  validation layer.
- **Compute cost** via pluggable `CpuMeter`:
  - Native sim: `UnlimitedMeter` (passive timing only).
  - Wasmtime and V8: thread CPU time (wall clock on Windows), stopped by an
    epoch / `TerminateExecution` at the official loop timeout.

## 5. Verification

Official `@screeps/engine` running under `oracle/` is the behavioral oracle.
Every engine rule is verified with differential tests feeding identical initial
states and intents to both `overtick-engine` and `@screeps/engine`, asserting
exact parity on synchronous `ErrorCode`, post-tick state, and `EventLog`.

Intentional divergences retained for determinism, integer typing, or fixes to
confirmed official JS bugs are documented in [docs/DIVERGENCES.md](docs/DIVERGENCES.md).
