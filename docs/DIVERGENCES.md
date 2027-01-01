# Intentional Divergences from Official Screeps

`overtick` targets behavioral parity with official `@screeps/common` (`^2.17.1`),
`@screeps/engine` (`^4.4.4`), `@screeps/driver` native `pf.cc`, and the official
HTTP/SockJS client protocol. Every accidental discrepancy is treated as a bug and
verified against `oracle/`.

This document records the **intentional** divergences retained to uphold
`overtick`'s core invariants in `ARCHITECTURE.md` (bit-exact determinism across
runs and thread schedules, zero wall-clock/RNG leaks inside core engine crates,
strongly-typed integer state, and clean fixes for confirmed official JS engine bugs).

---

## 1. Determinism: Tick-Based Clocks Replacing `Date.now()`

Official `@screeps/engine` uses wall-clock milliseconds (`Date.now()`) for several
long-lived timers, making headless replay depend on real elapsed time and tick speed.
`overtick-engine` reads a clock only to bill CPU and derives all simulation timers strictly
from `world.time` (converting to Unix epoch milliseconds only at the `overtick-server`
HTTP/client presentation boundary):

| Mechanic | Official Screeps | Overtick | Source |
| :--- | :--- | :--- | :--- |
| Market order lifetime | `30 days` wall-clock ms (`MARKET_ORDER_LIFE_TIME = 2_592_000_000`) | Fixed `864_000` ticks (`MARKET_ORDER_LIFE_TIME_TICKS`, ~30 days @ 3s/tick) | `overtick-types/src/constants.rs`, `overtick-engine/src/processor/market.rs` |
| PowerCreep spawn cooldown | `8 hours` wall-clock ms (`28_800_000`) | Fixed `9_600` ticks (`POWER_CREEP_SPAWN_COOLDOWN_TICKS`) | `overtick-types/src/power.rs`, `overtick-engine/src/processor/power_creeps.rs` |
| PowerCreep delete cooldown | `24 hours` wall-clock ms (`86_400_000`) | Fixed `28_800` ticks (`POWER_CREEP_DELETE_COOLDOWN_TICKS`) | `overtick-types/src/power.rs`, `overtick-engine/src/processor/power_creeps.rs` |
| `ControllerSign.datetime` | `Date.now()` at sign time | Deterministic `time * 3000` ms inside engine (`datetime_ms` preserved on JSON import); `overtick-server` puts in the wall-clock time after the tick | `overtick-engine/src/processor/controller.rs`, `overtick-engine/src/screeps_json.rs`, `overtick-server/src/runtime.rs` |
| `Game.market.getHistory()` buckets | Calendar UTC day (`YYYY-MM-DD`) | Deterministic `28_800`-tick buckets (`day-NNNN`, rolling 14 buckets per resource) | `overtick-engine/src/processor/market.rs` |
| Portal `unstableDate` | `Date.now() + PORTAL_UNSTABLE` ms | Tick-based `unstable_time` -> `decay_time = time + PORTAL_DECAY` | `overtick-types/src/entities.rs`, `overtick-engine/src/processor/structures.rs` |
| `Game.map.getRoomStatus().timestamp` | `Date.now()`-based epoch ms | Deterministic tick number (`end_time`) inside engine/V8; converted to Unix ms at `overtick-server` HTTP boundary | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http.rs` |
| `MarketOrder.createdTimestamp` | Wall-clock ms at creation | Omitted in engine/V8 `Game.market` orders (tick `created` exposed); synthesized as Unix ms in `overtick-server` HTTP API | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http.rs` |

---

## 2. Determinism: Seeded PRNG & Iteration Order

Official `@screeps/engine` calls unseeded `Math.random()` and iterates JavaScript
object/DB insertion order. `overtick-engine` uses deterministic `SplitMix64` / `mix64`
keyed on `(seed, room, time, entity_id)` and deterministic `BTreeMap` / sorted `Pos`
ordering:

