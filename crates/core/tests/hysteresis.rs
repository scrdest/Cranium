/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! The stock hysteresis considerations: thrash guard and perseveration guard.

use bevy::prelude::*;
use cranium_core::clock::CraniumClock;
use cranium_core::actions::ActionTemplate;
use cranium_core::considerations::{
    AcceptsConsiderationRegistrations, 
    ConsiderationKeyToSystemMap,
    ConsiderationParams,
};
use cranium_core::context::Context;
use cranium_core::hysteresis::{
    commit_to_goal, cooldown, incumbent_affinity, recency_penalty, ActionHistory, HistoryEntry,
    Outcome, REPEATABLE_PARAM, HISTORY_CAPACITY, WINDOW_PARAM,
};
use cranium_core::identifiers::ActionId;
use cranium_core::reflectmap::{ReflectMap, I32Marker};
use cranium_core::types::{ActionContextRef, ActionScore, ActionTemplateRef, CraniumKvMap};

fn context_with(value: i32) -> ActionContextRef {
    let mut map = ReflectMap::default();
    map.insert::<I32Marker>("targ".into(), value);

    ActionContextRef::new(Context { map: map })
}

fn template() -> ActionTemplateRef {
    ActionTemplateRef::new(
        ActionTemplate::new("Burn Mill", "GetAdjacentThings", Vec::new(), 1.0, "BurnHandler", None, None)
            .with_id("ruin:burn_mill"),
    )
}

fn action_id() -> ActionId {
    ActionId::from_string(String::from("ruin:burn_mill"))
}

/// Runs the single registered consideration against one candidate.
fn score(world: &World, ai: Entity, ctx: ActionContextRef, params: ConsiderationParams) -> Option<ActionScore> {
    let system = {
        let map = world.resource::<ConsiderationKeyToSystemMap>();
        map.mapping.iter().next().expect("a registered Consideration").1.clone()
    };

    let mut guard = system.write().expect("Consideration lock");

    guard
        .run_readonly((ai, None, ctx, template(), params), world)
        .expect("the Consideration should run")
}

fn history_test_app() -> (App, Entity) {
    let mut app = App::new();
    app.init_resource::<CraniumClock>();

    let ai = app.world_mut().spawn(ActionHistory::new()).id();

    (app, ai)
}

fn record(app: &mut App, ai: Entity, ctx: ActionContextRef, tick: u64, outcome: Outcome) {
    let mut entity = app.world_mut().entity_mut(ai);
    let mut history = entity.get_mut::<ActionHistory>().expect("history");

    history.record(HistoryEntry {
        action: action_id(),
        context: ctx,
        tick: tick,
        outcome: outcome,
    });
}

#[test]
fn the_ring_keeps_only_the_most_recent_entries() {
    let mut history = ActionHistory::new();

    for tick in 0..(HISTORY_CAPACITY as u64 + 4) {
        history.record(HistoryEntry {
            action: action_id(),
            context: context_with(tick as i32),
            tick: tick,
            outcome: Outcome::Succeeded,
        });
    }

    assert_eq!(history.len(), HISTORY_CAPACITY);
    // The oldest are dropped, so the first remembered tick is past the overflow.
    assert_eq!(history.entries()[0].tick, 4);
}

#[test]
fn contexts_compare_structurally() {
    let left = context_with(1);
    let same = context_with(1);
    let different = context_with(2);

    assert!(cranium_core::hysteresis::same_context(&left, &same));
    assert!(!cranium_core::hysteresis::same_context(&left, &different));
}

#[test]
fn the_incumbent_is_favoured_and_rivals_are_attenuated() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(incumbent_affinity, "test::incumbent");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let ctx = context_with(1);
    record(&mut app, ai, ctx.clone(), 3, Outcome::Running);

    let world = app.world_mut();

    // The Action actually running keeps a full score.
    assert_eq!(score(world, ai, ctx.clone(), Default::default()), Some(1.0));

    // The same Action on a different target is a rival, not the incumbent.
    assert_eq!(
        score(world, ai, context_with(2), Default::default()),
        Some(1.0 - cranium_core::hysteresis::DEFAULT_INCUMBENT_MARGIN)
    );
}

