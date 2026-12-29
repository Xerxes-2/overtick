# Changelog

What a bot or a server owner has to change, newest first.

## 0.2.8 — Unreleased

**Bots**

- `bridge.js` gives a power creep's tombstone the levels of its powers, which were always empty.
  Copy the new file into your bot.
- The blackbox records the tick a bot panics in, once the bot is built with the new SDK. Call
  `set_blackbox` first in the tick. A panic hook of your own replaces this.
- A raw `.wasm` bot may have one memory and up to 4 tables of 262,144 elements each.

**Blackbox**

- `collect` spreads its terrain requests over the API's rate limit, waits when it is refused and
  fetches the rooms in sight first. It used up the limit of its token for every other tool.
- `replay` and `diff` go on after a tick the recorded bot panicked in. Where only the replayed one
  does, they leave out what follows up to the recorded bot's next start, say so and exit 1 (`diff`
  with `--fail-on-diff`). `inspect` marks such ticks.
- `diff --fail-on-diff` exits 1 if the two builds differ on any compared tick.
- A command that fails exits 2, no longer 1: that now only means a difference in `replay` or `diff`.

**Servers**

- JavaScript bots have the official `console.addVisual`. `bridge.js` draws and records the blackbox
  with it, so such bots showed no visuals and were never recorded.
- A server with many busy rooms takes about a third less CPU: replays are written from what changed
  in a room instead of all that is in it.
- Upgrade a server with players you do not know: this release closes ways for one player to stop it
  or to exhaust its memory.
- `serve` exits with an error when its ticks stop after an internal error, instead of standing
  still. Have a supervisor restart it.
- Editing a path of a `Memory` the server cannot parse fails with a console error. It used to
  replace all of it, also for bots that keep their own binary format there.
- A player can place a spawn 180 seconds after a respawn at the earliest, as on the official server.
  Not so while the world is paused or has yet to start.
- Everything a save writes is one transaction, a sign-up included, and a failed sign-up leaves no
  player behind whose name is then taken.
- An upload or branch switch that fails changes nothing. The code a player had goes on running.
- A new database can be read by its owner only. For an existing one: `chmod 600 world.redb`.
- The log names players whose saved code does not start after a restart.
- `--wasm-only` accepts the keyframe request of `overtick-blackbox`.
- One player can keep 64 MB of code in all branches, send 4 uploads at a time and queue 1000 room
  actions and 1000 others a tick from the client. A client that reads nothing for 30 seconds is
  disconnected.
- Passwords are checked one at a time. With 32 waiting, sign-ins get status 503.

## 0.2.7 — 2026-12-28

**Servers**

- A raw `.wasm` bot stays after a restart when its player has made a branch in the client. An empty
  script used to take its place; such a bot comes back by itself.
- A stalled connection no longer keeps the server from stopping: it saves after 3 seconds.
- A room changed while someone signs up is saved as it is, not as it was before.
- `--director` strongholds vary in level and loot. All were level 3 with Biomass goods.
- Every 1000 ticks the transaction log drops all but the last 100 each player sent and received, as
  the official server does hourly. It grew forever, and each save wrote it whole. The money history
  gets shorter with it.
- One player can no longer fill the server's memory: of Memory edits, 100 or 2 MB wait for a tick,
  and their result stays within 2 MB; a player's own oldest messages go after 1000 or 2 MB; a
  connection that leaves 16 MB unread is closed.
- An official `db.json` brings along novice and respawn areas, rooms yet to open and the energy
  harvested towards the next raid; what it dates in real time ends when it should.
- The email given when a Steam player picks a name is kept.
- Requests for the version, or to write a segment, no longer wait for the bots of the tick.
- Console commands of a player without code draw on their CPU bucket. They had a full one each tick.
- The NixOS module allows 65536 open connections.

**Bots**

