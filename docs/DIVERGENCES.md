# Intentional Divergences from Official Screeps

`overtick` targets behavioral parity with `@screeps/common` (`^2.17.1`),
`@screeps/engine` (`^4.4.4`), `@screeps/driver` native `pf.cc`, and the official
HTTP/SockJS client protocol. Unintended differences are bugs verified against `oracle/`.

This reference lists the **intentional** differences kept for determinism, typed integer
state, confirmed official JS bug fixes, and private-server operations (see
[`ARCHITECTURE.md`](../ARCHITECTURE.md)).

---

## 1. Determinism: Tick-Based Clocks Replacing `Date.now()`

`@screeps/engine` uses `Date.now()` for long timers, tying outcomes to wall-clock speed.
`overtick-engine` reads a clock only for CPU metering and derives all game timers from
`world.time`, converting to Unix milliseconds only at `overtick-server`'s client
boundary:

| Mechanic | Official | Overtick | Source |
| :--- | :--- | :--- | :--- |
| Market order lifetime | `2_592_000_000` ms (30 days) | `864_000` ticks (`MARKET_ORDER_LIFE_TIME_TICKS`, 30 days @ 3 s/tick) | `overtick-types/src/constants.rs`, `overtick-engine/src/processor/market.rs` |
| PowerCreep spawn cooldown | `28_800_000` ms (8 h) | `9_600` ticks (`POWER_CREEP_SPAWN_COOLDOWN_TICKS`) | `overtick-types/src/power.rs`, `overtick-engine/src/processor/power_creeps.rs` |
| PowerCreep delete cooldown | `86_400_000` ms (24 h) | `28_800` ticks (`POWER_CREEP_DELETE_COOLDOWN_TICKS`) | `overtick-types/src/power.rs`, `overtick-engine/src/processor/power_creeps.rs` |
| `ControllerSign.datetime` | `Date.now()` at sign time | `time * 3000` ms in engine (`datetime_ms` preserved on JSON import); `overtick-server` stamps wall-clock time post-tick | `overtick-engine/src/processor/controller.rs`, `overtick-engine/src/screeps_json.rs`, `overtick-server/src/runtime.rs` |
| `Game.market.getHistory()` buckets | UTC calendar day (`YYYY-MM-DD`) | `28_800`-tick buckets (`day-NNNN`, rolling 14 per resource) | `overtick-engine/src/processor/market.rs` |
| Portal `unstableDate` | `Date.now() + PORTAL_UNSTABLE` ms | Tick `unstable_time` -> `decay_time = time + PORTAL_DECAY` | `overtick-types/src/entities.rs`, `overtick-engine/src/processor/structures.rs` |
| `Game.map.getRoomStatus().timestamp` | `Date.now()` epoch ms | Tick `end_time` in engine/V8; Unix ms on `overtick-server` HTTP API | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http.rs` |
| `MarketOrder.createdTimestamp` | Creation epoch ms | Omitted in engine/V8 (tick `created` exposed); synthesized as Unix ms on HTTP API | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http.rs` |

---

## 2. Determinism: Seeded PRNG & Iteration Order

`@screeps/engine` calls `Math.random()` and iterates DB/JS insertion order.
`overtick-engine` uses `SplitMix64` / `mix64` keyed on `(seed, room, time, entity_id)`
and `BTreeMap` / sorted `Pos` order:

