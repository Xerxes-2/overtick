# Changelog

What changes for Rust bots, simulators and `overtick-blackbox`, newest first. Before 1.0 the second number of a
version rises when you have to act.

## Unreleased

- `SectorConfig` makes no rooms any more that are walled off from the rest, so about a quarter of the seeds
  give another map.
- `DirectorConfig` looks for sectors without a stronghold every 100 ticks instead of 50,000, as officially.
- `CreepCmd::move_towards` walks as official `moveTo`: it gets through exits instead of turning back at them,
  goes around creeps, portals and sources, prefers roads and searches further for another room. It is `Ok`
  where the creep already is in range.
- `WorldView::room_status` is `Normal` or `Closed` in a simulator and for a raw `.wasm` too, where it was `None`.
- New: `SimRunner::last_logs` has what a bot logged in the last tick.
- `bridge.js`: a wall that will vanish has its `decay_time`, and a bot that started without a room learns its
  own name.
- `overtick-blackbox`: output can go to `head`; `query` names the shards there are if it has none of that name;
  `replay` and `diff` say when they start with an empty heap, where the recorded bot had one.

Up to 0.2.33 the changes are in [the changelog of the server](/CHANGELOG.md).