- On the official server, with the new `bridge.js`:
  - a spawn works with a Memory that is not JSON, and no longer adds `creeps` to one that is;
  - `OPERATE_STORAGE` shows in the capacity of a storage, and a claim in the `hits_max` of a wall;
  - visuals over 500 KB are left out with a line in the console. They cost the bot its heap, so a
    blackbox record that large meant a cold start every tick;
  - an 11th segment, as after `flush()` or in `on_panic`, is left out instead of the whole tick;
  - a portal to another shard is left out. It led to E0S0;
  - only market calls read the market. Placing a flag did too.
- `DistanceField` opens the rooms its goals are in before their neighbors. A goal near a border
  could leave its own room closed when `max_rooms` is small.
- JS: `WebAssembly.compile` settles, and after `main` throws all modules load anew, as they do on
  the official server.
- A log line over 1 KB is cut on `overtick` servers, as it is for JS bots. It was dropped.
- `hostile_creeps()` leaves out those still in a spawn, as `FIND_HOSTILE_CREEPS` does.

**Blackbox**

- Each shard has its own `ticks/SHARD` and `console/SHARD`, so collectors can share a data directory
  and `query --shard` works. The first collector to start takes over what an older one left there.
- A reset server starts a new recording; the old one moves to `ticks/SHARD-ended-TIME`. Its ticks
  used to be dropped until they passed the old count.
- Ticks that cannot be written to Parquet stay until they can. They were lost.
- `inspect`, `export` and `replay` leave out the ticks between a gap and the next keyframe and say
  so. The collector asks for that keyframe until it comes.
- `replay` and `diff` restart the bot where it had restarted, name the rooms whose terrain they do
  not know, and no longer report a bot that only reads its Memory as different.
- `collect` saves on SIGTERM, as systemd sends, and its `--help` no longer prints the token.
- A tick too large for the visuals of the sink room is reported in the console.

## 0.2.6 — 2026-12-28

**Servers**

- A tick of a large world costs a fraction of what it did, as recording room replays no longer
  holds it up.
- `--history-dir` keeps every room replay on disk, or those of the last `--history-ticks`.
- Without it, replays go back as far as fits in 64 MiB, roughly an hour or two on a 4x4 map at a
  tick a second. More than a hundred active rooms used to leave 40 ticks.
- An uploaded `.wasm` compiles on half the cores instead of one, and at a restart on all of them.

## 0.2.5 — 2026-12-28

**Servers**

- A Memory edit made before `--start-at` or during a pause is saved within a second, and one made
  as the server stops is saved too. A restart used to lose them.

## 0.2.4 — 2026-12-28

**Servers**

- `--season12` follows the live season: a sale to a trader scores the price it was paid, not
  1 to 243 points a unit; strongholds hold a fifth of the loot; `--director` no longer puts mineral
  orders on the traders' terminals. A sold out order keeps its place until its time is up. A
  highway keeper walks as other keepers do: it reads its path again every 50 ticks.
- A room too cramped for a terminal node 3 tiles from everything gets one at 2, as in
  `@screeps/common` 2.17.1.

## 0.2.3 — 2026-12-28

**Servers**

- `overtick-blackbox collect` records a raw `.wasm` bot. Before, the server dropped the recording.
- `POST /api/user/badge` accepts an integer `type`.
- `POST /api/game/add-global-intent` takes market prices in credits, as the official one does. It
  took them in thousandths of a credit.
- New maps follow the live server on highways: a crossroads terminal is sunk in rock and has no
  hits, and a `--season12` keeper lair sits in a wall. Saved worlds stay as they are.
- With Nix, an upgrade compiles only overtick's own crates, not its dependencies.

## 0.2.2 — 2026-12-28

**Servers**

- A raw `.wasm` bot may use 256 MB, as on the official server, not 64 MB. `--heap-mb` sets the
  limit for it as well as for a JavaScript bot.

## 0.2.1 — 2026-12-28

The crates are on crates.io: `overtick-sdk = "0.2"` replaces the Git dependency.

**Servers**

