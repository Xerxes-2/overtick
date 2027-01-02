# Changelog

What the owner of a server or of a JavaScript bot has to change, newest first. The first number of a
version rises when you or your players have to act, the second with something new, the third with fixes.

Rust bots and `overtick-blackbox` have [a changelog of their own](/overtick-sdk/CHANGELOG.md), and so have
[simulators](/overtick-engine/CHANGELOG.md).
Up to 0.2.33 all had one version, and are here.

## Unreleased

- `overtick --version`, the log of the server as it starts, and `overtick admin status` tell the version.
- JavaScript bots, as on the official server: `require.timestamp` and `module.timestamp` tell when the
  code was uploaded, in milliseconds, and `RawMemory.set` takes a `new String("…")`. For a public segment
  that its owner never wrote there is now a `RawMemory.foreignSegment`, whose `data` is `undefined`: check
  `data` before you parse it.
- The `structure.hitsMax` of a neutral extractor's ruin is `undefined`, as on the official server.
- `overtick serve --rules FILE` makes a world with rules of its own: the global control level, the
  controller level and the safe mode that players start with, and the energy that a tower holds.
  `--mod FILE` runs code of yours after each tick, which can add creeps, loot and points. See
  [the guide](/docs/SERVER.md#3-configure).
- On Linux with glibc, bots that replace the global `Memory` on every tick, as hivemind does, take less CPU
  with our V8: on a server with 27 JavaScript bots, their processes took 7% less. Nix has it; with Cargo set
  `RUSTY_V8_MIRROR` to `overtick.3`, as in [the guide](/docs/SERVER.md#1-install).

## 1.1.0 — 2027-01-02

**Servers**

- The room of the web page draws creeps as the game does: the same order and size of the parts, no ring for
  `carry`, and what a creep holds in its middle.
- That room also looks better: round rock and swamps, light around what stands there, ramparts and walls
  that join, and a shape of its own for each structure, which shows what it holds.
- It shows more of what happens: a creep that is born, a structure that is built or destroyed, a reaction
  in a lab, a controller that rises and a source that fills again, and how far a spawn, a construction
  site, a controller and a source are.
- `overtick admin say "Back in 5 minutes"` opens a dialog in the game of every player who is connected.
- Answers are compressed for who takes gzip: the web page and the game need about a third of the
  traffic. A proxy has nothing to add.
- The server runs where Linux does not allow io_uring, as in Docker and Podman; it used to stop right after
  it started.
- Clients that open connections and then do not read or send can no longer fill the memory of the server
  or take every connection: one that does nothing ends after 150 seconds, one that does not read its
  answer after 30. With 1024 connections, or half the limit of open files if that is less, each new one
  ends another: first those that never asked for anything, signed-in players last. With 64 MiB waiting to
  be read, who has read nothing for the longest is cut off. Who has not signed in can send 64 KiB in one
  request instead of 8 MiB, and one that arrives at less than 8 KiB a second ends after two minutes. The
  server also raises its limit of open files, where the system lets it. It no longer speaks HTTP/2 without
  TLS: a proxy has to talk HTTP/1.1 to it, as they do unless you set it otherwise.
- A new world has no rooms any more that are walled off from the rest. Before, about a quarter of the seeds
  of `--sector` had some. Those seeds now give another map; your world stays as it is.
- With `--director` an invader stronghold comes to every sector without one within 100 ticks, as on the
  official server. It took up to 50,000, so players will meet more raids.
- `overtick admin new-world` asks for `--sectors` if the server runs without `--sector` or `--sectors`. It
  used to make the 4 rooms of the demo, where nobody can place a spawn.
- A second Ctrl-C, one during `new-world`, or on Linux a terminal that closes no longer ends the server
  before its last save, which lost up to 20 ticks. Under `nohup` it goes on, as before.
- In the game "Random Room" and a new email address work, the market's history has dates with the newest
  first, and the limits of construction sites and flags are explained.
- A `.wasm` bot without `bridge.js` learns whether a room is normal or closed, as a JavaScript bot does.
- The map no longer shows the pictures of the world before `new-world`.
- A database that is in use, a `--history-dir` that cannot be made and `overtick admin` run by another
  system user are named in the error. `resume` and `new-world` say what the world still waits for.
- `overtick admin backup` leaves no copy beside the database if it is interrupted, and a long one no longer
  logs "SAVE FAILED". After one disk error, accounts and code are saved again without a restart.

**JavaScript bots**

- Look at the console of your bot after the upgrade. A tick fails, as on the official server, if an `async`
  function or a promise throws and nothing catches it: the error is in the console, and the intents and
  Memory of the tick are lost. There was no error, and the tick counted.
- Errors have the right line, which was two too high, so source maps work. A syntax error names its module
  and line.
- A class that extends a game class, such as `class Miner extends Creep`, keeps its own type and methods.
- `screeps-profiler` no longer measures every `pos.x`, which made a tick many times slower: as officially, a
  bot cannot redefine `x`, `y` and `roomName` of `RoomPosition` or `memory` of a game class any more.
- `find` takes its type as a string too, and filters work in a bot that replaces the global `_`.
- Work after the loop, such as a `toJSON` in Memory, has a second instead of five, and takes from the CPU
  bucket when it runs out of time.

## 1.0.0 — 2027-01-01

The server has a version of its own from here on, so that it no longer gives those who write bots a new
release that changes nothing for them. Nothing has to change on a server.

- If you use the crate `overtick-server`, its version is `1` now. That of `overtick-sdk` and
  `overtick-engine` stays at `0.2`.

**Servers**

- On arm64 Linux, JavaScript bots with much code could lose their process, and so their `global`, when V8
  freed memory: the lock refused a call that V8 makes there. The bot then got the error
  `The process of the bot ended: signal: …`.
- `fastest possible` in `overtick admin status` was too low for a slow server with viewers: it counted the
  frames of the game for every tick, not five times a second.
- The world map of the game and of the web page takes less traffic: a room that did not change is sent
  every five seconds, not with every frame. At one tick a second, 20 viewers of a grown world get 64%
  fewer messages and 25% fewer bytes.

## 0.2.33 — 2027-01-01

**Servers**

- `overtick admin status | head` no longer ends with a panic.
- With more bots than threads a tick is shorter, as the bots that take the longest run first: with 40
  grown bots they take about 30 ms together on 8 cores, not 32.
- JavaScript bots take less CPU (7% with 27 grown ones), as V8 no longer compiles the code that reads
  `Memory` anew on every tick. A bot that replaces `Memory` itself each tick gains little.

## 0.2.32 — 2027-01-01

**Servers**

- `overtick admin status` shows what the code of each bot takes of the CPU (`CPU avg`, `CPU max`) apart
  from what it is billed (`billed avg`, `billed max`), which also has 0.2 ms for each intent. The most
  expensive code comes first.
- The server gives back the memory that compiling a `.wasm` took: with one such bot, a
  JavaScript bot and two CPUs it holds about 100 MiB after a start, not 265.
- A start compiles a `.wasm` only once, however many players use it: with one in use by 20 and
  16 threads it takes 0.5 s, not 9.
- With many `.wasm` bots a tick is shorter, as JavaScript bots no longer wait until all of those are done.

**Tests and simulators**

- `overtick-runtime-v8`: `V8BotWorker::start_owned_snapshot` and `RunningTick` are gone; call
  `run_owned_snapshot_full` on a thread of your own.
- `overtick-server`: `BotCost` has `compute` and `billed` for `average_cpu_ms` and `longest_cpu_ms`.
  `ServerConfig` has the new field `memory_releaser`: with it your allocator gives back what compiling a
  `.wasm` took, as with `Some(|| mimalloc::collect(true))`.

## 0.2.31 — 2027-01-01

**Servers**

- What `/api/` answers carries `Cache-Control: no-store`, so a proxy such as Cloudflare does not keep
  it. The web page shows a new badge within seconds, no longer after up to ten minutes.
- The map of the web page stays sharp when you zoom in. The page takes far less CPU, as it draws only
  what changes.
- The process of a JavaScript bot takes less CPU, as V8 no longer copies the `Game` and `Memory` of the
  last tick: 45% less for hivemind in one room, 25% for a bot that keeps 600 KB in `Memory`.

## 0.2.30 — 2026-12-31

**Servers**

- The neutral extractors of source keeper and centre rooms have no hits, as on the official server: no
  creep or nuke destroys them any more. The server corrects a saved world when it starts, but does not
  bring back an extractor that is already gone.
- `--load` keeps the effects that an official world stores as an object, not a list: those of power
  creeps, and what protects a controller held by an invader core.
- A room on the web page shows the body of each creep as a ring in the colours of the game, with lost
  hits dim, where it looks, and what it does: strikes, shots, heals, work, transfers and deaths.

**Bots**

- `hits` and `hitsMax` of neutral extractors and terminals are `undefined`, as on the official server.
  Rust bots read 0 for both: do not divide by `hits_max`.

## 0.2.29 — 2026-12-31

**Servers**

- `--start-at` holds only a new world, which keeps its start in the database: a server that restarts
  with another `--start-at`, or none, does not change it. To hold a world that already runs, use
  `overtick admin pause`, or the new `--paused`: also for an old world that you serve to look at, and
  for one from `--load` that waits for its start during this update.
- `overtick admin new-world` takes a `--start-at` and `--sectors` of its own, so another world needs no
  restart of the server.
- `overtick admin status` names the players that the connections belong to.
- The map of the web page shows the rooms of strongholds as land of the invaders.
- The web page is as wide as the window. Its map opens on the rooms of the players; ⤢ shows the whole
  world.
- Clients that watch the map or a room take less time of each tick.

**Tests and simulators**

- In `overtick-server`, `ServerConfig::start_at` is now `start`, a `WorldStart`; `end_world` and
  `start_over` take the start of the next world, and `next_seed` is `next_world`. `RoomDiffTracker` has
  only the methods that take a `World`.

## 0.2.28 — 2026-12-31

**Servers**

- On Linux, the Nix package runs JavaScript bots on V8 15.8.62.113, 90 patch
  releases newer than that of the `v8` crate, security fixes among them. With Cargo, set
  [a variable](docs/SERVER.md#2-start-it) to get it. On arm64 it also brings the compressed
  pointers of 0.2.25: less CPU, and no heap over 4 GB.
- The map of the web page shows the creeps outside the rooms of their owners too, and what belongs to
  nobody: power banks, portals and, from near, sources, minerals, keeper lairs and terminal nodes.
- `overtick admin status` shows all that `perf` did, which is gone.

## 0.2.27 — 2026-12-31

**Servers**

- With a `STEAM_KEY`, the server no longer makes accounts with a password, nor signs any in. The game
  never does, but a script could make any number of them without Steam. Look for names you do not
  know in `overtick admin players`: `revoke NAME` ends their tokens, and `respawn NAME` takes what
  they have out of the world.
- A player you do know who has only a password can come back only with a token from
  `overtick admin token NAME`: Steam would make them a new account.
- `--load-password` is refused beside a `STEAM_KEY`: unset one of them.
- The web page at `http://HOST:21025/` shows the map and each room live, with replays, beside the
  leaderboard. No account is needed, so whoever can open the page sees every base.
- `overtick admin perf` shows where the time of a tick goes, what each bot takes, and what the machine
  has left.

## 0.2.26 — 2026-12-31

**Servers**

- The token that the game gets when a player connects expires after a day without use. Tokens made
  on the page of auth tokens or by `admin token` do not. Those from before 0.2.14 do: a tool that
  still uses one needs a new one.
- A player who joined over plain HTTP through a proxy, such as a Cloudflare Tunnel, can make no
  tokens, as others may read them. [How to join over HTTPS](docs/SERVER.md#4-let-your-friends-in).
  If your server took such players before, run `overtick admin revoke NAME` for each after the
  update: a token that leaked by then could still make others. That also ends their password and the
  tokens of their tools; they sign in again through Steam.

## 0.2.25 — 2026-12-31

**Servers**

- **Security, update before you let strangers in:** `console.log` no longer shows HTML in the game,
  nor do errors. The client runs what is in such HTML, so a creep with the right name could take over
  the computer of a player whose bot logs that name. The result of a command typed in the console
  stays HTML, as on the official server: do not type one that returns what other players wrote.
- On macOS and x86-64 Linux with glibc, JavaScript bots run on a V8 with compressed pointers. The
  JavaScript of a mid-size [Hivemind](https://github.com/Mirroar/hivemind) takes about 14% less CPU
  there, that of a Wasm bot behind `bridge.js` about 5% less. No heap can grow over 4 GB: with
  `--heap-mb` from about 4000, a bot that fills it loses its process, and starts afresh.
- If you set `RUSTY_V8_ARCHIVE` to build a server for one of those systems, it must now be the
  `ptrcomp` archive.
- Tools that read the console from `/socket/websocket`, `overtick-blackbox` among them, get the
  escaped text, such as `&lt;` for `<`, and an error in a message of its own, without `messages`.
- When a bot fails, the game shows what it logged before too, not only the error.
- The "Terminal nodes" view of the world map in the official client shows the nodes and their links.

**Bots**

- To show HTML in the console, call `console.logUnsafe`, as on the official server. Escape in it what
  other players wrote. A bot uploaded as a raw `.wasm` can only log text.

**Tests and simulators**

- On the same systems, without `ServerConfig::js_process`, the heaps of all JavaScript bots in your
  process share 4 GB, and V8 ends the process when they are full.
- There the C `malloc` of your process is now the one of V8. It ends the process at an allocation
  over about 2 GB, or about 16 GB in all; a bot can cause that with an `ArrayBuffer`. Another
  `#[global_allocator]`, such as mimalloc, avoids it.
- A workspace that builds for another system needs Cargo's `resolver = "2"` or later.

## 0.2.24 — 2026-12-31

**Servers**

- JavaScript bots run at the same time as the others, no longer after them, if there is a CPU for
  each: with two Wasm bots and a JavaScript bot, a tick of our test world takes a quarter less time.

**Bots**

- A Wasm bot built with this SDK skips nearly all structures that did not change since the last
  tick when it reads the world: with 26 rooms in sight that saves about 30 µs a tick.

## 0.2.23 — 2026-12-30

**Servers**

- A JavaScript bot costs the server's own threads a quarter of the time it did: its process now
  writes the JSON of the snapshot. In our test world with 26 visible rooms that is 0.4 ms a tick.
- The time a JavaScript bot takes for a tick without its own code is down by two fifths, from 3.4 to
  2.0 ms in that world: roads, walls and ramparts reach its JavaScript in a shorter form, and
  its process collects the garbage of a tick after its answer.

**Bots**

- `PathFinder.search` of JavaScript bots costs less CPU, with the same results: at least
  2 µs less for each, more with a `CostMatrix`.
- `getTerrain`, `find(FIND_EXIT…)`, `describeExits`, `findRoute` and `CostMatrix.set` of JavaScript
  bots no longer cost more CPU than on the official server: up to 80 times less than before.
- Intents whose target is in another room are refused in half the time if there are many of them, as
  the first one of a tick makes an index: 0.5 µs less for each, in the SDK too.
- `getRawBuffer` of a terrain throws for a destination that is no typed array or too short, as on
  the official server.

## 0.2.22 — 2026-12-30

**Bots**

- `bridge.js` moved from `overtick-bridge-js/` to `overtick-sdk/`, and comes with the crate on
  crates.io too: a build script that takes it by path finds it next to the SDK's `Cargo.toml`.

## 0.2.21 — 2026-12-30

**Servers**

- Lesser invader cores, of which an empty 4x4 map can hold more than 300, no longer cost time every
  tick once they hold a full reservation.

**Bots**

- The full reservation of an invader core now has 4,900 to 4,999 ticks left: it runs down and is
  then filled at once. It used to stay at 4,998 or 4,999, as on the official server.
- `PathFinder` searches take a third less time, with the same results. A bot built with
  `-C target-feature=+simd128` gains a little more, most of all in short searches.

## 0.2.20 — 2026-12-30

**Servers**

- A room where only source keepers stand no longer costs time every tick. In our test world with 4
  bots this halves the CPU time of the server; with `--season12` it is about a fifth less.

## 0.2.19 — 2026-12-30

**Servers**

- A JavaScript bot costs the server about a quarter less time per tick in our test world.
- One very expensive deal on the market, such as a unit for 5 million credits, no longer stops all
  JavaScript bots.

## 0.2.18 — 2026-12-30

**Servers**

- Ticks took about a fifth less time in our two test worlds, and no longer wait for the disk when
  the world is saved.

**Tests and simulators**

- `ServerState::step_once` returns before its periodic save is on the disk. Call `flush_snapshot`
  before you exit or open the file again.

## 0.2.17 — 2026-12-30

**Servers**

- The game client no longer shows a white page for a room with a power bank. The API now has the
  power in `store.power`, as the official one does, not in `power`. Replays that `--history-dir`
  kept from before still show the white page.
- With `--season12`, the season score has a leaderboard: at `http://HOST:21025/`, and in the game
  under "Season score" in the menu on the left.

## 0.2.16 — 2026-12-30

**Servers**

- `--season12` on a saved world that was made without it adds the keeper lairs of the highways.

## 0.2.15 — 2026-12-30

**Servers**

- Controller signs show the date they were made, not one in 1970. Older ones keep theirs until the
  controller is signed again.
- Invaders have their badge from the official server, and own the rooms they hold in the overview.
- A room frame on the socket has `users` only when they changed: your own tools have to keep those
  they got before, as with the official server.
- An `overtick admin` command given just as `new-world` starts the new one fails instead of never
  ending.

## 0.2.14 — 2026-12-30

**Servers**

- Players make and remove their own tokens in the official client. To get there, and to the rank
  pages, they enter `overtick` in the console of a room; the server answers it, not the bot.
  Tokens you gave out before this version are among the "Other sign-ins" there, and end with them.
- With ticks shorter than 200 ms, the game gets 5 frames a second instead of one per tick, which it
  could not keep up with, and the console output of the ticks between with the next one. Tools on
  `/socket/websocket`, such as `overtick-blackbox`, still get every tick.

## 0.2.13 — 2026-12-30

**Servers**

- Players are ranked by control points and power: on a page at the server's own address, and on the
  official client's rank pages, which "Compare yourselves" in `docs/SERVER.md` says how to open.
- `overtick admin new-world` starts another world with the same players and code, and archives the
  old one with its replays. "A new world" in `docs/SERVER.md` says what is reset.

## 0.2.12 — 2026-12-30

**Servers**

- While systemd restarts the server, players wait instead of being refused, which made the official
  client sign them out if they opened another page. The NixOS module does this; in your own unit, set
  `FileDescriptorStoreMax=1` and use `systemctl restart`, not `stop` and `start`.

**Tests and simulators**

- `overtick_server::serve` takes a listener instead of an address.

## 0.2.11 — 2026-12-29

**Servers**

- On Linux and macOS, `overtick serve` runs each JavaScript bot in a process of its own, which gets
  no environment variables. A bot that crashes V8 loses a tick, its `global` and 500 CPU; it used to
  stop the server. On Linux such a process can open no file, connection or program. It needs `/proc`
  and seccomp: where a container forbids them, no JavaScript bot starts, and uploads are refused.
- Such a process takes about 120 MB for a mid-size bot, on top of the server.
- The limits of time and memory stop loops such as `for (;;) list.push(new Array(1000).fill(1.5))`.
  V8 ignored them there, so that one bot could take all memory of the machine.
- A bot whose process keeps holding up the server, or uses much more CPU than it is billed, rests for
  5 minutes.
- In your own systemd unit, set `OOMPolicy=continue`. Without memory the system ends a bot first, and
  systemd would then stop the server.

**JavaScript bots**

- As on the official server, the methods of a `store` cannot be replaced, and setting a segment that
  is not loaded to `undefined` throws.
- The game objects cost less CPU: a mid-size [Hivemind](https://github.com/Mirroar/hivemind) is
  billed about a quarter less, intents aside.
- On a Linux server, `Date` gives local times in UTC, whatever its time zone.

**Tests and simulators**

- In `overtick-server`, `ServerConfig::js_process` starts those processes. It is `None` by default,
  which runs JavaScript bots in your own process as before: one that crashes V8 ends it.
- In `overtick-runtime-v8`, `V8BotWorker::spawn_bundle` takes that command too, and terrains go in
  an `Arc`.

**Blackbox**

- The Nix package of `overtick-blackbox` builds again: since 0.2.9 its tests failed in the sandbox.

## 0.2.10 — 2026-12-29

**Servers**

- Placing a flag or a spawn, or respawning, no longer makes everyone wait until the Wasm bots of that
  tick are done.
- A client that opens a room no longer sometimes shows creeps that are gone until it is reloaded.

**Tests and simulators**

- In `overtick-server`, `SubscriptionHub::unsubscribe_room` and `remove_client` return nothing:
  the hub forgets rooms without observers itself. `publish_room_with_overlays` and
  `UserRoomOverlay` are no longer public.

## 0.2.9 — 2026-12-29

**Bots**

- Memory that is not UTF-8 is not saved on the official server: the new `bridge.js` logs an error
  and leaves the old. It used to save it with such bytes replaced. Encode the data as text there.
- Room visuals of many rooms no longer cost a Wasm bot its intents and Memory of that flush, once it
  is built with the new SDK. A visual over the 500 KB of a room is dropped alone. The server takes a
  flush of 16 MB instead of 8, and logs one it refuses.
- Return codes match the official ones:
  - a tower, lab, link or spawn finds a target in another visible room, and answers that it is too
    far away, not that the target is wrong; a tower takes it. `PowerCreep.move(creep)` likewise.
  - `create_order` of nothing is `InvalidArgs`, `create_flag` in an unseen room `NotFound`.
- In native bots, a spawn site cannot have the name of another player's spawn or site in sight. In
  native and Wasm bots, an unnamed one gets a name nobody in sight has, when the bot places it.
- In native bots, `flush` counts the intents of `try_submit`, as in Wasm: the index of a refusal was
  too low after one.
- Of each account call on power creeps, a bot's first 50 in a tick count, as of `cancelOrder`,
  `changeOrderPrice` and `extendOrder`, and it pays for no more. Wasm and JavaScript bots pay for
  one `activateSafeMode`.
- `bridge.js` gives the density of a mineral that changed out of sight, the capacity of a new
  extension in a room without controller level, and the name of a new trade partner in the same
  tick, from the second on which the bot reads trades.
- `"custom_7"` parses as a `ResourceType`, `"W32767N32767"` no longer as a `RoomName`.
- `DistanceField` spends `max_rooms` on the nearest rooms a goal can be reached in, costs 0 for an
  origin in range in a room it did not open. In `overtick-screeps`, `max_rooms(0)` is unset.

**Blackbox**

- `collect` gives a server that does not answer 20 seconds, then goes on.
- `collect` ends a recording when the server went back a few ticks and played them otherwise, or
  played some the recording lacks. It mixed the two.
- `replay` and `diff` list the terrain and the data the recording lacks and the bot asked for.

**Servers**

- `serve --load`: dates in real time (novice areas, rooms yet to open, cooldowns of power creeps)
  end when they should at your `--tick-ms`. They were converted at 3 seconds a tick.
- `serve --load` no longer crashes the server, or puts an object on another tile, over a number out
  of range in the file.
- A construction site refused for its name no longer uses up one of the player's 100 for the tick.
- A room that was too cramped for a terminal node before 0.2.4 grows one after the upgrade.
- On the four corner tiles, such as (1, 1), only an exit in the row above or below keeps the first
  spawn away, as on the official server.

**Tests and simulators**

- `spawn_stronghold` without a delay gives its structures ids nothing else has, and they take damage
  from the first tick on. A stronghold keeps its id through export and import.
- A loaded tombstone without `decayTime` lasts 5 ticks for each part of its `creepBody`, 500 for a
  power creep, from its death on. It was 50 for all.
- `load_screeps_world_json` reads the length of a tick from `tickMs` at the root of the document;
  `serve` sets it to `--tick-ms`.

## 0.2.8 — 2026-12-29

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

- Upgrade a server with players you do not know: this release closes ways for one player to stop it
  or to exhaust its memory.
- JavaScript bots have the official `console.addVisual`. `bridge.js` draws and records the blackbox
  with it, so such bots showed no visuals and were never recorded.
- A server with many busy rooms takes about a third less CPU: replays are written from what changed
  in a room instead of all that is in it.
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