| Mechanic | Official | Overtick | Source |
| :--- | :--- | :--- | :--- |
| Stronghold collapse, tower refill & targeting | `Math.random()` jitter on collapse and tower refills; bunker4/5 kill estimates have ±15% noise and random tie-breaks | Fixed `STRONGHOLD_DECAY_TICKS = 75_000` (midpoint roll; `oracle/` pins `Math.random` to `0.5`), fixed refill cadence, zero estimate noise, middle candidate on ties | `overtick-engine/src/stronghold.rs` |
| Stronghold loot, guards & placement | `Math.random()` rolls; `_.sample` over valid centers | Same algorithms driven by seeded `SplitMix64` | `overtick-engine/src/stronghold.rs` |
| `WorldDirectorMod` cadence | Wall-clock cron (5/15 min); per-bus-room `powerBankTime`; deposit throughput gate; `genInvaders` on inactive rooms only; `genStrongholds` every 5 min | Per-tick cadence: one PowerBank/Deposit room per interval; raids checked in all rooms (`createRaid` bodies/squads/goals); one stronghold per core-less sector every `stronghold_interval` (`100`) ticks | `overtick-engine/src/director.rs` |
| Stronghold antinuke `hitsTarget` | Persisted every 10 ticks | Recomputed from nukes alive at the last 10th tick (nukes landing since drop out early) | `overtick-engine/src/stronghold.rs` |
| Worldgen terrain | `cli/map.js` cellular terrain | Same, seeded; highways, sealed borders, spread keeper-room objects, and prebuilt keeper/center extractors match live shards (as in xxscreeps) | `overtick-engine/src/worldgen.rs` |
| Legacy `Spawn.createCreep` auto-name | `Math.random()` suffix | `${spawn.name}_${Game.time}_${seq}` | `overtick-runtime-v8/src/shim.js` |
| `MovementPlanner` pull-chain deadlock tie-break | JS object insertion order | Sorted `Pos` order (differs only on simultaneous pull-chain deadlocks) | `overtick-engine/src/processor/movement.rs` |
| Cross-user Market stage order | Per-user loop (allows `changeOrderPrice` front-running `deal` by user order) | Staged across all users (`create` -> `changePrice` -> `extend` -> `cancel` -> `deal`) | `overtick-engine/src/processor/market.rs` |
| Inter-shard `directDeals` order | `_.shuffle(directDeals)` | User/intent submission order | `overtick-engine/src/processor/market.rs` |
| `TerminalNode` placement & `Mineral` density | `Math.random()` | Seeded (`find_terminal_node_position`, `next_mineral_density`) | `overtick-engine/src/processor/terminal_nodes.rs`, `overtick-engine/src/processor/harvest.rs` |
| Room tick phase ordering | Single pass over `roomObjects` in DB insertion order | Fixed typed phases (`controller` -> `sources` -> `deposits` -> `minerals/extractors` -> `structure decay` -> `keeper lairs` -> `spawns` -> `nukes` -> `ruins` -> `creeps` -> `power creeps` -> `links` -> `tombstones` -> `terminal nodes`), with dropped piles decaying in their creation slot among creeps/power creeps; differs by 1 tick only when a newer structure/nuke interacts with an older entity, or a structure/ruin/tombstone feeds a pile across its slot | `overtick-engine/src/processor/mod.rs` |
| Store resource order (corpse into container, store spilling to piles) | Store key insertion order | `RESOURCES_ALL` order (decides tombstone overflow and pile IDs / `find` / `lookFor` order when multiple resources spill on one tile) | `overtick-types/src/store.rs`, `overtick-engine/src/processor/combat.rs` |

---

## 3. Strongly-Typed Integer Arithmetic

