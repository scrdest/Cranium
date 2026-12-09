/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! What a focused trace keeps, and what it refuses to lose to noise.

use bevy::prelude::*;
use cranium_core::identifiers::ConsiderationIdentifier;
use cranium_core::context::Context;
use cranium_core::identifiers::ActionId;
use cranium_core::reflectmap::{ReflectMap, I32Marker};
use cranium_core::traces::{
    subject_of, TraceEntry, TraceFocus, TraceGranularity, TraceOutcome, TraceSink, TraceSubject,
};
use cranium_core::types::ActionContextRef;

fn action(name: &str) -> ActionId {
    ActionId::from_string(String::from(name))
}

fn context(value: i32) -> ActionContextRef {
    let mut map = ReflectMap::default();
    map.insert::<I32Marker>("targ".into(), value);

    ActionContextRef::new(Context { map: map })
}

fn scored(name: &str, score: f32) -> TraceEntry {
    TraceEntry {
        subject: subject_of(&action(name), &context(1), TraceGranularity::Context),
        outcome: TraceOutcome::Displaced { score: score, by: score + 1.0 },
    }
}

fn ceiling_skip(name: &str) -> TraceEntry {
    TraceEntry {
        subject: subject_of(&action(name), &context(1), TraceGranularity::Context),
        outcome: TraceOutcome::BelowCeiling { priority: 1.0, ceiling: 3.0 },
    }
}

fn cut(name: &str, progress: f32) -> TraceEntry {
    TraceEntry {
        subject: subject_of(&action(name), &context(1), TraceGranularity::Context),
        outcome: TraceOutcome::Cut {
            consideration: ConsiderationIdentifier::from(String::from("IsLoaded")),
            progress: progress,
        },
    }
}

fn weight(outcome: &TraceOutcome) -> f32 {
    match outcome {
        TraceOutcome::Ranked { score, .. } => *score,
        TraceOutcome::Displaced { score, .. } => *score,
        TraceOutcome::Cut { progress, .. } => *progress,
        TraceOutcome::BelowCeiling { .. } => 0.0,
    }
}

fn tier(outcome: &TraceOutcome) -> u8 {
    match outcome {
        TraceOutcome::Ranked { .. } => 0,
        TraceOutcome::Displaced { .. } => 0,
        TraceOutcome::Cut { .. } => 1,
        TraceOutcome::BelowCeiling { .. } => 2,
    }
}

fn weights(sink: &TraceSink) -> Vec<f32> {
    sink.slots().iter().map(|entry| weight(&entry.outcome)).collect()
}

fn entity() -> Entity {
    let mut world = World::new();

    world.spawn_empty().id()
}

/// Two distinct entities, from one World - separate Worlds reuse the same index.
fn two_entities() -> (Entity, Entity) {
    let mut world = World::new();

    (world.spawn_empty().id(), world.spawn_empty().id())
}

#[test]
fn the_drawer_keeps_the_highest_scoring_runner_ups() {
    let mut sink = TraceSink::new(2);

    sink.consider(scored("a", 3.0));
    sink.consider(scored("b", 5.0));
    sink.consider(scored("c", 4.0));

    assert_eq!(sink.len(), 2);
    assert_eq!(weights(&sink), vec![5.0, 4.0]);
}

#[test]
fn a_flood_of_ceiling_skips_never_evicts_a_scored_entry() {
    let mut sink = TraceSink::new(2);

    sink.consider(scored("a", 5.0));
    sink.consider(scored("b", 4.0));

    // A template with far more candidates than slots, all skipped before being scored.
    for index in 0..40 {
        sink.consider(ceiling_skip(&format!("skip{}", index)));
    }

    assert_eq!(weights(&sink), vec![5.0, 4.0]);
}

#[test]
fn a_cut_outranks_a_ceiling_skip_but_not_a_score() {
    let mut sink = TraceSink::new(2);

    sink.consider(ceiling_skip("skipped"));
    sink.consider(cut("refused", 0.9));
    sink.consider(scored("scored", 1.5));

    let tiers: Vec<u8> = sink.slots().iter().map(|entry| tier(&entry.outcome)).collect();

    assert_eq!(tiers, vec![0, 1]);
}

#[test]
fn focus_is_mandatory_per_ai() {
    let (focused, other) = two_entities();

    let focus = TraceFocus::focused_on(focused, 4);

    assert!(focus.accepts(focused, &action("ruin:burn_mill")));
    assert!(!focus.accepts(other, &action("ruin:burn_mill")));
}

#[test]
fn an_expired_budget_records_nothing() {
    let focused = entity();

    let mut focus = TraceFocus::focused_on(focused, 1);
    assert!(focus.accepts(focused, &action("ruin:burn_mill")));

    focus.spend_one();

    assert!(!focus.is_active());
    assert!(!focus.accepts(focused, &action("ruin:burn_mill")));
}

#[test]
fn template_filters_narrow_what_is_recorded() {
    let focused = entity();

    let mut focus = TraceFocus::focused_on(focused, 4);
    focus.templates = vec![action("ruin:burn_mill")];

    assert!(focus.accepts(focused, &action("ruin:burn_mill")));
    assert!(!focus.accepts(focused, &action("ruin:burn_village")));
}

#[test]
fn template_granularity_counts_every_target_it_saw() {
    let mut sink = TraceSink::new(2);
    let targeted = action("ruin:burn_mill");

    sink.note_scanned(&targeted);
    sink.note_scanned(&targeted);
    sink.note_dropped(&targeted);

    match sink.subject(&targeted, &context(1), TraceGranularity::Template) {
        TraceSubject::Template {
            contexts_scanned,
            contexts_dropped,
            ..
        } => {
            assert_eq!(contexts_scanned, 2);
            assert_eq!(contexts_dropped, 1);
        }

        TraceSubject::Context { .. } => panic!("expected a template subject"),
    }
}

#[test]
fn an_entry_speaks_for_at_least_one_target() {
    let sink = TraceSink::new(2);
    let untouched = action("ruin:burn_mill");

    // No visits noted, but an entry exists because something was evaluated.
    match sink.subject(&untouched, &context(1), TraceGranularity::Template) {
        TraceSubject::Template { contexts_scanned, .. } => assert_eq!(contexts_scanned, 1),
        TraceSubject::Context { .. } => panic!("expected a template subject"),
    }
}

#[test]
fn context_granularity_keeps_the_target_it_scored() {
    let mut sink = TraceSink::new(2);
    let targeted = action("ruin:burn_mill");

    sink.note_scanned(&targeted);

    match sink.subject(&targeted, &context(7), TraceGranularity::Context) {
        TraceSubject::Context { action: named, context: target } => {
            assert_eq!(named, targeted);
            assert!(cranium_core::hysteresis::same_context(&target, &context(7)));
        }

        TraceSubject::Template { .. } => panic!("expected a context subject"),
    }
}
