# overtick-screeps

Drop-in `screeps::pathfinder` replacement for
[`screeps-game-api`](https://github.com/rustyscreeps/screeps-game-api) bots, running
`overtick-pathfinder` inside the bot's Wasm module instead of calling the host's native
`PathFinder`.

- **Exact parity**: path, `ops`, `cost`, and `incomplete` match the official native
  module (verified by differential fuzzing against `pf.cc` and by `tests/server_e2e.rs`
  on `overtick-server`).
- **2.7–3.8× as fast**: 2.7–3.6× on real shard terrain under Node 26, and 3.3–3.8× when
  compiled with `-C target-feature=+simd128`.
- **Fewer trips to JS**: terrain is fetched from JS once per room and cached for the
  lifetime of the Wasm instance; callbacks and cost matrices stay in Rust.

## Usage

```toml
[dependencies]
overtick-screeps = { git = "https://github.com/Xerxes-2/overtick" }
```

Screeps lacks `TextDecoder` and `TextEncoder`, which the glue of `wasm-bindgen` needs: load
a polyfill before the module, as
[`fixtures/pathfinder-bot/loader.js`](fixtures/pathfinder-bot/loader.js) does.

Then replace the import. `search`, `search_many`, `SearchOptions`, `SearchGoal`, and
`SearchResults` match `screeps::pathfinder`, except:

1. `SearchGoal::pos` returns `Position`.
2. `SearchResults` has `into_path(self) -> Vec<Position>` and no `opaque_path`.
3. Room callbacks return `MultiRoomCostResult<'a>` (holding a borrowed or owned
   `pathfinder::CostMatrix`):

```rust
use overtick_screeps::pathfinder::{self, MultiRoomCostResult, SearchOptions};

let opts = SearchOptions::new(|room| match matrices.get(&room) {
    Some(m) => m.into(), // &LocalCostMatrix
    None => MultiRoomCostResult::Default,
})
.max_ops(20_000);
let res = pathfinder::search(from, to, 1, Some(opts));
```

| `.into()` source | Conversion cost |
| :--- | :--- |
| `&pathfinder::CostMatrix` | zero-copy borrow (fastest) |
| `pathfinder::CostMatrix` | zero-copy move |
| `&LocalCostMatrix` | 2,500-byte transpose (column-major to row-major) |
| `&screeps::CostMatrix` | copy from JS, then 2,500-byte transpose |

Store reusable matrices as `pathfinder::CostMatrix` (`convert::cost_matrix` converts a
`LocalCostMatrix`).

## Details

- Option coercion matches `@screeps/driver`: `0` uses the default, and `max_ops` or
  `max_cost` at or above `2^31` wraps negative and clamps to `1`.
- Entering a room without terrain data throws `Error: Could not load terrain data`.
- `search` and `search_many` reuse thread-local scratch memory (nested searches inside a
  room callback allocate their own). `PathFinder` manages dedicated scratch state, and
  `PathFinder::with_terrain` accepts a custom `TerrainProvider`.
- `convert` maps `Position`, `RoomName`, and `LocalCostMatrix` to `overtick` types and
  back, and `LocalRoomTerrain` to `Terrain`.

## Extra utilities

`DistanceField` floods once from multiple goals and answers optimal cost and path from
any reached tile. That is one flood instead of a search per creep, for creeps sharing a
destination, or remote mining routes from every tile of a room:

```rust
use overtick_screeps::pathfinder::{DistanceField, SearchGoal, SearchOptions};

let field = DistanceField::new(
    sources.iter().map(|s| SearchGoal::new(s.pos(), 1)),
    Some(SearchOptions::new(|room| callback(room)).swamp_cost(10)),
);
let cost = field.cost(creep.pos()); // Option<u32>
let path = field.path(creep.pos()); // Option<Vec<Position>>, excluding origin
```

`flee`, `max_ops`, and `heuristic_weight` are ignored; `max_cost` applies to the final
step too; `max_rooms` defaults to all `64` rooms a search can open, nearest first; rooms
without terrain stay closed. It moves as `search` does (border tiles included). Its cost
equals that of `search` on most origins, and is lower where the jump points of `search`
settle for a costlier path or miss a way off an exit tile.

`distance_transform(room, matrix)` returns `Option<LocalCostMatrix>` (`None` if `room`
has no terrain) with each tile's Chebyshev distance to the nearest terrain wall (unless
cleared by a non-zero `matrix` cost), `255` in `matrix`, or tile outside `room`. A tile
with value `d` centers a clear `(2d - 1) × (2d - 1)` square.