| Mechanic | Official Screeps | Overtick | Source |
| :--- | :--- | :--- | :--- |
| Stronghold collapse, refill cadence & targeting | `Math.random()` jitter on collapse timer and tower refill timing; bunker4/5 kill estimates carry ±15% noise and ties go to a random hostile | Fixed collapse window (`STRONGHOLD_DECAY_TICKS = 75_000`, the official one at the midpoint roll; the oracle pins `Math.random` to 0.5) and deterministic tick cadence; targeting takes the same midpoint roll (no estimate noise, the middle candidate is picked) | `overtick-engine/src/stronghold.rs` |
| Stronghold loot, guard & spot selection | `Math.random()` reward/template rolls; `_.sample` over every valid centre | Official algorithms ported with seeded `SplitMix64` stand-ins for `Math.random` | `overtick-engine/src/stronghold.rs` |
| `WorldDirectorMod` cadence | Wall-clock cron (5/15 min); per-bus-room `powerBankTime`; deposit throughput gate; `genInvaders` only on inactive rooms; `genStrongholds` fills every core-less sector each 5 min | Per-tick checks; one PowerBank/Deposit room per configured interval; raids checked in every room (raid bodies, squads and goals follow `createRaid`); one stronghold in each core-less sector every `stronghold_interval` (50 000) ticks | `overtick-engine/src/director.rs` |
| Stronghold antinuke `hitsTarget` | Stored every 10 ticks | Recomputed from nukes alive at the last 10th tick; nukes that landed since drop out early | `overtick-engine/src/stronghold.rs` |
| Worldgen terrain | `cli/map.js` cellular terrain | Same, seeded; highways, sealed borders, spread keeper-room objects and prebuilt keeper/centre extractors follow the live world as in xxscreeps | `overtick-engine/src/worldgen.rs` |
| Legacy `Spawn.createCreep` auto-name | `Math.random()` suffix | Deterministic `${spawn.name}_${Game.time}_${seq}` | `overtick-runtime-v8/src/shim.js` |
| `MovementPlanner` pull-chain deadlock tie-break | JS object insertion order | Sorted `Pos` order (identical on all valid moves; only affects rare simultaneous pull-chain deadlocks) | `overtick-engine/src/processor/movement.rs` |
| Cross-user Market stage order | Single user loop (allows tick-order `changeOrderPrice` front-running against `deal`) | Stage-ordered across all users (`create` -> `changePrice` -> `extend` -> `cancel` -> `deal`) to prevent order-dependent front-running | `overtick-engine/src/processor/market.rs` |
| Inter-shard `directDeals` order | `_.shuffle(directDeals)` | Deterministic user/intent submission order | `overtick-engine/src/processor/market.rs` |
| `TerminalNode` placement & `Mineral` density roll | `Math.random()` sampling | Deterministic seeded selection (`find_terminal_node_position`, `next_mineral_density`) | `overtick-engine/src/processor/terminal_nodes.rs`, `overtick-engine/src/processor/harvest.rs` |
| Room tick phase ordering | Single pass over `roomObjects` in DB insertion order | Fixed type-grouped SoA phases (controller -> sources -> deposits -> minerals -> structure decay -> keeper lairs -> spawns -> nukes -> ruins -> creeps -> power creeps -> links -> tombstones), with each dropped pile decaying in its creation slot among creeps and power creeps; matches the dominant worldgen-before-creeps ordering while preserving typed SoA throughput, differing by 1 tick only when a newly created structure/nuke interacts with an older entity, or a structure, ruin or tombstone feeds a pile ticking on the other side of it | `overtick-engine/src/processor/mod.rs` |
| Store resource order (corpse store into a container, a store spilling into piles) | Store key insertion order | `RESOURCES_ALL` order; decides what overflows into a tombstone, and which of several piles spilled on one tile at once is newer (their ids, and `find`/`lookFor` order) | `overtick-types/src/store.rs`, `overtick-engine/src/processor/combat.rs` |

---

## 3. Strongly-Typed Integer Arithmetic

