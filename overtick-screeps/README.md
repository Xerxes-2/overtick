# overtick-screeps

`screeps::pathfinder` for bots built on
[`screeps-game-api`](https://github.com/rustyscreeps/screeps-game-api), searched
inside the bot's own wasm by `overtick-pathfinder` instead of the game's native
`PathFinder`.

- **Same results.** Path, ops, cost and `incomplete` match the official
  PathFinder: checked against the official native module by differential fuzzing,
  and against the runtime's `PathFinder` by a `screeps-game-api` bot on
  `overtick-server` (`tests/server_e2e.rs`).
- **Faster.** On real shard terrain, under Node 26, the search itself is 2.7–3.6×
  as fast as the game's native one, and 3.3–3.8× in a bot built with
  `-C target-feature=+simd128`.
- **Fewer trips to JS.** Terrain is read from the game once per room and kept for
  the life of the wasm instance; room callbacks and cost matrices stay in Rust.

## Use

```toml
[dependencies]
overtick-screeps = { git = "https://github.com/Xerxes-2/overtick" }
```

Swap the import; `search`, `search_many`, `SearchOptions`, `SearchGoal` and
`SearchResults` keep their signatures, but for two: `SearchGoal::pos` returns a
`Position`, and there is no `SearchResults::opaque_path`.

```rust
// use screeps::pathfinder::{self, MultiRoomCostResult, SearchOptions};
use overtick_screeps::pathfinder::{self, MultiRoomCostResult, SearchOptions};

let opts = SearchOptions::new(|room| match matrices.get(&room) {
    Some(m) => m.into(), // &LocalCostMatrix
    None => MultiRoomCostResult::Default,
})
.max_ops(20_000);
let res = pathfinder::search(from, to, 1, Some(opts));
```

The other change is what a room callback returns: `MultiRoomCostResult<'a>` holds
overtick's `CostMatrix`, borrowed or owned. `.into()` makes one from:

| From | Cost |
| --- | --- |
| `&pathfinder::CostMatrix` | none: borrowed, the fastest |
| `pathfinder::CostMatrix` | none |
| `&LocalCostMatrix` | a 2500-byte copy (it is column-major; overtick's is row-major) |
| `&screeps::CostMatrix` | a copy out of JS, then as `&LocalCostMatrix` |

To keep matrices you build yourself, keep them as `pathfinder::CostMatrix`
(`convert::cost_matrix` turns a `LocalCostMatrix` into one).

## Behavior

- Options are coerced as the official driver does: `0` means the default, and
  `max_ops` or `max_cost` past 2^31 becomes 1.
- A search reaching a room with no terrain throws the official
  `Error: Could not load terrain data`.
- `search` and `search_many` reuse one search memory per thread; a search
  started from inside a room callback gets its own. `PathFinder` holds a memory
  of your own, and `PathFinder::with_terrain` takes any `TerrainProvider`.
- `convert` maps `Position`, `RoomName`, `LocalCostMatrix` and
  `LocalRoomTerrain` to overtick's types and back.

## Beyond the game's PathFinder

`DistanceField` floods once from any number of goals and then answers, for any
tile it reached, what a search from there would cost and which way to go: one
flood instead of a search per creep, for creeps sharing a destination, or
remote mining routes from every tile of a room.

```rust
use overtick_screeps::pathfinder::{DistanceField, SearchGoal, SearchOptions};

let field = DistanceField::new(
    sources.iter().map(|s| SearchGoal::new(s.pos(), 1)),
    Some(SearchOptions::new(|room| callback(room)).swamp_cost(10)),
);
let cost = field.cost(creep.pos()); // Option<u32>
let path = field.path(creep.pos()); // Option<Vec<Position>>, as a search's path
```

It takes a search's options, but `flee`, `max_ops` and `heuristic_weight` do not
apply, `max_cost` holds for the last step too, and `max_rooms` defaults to all
64 a search may open, nearest first. It
moves as the official search does (border tiles included) and its cost is the
cheapest such a path can have: equal to the search's on most origins, and
cheaper where the search's jump points settle for a costlier path or miss a way
off an exit tile.

`distance_transform(room, matrix)` gives each tile its Chebyshev distance to the
nearest wall, `255` in `matrix`, or the room's edge, as a `LocalCostMatrix`: a
tile at `d` centres a clear square `2d - 1` wide, for placing a base or a
stamp.

## Runtime

The Screeps runtime has no `TextDecoder` or `TextEncoder`, which wasm-bindgen's
glue needs: load a polyfill first, as
[`fixtures/pathfinder-bot/loader.js`](fixtures/pathfinder-bot/loader.js) does.
