# Changelog

What changes for Rust bots and `overtick-blackbox`, newest first. Before 1.0 the second number of a version
rises when you have to act. Simulators also have [that of the engine](/overtick-engine/CHANGELOG.md).

## Unreleased

- `overtick-blackbox --version` tells the version.
- `bridge.js` takes about a tenth less CPU to read the world, and makes less garbage.

## 0.2.34 — 2027-01-02

- `overtick-engine` has versions of its own, and the feature `native` takes any newer one that fits: nothing
  has to change, and bots get no more releases that only matter to simulators.
- `CreepCmd::move_towards` walks as official `moveTo`: it gets through exits instead of turning back at them,
  goes around creeps, portals and sources, prefers roads and searches further for another room. It is `Ok`
  where the creep already is in range.
- `WorldView::room_status` is `Normal` or `Closed` in a simulator, where it was `None`; for a raw `.wasm` too on
  a server newer than 1.0.0.
- New in `types`: `RoomState::path_obstacles`, `RoomStatusInfo::shown` and `constants::MARKET_DAY_TICKS`.
- `bridge.js`: a wall that will vanish has its `decay_time`, and a bot that started without a room learns its
  own name.
- `overtick-blackbox`: output can go to `head`; `query` names the shards there are if it has none of that name;
  `replay` and `diff` say when they start with an empty heap, where the recorded bot had one.

Up to 0.2.33 the changes are in [the changelog of the server](/CHANGELOG.md).