#[test]
fn an_ai_without_history_scores_neutrally() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(incumbent_affinity, "test::incumbent");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let world = app.world_mut();

    // No opinion, not a disqualification.
    assert_eq!(score(world, ai, context_with(1), Default::default()), Some(1.0));
}

#[test]
fn a_recent_failure_is_penalised_and_an_old_one_is_forgiven() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(recency_penalty, "test::recency");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let ctx = context_with(1);
    record(&mut app, ai, ctx.clone(), 3, Outcome::Failed);

    app.world_mut().resource_mut::<CraniumClock>().snap_to_tick(5);
    assert_eq!(score(app.world(), ai, ctx.clone(), Default::default()), Some(0.0));

    // Past the window the failure stops counting.
    app.world_mut().resource_mut::<CraniumClock>().snap_to_tick(10_000);
    assert_eq!(score(app.world(), ai, ctx, Default::default()), Some(1.0));
}

#[test]
fn a_recent_success_suppresses_a_repeat_unless_it_is_repeatable() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(recency_penalty, "test::recency");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let ctx = context_with(1);
    record(&mut app, ai, ctx.clone(), 3, Outcome::Succeeded);

    app.world_mut().resource_mut::<CraniumClock>().snap_to_tick(5);
    assert_eq!(score(app.world(), ai, ctx.clone(), Default::default()), Some(0.0));

    let mut params = CraniumKvMap::<String, cranium_core::considerations::ParamValue>::default();
    params.insert(String::from(REPEATABLE_PARAM), cranium_core::considerations::ParamValue::Bool(true));

    assert_eq!(
        score(app.world(), ai, ctx, ConsiderationParams::new(params)),
        Some(1.0)
    );
}

#[test]
fn a_cooldown_counts_from_the_pick_whatever_it_was_aimed_at() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(cooldown, "test::cooldown");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    // The pick was on one context; the candidate on the table is another. A cooldown is about
    // the Action, so the target makes no difference.
    record(&mut app, ai, context_with(1), 3, Outcome::Running);

    let mut params = CraniumKvMap::<String, cranium_core::considerations::ParamValue>::default();
    params.insert(String::from(WINDOW_PARAM), cranium_core::considerations::ParamValue::Float(100.0));

    app.world_mut().resource_mut::<CraniumClock>().snap_to_tick(5);
    assert_eq!(
        score(app.world(), ai, context_with(2), ConsiderationParams::new(params.clone())),
        Some(0.0)
    );

    // Past the window it is available again, on any target.
    app.world_mut().resource_mut::<CraniumClock>().snap_to_tick(10_000);
    assert_eq!(
        score(app.world(), ai, context_with(2), ConsiderationParams::new(params)),
        Some(1.0)
    );
}

#[test]
fn a_cooldown_with_no_history_scores_neutrally() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(cooldown, "test::cooldown");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    assert_eq!(score(app.world(), ai, context_with(1), Default::default()), Some(1.0));
}

#[test]
fn committing_to_the_goal_scores_only_the_incumbent_context() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(commit_to_goal, "test::commit");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    // Nothing running: every candidate is as good as any other.
    assert_eq!(score(app.world(), ai, context_with(1), Default::default()), Some(1.0));

    record(&mut app, ai, context_with(1), 3, Outcome::Running);

    // The incumbent's own target is the one that scores; any other candidate of the same Action
    // is vetoed, so a gate that flickers with position cannot swap the goal under the walk.
    assert_eq!(score(app.world(), ai, context_with(1), Default::default()), Some(1.0));
    assert_eq!(score(app.world(), ai, context_with(2), Default::default()), Some(0.0));
}

#[test]
fn committing_to_the_goal_does_not_score_another_action() {
    let (mut app, ai) = history_test_app();
    app.register_consideration(commit_to_goal, "test::commit");
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    // An incumbent of a different Action is not this Action's goal to commit to.
    app.world_mut()
        .entity_mut(ai)
        .get_mut::<ActionHistory>()
        .unwrap()
        .record(HistoryEntry {
            action: ActionId::from_string(String::from("ruin:other")),
            context: context_with(1),
            tick: 3,
            outcome: Outcome::Running,
        });

    assert_eq!(score(app.world(), ai, context_with(2), Default::default()), Some(1.0));
}
