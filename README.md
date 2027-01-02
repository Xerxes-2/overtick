# overtick

Write your Screeps bot in Rust, test it in milliseconds, and ship the same
`.wasm` to Official Screeps.

- **5,000 ticks in 23 ms.** That is a one-room starter colony as native code, or
  111 ms as `.wasm` (Ryzen 9 9950X3D). Bot tests become ordinary `cargo test`s.
- **The real rules.** The engine is a Rust port checked against the official
  `@screeps/engine` 4.4.4 by differential tests and fuzzing. The same world and
  bot always give the same result, and every intentional difference is
  [documented](/docs/DIVERGENCES.md).
- **One bot, three places.** The same code runs in the simulator, on your own
  server and on Official Screeps, without `wasm-bindgen`.
- **Replay what happened live.** Record your bot on the official server, re-run
  those ticks offline, and see which intents a new build would change.
- **A private server in one binary.** It speaks the official client protocol,
  runs JavaScript and Rust bots side by side, and loads an official `db.json`.

**Already have a `screeps-game-api` bot?** You can take just the pathfinder:
[`overtick-screeps`](/overtick-screeps/README.md) replaces `screeps::pathfinder`
with the same results, 2.7–3.8× as fast.

## Start from a bot that plays

```bash
cargo install cargo-generate
cargo generate Xerxes-2/overtick template --name my-bot
```

This gives you [a small bot](/template) that runs a room, a test that plays it, and `cargo deploy`,
which uploads it to your own server or the official one. Its README goes through all three.

## Write a bot

In Screeps, `creep.harvest(source)` does not harvest. It writes down an order, an *intent*, and the
server carries out everybody's together once all bots are done. Until then nothing in your world
changes. So a tick is a function: a world goes in, a list of intents comes out.

The API has that shape. `WorldView` is the world, which you only read, and `TickOut` takes the
intents. In between are plain values and functions of your own. Coming from a bot made of objects:

