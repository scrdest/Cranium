/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! Cranium time: the tick counter the whole library measures in.
//!
//! An AI needs a sense of time nearly by definition - how long a belief is worth believing, how
//! recently an Action failed, how long until a plan is stale - so the clock is core rather than
//! something each subsystem brings along.
//!
//! # Ticks, not seconds
//!
//! Ticks are the unit everything is stored in, because a decision has to be reproducible from the
//! same inputs and because an integer deadline survives a save and reload exactly. Seconds are a
//! translation for hosts, not the internal unit.

use bevy::prelude::*;

/// What one tick is worth when the host does not say.
///
/// A host whose fixed timestep is 60 Hz wants `1.0 / 60.0`; one whose tick is a nominal second
/// wants the default.
pub const DEFAULT_SECONDS_PER_TICK: f64 = 1.0;

/// Cranium time.
///
/// One tick is one [`FixedUpdate`] step. The clock can be driven by [`CraniumClockPlugin`], or
/// directly by a host that keeps its own schedule.
///
/// # Cranium time and host time
///
/// [`CraniumClock::snap_to_tick`] and [`CraniumClock::snap_to_seconds`] move Cranium time to a
/// reading from the host; [`CraniumClock::tick`] and [`CraniumClock::seconds`] read it back.
/// Snapping is absolute on purpose: deadlines are stored as ticks, so a host that restores the
/// clock from a save at the same moment gets deadlines that mean exactly what they meant when
/// they were written.
///
/// # `seconds_per_tick`
///
/// It says what one tick is *worth*, and it can be changed at any time:
/// [`CraniumClock::seconds`] is derived from the ratio rather than accumulated, so a new ratio
/// takes effect immediately and moves no stored deadline. Deadlines are ticks, and a tick
/// stays a tick.
///
/// That leaves a host two separate ways to keep Cranium time aligned with its own clock:
///
/// - how often ticks elapse, which is a matter of driving the fixed schedule: the
///   `Time<Virtual>` relative speed, or stepping it more often. This is what game speed looks
///   like from in here.
/// - the ratio itself, or a [`CraniumClock::snap_to_tick`] when the two timelines have drifted
///   apart and a one-off correction is wanted.
///
/// A host whose own clock runs at a different rate need not snap every frame: setting the ratio
/// once brings the two into step, and snapping stays for the moments they must agree exactly -
/// a load, a time skip, a debug command.
///
/// # Wrapping
///
/// The counter is a `u64` and it wraps: [`CraniumClock::advance`] goes from `u64::MAX` back to
/// zero rather than panicking, and nothing in the library multiplies or divides a tick, so no
/// tick arithmetic can overflow or trap. At sixty ticks a second the wrap arrives after roughly
/// ten billion years, which is why nothing compensates for it.
///
/// If the clock is ever driven or snapped that far, the consequence is defined rather than
/// undefined: a deadline written near the end of the cycle reads as still in the future after
/// the wrap, so those beliefs look alive again. That is indistinguishable from time having been
/// set back, which is what a wrap is.
#[derive(Resource, Debug)]
pub struct CraniumClock {
    tick: u64,
    seconds_per_tick: f64,
}

impl Default for CraniumClock {
    fn default() -> Self {
        Self {
            tick: 0,
            seconds_per_tick: DEFAULT_SECONDS_PER_TICK,
        }
    }
}

impl CraniumClock {
    /// The current tick.
    #[inline]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// How much game time one tick represents.
    #[inline]
    pub fn seconds_per_tick(&self) -> f64 {
        self.seconds_per_tick
    }

    /// Game time elapsed so far, in seconds.
    #[inline]
    pub fn seconds(&self) -> f64 {
        self.tick as f64 * self.seconds_per_tick
    }

    /// Declares what one tick is worth.
    ///
    /// Safe to call at any time: [`CraniumClock::seconds`] is derived from the ratio rather than
    /// accumulated, so changing it re-reads every elapsed tick under the new ratio and moves no
    /// stored deadline. A non-positive value is ignored rather than accepted, because it would
    /// make the whole clock meaningless rather than merely wrong.
    pub fn set_seconds_per_tick(&mut self, seconds: f64) {
        if seconds > 0.0 && seconds.is_finite() {
            self.seconds_per_tick = seconds;
        }
    }

    /// Moves Cranium time to a tick the host has decided on.
    ///
    /// Deadlines are absolute, so anything due before the new tick has passed. Use this when
    /// restoring a save: the saved tick went with the saved deadlines.
    pub fn snap_to_tick(&mut self, tick: u64) {
        self.tick = tick;
    }

    /// Moves Cranium time to a reading from the host's clock, in seconds.
    pub fn snap_to_seconds(&mut self, seconds: f64) {
        self.tick = self.tick_at_seconds(seconds);
    }

    /// The tick a host clock reading falls on.
    pub fn tick_at_seconds(&self, seconds: f64) -> u64 {
        if !(self.seconds_per_tick > 0.0) {
            return 0;
        }

        (seconds.max(0.0) / self.seconds_per_tick).round() as u64
    }

    /// Advances by one tick, wrapping from `u64::MAX` to zero rather than panicking.
    ///
    /// [`CraniumClockPlugin`] does this once per fixed step; a host with its own schedule calls
    /// it instead.
    #[inline]
    pub fn advance(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }
}

/// Advances [`CraniumClock`] by one tick.
pub fn advance_cranium_clock(mut clock: ResMut<CraniumClock>) {
    clock.advance();
}