| Mechanic | Official | Overtick | Source |
| :--- | :--- | :--- | :--- |
| `POWER_BANK_HIT_BACK` fractional damage | Float `hits` (`100 - 0.5 = 99.5`; `1 - 0.5 = 0.5` survives) | `u32` `hits`: floors fractional damage, clamps surviving creeps to `>= 1` HP, and truncates hit-back event `damage` | `overtick-engine/src/processor/combat.rs` |
| Market prices & fees | IEEE-754 float credits | Integer millicredits (`u64`, `1000 = 1.000` credit); prices `< 0.0005` round to `0` (`ERR_INVALID_ARGS`, skipped on import); expired-order fee refunds truncate to millicredits | `overtick-types/src/market.rs`, `overtick-engine/src/processor/market.rs`, `overtick-runtime-v8/src/shim.js` |
| `Game.market.getHistory()` `avgPrice` / `stddevPrice` | Float sums + `toFixed(3)` (`calcMarketStats`) | Exact integer sums of `amount·price` and `amount·price²` per bucket, rounded half-up to 1 millicredit | `overtick-types/src/market.rs`, `overtick-engine/src/processor/market.rs` |
| NPC sell deal on its own terminal | `executeTransfer` debits unowned seller without stock check, allowing negative/`NaN` stock | Clamps stock debit at `0` | `overtick-engine/src/processor/market.rs` |
| `RoomName::from_str` | Some helpers accept lowercase (`w0n0`) | Canonical uppercase `[WE]\d+[NS]\d+` plus `'sim'`; rejects `W32767N32767` (whose packed coordinates represent `'sim'`) | `overtick-types/src/coords.rs`, `overtick-runtime-v8/src/shim.js` |
| Fractional `amount` (`drop`, `transfer`, `send`, ...) | Stored as float in stores and piles | Floored to whole units | `overtick-runtime-v8/src/shim.js` |
| Negative `creep.drop` after a valid `drop` same tick | Overwrites the earlier `drop` with a no-op | Queues nothing; earlier `drop` stands | `overtick-runtime-v8/src/shim.js` |
| `say` / `signController` truncation | UTF-16 `substring`, can split a surrogate pair | Truncates before an incomplete surrogate pair | `overtick-engine/src/processor/controller.rs` |
| `spawnCreep` with `energyStructures` in another room | API counts all visible rooms, processor fails silently | Validation counts only the spawn's room (`ERR_NOT_ENOUGH_ENERGY`) | `overtick-rules/src/validate.rs` |

---

## 4. Official Engine Bugs Intentionally Not Replicated

| Official Bug | Official Location | Overtick Behavior | Source |
| :--- | :--- | :--- | :--- |
| Nuke `upgradeBlocked` precedence bug (`user && !invulnerable && !upgradeBlocked \|\| upgradeBlocked < gameTime`) | `nukes/tick.js:70-72` | Sets `CONTROLLER_NUKE_BLOCKED_UPGRADE` (`200`) only on owned, non-invulnerable controllers | `overtick-engine/src/processor/endgame.rs` |
| `attackController` falsy check (`!object.downgradeTime`) resets timer at tick `0` | `controllers/tick.js:33` | `Option<u32>` distinguishes `None` from `Some(0)` | `overtick-engine/src/processor/controller.rs` |
| Timed (novice/respawn) walls lose hits in memory only (`_damage.js` never persists), making ownerless ones indestructible while yielding `dismantle` energy forever | `processor/intents/_damage.js:30,43-45`, `creeps/dismantle.js` | Timed walls take no damage; dismantling an ownerless one yields no energy | `overtick-engine/src/processor/combat.rs`, `overtick-engine/src/processor/work.rs` |
| Nuke hitting a PowerBank throws (`nuke` lacks `actionLog` for hit-back) | `_damage.js` | Applies damage without hit-back | `overtick-engine/src/processor/endgame.rs` |
| Filtered `find(FIND_EXIT, opts)` poisons the room's `FIND_EXIT` cache for the rest of the tick | `game/rooms.js:252-258` | Filters apply only to their own call | `overtick-runtime-v8/src/shim.js` |
| Numeric-string `amount` concatenates with `+` (`link.transferEnergy(t, '10')` -> `ERR_FULL`) | `game/structures.js:532` et al. | Coerces numeric strings to numbers | `overtick-runtime-v8/src/shim.js` |
| `Tombstone.creep` PowerCreep `level` off-by-one (`level * 1000` / `level * 100`) | `game/tombstones.js:195,215` | Reports `(level + 1) * 1000` `hitsMax` and `(level + 1) * 100` `storeCapacity` | `overtick-runtime-v8/src/shim.js` |
| Same-tick `createPowerCreep`/`renamePowerCreep` duplicate names & stale `spawn`+`upgrade` room object | `global-intents/power/{create,rename,spawn,upgrade}PowerCreep.js` | Rejects same-tick duplicate names; syncs `level`/`hitsMax`/`storeCapacity` onto spawned object | `overtick-engine/src/processor/power_creeps.rs` |
| `PowerCreep.transfer` to a controller calls missing `this.upgradeController`, throwing `TypeError` | `game/power-creeps.js:131`, `game/creeps.js:456` | Returns an `ErrorCode` without throwing | `overtick-rules/src/validate.rs` |
| Removing a same-tick insert in `bulk.js` (e.g. a pile decaying to 0 on drop) decrements `insertCnt` and overwrites another pending insert | `@screeps/driver` `lib/bulk.js` `remove` | Preserves all created objects (`oracle/real_driver.cjs` patches `bulk.js` to match) | `oracle/real_driver.cjs` |
| Stronghold deploy on a PowerCreep calls `creeps/_die`, reading `body.length` and throwing | `invader-core/stronghold/stronghold.js:85-87`, `creeps/_die.js:15` | Kills the PowerCreep cleanly | `overtick-engine/src/stronghold.rs` |
| `new RoomPosition(x, y, 'E128N1')` packs into 8 bits and reads back as `W127N1` | `game/rooms.js` (`__packedPos`) | Preserves the room name | `overtick-runtime-v8/src/shim.js` |
| Multi-user intents in one room/tick overwrite earlier users' flag updates from tick-start data (inserting new flag docs twice) | `room/intents.js:7-10,42-51` | Applies every user's flag updates | `overtick-engine/src/processor/mod.rs` |
| Same-tick `Flag.setPosition` + `setColor` collision & multi-room double `activateSafeMode` | `game/flags.js:63-91`, `controllers/activateSafeMode.js` | Applies both flag updates; deduplicates cross-room `activateSafeMode` (last room wins) | `overtick-engine/src/processor/mod.rs` |

