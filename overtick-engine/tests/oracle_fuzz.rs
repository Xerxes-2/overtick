#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Randomised differential testing against the official engine: seeded rooms, several
//! terminal rooms with a market, a block of rooms whose creeps walk across their borders, or
//! power creep accounts and flags, and multi-user intents; full-state comparison, and shrinking
//! of any divergence. Path searches go to the official native PathFinder alone.
//!
//! `OVERTICK_FUZZ_CASES` (default 64, 512 for paths) and `OVERTICK_FUZZ_SEED` (default 1) choose the
//! cases; a failure reports its seed, so `OVERTICK_FUZZ_SEED=<seed> OVERTICK_FUZZ_CASES=1`
//! replays it, and `OVERTICK_FUZZ_SHRINK=0` reports it unshrunk.

mod fuzz;
mod oracle;

use fuzz::*;

#[test]
fn fuzz_rooms_against_official_engine() {
    run_fuzz::<Case>();
}

#[test]
fn fuzz_markets_against_official_engine() {
    run_fuzz::<MarketCase>();
}

#[test]
fn fuzz_borders_against_official_engine() {
    run_fuzz::<BorderCase>();
}

#[test]
fn fuzz_accounts_against_official_engine() {
    run_fuzz::<AccountCase>();
}

#[test]
fn fuzz_paths_against_official_pathfinder() {
    run_fuzz::<PathCase>();
}
