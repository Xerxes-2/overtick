# overtick

Write your Screeps bot in Rust, test it in milliseconds, and ship the same `.wasm` to
Official Screeps.

- **Fast**: 5,000 ticks of a one-room colony take 23 ms as native code, or 111 ms as
  `.wasm` (Ryzen 9 9950X3D). Bot tests become ordinary `cargo test`s.
- **The real rules**: a deterministic Rust port of `@screeps/engine` 4.4.4, checked against
  it by differential tests and fuzzing. Every intentional difference is
  [documented](/docs/DIVERGENCES.md).
- **One bot, three places**: the simulator, your own server, and Official Screeps, without
  `wasm-bindgen`.

| You want to | Start at |
| :--- | :--- |
| Write a bot in Rust | [Quick start](#quick-start) |
| Speed up a `screeps-game-api` bot | [`overtick-screeps`](/overtick-screeps/README.md): the same paths, 2.7–3.8× as fast |
| Host a private server for JavaScript and Rust bots | [Run a server](#run-a-server) |
| Join a server | [Play on a server](/docs/SERVER.md#play-on-a-server) |
| Step worlds in your own program | [Test in the simulator](#test-in-the-simulator) |
| Find out what your live bot did | [Record and replay live games](#record-and-replay-live-games) |

## Quick start

```bash
cargo install cargo-generate
cargo generate Xerxes-2/overtick template --name my-bot
```

This generates [a one-room bot](/template), an integration test that plays it, and
`cargo deploy` for uploading to a local or official server.

## Write a Rust bot

In Screeps, actions do not mutate the world mid-tick: bots submit *intents*, and the
server resolves everyone's intents together at tick end. `overtick-sdk` matches that
dataflow: `WorldView` is read-only world state, and `TickOut` collects intents.

| Official JS | `overtick-sdk` |
| :--- | :--- |
| `creep.harvest(source)` | `Intent::Creep { actor, action: CreepAction::Harvest(source.id) }`, or `out.creep(creep).harvest(source.id)` |
| `creep.moveTo(target)` | `out.creep(creep).move_towards(world, room, pos, range)`, or [a room-wide step plan](/template/src/movement.rs) |
| `class Hauler { run() { … } }` per creep | one function that gives all haulers their jobs, so that no two take the same |
| keeping a `Game` object across ticks | keeping its `ObjId` and looking it up next tick |
| `creep.memory.working` | fields on your bot struct, plus [`WorldView::raw_memory`](https://docs.rs/overtick-sdk/latest/overtick_sdk/struct.WorldView.html#method.raw_memory) across restarts |

Why split `WorldView` and `TickOut`:

- **No borrow conflicts**: plan with `&WorldView` and `&self`, then submit through `&mut TickOut`.
- **Inspectable plans**: `Intent` is plain data—test, filter, or replace plans without stepping a world.
- **One boundary crossing**: `.wasm` bots receive visible rooms in one frame and flush intents in one batch, with no per-property JS calls.
- **Deterministic replay**: identical world state and bot state produce identical intents.

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
overtick-sdk = "0.2"

[dev-dependencies]
overtick-engine = "0.2"
overtick-sdk = { version = "0.2", features = ["native"] }
```

```rust
use overtick_sdk::{CreepAction, Intent, RoomName, ScreepsBot, TickOut, WorldView};

#[derive(Default)]
pub struct MyBot;

impl ScreepsBot for MyBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
        for (room, intent) in plan(world) {
            if let Err(error) = out.try_submit(room, intent) {
                out.log(&format!("{error:?}"));
            }
        }
    }
}

fn plan(world: &WorldView<'_>) -> Vec<(RoomName, Intent)> {
    let mut intents = Vec::new();
    for creep in world.my_creeps() {
        if let Some(source) = world.sources(creep.room).first() {
            let action = CreepAction::Harvest(source.id);
            intents.push((creep.room, Intent::Creep { actor: creep.id(), action }));
        }
    }
    intents
}

overtick_sdk::export_bot!(MyBot);
```

`try_submit` validates locally and returns official `ErrorCode`s such as `NotInRange`.
`overtick-sdk` is the only dependency a bot needs: game types live at its root and in
`types`, pathfinding in `pathfinder`. A panic is logged and costs
the tick and the heap; override `ScreepsBot::on_panic` to save something first.

## Test in the simulator

Load an official `db.json` or a minimal JSON scenario using the same object fields:

```rust
use my_bot::MyBot;
use overtick_engine::{SimRunner, load_screeps_world_str};
use overtick_sdk::{NativeBotAdapter, ResourceType};

#[test]
fn miner_fills_up() {
    let saved = load_screeps_world_str(include_str!("colony.json")).unwrap();
    let me = saved.user_ids["me"];

    let mut sim = SimRunner::new(saved.world);
    sim.seat_bot(me, "me", Box::new(NativeBotAdapter::new(MyBot)));
    sim.run_ticks(30);

    let room = &sim.world().rooms[&"W1N1".parse().unwrap()];
    assert_eq!(room.creeps[0].store.amount(ResourceType::Energy), 50);
}
```

`tests/colony.json` (omitting `terrain` makes every tile plain):

```json
{
  "time": 100,
  "users": { "me": "me" },
  "rooms": [{
    "name": "W1N1",
    "objects": [
      { "_id": "a1", "type": "source", "x": 10, "y": 10, "energy": 3000, "energyCapacity": 3000 },
      { "_id": "a2", "type": "controller", "x": 30, "y": 30, "level": 1, "user": "me" },
      { "_id": "a3", "type": "creep", "x": 11, "y": 10, "name": "miner", "user": "me",
        "body": [{ "type": "work", "hits": 100 }, { "type": "carry", "hits": 100 }],
        "hits": 200, "hitsMax": 200, "store": {}, "storeCapacity": 50, "ageTime": 1600 }
    ]
  }]
}
```

## Ship to Official Screeps

`cargo deploy` in [`template/`](/template) handles this automatically. Manually:

```bash
cargo build --release --target wasm32-unknown-unknown
```

Upload the `.wasm` as a binary module (here `my_bot`) alongside
[`bridge.js`](/overtick-sdk/bridge.js), with `main.js`:

```js
const { createBridge } = require("bridge");
module.exports.loop = createBridge(require("my_bot"));
```

`my_bot.wasm` and `bridge.js` must come from the same `overtick-sdk` version because
they share a binary wire format. Copy the matching `bridge.js` from the crate
(or read `overtick_sdk::BRIDGE_JS` in Rust):

```bash
cp "$(cargo metadata --format-version 1 | jq -r '.packages[]
  | select(.name == "overtick-sdk").manifest_path | rtrimstr("Cargo.toml")')bridge.js" .
```

## Run a server

```bash
cargo install overtick --locked

# Fresh 10×10 sector saved to disk, with invaders, power banks, and deposits
overtick serve --sector --director --db world.redb

# Resume from an official private-server db.json with code preloaded (no STEAM_KEY)
overtick serve --load db.json \
    --load-user me --load-password secret --load-code ./dist
```

[`docs/SERVER.md`](/docs/SERVER.md) covers Steam sign-in, code uploads, administration,
backups, and NixOS.

### Throughput

On 8 cores (16 threads) of a Ryzen 9 9950X3D, 40 bots ran 200,000 ticks uncapped
(0.2.32, `--sectors 6x6 --cpu-limit 100`, no `--director`, no connected clients, other
load on the machine). At the end they had **67 rooms and 1,880 creeps**, 484 of 3,844 rooms
were active, and no player had lost their last room:

| RCL | 4 | 5 | 6 | 7 |
|---|---|---|---|---|
| Rooms | 8 | 5 | 27 | 27 |

39 of the 40 were at GCL 3, one at GCL 2.

The final 20,000 ticks averaged **39 ms/tick (26 ticks/s)**: 34 ms in bots, 3.4 ms in
world rules, 0.9 ms in replays; the slowest of 3,900 sampled ticks took 168 ms. Server
RSS was 1.6 GiB. Rooms and creeps below are totals; CPU and memory are per-player
averages:

| Bot | Players | Rooms | Creeps | CPU/tick | Billed | Memory |
|---|---|---|---|---|---|---|
| [hivemind](https://github.com/Mirroar/hivemind) (JS) | 14 | 41 | 850 | 8.1 ms | 19.0 ms | 122 MiB |
| A Rust bot, called from JavaScript | 13 | 13 | 511 | 3.1 ms | 10.1 ms | 128 MiB |
| The same bot as raw `.wasm` | 13 | 13 | 519 | 2.4 ms | 9.5 ms | in server |

Billed matches `Game.cpu` (including 0.2 ms for most intents; default limit is 20 ms,
and the busiest hivemind averaged 22.8 ms).

## Record and replay live games

Enable the `blackbox` feature on `overtick-sdk` and call `out.set_blackbox(..)` each tick,
naming a `sink_room` whose room visuals carry the recording. Call it first: a tick that
panics after it is recorded too, one that runs out of CPU or memory is not. From a clone
of this repository:

```bash
# Collect live ticks (reads SCREEPS_TOKEN)
cargo run --release -p overtick-blackbox -- collect --sink-room E13N26 \
    --api-url https://screeps.com --shard shard3

# Collect from an overtick server (official private servers have no shards)
cargo run --release -p overtick-blackbox -- collect --sink-room E1N1 \
    --api-url http://HOST:21025 --shard shard0

# Inspect a single Parquet file or a whole shard directory
cargo run --release -p overtick-blackbox -- inspect --input blackbox-data/ticks/shard3 \
    --from 100 --to 120 --room E13N26

# Export one tick as a simulator world JSON (without Memory or segments)
cargo run --release -p overtick-blackbox -- export --input blackbox-data/ticks/shard3 \
    --tick 110 --rooms E13N26 --terrain-dir blackbox-data/terrain/shard3 --out world.json

# Render a room or map (.png or .svg) and print a text summary; --at 17,21 zooms in,
# --to E20N11 draws a map range, --overlay adds markers. Accepts Parquet, world JSON,
# room-history chunks, or /api/game/room-objects output
cargo run --release -p overtick-blackbox --features render -- render \
    --input blackbox-data/ticks/shard3 --tick 110 --room E13N26 \
    --terrain-dir blackbox-data/terrain/shard3 --out room.png

# Compare intents and memory hashes of two .wasm builds across recorded ticks
cargo run --release -p overtick-blackbox --features replay -- diff \
    --base old.wasm --head new.wasm --input blackbox-data/ticks/shard3 \
    --terrain-dir blackbox-data/terrain/shard3
```

---

Upgrade notes: [servers and JavaScript bots](/CHANGELOG.md),
[Rust bots and blackbox](/overtick-sdk/CHANGELOG.md),
[simulators](/overtick-engine/CHANGELOG.md).

Contributing: [`ARCHITECTURE.md`](/ARCHITECTURE.md) and
[`AGENTS.md`](/AGENTS.md#shipping-a-change). MIT licensed.