---

## 5. Opt-In & Private-Server Extensions

- **Season 12 (`Season12Mod`)**: opt-in `RuleMod` (`--season12` / `ServerConfig::enable_season12`); classic rules are unchanged when off.
- **Rules of a world (`World::rules`)**: opt-in (`--rules FILE`): starting GCL, controller level and safe mode, capacity of built towers. The constants that bots see stay official.
- **Mods (`CodeMod`)**: opt-in (`--mod FILE`): code of the server owner that adds creeps, resources and control points after a tick.
- **CPU metering (`CpuMeter`)**: Native sim uses `UnlimitedMeter`. Wasmtime and V8 meter thread CPU time under official bucket, `tickLimit`, and intent-cost rules (so `--wasm` bots that read CPU or time out are not deterministic across runs). Loop timeout also meters thread CPU time (official: wall clock) with a 5 s wall-clock cap; V8's loop timeout includes building the JS game snapshot.
- **Invader Core reservation**: official cores top up +2 ticks continuously, keeping the room active forever. Overtick stops at `5,000`, lets reservation decay to `4,900`, and refills at once so the room sleeps in between (`overtick-engine/src/processor/structures.rs`).
- **Single-shard scope**: `shard0` only. Inter-shard `Portal` destinations (`{ shard, room }`), system `Controller.hardSign`, `Game.cpu.generatePixel()`, and `Game.cpu.unlock()` are omitted.

---

## 6. Runtime & Server Protocol

