# Architecture

`overtick` is a deterministic, strongly-typed Rust engine, SDK, and server for Screeps.
One `ScreepsBot` implementation and one `.wasm` artifact run on three targets:

1. **Native simulator**: zero-copy in-memory stepping for fast Rust tests and rigs.
2. **Private server**: Wasmtime for raw `.wasm` bots and V8 for JavaScript bots.
3. **Official Screeps**: `overtick-sdk/bridge.js` hosting the `.wasm` on V8 without
   `wasm-bindgen`.

## 1. Workspace, Boundaries, and Versioning

### Layout (flat workspace root)

- `overtick-types` (`wasm32`): shared primitives, constants, views, intents, `ErrorCode`,
  memory/segment limits, and pure rule math.
- `overtick-pathfinder` (`wasm32`): pure Rust `PathFinder` matching official semantics,
  plus our own `DistanceField` and `distance_transform`.
- `overtick-screeps` (`wasm32`): `overtick-pathfinder` behind the `screeps::pathfinder`
  API for `screeps-game-api` bots.
- `overtick-rules` (`wasm32`): synchronous intent validation and intent CPU accounting
  shared by engine, runtimes, and `overtick-sdk` (`local-validate`).
- `overtick-wire` (`wasm32`): linear-memory binary ABI (`TickFrame`, revision-cached lazy
  channels, batched `TickBatch` / `IntentRefusal`, `host_ext`).
- `overtick-engine`: in-memory deterministic simulation kernel (parallel Room Phase,
  sorted-`Outbox` Global Phase, `RuleMod`, `CpuMeter`).
- `overtick-sdk` (`wasm32` + native): split-borrow bot SDK (`WorldView` / `TickOut`) over
  Native `&WorldSnapshot` + `IntentSink` or `overtick-wire`.
- `overtick-sdk/bridge.js`: zero-`wasm-bindgen` JS bridge hosting `overtick-wire` `.wasm`
  bots on Official Screeps.
- `overtick-runtime-wasm`: Wasmtime sandbox (thread CPU metering, epoch interruption,
  vision-isolated wire frames and channels).
- `overtick-runtime-v8`: `rusty_v8` isolate with `shim.js` over shared validation. On
  Unix, `serve` runs each bot in an isolated worker process (locked with seccomp on Linux)
  and re-validates outputs as it does for `.wasm` bots.
- `overtick-server`: official HTTP/SockJS protocol, on-demand JSON diffs for observed
  rooms only, ACID `redb` persistence writing dirty rooms only.
- `overtick-blackbox`: `compio`/`compio-ws`/`cyper` live WebSocket collector, WAL + ZSTD
  Parquet store, `inspect`, single-tick world `export`, room/map `render`, and Wasmtime
  `replay` / `diff`.
- `overtick`: CLI binary (`sim`, `bench`, `serve`, `admin`).
- `template/`: standalone `cargo generate` starter bot, integration test, and `cargo
  deploy` (outside workspace; verified by `scripts/template-check.sh`).
- `oracle/`: Node `@screeps/engine` differential test harness.

### Dependency direction

Dependencies flow strictly downward:

- `overtick-types` has zero engine or runtime dependencies.
- `overtick-rules`, `overtick-wire`, and `overtick-pathfinder` depend only on
  `overtick-types`.
- `overtick-screeps` adds only `screeps-game-api` and `wasm-bindgen` over
  `overtick-pathfinder` and `overtick-types`.
- `overtick-engine` depends only on `overtick-types`, `overtick-rules`, and
  `overtick-pathfinder`.
- `overtick-sdk`, runtimes, blackbox, and server depend downward only.

### Public API promises

- **Bots** depend on `overtick-sdk` alone. Its root exports plus `types`, `pathfinder`,
  `rules`, `host`, and `mods` form the entire public contract (`types` lists each game type
  explicitly so additions to `overtick-types` are never exported by accident).
- **Simulators and test rigs** add `overtick-engine` and `overtick-sdk`'s `native`
  feature; breaking changes document their replacement in `overtick-engine/CHANGELOG.md`.
- All other crates—and `overtick-sdk`'s hidden `wire` and `wasm_abi` modules—are internal.

### Version lines

Three release lines keep unrelated releases out of downstream consumers:

- **SDK (`overtick-sdk-v*`)**: `overtick-sdk`, `-types`, `-rules`, `-wire`, and
  `-pathfinder`. Pre-1.0 breaking changes bump minor; `scripts/api-check.sh` checks
  against the latest tag.
