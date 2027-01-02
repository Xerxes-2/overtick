# Screeps starter bot in Rust

This bot runs one room by itself. Its creeps mine, haul, upgrade, repair, and build, from
extensions and roads to towers and more spawns. It defends the room with towers and safe
mode, and starts over when its creeps die. Change it from there.

Install [Rust](https://rustup.rs) first. Run all commands below from this directory.

## 1. Run in a test

```bash
cargo test the_room_grows -- --nocapture
```

This simulates 10,000 ticks under official rules in under a second and prints colony
growth. `tests/room.json` defines the map; `tests/economy.rs` asserts milestones.

Try an edit: in `src/spawning.rs`, lower the worker cap from `10` to `3` and run
`cargo test`. The growth assertions now fail.

## 2. Watch on a local server

```bash
cargo install overtick --locked
overtick serve --sector --director --db world.redb
```

The first line takes some minutes. Keep the server running, then in another terminal:

```bash
cargo deploy
```

`cargo deploy` compiles the `.wasm` bot, creates `screeps.toml` on first run, registers
the `starter` account, uploads the bot, places its first spawn, and prints the browser
URL for the room. The first creep digs alone for about a minute, until the spawn has
energy for the second. Re-run `cargo deploy` after code edits; delete `world.redb` to
reset the map.

`cargo log` prints recent console lines: cold starts, panics, and rejected intents.

If you have the game, [it can connect too][server], with an account of its own beside the
bot's. The server needs a `STEAM_KEY` for that, which turns passwords off:

1. Run `cargo deploy` once without the key, as above, so that the bot has its account.
2. Restart the server with `STEAM_KEY` set.
3. In `screeps.toml`, replace `username` and `password` under `[local]` with a `token` from
   `overtick admin --db world.redb token starter`.

## 3. Deploy to Official Screeps

Uncomment `[official]` in `screeps.toml` and paste an API token. Uploading replaces the
code on that branch:

```bash
cargo deploy official
```

Place your first spawn in-game with clear tiles around it. Git ignores `screeps.toml`: keep
it that way, as a token is a password.

## How the bot is organized

Data flows one way each tick; only `StarterBot::tick` in `src/lib.rs` submits intents:

```text
WorldView -> Board -> a Job for each creep -> a step for each -> Intents
```

Spawning, construction, and defense add theirs.

| File | Output |
| :--- | :--- |
| `src/board.rs` | available energy supplies and structure demands |
| `src/jobs.rs` | one `Job` per creep, deducting claimed supply and demand from `Board` |
| `src/movement.rs` | collision-free single-step moves (swapping blockers) |
| `src/spawning.rs` | next creep to spawn |
| `src/construction.rs` | next construction sites |
| `src/defense.rs` | tower actions and safe mode |

Because planning functions return plain values without holding mutable borrows, unit
tests can inspect plans directly without running a tick (see `src/lib.rs`).

To add a creep role, add a variant to `Role` in `src/jobs.rs`, follow compiler errors,
and schedule it in `Crew::missing` in `src/spawning.rs`. For state that must survive a
heap reset, use [`WorldView::raw_memory`][memory].

Ideas to build next: links and mineral extraction in `src/construction.rs`, remote
mining, multi-room expansion, or rebuilding a room that lost its spawn. Browse
[`WorldView` and `Intent` on docs.rs][docs].

[server]: https://github.com/Xerxes-2/overtick/blob/main/docs/SERVER.md#play-on-a-server
[docs]: https://docs.rs/overtick-sdk
[memory]: https://docs.rs/overtick-sdk/latest/overtick_sdk/struct.WorldView.html#method.raw_memory