- `--sectors` builds a new world around the corner of `E0S0`, as the official one is: `2x2` is
  `W10N10` to `E10S10`, not `E0N20` to `E20N0`. Saved worlds stay as they are, and so do new ones
  of one sector.
- The world map of the official client reaches every room of a world of more than 3×3 sectors,
  and shows owners and minerals of all of them when zoomed out.
- New worlds have no portals. Those of a saved world stay.

**Tests and simulators**

- `SectorConfig::multi_sector` with more than one sector gives other rooms, by the same rule. Do
  not set `origin_wx` or `origin_wy` of its result: `width` and `height` now go with them.
- Generated worlds have portals only with `SectorConfig::enable_portals` set.

## 0.2.0 — 2026-12-28

Terminal nodes are a fixed rule, as in the official engine: every room grows one, and
`Terminal.send` and market deals need a connection (`Game.map.hasTerminalConnection`).

**Servers**

- Drop `--terminal-nodes`; `serve` no longer takes it.
- A world saved without nodes grows them after the upgrade. They work after 5,000 ticks;
  until then terminals reach only their own and adjacent rooms.
- `overtick token NAME --db FILE` is now `overtick admin --db FILE token NAME`, and the server
  has to be running. `overtick admin` also revokes tokens, pauses, backs up and more; see
  [`docs/SERVER.md`](docs/SERVER.md#5-manage-it-while-it-runs).
- New `serve` flags, both optional: `--closed-registration` and `--wasm-only`.

**Tests and simulators**

- Drop `World::enable_terminal_nodes`, `World::terminal_nodes_enabled` and
  `SectorConfig::enable_terminal_nodes`. Generated worlds start with active nodes.
- `ServerState::queue_console` returns a `Result`.
- `ServerConfig` has the new fields `closed_registration` and `wasm_only`; `StorageError::is_in_use` is gone.
- `World::terminal_network` is no longer an `Option`.
- In a world of your own, put an active `terminalNode` in the rooms between two terminals
  that trade over more than one room.

## 0.1.3 — 2026-12-28

Nothing to change. `SimRunner::step_tick` returns the `TickReport` of the tick, so
a simulation sees which queued intents were refused.

## 0.1.2 — 2026-12-27

**Bots**

- On the official or a vanilla server, bundle the new `bridge.js`: with the old
  one, every frame fails to decode while a power creep's tombstone is in sight.

## 0.1.1 — 2026-12-27

Nothing to change. `overtick-blackbox export` writes a recorded tick as a world to
simulate from, and the bridge costs less for empty creeps, tombstones and ruins.

## 0.1.0 — 2026-12-25

The first tagged release. Coming from a pinned commit (`94497fc0` or later):

**Bots**

- Depend on `overtick-sdk` alone; drop `overtick-types` and
  `overtick-pathfinder`. Game types are in `overtick_sdk::types`, path search in
  `overtick_sdk::pathfinder`.
- `view::X`, `out::X` and `native::X` are now `overtick_sdk::X`; `types::boosts::X`
  and `types::commodities::X` are now `types::X`.
- `rules` holds only `can_place_construction_site`.
- A panic is logged. Override `ScreepsBot::on_panic` to save something first, and
  `ScreepsBot::before_decode` to time the decode.
- `host::cpu_used` and `host::has_terminal_connection` work without a `WorldView`.
- `RoomState` has no `actions` or `npc_move`; bots always got them empty.

**Simulators**

- `World.rooms` holds `overtick_engine::Room`, which derefs to `RoomState` and has
  `actions` and `npc_move`. Turn a `RoomState` into one with `.into()`.
- `LoggedAction`, `LoggedActionKind`, `NpcMoveMemory` and `BotOutput` are in
  `overtick_engine`.

**Servers**

- Bots are billed and timed out by thread CPU time, not wall time.
- `ArrayBuffer` and WASM memory count toward a JavaScript bot's memory limit.
- `--start-at` holds the world still until a set time; `overtick token` issues a
  player's token; a NixOS module is in the flake ([guide](docs/SERVER.md)).
- Older saves load unchanged.