/// Installs [`CraniumClock`] and the system that advances it.
///
/// This is the one place the clock is installed: `CraniumPlugin` adds it, so subsystems such
/// as hysteresis and memories can simply assume the clock exists and read it. A host building
/// its own app adds it too, or drives [`CraniumClock`] itself and leaves it out.
///
/// Adding it more than once is a no-op rather than an error. That is what keeps the clock
/// honest: two advance systems on one resource would double its rate, and this plugin exists
/// to make that impossible.
pub struct CraniumClockPlugin;

/// Records that the clock is already installed, so a second install is a no-op.
///
/// Bevy tolerates a duplicate non-unique plugin but builds it again rather than skipping it,
/// so the check has to be explicit.
#[derive(Resource)]
struct ClockInstalled;

impl Plugin for CraniumClockPlugin {
    fn build(&self, app: &mut App) {
        if app.world().contains_resource::<ClockInstalled>() {
            return;
        }

        app.insert_resource(ClockInstalled)
            .init_resource::<CraniumClock>()
            .add_systems(
                FixedUpdate,
                advance_cranium_clock.in_set(crate::schedule::CraniumSet::Preflights),
            );
    }

    /// Duplicates are ignored rather than refused.
    ///
    // Bevy would otherwise panic before `build` ever runs, which is the opposite of what a
    // shared infrastructure plugin wants.
    fn is_unique(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_clock_starts_at_zero() {
        let clock = CraniumClock::default();

        assert_eq!(clock.tick(), 0);
        assert_eq!(clock.seconds(), 0.0);
        assert_eq!(clock.seconds_per_tick(), DEFAULT_SECONDS_PER_TICK);
    }

    #[test]
    fn seconds_follow_from_ticks() {
        let mut clock = CraniumClock::default();
        clock.set_seconds_per_tick(0.5);
        clock.snap_to_tick(10);

        assert_eq!(clock.seconds(), 5.0);
    }

    #[test]
    fn snapping_to_a_tick_takes_the_seconds_with_it() {
        let mut clock = CraniumClock::default();
        clock.snap_to_tick(42);

        assert_eq!(clock.tick(), 42);
        assert_eq!(clock.seconds(), 42.0);
    }

    #[test]
    fn snapping_to_seconds_uses_the_ratio() {
        let mut clock = CraniumClock::default();
        clock.set_seconds_per_tick(0.25);

        clock.snap_to_seconds(6.0);

        assert_eq!(clock.tick(), 24);
    }

    /// A zero or negative ratio would make every conversion meaningless, so it is refused rather
    /// than stored.
    #[test]
    fn a_nonsense_ratio_is_ignored() {
        let mut clock = CraniumClock::default();

        clock.set_seconds_per_tick(0.0);
        assert_eq!(clock.seconds_per_tick(), DEFAULT_SECONDS_PER_TICK);

        clock.set_seconds_per_tick(-2.0);
        assert_eq!(clock.seconds_per_tick(), DEFAULT_SECONDS_PER_TICK);

        clock.set_seconds_per_tick(f64::NAN);
        assert_eq!(clock.seconds_per_tick(), DEFAULT_SECONDS_PER_TICK);
    }

    #[test]
    fn a_negative_host_reading_snaps_to_zero_rather_than_wrapping() {
        let mut clock = CraniumClock::default();
        clock.snap_to_seconds(-5.0);

        assert_eq!(clock.tick(), 0);
    }

    #[test]
    fn advance_moves_exactly_one_tick() {
        let mut clock = CraniumClock::default();

        clock.advance();
        clock.advance();

        assert_eq!(clock.tick(), 2);
    }

    /// A long-running process must not fall over when the counter runs out of numbers.
    #[test]
    fn the_clock_wraps_rather_than_panicking() {
        let mut clock = CraniumClock::default();
        clock.snap_to_tick(u64::MAX);

        clock.advance();

        assert_eq!(clock.tick(), 0);
    }

    /// The bug this plugin exists to prevent: two plugins each adding an advance system would
    /// advance the shared clock twice per fixed step.
    #[test]
    fn adding_the_plugin_twice_does_not_double_the_rate() {
        let mut app = App::new();
        app.add_plugins(CraniumClockPlugin);
        app.add_plugins(CraniumClockPlugin);

        for _ in 0..3 {
            app.world_mut().run_schedule(FixedUpdate);
        }

        assert_eq!(app.world().resource::<CraniumClock>().tick(), 3);
    }

    /// The clock is installed once, by the app; both subsystems simply read it.
    #[test]
    fn memory_and_hysteresis_share_one_clock() {
        let mut app = App::new();
        app.add_plugins(CraniumClockPlugin);
        app.add_plugins(crate::memories::MemoryPlugin);
        app.add_plugins(crate::hysteresis::HysteresisPlugin);

        for _ in 0..3 {
            app.world_mut().run_schedule(FixedUpdate);
        }

        assert_eq!(app.world().resource::<CraniumClock>().tick(), 3);
    }

    /// A subsystem does not drive time: without `CraniumClockPlugin` nothing advances, which
    /// is what lets a host run the clock itself instead.
    #[test]
    fn installing_memories_alone_does_not_advance_the_clock() {
        let mut app = App::new();
        app.add_plugins(crate::memories::MemoryPlugin);

        for _ in 0..3 {
            app.world_mut().run_schedule(FixedUpdate);
        }

        assert_eq!(app.world().resource::<CraniumClock>().tick(), 0);
    }

    /// Changing the ratio re-reads elapsed time; it does not move the tick, so no stored
    /// deadline moves with it.
    #[test]
    fn changing_the_ratio_does_not_move_the_tick() {
        let mut clock = CraniumClock::default();
        clock.snap_to_tick(10);

        clock.set_seconds_per_tick(0.5);

        assert_eq!(clock.tick(), 10);
        assert_eq!(clock.seconds(), 5.0);
    }
}
