/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Registry refresh, against a real `World`.
//! 
//! ContextFetchers and Considerations are stored as `Arc<RwLock<dyn System>>` and have to be
//! `initialize()`d before they can be run at all - an uninitialized System panics with "System's
//! state was not found". On top of that, `world_structure_changed` is what tells the app when to do
//! it again, so a refresh that leaves the World looking stale costs every app a redundant pass.
//! 
//! Both are easy to get wrong in ways nothing else notices, which is why they are tested directly
//! rather than through the decision loop.

use cranium_core::bevy::prelude::*;

use cranium_core::considerations::{
    reinit_consideration_queries, AcceptsConsiderationRegistrations, ConsiderationInputs,
    ConsiderationKeyToSystemMap, ConsiderationOutputs,
};
use cranium_core::context::Context;
use cranium_core::context_fetchers::{
    reinit_cf_queries, AcceptsContextFetcherRegistrations, ContextFetcherInputs,
    ContextFetcherKeyToSystemMap, ContextFetcherOutputs,
};
use cranium_core::reflectmap::ReflectMap;
use cranium_core::reinit::{world_structure_changed, CraniumWorldStructureVersion};
use cranium_core::types::{ActionScore, ThreadSafeRef};

/// A component nothing else in Cranium knows about.
/// 
/// Spawning the first entity that carries it creates a new archetype, which is the event these tests
/// are about.
#[derive(Component)]
struct Marker;

fn empty_context() -> ThreadSafeRef<Context> {
    ThreadSafeRef::new(Context {
        map: ReflectMap::default(),
    })
}

/// One candidate Context per entity carrying a `Marker`.
fn marker_contexts(_inputs: ContextFetcherInputs, markers: Query<&Marker>) -> ContextFetcherOutputs {
    markers.iter().map(|_| empty_context()).collect()
}

/// Scores by how many entities carry a `Marker`.
fn marker_score(_inputs: ConsiderationInputs, markers: Query<&Marker>) -> ConsiderationOutputs {
    Some(markers.iter().count() as ActionScore)
}

/// Runs the single registered ContextFetcher and reports how many Contexts it produced.
fn run_context_fetcher(world: &World, ai: Entity) -> usize {
    let system = {
        let map = world.resource::<ContextFetcherKeyToSystemMap>();
        assert_eq!(map.mapping.len(), 1, "expected exactly one registered ContextFetcher");

        map.mapping.iter().next().expect("a registered ContextFetcher").1.clone()
    };

    // Cloned out of the resource first, so the World can be borrowed again below.
    let mut guard = system.write().expect("ContextFetcher lock");

    let params = cranium_core::context_fetchers::ContextFetcherParams::new(
        cranium_core::types::CraniumKvMap::<
            String,
            cranium_core::considerations::ParamValue,
        >::default(),
    );

    guard
        .run_readonly((ai, None, params), world)
        .expect("the ContextFetcher should run against an initialized World")
        .len()
}

/// A stand-in ActionTemplate, since the inputs tuple carries one.
fn test_template() -> cranium_core::types::ActionTemplateRef {
    cranium_core::types::ActionTemplateRef::new(cranium_core::actions::ActionTemplate::new(
        "test_action",
        "test::marker_contexts",
        Vec::new(),
        1.0,
        "test_handler",
        None,
        None,
    ))
}

/// Runs the single registered Consideration and reports the score it produced.
fn run_consideration(world: &World, ai: Entity) -> Option<ActionScore> {
    let system = {
        let map = world.resource::<ConsiderationKeyToSystemMap>();
        assert_eq!(map.mapping.len(), 1, "expected exactly one registered Consideration");

        map.mapping.iter().next().expect("a registered Consideration").1.clone()
    };

    let mut guard = system.write().expect("Consideration lock");

    guard
        .run_readonly((ai, None, empty_context(), test_template(), Default::default()), world)
        .expect("the Consideration should run against an initialized World")
}

#[test]
fn a_context_fetcher_sees_entities_spawned_after_registration() {
    let mut app = App::new();
    app.register_context_fetcher(marker_contexts, "test::marker_contexts");

    // What the Startup pass does: initialize every registered System and stamp the version.
    reinit_cf_queries(app.world_mut());

    let ai = app.world_mut().spawn_empty().id();

    assert_eq!(run_context_fetcher(app.world(), ai), 0);
    assert!(!world_structure_changed(app.world()));

    app.world_mut().spawn(Marker);

    // The new archetype is exactly what makes the registries stale...
    assert!(world_structure_changed(app.world()));

    // ...so the next refresh is what tells the app to re-initialize.
    reinit_cf_queries(app.world_mut());

    assert!(!world_structure_changed(app.world()));
    assert_eq!(run_context_fetcher(app.world(), ai), 1);
}

#[test]
fn a_consideration_scores_entities_spawned_after_registration() {
    let mut app = App::new();
    app.register_consideration(marker_score, "test::marker_score");

    reinit_consideration_queries(app.world_mut());

    let ai = app.world_mut().spawn_empty().id();

    assert_eq!(run_consideration(app.world(), ai), Some(0.));
    assert!(!world_structure_changed(app.world()));

    app.world_mut().spawn(Marker);

    assert!(world_structure_changed(app.world()));

    reinit_consideration_queries(app.world_mut());

    assert!(!world_structure_changed(app.world()));
    assert_eq!(run_consideration(app.world(), ai), Some(1.));
}

#[test]
#[should_panic(expected = "Did you forget to initialize this system")]
fn running_a_system_before_it_is_initialized_panics() {
    // This is the failure the refresh path exists to prevent, and it is worth pinning down: a
    // registry entry that never got initialized does not run and return nothing, it panics on the
    // first decision that reaches it.
    let mut app = App::new();
    app.register_context_fetcher(marker_contexts, "test::marker_contexts");

    let ai = app.world_mut().spawn_empty().id();

    run_context_fetcher(app.world(), ai);
}

#[test]
fn a_refresh_stamps_the_version_even_when_no_plugin_initialized_it() {
    // `CraniumWorldStructureVersion` is normally added by `CraniumPlugin`. The refresh path has to
    // cope without it, because a bare `ContextFetcherPlugin` - or a host driving the registries by
    // hand - is a supported shape.
    let mut app = App::new();
    app.register_context_fetcher(marker_contexts, "test::marker_contexts");

    let world = app.world_mut();

    assert!(world.get_resource::<CraniumWorldStructureVersion>().is_none());

    reinit_cf_queries(world);

    assert!(world.get_resource::<CraniumWorldStructureVersion>().is_some());
    assert!(
        !world_structure_changed(world),
        "a refresh has to leave the registries matching the World it just refreshed against"
    );
}

#[test]
fn the_plugin_refreshes_at_startup_and_again_when_archetypes_appear() {
    use cranium_core::bevy::platform::thread::sleep;
    use cranium_core::context_fetchers::ContextFetcherPlugin;

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, ContextFetcherPlugin));

    app.update();

    assert!(
        !world_structure_changed(app.world()),
        "the Startup pass should have refreshed the registries"
    );

    app.world_mut().spawn(Marker);

    assert!(
        world_structure_changed(app.world()),
        "spawning a new archetype should mark the registries stale"
    );

    // `FixedUpdate` is where staleness is acted on, and the fixed clock only steps once wall-clock
    // time has advanced - a tight `update()` loop would never reach it.
    sleep(core::time::Duration::from_millis(20));
    app.update();

    assert!(
        !world_structure_changed(app.world()),
        "the fixed-step refresh should have caught up"
    );
}
