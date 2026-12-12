/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! The ECS half of memories: the clock, the sweep pass and persistence.

use std::time::Duration;

use bevy::prelude::*;
use bevy::reflect::{Reflect, TypePath, TypeRegistry};
use bevy::time::{Fixed, Time};

use cranium_core::clock::{CraniumClock, CraniumClockPlugin};
use cranium_core::memories::{
    Belief, Memory, MemoryComponent, MemoryDeadline, MemoryPlugin, MemorySlot, MemorySlotMarker,
    MemorySource, MemorySweepInterval, MemoryTick, MemoryTtl, RegisterMemorySlot, Timed,
    get_memory,
};
use cranium_core::reflectmap::{ReflectMapTypeMarker, persistence::ReflectMapSave};
use cranium_core::reflectmap::registry::ReflectMapMarkerRegistry;

#[derive(Debug, Clone, PartialEq, Reflect)]
struct Sighting {
    x: i32,
}

fn sighting(x: i32) -> Sighting {
    Sighting { x }
}

#[derive(TypePath)]
struct EnemiesSlot;

impl ReflectMapTypeMarker for EnemiesSlot {
    type Value = MemorySlot<Sighting>;
    const NAME: &'static str = "EnemiesSlot";
}

impl MemorySlotMarker for EnemiesSlot {
    type Base = Sighting;
}

/// One fixed step per second, so a test can say "advance three ticks" and mean it.
fn test_app(interval: u64) -> App {
    let mut app = App::new();

    app.add_plugins(MinimalPlugins)
        .insert_resource(Time::<Fixed>::from_hz(1.0))
        .insert_resource(MemorySweepInterval(interval))
        // Installing the clock is the job of whoever owns the app: `CraniumPlugin` does it,
        // so a test app that wants time moving has to do the same.
        .add_plugins(CraniumClockPlugin)
        .add_plugins(MemoryPlugin)
        .register_memory_slot::<EnemiesSlot>();

    app
}

/// Runs the `FixedUpdate` schedule directly, once per tick.
///
/// Driving the schedule beats nudging the fixed-step accumulator: it is deterministic, and it
/// exercises the label the systems were actually registered under.
fn advance(app: &mut App, ticks: u64) {
    for _ in 0..ticks {
        app.world_mut()
            .resource_mut::<Time<Fixed>>()
            .advance_by(Duration::from_secs(1));
        app.world_mut().run_schedule(FixedUpdate);
    }
}

#[test]
fn the_plugin_installs_a_clock_a_interval_and_a_registry() {
    let app = test_app(30);

    assert!(app.world().get_resource::<CraniumClock>().is_some());
    assert!(app.world().get_resource::<MemorySweepInterval>().is_some());
    assert!(app
        .world()
        .get_resource::<cranium_core::memories::MemorySlotRegistry>()
        .is_some());
}

#[test]
fn the_clock_advances_once_per_fixed_tick() {
    let mut app = test_app(30);

    advance(&mut app, 3);

    assert_eq!(app.world().resource::<CraniumClock>().tick(), 3);
}

#[test]
fn a_live_slot_survives_the_sweep_pass() {
    let mut app = test_app(1);
    let memory = Memory::new();
    memory.write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(100), MemoryTick(0));
    app.world_mut().spawn(MemoryComponent(memory.clone()));

    advance(&mut app, 3);

    assert_eq!(memory.len(), 1);
    assert_eq!(
        memory.read::<EnemiesSlot>("enemies".into(), MemoryTick(3)),
        Some(sighting(1))
    );
}

#[test]
fn an_expired_slot_is_reclaimed_by_the_sweep_pass() {
    let mut app = test_app(1);
    let memory = Memory::new();
    memory.write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(1), MemoryTick(0));
    app.world_mut().spawn(MemoryComponent(memory.clone()));

    advance(&mut app, 3);

    assert_eq!(memory.len(), 0, "the slot was dead at tick 1 and swept on the way past");
}

#[test]
fn a_zero_interval_leaves_sweeping_to_the_host() {
    let mut app = test_app(0);
    let memory = Memory::new();
    memory.write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(1), MemoryTick(0));
    app.world_mut().spawn(MemoryComponent(memory.clone()));

    advance(&mut app, 5);

    assert_eq!(memory.len(), 1, "sweeping disabled means the storage is untouched");
    assert_eq!(
        memory.read::<EnemiesSlot>("enemies".into(), MemoryTick(5)),
        None,
        "but the belief still reads as absent"
    );
}

#[test]
fn a_component_on_no_entity_is_never_swept() {
    let mut app = test_app(1);
    let memory = Memory::new();
    memory.write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(1), MemoryTick(0));

    advance(&mut app, 5);

    assert_eq!(memory.len(), 1, "the pass walks entities, not every memory in existence");
}

#[cfg(feature = "reflectmap_persistence")]
mod persistence {
    use super::*;