| Mechanic | Official Screeps | Overtick | Source |
| :--- | :--- | :--- | :--- |
| `POWER_BANK_HIT_BACK` fractional damage | IEEE-754 float `hits` (e.g., `100 - 0.5 = 99.5`; `1 - 0.5 = 0.5` survives 1 tick) | Integer `u32` `hits`: floors fractional damage while clamping surviving creeps to `>= 1` HP (preventing 0-HP living creeps); the hit-back event `damage` is truncated too | `overtick-engine/src/processor/combat.rs` |
| Market order price & fee accounting | JS IEEE-754 `Number` credits | Unsigned integer millicredits (`u64`, `1000 = 1.000` credit); prices `< 0.0005` credit round to `0` (`ERR_INVALID_ARGS`; such imported orders are skipped) and expired-order fee refunds truncate cleanly to integer millicredits | `overtick-types/src/market.rs`, `overtick-engine/src/processor/market.rs`, `overtick-runtime-v8/src/shim.js` |
| `Game.market.getHistory()` `avgPrice` / `stddevPrice` | Backend `calcMarketStats`: float sums, then `toFixed(3)` | Exact integer sums of `amount·price` and `amount·price²` per bucket, rounded half-up to one millicredit | `overtick-types/src/market.rs`, `overtick-engine/src/processor/market.rs` |
| NPC sell deal against its own terminal | `executeTransfer` debits an unowned seller terminal without a stock check, leaving negative or `NaN` stock | The same debit, stopping at `0` | `overtick-engine/src/processor/market.rs` |
| `RoomName::from_str` | Accepts lowercase (`w0n0`) and `'sim'` in some internal helpers | Strict uppercase Screeps canonical format (`[WE]\d+[NS]\d+`); also `'sim'`, but not `W32767N32767`, whose coordinates stand for it | `overtick-types/src/coords.rs`, `overtick-runtime-v8/src/shim.js` |
| Fractional `amount` arguments (`drop`, `transfer`, `send`, ...) | Kept as given, so stores and piles can hold fractions | Floored to whole units | `overtick-runtime-v8/src/shim.js` |
| A negative `creep.drop` after another `drop` of that creep in the tick | The negative `drop` replaces the earlier one, so nothing is dropped | The negative `drop` queues nothing, so the earlier one stands | `overtick-runtime-v8/src/shim.js` |
| `say` / `signController` truncation | `substring` on UTF-16 units, may split a surrogate pair | Stops before a pair that does not fit (Rust strings cannot hold lone surrogates) | `overtick-engine/src/processor/controller.rs` |
| `spawnCreep` with `energyStructures` in another room | API counts every visible room's, processor then fails silently | Only the spawn's room counts at validation (`ERR_NOT_ENOUGH_ENERGY`) | `overtick-rules/src/validate.rs` |

---

## 4. Official Engine Bugs Intentionally Not Replicated

