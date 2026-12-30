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

## Write a bot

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
use overtick_sdk::{ScreepsBot, TickOut, WorldView};

#[derive(Default)]
pub struct MyBot;

impl ScreepsBot for MyBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
        for creep in world.my_creeps() {
            if let Some(source) = world.sources(creep.room).first() {
                let _ = out.creep(creep).harvest(source.id);
            }
        }
    }
}

overtick_sdk::export_bot!(MyBot);
```

[`colony-bot`](/overtick-runtime-wasm/fixtures/colony-bot) is a fuller example.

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
  "gameTime": 100,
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

```bash
cargo build --release --target wasm32-unknown-unknown
```

Upload the `.wasm` as a binary module (here `my_bot`) next to
[`bridge.js`](/overtick-sdk/bridge.js), with this as `main`:

```js
const { createBridge } = require("bridge");
module.exports.loop = createBridge(require("my_bot"));
```

The bot and `bridge.js` must be of the same overtick release: they share a binary
format that is versioned together. The one that fits comes with `overtick-sdk`,
next to its `Cargo.toml`:

```bash
cp "$(cargo metadata --format-version 1 | jq -r '.packages[]
  | select(.name == "overtick-sdk").manifest_path | rtrimstr("Cargo.toml")')bridge.js" .
```

## Run your own server

From a clone of this repository:

```bash
# A fresh 10×10 sector, saved to disk, with invaders, power banks and deposits
cargo run --release -p overtick -- serve --sector --director --db world.redb

# Continue from an official private server's save, with your code already loaded
cargo run --release -p overtick -- serve --load db.json \
    --load-user me --load-password secret --load-code ./dist
```

[Running and joining a server](/docs/SERVER.md) covers Steam sign-in, uploading
code, backups and the NixOS module.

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

# What happened in this room?
cargo run --release -p overtick-blackbox -- inspect --input slice.parquet \
    --from 100 --to 120 --room E13N26

# Take one tick as a world a simulator can start from (no Memory, no segments)
cargo run --release -p overtick-blackbox -- export --input slice.parquet \
    --tick 110 --rooms E13N26 --terrain-dir terrain --out world.json

# What would the new build have done differently?
cargo run --release -p overtick-blackbox --features replay -- diff \
    --base old.wasm --head new.wasm --input slice.parquet \
    --terrain-dir blackbox-data/terrain/shard3
```

---

[CHANGELOG.md](/CHANGELOG.md) says what to change when you upgrade.

Contributing: [ARCHITECTURE.md](/ARCHITECTURE.md) has the design, and
[AGENTS.md](/AGENTS.md#shipping-a-change) how a change is reviewed, checked and
sent, with git or jj. MIT licensed.
