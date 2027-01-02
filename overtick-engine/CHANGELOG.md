# Changelog

What changes for simulators, newest first. Before 1.0 the second number of a version rises when you have to
act. Bots have [a changelog of their own](/overtick-sdk/CHANGELOG.md).

## Unreleased

- New: `event_action_log_key`, the official `actionLog` key of an event.
- New: `World::rules`, what a world does differently from the official server: the GCL of a new player, the
  controller level and the safe mode of a spawn that a player places, and the energy of a tower that a player
  builds.
- New: `CodeMod` runs a function that sees the whole world after each tick and answers with `ModCommand`s, as
  `overtick serve --mod` does.

## 0.2.35 — 2027-01-02

- Two creeps move to one tile, and one of them dies in that tick: it competes with the load it died with, as
  officially, not with that of its `move`.
- `room_objects` leaves out the `structure.hitsMax` of a neutral extractor's ruin, which was 0. New:
  `ruin_hits_max`.

## 0.2.34 — 2027-01-02

- This crate has versions of its own. With `overtick-sdk` from 0.2.34 on, `cargo update` brings a newer engine
  without a newer SDK.
- `SectorConfig` makes no rooms any more that are walled off from the rest, so about a quarter of the seeds
  give another map.
- `DirectorConfig` looks for sectors without a stronghold every 100 ticks instead of 50,000, as officially.
- `WorldSnapshot::room_status` is `Normal` or `Closed` where it was `None`, as officially.
- New: `SimRunner::last_logs` has what a bot logged in the last tick.

Up to 0.2.33 the changes are in [the changelog of the server](/CHANGELOG.md).