| Official Bug | Official Location | Overtick Behavior | Source |
| :--- | :--- | :--- | :--- |
| Nuke `upgradeBlocked` operator-precedence typo (`user && !invulnerable && !upgradeBlocked \|\| upgradeBlocked < gameTime`) | `nukes/tick.js:70-72` | Applies full `CONTROLLER_NUKE_BLOCKED_UPGRADE` (`200`) consistently only on owned, non-invulnerable controllers | `overtick-engine/src/processor/endgame.rs` |
| `attackController` JS falsy check (`!object.downgradeTime` resets timer if it lands on exact tick `0`) | `controllers/tick.js:33` | Explicit `Option<u32>` (`None` vs `Some(0)`) | `overtick-engine/src/processor/controller.rs` |
| Timed (novice/respawn) walls lose hits only in memory (`_damage.js` never persists them), so an ownerless one is indestructible yet `dismantle` yields energy every tick | `processor/intents/_damage.js:30,43-45`, `creeps/dismantle.js` | Timed walls take no damage from any source; dismantling an ownerless one yields no energy | `overtick-engine/src/processor/combat.rs`, `overtick-engine/src/processor/work.rs` |
| Nuke landing on a PowerBank throws (nuke has no `actionLog` for the hit-back) | `_damage.js` | Applies the damage without hit-back | `overtick-engine/src/processor/endgame.rs` |
| `find(FIND_EXIT, opts)` caches the union of the filtered side finds, so a filtered call decides every later `FIND_EXIT` of that room and tick | `game/rooms.js:252-258` | A filter applies to its own call only | `overtick-runtime-v8/src/shim.js` |
| A numeric-string `amount` stays a string, so `+` concatenates (`link.transferEnergy(t, '10')` checks `store.energy + '10'` against the capacity: `ERR_FULL`) | `game/structures.js:532`, and alike | Converts the string to a number | `overtick-runtime-v8/src/shim.js` |
| `Tombstone.creep` PowerCreep `level` off-by-one (`level * 1000` / `level * 100` instead of `(level + 1) * ...`) | `game/tombstones.js:195,215` | Exposes accurate `(level + 1) * 1000` `hitsMax` and `(level + 1) * 100` `storeCapacity` | `overtick-runtime-v8/src/shim.js` |
| Same-tick `createPowerCreep`/`renamePowerCreep` duplicate names & `spawn`+`upgrade` stale room object | `global-intents/power/{create,rename,spawn,upgrade}PowerCreep.js` | Rejects same-tick duplicate names and syncs `level`/`hitsMax`/`storeCapacity` onto newly spawned room object | `overtick-engine/src/processor/power_creeps.rs` |
| `PowerCreep.transfer` to a controller borrows `Creep.prototype.transfer`, which calls the missing `this.upgradeController` and throws a `TypeError` in player code | `game/power-creeps.js:131`, `game/creeps.js:456` | Returns an error code; no intent either way | `overtick-rules/src/validate.rs` |
| Same-tick insert removed in the same batch (`remove()` of a pile that decays to 0 the tick it drops) decrements `insertCnt`, so the next insert overwrites another pending one and that object is lost | `@screeps/driver` `lib/bulk.js` `remove` | Every created object is kept; the oracle loads `bulk.js` with that decrement removed | `oracle/real_driver.cjs` |
| Stronghold deploy on a power creep's tile passes it to `creeps/_die`, which reads `body.length` and throws, failing the room's tick | `invader-core/stronghold/stronghold.js:85-87`, `creeps/_die.js:15` | Kills the power creep | `overtick-engine/src/stronghold.rs` |
| `new RoomPosition(x, y, 'E128N1')` accepted but packed into 8 bits, so `roomName` reads `W127N1` | `game/rooms.js` (`__packedPos`) | Accepted; the room name stays as given | `overtick-runtime-v8/src/shim.js` |
| Two users' room intents in one room and tick: the later user's pass rewrites the earlier one's flag document from its tick-start data, undoing that user's flag changes (a new document is inserted twice) | `room/intents.js:7-10,42-51` | Every user's flag changes apply | `overtick-engine/src/processor/mod.rs` |
| Same-tick `Flag.setPosition` + `setColor` collision & multi-room double `activateSafeMode` | `game/flags.js:63-91`, `controllers/activateSafeMode.js` | Applies both flag updates cleanly; suppresses cross-room duplicate `activateSafeMode` deterministically (last room wins) | `overtick-engine/src/processor/mod.rs` |

---

## 5. Opt-In & Private-Server Extensions

- **Season 12 (`Season12Mod`)**: Optional `RuleMod` (`--season12` / `ServerConfig::enable_season12`), keeping classic rules untouched when off.
- **CPU Metering (`CpuMeter`)**: Native headless simulation uses `UnlimitedMeter`; Wasmtime and V8 meter thread CPU time under the official bucket/`tickLimit`/intent-cost rules, so a `--wasm` run whose bot reads its CPU or times out is not reproducible; the loop timeout counts that CPU time too (official: wall clock), with a 5 s wall-clock cap; V8's timeout also covers building the game snapshot.
- **Invader Core Reservation**: an official core adds its 2 ticks whenever they fit, which changes its room for as long as it stands. Ours stops at 5,000, lets the reservation run down to 4,900 and fills it at once, so the room can sleep in between (`overtick-engine/src/processor/structures.rs`).
- **Single-Shard Scope**: Single shard (`shard0`) only — inter-shard `Portal` destinations (`{ shard, room }`), system `Controller.hardSign`, `Game.cpu.generatePixel()`, and `Game.cpu.unlock()` are intentionally omitted.

---

## 6. Runtime & Server Protocol