    fn registries() -> (ReflectMapMarkerRegistry, TypeRegistry) {
        let mut markers = ReflectMapMarkerRegistry::default();
        markers.register::<EnemiesSlot>();

        let mut types = TypeRegistry::default();
        types.register::<MemorySlot<Sighting>>();
        types.register::<Sighting>();

        (markers, types)
    }

    #[test]
    fn a_memory_round_trips_and_keeps_its_deadlines() {
        let (markers, types) = registries();

        let memory = Memory::new();
        memory.write_slot::<EnemiesSlot>(
            "enemies".into(),
            MemorySlot::Many(vec![
                Belief::Plain(Timed { value: sighting(1), deadline: MemoryDeadline(10) }),
                Belief::Plain(Timed { value: sighting(2), deadline: MemoryDeadline(30) }),
            ]),
        );

        let save = memory
            .save::<serde_json::Value>(&markers, &types)
            .expect("capture a memory");
        assert_eq!(save.entries.len(), 1);

        let restored = Memory::new();
        restored.load::<serde_json::Value>(&save, &markers, &types, None);

        assert_eq!(
            restored.read_all_values::<EnemiesSlot>("enemies".into(), MemoryTick(20)),
            vec![sighting(2)],
            "the entry with the later deadline is the one that survived the round trip"
        );
        assert!(restored
            .read_all_values::<EnemiesSlot>("enemies".into(), MemoryTick(30))
            .is_empty());
    }

    #[test]
    fn provenance_survives_the_round_trip() {
        let (markers, types) = registries();

        let memory = Memory::new();
        memory.write_sourced::<EnemiesSlot>(
            "enemies".into(),
            sighting(4),
            MemorySource::Fabricated,
            cranium_core::memories::Credence::clamped(0.5),
            MemoryTtl(50),
            MemoryTick(0),
        );

        let save: ReflectMapSave<serde_json::Value> = memory
            .save::<serde_json::Value>(&markers, &types)
            .expect("capture a memory");

        let restored = Memory::new();
        restored.load::<serde_json::Value>(&save, &markers, &types, None);

        let belief = restored
            .read_belief::<EnemiesSlot>("enemies".into(), MemoryTick(1))
            .expect("a belief");

        assert_eq!(
            belief.attribution(),
            Some((MemorySource::Fabricated, cranium_core::memories::Credence(0.5)))
        );
    }

    #[test]
    fn restoring_replaces_what_was_there() {
        let (markers, types) = registries();

        let source = Memory::new();
        source.write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(100), MemoryTick(0));
        let save = source
            .save::<serde_json::Value>(&markers, &types)
            .expect("capture a memory");

        let target = Memory::new();
        target.write::<EnemiesSlot>("stale".into(), sighting(9), MemoryTtl(100), MemoryTick(0));

        target.load::<serde_json::Value>(&save, &markers, &types, None);

        assert_eq!(target.len(), 1);
        assert_eq!(
            target.read::<EnemiesSlot>("stale".into(), MemoryTick(1)),
            None,
            "the restored snapshot replaced the old contents rather than merging"
        );
        assert_eq!(
            target.read::<EnemiesSlot>("enemies".into(), MemoryTick(1)),
            Some(sighting(1))
        );
    }
}


#[test]
fn a_huge_ttl_saturates_rather_than_overflowing() {
    let deadline = MemoryTick(u64::MAX - 1).deadline_after(MemoryTtl(10));

    assert_eq!(deadline, MemoryDeadline(u64::MAX));
}

/// Documents the one place a wrap is visible: a belief written just before it looks alive
/// again just after. That is the clock having been set back, which is what a wrap is.
#[test]
fn a_belief_from_before_the_wrap_reads_as_unexpired_after_it() {
    let just_before = MemoryTick(u64::MAX - 1);
    let after = MemoryTick(0);

    assert!(!just_before.deadline_after(MemoryTtl(1)).has_passed(just_before));
    assert!(!just_before.deadline_after(MemoryTtl(1)).has_passed(after));
}

#[test]
fn an_ai_that_was_never_told_anything_believes_nothing() {
    assert_eq!(get_memory::<EnemiesSlot>(None, "enemies", MemoryTick(0)), None);
}

#[test]
fn get_memory_collapses_absent_and_expired_into_the_same_answer() {
    let memory = MemoryComponent(Memory::new());

    assert_eq!(
        get_memory::<EnemiesSlot>(Some(&memory), "enemies", MemoryTick(0)),
        None,
        "nothing was ever stored"
    );

    memory
        .0
        .write::<EnemiesSlot>("enemies".into(), sighting(1), MemoryTtl(5), MemoryTick(0));

    assert_eq!(
        get_memory::<EnemiesSlot>(Some(&memory), "enemies", MemoryTick(4)),
        Some(sighting(1))
    );
    assert_eq!(
        get_memory::<EnemiesSlot>(Some(&memory), "enemies", MemoryTick(5)),
        None,
        "the deadline has passed"
    );
}