| Area | Official | Overtick | Source |
| :--- | :--- | :--- | :--- |
| **Shards & Auth** | | | |
| Shards | Private server has no shards (`Game.shard` absent) | Exposes `shard0`, MMO `Game.shard`, and single-shard MMO response shapes; accepts `shard` parameter | `overtick-server/src/http.rs`, `overtick-runtime-v8/src/shim.js` |
| Steam auth | Web API with `STEAM_KEY`, else local Steam client | Web API with `STEAM_KEY` (disabling passwords); else password login only | `overtick-server/src/steam.rs`, `overtick-server/src/runtime.rs` |
| Auth tokens | Rotated per response; 60 s expiry | Fixed per session; 24 h idle expiry for client sign-ins, no expiry for player/admin tokens | `overtick-server/src/runtime/tokens.rs` |
| Auth tokens page | MMO only; endpoint-scoped tokens | Full-access tokens only; groups game-client sign-ins as one entry | `overtick-server/src/http_tokens.rs` |
| `/api/version` `users` | `active != 0`, `cpu > 0`, non-bot | Accounts with seated JS or Wasm code (excludes native bots) | `overtick-server/src/runtime.rs` |
| **HTTP & Client Actions** | | | |
| Console command `overtick` | Evaluated in bot | Intercepted by server; prints links to client pages hidden on private servers | `overtick-server/src/http.rs` |
| Console queue | Unbounded | Max 32 pending commands per user (`{error:"too many console commands"}`) | `overtick-server/src/runtime.rs` |
| Client action queues (`add-object-intent`, `add-global-intent`, etc.) | Unbounded | Max 1,000 room actions and 1,000 global actions per user per tick | `overtick-server/src/runtime.rs` |
| Code storage | 5 MB per branch | 64 MB across all branches per user; max 4 concurrent code changes | `overtick-server/src/runtime.rs` |
| `create-construction` | Returns site `_id` | Returns `{ok:1}`; site is created next tick | `overtick-server/src/http.rs` |
| `create-flag` coordinates | Fractional `x`/`y` passes `_.isNumber` | Rejects non-integer coordinates (`{error:"invalid params"}`) | `overtick-server/src/http_extra.rs` |
| `create-flag` empty name | Stores `""` | Generates `FlagN` | `overtick-server/src/runtime.rs` |
| `place-spawn` blockers | `checkConstructionSpot` list only | Also rejects non-constructible structures, sources, minerals, and deposits | `overtick-server/src/runtime.rs` |
| `place-spawn` 180 s respawn cooldown | Always enforced | Enforced, but not after a respawn made before the world starts or while it is paused, nor after a server restart | `overtick-server/src/runtime.rs` |
| Respawn ruins | Owned by system user `Screeps` | Unowned (no system user) | `overtick-server/src/runtime.rs` |
| `world-size` | Bounding square of rooms (`calcWorldSize`) | Square centered on `(0, 0)` containing all rooms (matches client map); `Game.map.getWorldSize` stays official | `overtick-server/src/http.rs` |
| `world-start-room` | Random owned room, else `W5N5` | Owned room, else first claimable room, else first room (`W5N5` only when empty) | `overtick-server/src/http.rs` |
| `POST /user/memory` | Hidden console expression next tick | Applied before next tick's bots (even without code); `gz:` replaces raw bytes; `path` fails on unparseable JSON, root write replaces it | `overtick-server/src/runtime.rs` |
| `POST /user/memory-segment` | Direct write; bot save same tick overwrites | Direct write; write during a running tick wins over bot save | `overtick-server/src/runtime.rs` |
| Leaderboards | Empty on private server; monthly deltas on MMO | Whole-world cumulative GCL and GPL, though the client's page says monthly (`--season12` adds NPC-commodity score) | `overtick-server/src/leaderboard.rs` |
| Money history | `users.money` rows for deals, fees, refunds | Deals only (within unpurged transaction log); balances derived backwards from current balance | `overtick-server/src/http_extra.rs` |
| Message index | Grouped by `message.user` (single viewer entry) | One entry per respondent, newest first | `overtick-server/src/http_extra.rs` |
| `notifyWhenAttacked` | Stored; sends attack emails | Validated only; no emails | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http_game.rs` |
| Room `openTime`, power experimentations | Supported | Omitted; experimentation returns `"no power resets"` | `overtick-server/src/http_game.rs` |
| CPU bucket persistence | Stored in DB every tick | Saved with periodic snapshots | `overtick-server/src/runtime.rs` |
| **WebSocket & Subscriptions** | | | |
| Room/map subscriptions | Require auth; per-user limit; over-limit rooms shuffled | No auth required; per-connection limit; oldest keep streaming, newer receive `err@` until under limit | `overtick-server/src/hub.rs` |
| Update throttle | Frames <= 1 per 200 ms; console immediate | SockJS throttles frames and batches console to 200 ms; raw `/socket/websocket` streams every tick | `overtick-server/src/runtime/hubs.rs` |
| Diff nested removals | Key omitted | Sent as `null` (serializer omits zero subkeys, so omitting removals would leave stale client fields) | `overtick-server/src/diff.rs` |
| **V8 & Wasmtime Runtimes** | | | |
| JS memory limit | V8 heap + fixed `ArrayBuffer`s (`RangeError` over limit) | V8 heap + all `ArrayBuffer`s + Wasm memory; exceeding drops the tick and isolate global | `overtick-runtime-v8/src/memory.rs` |
| `SharedArrayBuffer`, shared Wasm memory, Wasm without exported memory | Allowed | Refused (uncountable against memory cap) | `overtick-runtime-v8/src/memory.rs` |
| Work after the loop (`toJSON` in `Memory`, segments) | Shares 5 s loop budget; unbilled on timeout | Dedicated 1 s budget; billed on timeout | `overtick-runtime-v8/src/isolate.rs` |
| `Memory` property after read | Replaced with a read-only value | Remains a getter so V8 keeps IC optimizations across ticks | `overtick-runtime-v8/src/shim.js` |
| Game object constructors (`new Creep(id)`, etc.) | Allocate a fresh wrapper every call | Return the tick's singleton (`new Creep(id) === Game.getObjectById(id)`), or a typed copy for subclasses (`super.name` etc. are `undefined`); `Creep.call(this, id)` throws | `overtick-runtime-v8/src/shim.js` |
| Mutating a `CostMatrix` after returning it from `roomCallback` / `costCallback` | Search observes later mutations | Copied on return; each room keeps its returned snapshot | `overtick-runtime-v8/src/callbacks.rs` |
| `PowerCreep.usePower` on a non-object (`RoomPosition`, ID string) | Range-checked, emits targetless intent | Returns `ERR_INVALID_TARGET` | `overtick-runtime-v8/src/shim.js` |
| Console methods & errors | `console.log` (`logUnsafe`); command errors abort output | Adds `console.warn` / `console.error`; command errors reported separately | `overtick-runtime-v8/src/shim.js` |
| Console HTML escaping | `console.log` escaped; stack errors escape `<` only, stackless none | Errors escaped identically to `console.log` | `overtick-server/src/runtime.rs` |
| Console output cap | Unbounded | Capped at 64 lines × 1,024 bytes per tick | `overtick-runtime-v8/src/config.rs`, `overtick-runtime-wasm/src/config.rs` |
| **Engine rules** | | | |
| PowerCreep deletion GPL loss | Wall-clock backend cron | Deducted on `delete_time` expiry in user-ID order | `overtick-engine/src/processor/power_creeps.rs` |
| Room exits | Only `accessibleRooms` checked; novice/respawn split by border walls | Crossings between novice/respawn and other rooms (and into Closed rooms) also blocked in engine | `overtick-engine/src/processor/mod.rs` |
| **Rust SDK & `bridge.js`** | | | |
| Over-limit segment write or visual (SDK / Wasmtime) | >10 segments (including active) or >500 KB room / >1,000 KB map visual throws and aborts tick | Refuses only that write (`ERR_FULL`); rest of tick output stands | `overtick-types/src/constants.rs`, `overtick-sdk/src/wasm_abi.rs` |
| Hostile creeps still spawning (SDK) | Absent from `find` and `bridge.js` | Present in `RoomState.creeps` with `spawning: true`; excluded by `RoomView::hostile_creeps` | `overtick-sdk/src/view.rs` |
| Epoch-ms timers on official servers (`bridge.js`) | Room status `timestamp` and PowerCreep cooldowns are epoch ms | Converted to ticks using observed tick rate (expired values clamp to `Game.time`) | `overtick-sdk/bridge.js` |
| Inter-shard portals (`bridge.js`) | `destination` is `{ shard, room }` | Filtered out (wire format is single-shard) | `overtick-sdk/bridge.js` |