| Area | Official | Overtick | Source |
| :--- | :--- | :--- | :--- |
| Shards | Private backend has no shards (no `Game.shard`) | Advertises single `shard0`, also as the MMO's `Game.shard`; MMO single-shard response shapes; `shard` param accepted | `overtick-server/src/http.rs`, `overtick-runtime-v8/src/shim.js` |
| Steam auth | Web API with `STEAM_KEY`, else the local Steam client | Web API with `STEAM_KEY`, and then no passwords; else password login only | `overtick-server/src/steam.rs` |
| Auth token | Rotated on responses; expires in 60 s | Fixed per session; expires after a day without use, but not one that a player or the owner made | `overtick-server/src/runtime/tokens.rs` |
| Auth tokens page | MMO only; tokens can be limited to some endpoints | Full access only; lists the game's own sign-ins too, as one entry | `overtick-server/src/http_tokens.rs` |
| Console command `overtick` | Runs in the bot | Answered by the server, with links to the client's pages that it hides on private servers | `overtick-server/src/http.rs` |
| Room/map subscriptions | Require auth; limit per user; over-limit rooms chosen by shuffle each tick | Work without auth; limit per connection; oldest subscriptions keep streaming, later ones get `err@` until resumed | `overtick-server/src/hub.rs` |
| Update throttle | Frames at most every 200 ms, console output at once | The same for SockJS, as the game connects, with the console output of the ticks between held for the next frame; a plain WebSocket at `/socket/websocket` gets every tick | `overtick-server/src/runtime/hubs.rs` |
| Diff nested removals | Removed key dropped | Sent as `null` (our serializer omits zero subkeys official keeps, so dropping would leave stale client values) | `overtick-server/src/diff.rs` |
| Leaderboards | Private backend answers with empty lists; the MMO ranks what a month added | Rank the GCL and GPL points of the whole world, its one season, though the client's page says monthly. `--season12` adds the season score, on the client's page of the season server | `overtick-server/src/leaderboard.rs` |
| `create-construction` | Returns site `_id` | `{ok:1}`; the site is created at the next tick | `overtick-server/src/http.rs` |
| `create-flag` | A fractional `x`/`y` passes `_.isNumber` and is stored | `{error:"invalid params"}`: a flag sits on a tile | `overtick-server/src/http_extra.rs` |
| `notifyWhenAttacked` | Flag stored, attack e-mails sent | Validated only; no notifications | `overtick-runtime-v8/src/shim.js`, `overtick-server/src/http_game.rs` |
| Room `openTime`, power experimentations | Supported | Not reported; experimentation returns "no power resets" | `overtick-server/src/http_game.rs` |
| CPU bucket | Stored in the DB | Saved with periodic snapshots | `overtick-server/src/runtime.rs` |
| Respawn ruins | Owned by the system user `Screeps` | Unowned (no system user exists) | `overtick-server/src/runtime.rs` |
| `place-spawn` location | `checkConstructionSpot` blocker list only | Also rejects non-constructible structures, sources, minerals and deposits on the tile | `overtick-server/src/runtime.rs` |
| `world-size` | The square the rooms span (`calcWorldSize`) | The square around `(0, 0)` that holds them, as the client's map takes it; `Game.map.getWorldSize` stays official | `overtick-server/src/http.rs` |
| `world-start-room` | Random owned room, else `W5N5` | Owned room, else first claimable room, else first world room (`W5N5` only for an empty world) | `overtick-server/src/http.rs` |
| `POST /user/memory` | Hidden console expression run in the user's next tick | Applied before the next tick's bots run, even for users without code; a `gz:` string replaces raw memory bytes. A `path` in a Memory the server cannot parse fails, and without a `path` such a Memory is replaced | `overtick-server/src/runtime.rs` |
| `POST /user/memory-segment` | Written directly; a bot saving the same segment that tick overwrites it | Written directly; a write during a running tick wins over the bot's save | `overtick-server/src/runtime.rs` |
| Actions of the client (`add-object-intent`, `add-global-intent` and the like) | Unbounded | At most 1000 for rooms and 1000 others a tick per user | `overtick-server/src/runtime.rs` |
| Code | 5 MB per branch | 64 MB in all branches of a user, and 4 changes at a time | `overtick-server/src/runtime.rs` |
| `place-spawn` within 180 s of a respawn | Refused | Refused, but not after a respawn before the world starts or while it is paused, nor once the server has restarted | `overtick-server/src/runtime.rs` |
| Console queue | Unbounded | At most 32 pending commands per user; extras get `{error:"too many console commands"}` | `overtick-server/src/http.rs` |
| Money history | `users.money` rows for deals, fees and fee refunds | Deals only (the engine logs no fee rows), as far back as the transaction log's purge leaves them; each row's `balance` is derived backwards from the current balance | `overtick-server/src/http_extra.rs` |
| `/api/version` `users` | `active != 0`, `cpu > 0`, not a bot | Accounts with seated JS/Wasm code (native bots excluded) | `overtick-server/src/runtime.rs` |
| Message index | Grouped by `message.user` (always the viewer: one entry) | One entry per respondent, newest conversation first | `overtick-server/src/http_extra.rs` |
| `create-flag` empty name | Stores a flag named `""` | Generates `FlagN` | `overtick-server/src/runtime.rs` |
| HTML in the console | Escaped in `console.log`; of an error with a stack only `<`, of another nothing | Errors are escaped like `console.log` | `overtick-server/src/runtime.rs` |
| Console | `console.log` only; command errors abort output | Also `console.warn`/`console.error`; command errors reported separately | `overtick-runtime-v8/src/shim.js` |
| Over-limit segment save or visual (Rust SDK / Wasmtime) | `RawMemory.segments` past 10 (loaded active segments included) or a visual past 500 KB room / 1000 KB map throws, failing the tick | Only that write is refused (`ERR_FULL`); the tick's other output stands | `overtick-types/src/constants.rs` |
| Wasm bots on official servers (`bridge.js`) | Room status `timestamp`, `PowerCreep.spawnCooldownTime`/`deleteTime` are epoch ms | Converted to ticks with the observed tick rate; expired values read as the current tick | `overtick-sdk/bridge.js` |
| Hostile creeps still in a spawn (Rust SDK) | No `find` shows them, so neither does `bridge.js` | In `RoomState.creeps` with `spawning` set; `RoomView::hostile_creeps` leaves them out | `overtick-sdk/src/view.rs` |
| Portals to another shard (`bridge.js`) | `destination` is `{ shard, room }` | Left out: a destination has no shard | `overtick-sdk/bridge.js` |
| JS memory limit | V8 heap plus fixed-size `ArrayBuffer`s; a buffer over it throws `RangeError` | Heap, every `ArrayBuffer` and WASM memory; over it the bot loses the tick and its global | `overtick-runtime-v8/src/memory.rs` |
| `SharedArrayBuffer`, shared WASM memory, WASM modules that do not export their memory | Available | Refused: their size cannot be counted | `overtick-runtime-v8/src/memory.rs` |
| Work after the loop (`toJSON` in `Memory`) | Shares the 5 s of the loop, free when it times out | 1 s of its own, billed when it times out | `overtick-runtime-v8/src/isolate.rs` |
| Console output | Unbounded per tick | Capped at 64 lines × 1024 bytes per tick | `overtick-runtime-v8/src/config.rs`, `overtick-runtime-wasm/src/config.rs` |
| `Memory` once a bot has read it | A read-only value | Still a getter: a new property on every tick makes V8 drop the optimized code that reads it | `overtick-runtime-v8/src/shim.js` |
| Object constructors | `new Creep(id)` etc. build a new object on each call | Return the tick's own object (`new Creep(id) === Game.getObjectById(id)`), or for a subclass a copy of it, where `super.name` and the like are `undefined`; `Creep.call(this, id)` throws | `overtick-runtime-v8/src/shim.js` |
| `CostMatrix` that a `roomCallback` or `costCallback` returned, changed later in the same search (one matrix refilled for every room) | The search sees the change | Copied when returned: each room keeps the costs it was given | `overtick-runtime-v8/src/callbacks.rs` |
| `PowerCreep.usePower` at a non-object (a `RoomPosition`, an id string) | Accepted as a target: range-checked, then an intent naming no object | `ERR_INVALID_TARGET` (an intent names objects only) | `overtick-runtime-v8/src/shim.js` |
| Power creep deletion GPL loss | Wall-clock backend cron | Applied at the tick `delete_time` expires, accounts in id order | `overtick-engine/src/processor/power_creeps.rs` |
| Room exits | Only `accessibleRooms` checked; novice/respawn split by border walls | Crossings between novice/respawn and other rooms (and into Closed rooms) also blocked | `overtick-engine/src/processor/mod.rs` |
