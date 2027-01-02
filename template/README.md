# A Screeps bot in Rust

It runs one room by itself: it mines, builds extensions, a tower, containers, roads and a storage,
upgrades the controller, and starts over when its creeps die. Change it from there.

You need [Rust](https://rustup.rs). Everything below runs in this directory.

## 1. Play in a test

```bash
cargo test the_room_grows -- --nocapture
```

This plays 10,000 ticks of the official rules in less than a second and prints how the room grows.
`tests/room.json` is the room, `tests/economy.rs` says what the bot must reach.

Try a change: in `src/spawning.rs`, let it make 3 workers instead of 10. `cargo test` runs all tests,
and now some fail: the room no longer grows as fast as they ask.

## 2. Watch it on your own server

```bash
cargo install overtick --locked
overtick serve --sector --director --db world.redb
```

The first line takes some minutes. Leave the server running and in another terminal:

```bash
cargo deploy
```

This builds the bot, makes its account, uploads it, places its first spawn and prints the address
of the room. Open that in a browser. The first creep digs alone for about a minute, until the spawn
has energy for the second. After a change, `cargo deploy` again: the room stays. Delete `world.redb`
to start over. If you have the game, [it can connect too][server], with an account of its own; the
server needs a Steam key for that.

`cargo log` prints what the bot logged last: its starts, panics, and every order that the game
refuses, with the reason.

## 3. Play on the official server

Uncomment `[official]` in `screeps.toml`, which the first `cargo deploy` made, and put a token in.
The upload replaces the code you have there. Then:

```bash
cargo deploy official
```

Place the spawn in the game yourself, with open ground around it. Git ignores `screeps.toml`:
keep it that way, as a token is a password.

## How it works

Each tick is data going one way, and only the last step sends anything:

```text
world -> Board: energy and who wants it -> a Job for each creep -> one step for each -> Intents
```

| File | Returns |
| :--- | :--- |
| `src/board.rs` | the energy that lies around, and the structures that want some |
| `src/jobs.rs` | what each creep does; what one takes is off the board for the next |
| `src/movement.rs` | a step for each creep that is not there yet |
| `src/spawning.rs` | the next creep |
| `src/construction.rs` | the next construction sites |
| `src/defense.rs` | what the towers do |

No step holds the world or a creep, so nothing fights over who may borrow it, and a test can look at
what each returns: see the end of `src/lib.rs`.

To add a role, add it to `Role` in `src/jobs.rs` and follow the compiler, then say in `missing` in
`src/spawning.rs` when it is wanted. To remember something, [load and save it][memory] as shown there.

Where to go next: links and an extractor in `construction.rs`, a role that mines in the next room,
a second room, a new spawn in a room that lost its own. Everything the game gives is in the
[`WorldView`][docs] and everything you can do is an [`Intent`][docs].

[server]: https://github.com/Xerxes-2/overtick/blob/main/docs/SERVER.md#play-on-a-server
[docs]: https://docs.rs/overtick-sdk
[memory]: https://docs.rs/overtick-sdk/latest/overtick_sdk/struct.WorldView.html#method.raw_memory