| You may be used to | Here |
| :--- | :--- |
| `creep.harvest(source)` | return `Intent::Creep { actor, action: CreepAction::Harvest(source.id) }` |
| `creep.moveTo(target)` | `out.creep(creep).move_towards(world, room, pos, range)`, or [one plan for all steps](/template/src/movement.rs) |
| `class Hauler { run() { … } }`, each creep deciding for itself | a function that gives all haulers their jobs, so that no two take the same |
| a `Game` object kept for later | its `ObjId`, looked up again next tick |
| `creep.memory.working` | a field of your bot, and [raw memory](https://docs.rs/overtick-sdk/latest/overtick_sdk/struct.WorldView.html#method.raw_memory) for what must survive a restart of it |

What you get for it:

- **The compiler stays out of your way.** In Rust, `for hauler in &self.haulers { self.assign(hauler) }`
  does not compile if `assign` changes `self`, which the loop still reads. Here you read through `&`
  and need `&mut` once, to send.
- **You can look before you send.** An `Intent` is data: compare it, drop it, replace it, or let a
  test check the plan without playing a tick.
- **It is fast as `.wasm`.** All visible rooms come in at once and the intents leave at once, without
  a call to JavaScript for every property.
- **It can be run again.** The same world and bot give the same intents, so a recorded tick shows
  what a new build would do differently.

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

`try_submit` answers as the official call would, such as `NotInRange`. For one call at a time there
is also `out.creep(creep).harvest(source.id)`, and the like. The [template](/template) shows a whole
bot built from such steps.

`overtick-sdk` is the only crate a bot needs: game types are in its root and in
`types`, path search in `pathfinder`. A panic is logged and costs the tick and
the heap; override `ScreepsBot::on_panic` to save something first.

## Test it

Start from a world in JSON: an official `db.json`, or a small scenario of your
own with the same object fields.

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

`tests/colony.json` (a room without `terrain` is all plain):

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

## Ship it to Official Screeps

`cargo deploy` of the [template](/template) does this. By hand:

```bash
cargo build --release --target wasm32-unknown-unknown
```

Upload the `.wasm` as a binary module (here `my_bot`) next to
[`bridge.js`](/overtick-sdk/bridge.js), with this as `main`:

```js
const { createBridge } = require("bridge");
module.exports.loop = createBridge(require("my_bot"));
```

The bot and `bridge.js` must be of the same version of `overtick-sdk`: they share a
binary format. The one that fits comes with the crate, next to its `Cargo.toml`:

```bash
cp "$(cargo metadata --format-version 1 | jq -r '.packages[]
  | select(.name == "overtick-sdk").manifest_path | rtrimstr("Cargo.toml")')bridge.js" .
```

## Run your own server

```bash
cargo install overtick --locked

# A fresh 10×10 sector, saved to disk, with invaders, power banks and deposits
overtick serve --sector --director --db world.redb

# Continue from an official private server's save, with your code already loaded
overtick serve --load db.json \
    --load-user me --load-password secret --load-code ./dist
```

[Running and joining a server](/docs/SERVER.md) covers Steam sign-in, uploading
code, backups and the NixOS module.

### What it can take

40 bots on 8 cores (16 threads) of a Ryzen 9 9950X3D ran 200,000 ticks at full
speed (0.2.32, `--sectors 6x6 --cpu-limit 100`, no `--director`, no client
connected, other work on the machine). At the end they had **67 rooms and 1,880
creeps**, 484 of 3,844 rooms were active, and no player had lost their last room:

| RCL | 4 | 5 | 6 | 7 |
|---|---|---|---|---|
| Rooms | 8 | 5 | 27 | 27 |

39 of the 40 were at GCL 3, one at GCL 2.

The last 20,000 ticks took **39 ms each, or 26 a second**: 34 ms for the bots,
3.4 ms for the world and 0.9 ms for replays. Of 3,900 sampled ticks the slowest
took 168 ms. The server held 1.6 GiB. Rooms and creeps are totals, the rest averages
for each player:

| Bot | Players | Rooms | Creeps | CPU a tick | Billed | Memory |
|---|---|---|---|---|---|---|
| [hivemind](https://github.com/Mirroar/hivemind), JavaScript | 14 | 41 | 850 | 8.1 ms | 19.0 ms | 122 MiB |
| A Rust bot, called from JavaScript | 13 | 13 | 511 | 3.1 ms | 10.1 ms | 128 MiB |
| The same bot as a raw `.wasm` | 13 | 13 | 519 | 2.4 ms | 9.5 ms | in the server |

Billed is what `Game.cpu` counts: also 0.2 ms for most intents. The default limit is
20 ms, and the busiest hivemind averaged 22.8.

## Record and replay live games

Turn on the SDK's `blackbox` feature and call `out.set_blackbox(..)` each tick,
naming a `sink_room` whose visuals carry the recording. Call it first: a tick that
panics after it is recorded too, one that runs out of CPU or memory is not. Then
collect it and work offline:

```bash
# Record the live bot (token in SCREEPS_TOKEN)
cargo run --release -p overtick-blackbox -- collect --sink-room E13N26 \
    --api-url https://screeps.com --shard shard3

# On an overtick server (not on the official private server, which has no shards)
cargo run --release -p overtick-blackbox -- collect --sink-room E1N1 \
    --api-url http://HOST:21025 --shard shard0

# What happened in this room? The input is one file from there, or all of them
cargo run --release -p overtick-blackbox -- inspect --input blackbox-data/ticks/shard3 \
    --from 100 --to 120 --room E13N26

# Take one tick as a world a simulator can start from (no Memory, no segments)
cargo run --release -p overtick-blackbox -- export --input blackbox-data/ticks/shard3 \
    --tick 110 --rooms E13N26 --terrain-dir blackbox-data/terrain/shard3 --out world.json

# Draw that tick (.png or .svg) and print what is in the picture; --at 17,21 zooms in, --to E20N11
# draws the map from --room to there, --overlay adds your own marks. It also takes a world file, a
# room history chunk and the answer of /api/game/room-objects
cargo run --release -p overtick-blackbox --features render -- render --input blackbox-data/ticks/shard3 \
    --tick 110 --room E13N26 --terrain-dir blackbox-data/terrain/shard3 --out room.png

# What would the new build have done differently?
cargo run --release -p overtick-blackbox --features replay -- diff \
    --base old.wasm --head new.wasm --input blackbox-data/ticks/shard3 \
    --terrain-dir blackbox-data/terrain/shard3
```

---

What to change when you upgrade: [for servers and JavaScript bots](/CHANGELOG.md),
[for Rust bots](/overtick-sdk/CHANGELOG.md), [for simulators](/overtick-engine/CHANGELOG.md).

Contributing: [ARCHITECTURE.md](/ARCHITECTURE.md) has the design, and
[AGENTS.md](/AGENTS.md#shipping-a-change) how a change is reviewed, checked and
sent, with git or jj. MIT licensed.
