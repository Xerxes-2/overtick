# Changelog

What changes for simulators, newest first. Before 1.0 the second number of a version rises when you have to
act. Bots have [a changelog of their own](/overtick-sdk/CHANGELOG.md).

## 0.2.34 — 2027-01-02

- This crate has versions of its own. With `overtick-sdk` from 0.2.34 on, `cargo update` brings a newer engine
  without a newer SDK.
- `SectorConfig` makes no rooms any more that are walled off from the rest, so about a quarter of the seeds
  give another map.
- `DirectorConfig` looks for sectors without a stronghold every 100 ticks instead of 50,000, as officially.
- `WorldSnapshot::room_status` is `Normal` or `Closed` where it was `None`, as officially.
- New: `SimRunner::last_logs` has what a bot logged in the last tick.

Up to 0.2.33 the changes are in [the changelog of the server](/CHANGELOG.md).