- **Engine (`overtick-engine-v*`)**: `overtick-engine`, under the same pre-1.0 rule.
  Because SDK and engine share `overtick-types`, every SDK release also releases the
  engine. The engine can release alone when crates below it do not change; if the engine
  breaks, the SDK follows. `overtick-sdk`'s optional `overtick-engine` edge is the only
  internal dependency without `=`.
- **Server (`v*`)**: `overtick`, `overtick-server`, `overtick-runtime-wasm`, and
  `overtick-runtime-v8`. Major bumps mean server owners or players must act; minor bumps
  mark new features. Rust APIs of server crates carry no semver promise.

Breaking commits bump their version and `=` requirements in the same commit. A server runs
`.wasm` bots from any SDK matching its `WIRE_MAGIC`; incompatible wire changes require a
new `WIRE_MAGIC` and a major server version.

## 2. Core Data Model

- **Typed per-room tables**: `RoomState` stores entities in typed `Vec`s (`creeps`,
  `power_creeps`, `structures`, `sites`, `sources`, `minerals`, `deposits`, `resources`,
  `tombstones`, `ruins`, `nukes`).
- **Engine-private `Room` wrapper**: `World.rooms` holds `Room`, which adds the action log
  and NPC path memory to `RoomState`. A field no bot may see goes there; snapshots,
  `overtick-sdk`, and the room hooks of `RuleMod` get the inner `RoomState`.
- **Compact representations**:
  - `Pos(u16)` packs `x: 0..50`, `y: 0..50`.
  - `RoomName { wx: i16, wy: i16 }` stores signed world coordinates.
  - `Terrain([u8; 625])` packs 2 bits per tile (plain, wall, swamp).
  - `Store` uses a sparse sorted `SmallVec` with explicit general vs per-resource capacity
    mode.
  - `Effects` live in a sparse `BTreeMap<ObjId, SmallVec<[Effect; 2]>>` side-table (zero
    overhead on unaffected objects).
- **Single validation layer**: `validate_visible_intent` / `validate_intent` and
  `validate_global_intent_view` in `overtick-rules` are shared across Native, Wasmtime
  guest/host, and V8.
- **Rules of a world**: `WorldRules` holds the values that may differ from the official ones, and
  is saved with the world. Only what a bot can see in the world goes there, as the
  constants are compiled into bots.
- **Mods**: `CodeMod` is a `RuleMod` whose code sees the world after each tick and answers with
  commands; `WasmMod` is that code from a file. It gets a fresh instance and a count of
  instructions on each tick, so that a world goes the same way after a restart and on any machine.
- **Rule extensions**: `trait RuleMod` hooks into tick phases; seasonal resources and
  objects stay isolated behind mod-only variants.

## 3. Deterministic Parallel Tick Pipeline

1. **Room Phase** (parallel across active rooms via `rayon`):
   - Collect player and NPC (Source Keeper, Invader, Invader Core) intents.
   - Prune conflicting per-creep intents by official priority rules.
   - Accumulate combat damage and healing against start-of-tick state (creeps execute
     current-tick actions before dying at tick end).
   - Resolve harvesting, construction, spawning, towers, links, labs, factories, and
     power.
   - Resolve movement and pull graphs (swaps, cycles, fatigue, border exits queued into
     the room `Outbox`).
   - Finalize deaths into tombstones and ruins, decay, effect timers, and `RoomEvent`
     logs.
2. **Global Phase** (single-threaded barrier):
   - Drain per-room `Outbox`es sorted by `RoomName` for bit-exact determinism across
     thread schedules.
   - Resolve inter-room transfers, terminal network and market, nukes, GCL/GPL, room
     activation and sleep, and seeded-PRNG director tasks.

## 4. CPU Metering

- **Intent cost**: deterministic `0.2 CPU` per accepted intent in `overtick-rules` (`say`
  and `pull` are free; an object's intent that replaces its earlier one of the same kind
  is not billed twice).
- **Compute cost** (`trait CpuMeter`):
  - Native simulator: `UnlimitedMeter` (passive timing only).
  - Wasmtime and V8: thread CPU time (wall clock on Windows), interrupted via Wasmtime
    epoch or V8 `TerminateExecution` at the official loop timeout (backed by a hard
    wall-clock cap).

## 5. Verification

Official `@screeps/engine` running under `oracle/` is the reference implementation.
Every engine rule is verified with differential tests that feed identical initial states
and intents to both `overtick-engine` and `@screeps/engine`, asserting exact parity on
synchronous `ErrorCode`, post-tick state, and `EventLog`.

Intentional differences for determinism, integer state, and confirmed official JS bug
fixes are cataloged in [`docs/DIVERGENCES.md`](docs/DIVERGENCES.md).
