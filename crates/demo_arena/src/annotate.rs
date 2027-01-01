//! Bookmarks for the person watching the demo.
//!
//! Two keys, two log lines. **PageUp** means "something looks wrong starting about here",
//! **PageDown** means "and it is over now". The line carries everything needed to go back to
//! the moment without watching the whole run again - the run's base seed, the round, the seed
//! of that round (so `arena <seed> <round>` jumps straight to it) and the tick within the
//! round, which is the same number the `face`/`pick`/`look-*` debug lines print.
//!
//! So the workflow is: play the demo with the log tee'd to a file, hit the keys when something
//! looks wrong, then `findstr ANNOTATE the.log` to find the window and read the debug lines
//! between the two ticks.
//!
//! Deliberately on the frame clock (`Update`): the key press lands on the frame it was pressed,
//! not on the next tick, and the reaction time of a human is far larger than either anyway.

use bevy::input::ButtonInput;
use bevy::prelude::*;
use cranium_core::clock::CraniumClock;

use crate::{round_ticks, RoundEpoch, RunSeed, Seed};

/// Adds the bookmark observers.
pub fn register(app: &mut App) -> &mut App {
    app.add_systems(Update, annotate)
}

/// Turns a key press into a bookmark in the log.
///
/// `info!` rather than `warn!`: this is not a problem the engine found, it is a note from the
/// person driving, and it should show up in a default run (and in `arena=info`), not only in a
/// debug one. The `ANNOTATE` prefix is what makes the lines greppable.
fn annotate(
    keys: Res<ButtonInput<KeyCode>>,
    clock: Res<CraniumClock>,
    epoch: Res<RoundEpoch>,
    run: Res<RunSeed>,
    seed: Res<Seed>,
    mut last: Local<u64>,
) {
    let tick = round_ticks(clock.tick(), epoch.0, &mut last);

    // A key held down repeats `just_pressed` only once per press, which is the behaviour wanted:
    // one press, one bookmark.
    if keys.just_pressed(KeyCode::PageUp) {
        info!(
            "ANNOTATE begin t{} round {} seed {} run {} (arena {} {}) | issue starts about here",
            tick, run.round, seed.0, run.base, run.base, run.round
        );
    }

    if keys.just_pressed(KeyCode::PageDown) {
        info!(
            "ANNOTATE end t{} round {} seed {} run {} (arena {} {}) | no longer relevant",
            tick, run.round, seed.0, run.base, run.base, run.round
        );
    }
}
