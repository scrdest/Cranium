/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! A live decision, end to end: does a focused AI actually record what happened?

use cranium_core::bevy::prelude::*;

use cranium_core::actions::ActionTemplate;
use cranium_core::actionset::ActionSet;
use cranium_core::ai::AIController;
use cranium_core::considerations::{
    AcceptsConsiderationRegistrations, ConsiderationData, ConsiderationInputs, ConsiderationOutputs,
};
use cranium_core::context::Context;
use cranium_core::context_fetchers::{
    AcceptsContextFetcherRegistrations, ContextFetcherInputs, ContextFetcherOutputs,
};
use cranium_core::curves::{AcceptsCurveRegistrations, LinearCurve};
use cranium_core::decision_loop::{decision_engine, DecisionEngineConfig};
use cranium_core::events::{
    drain_decision_requests_into_buffer, maintain_decision_requests_buffer, select_decision_batch,
    AiDecisionRequestedMessage, AiDecisionRequestsBuffer,
};
use cranium_core::reflectmap::ReflectMap;
use cranium_core::smart_object::{ActionSetStore, SmartObjects};
use cranium_core::traces::{DecisionTraces, TraceFocus};
use cranium_core::types::{ActionContextRef, ActionSetRef, ActionSetsRef};

fn contexts(_inputs: ContextFetcherInputs) -> ContextFetcherOutputs {
    vec![ActionContextRef::new(Context {
        map: ReflectMap::default(),
    })]
}

fn score(_inputs: ConsiderationInputs) -> ConsiderationOutputs {
    Some(1.0)
}

fn action_set() -> ActionSet {
    ActionSet::new_raw(
        "ruin",
        vec![ActionTemplate::new(
            "Burn Mill",
            "test::contexts",
            vec![ConsiderationData::new("test::score", "test::linear", 0.0, 1.0)],
            1.0,
            "BurnHandler",
            None,
            None,
        )
        .with_id("ruin:burn_mill")],
    )
}

fn smart_objects() -> SmartObjects {
    SmartObjects {
        actionset_refs: ActionSetsRef::new(vec![ActionSetRef::new(String::from("ruin"))]),
    }
}

/// An app that runs the decision engine over whatever it is asked about.
fn harness() -> App {
    let mut app = App::new();

    app
        .register_context_fetcher(contexts, "test::contexts")
        .register_consideration(score, "test::score")
        .register_utility_curve(LinearCurve, "test::linear");

    app
        .init_resource::<ActionSetStore>()
        .init_resource::<AiDecisionRequestsBuffer>()
        .init_resource::<DecisionEngineConfig>()
        .init_resource::<DecisionTraces>()
        .init_resource::<cranium_core::events::LastAiDecisionRequested>()
        .add_message::<AiDecisionRequestedMessage>()
        .add_message::<cranium_core::events::AiActionPickedMessage>()
        .add_message::<cranium_core::events::AiActionDispatchToUserCode>();

    app
        .world_mut()
        .resource_mut::<ActionSetStore>()
        .map_by_name
        .insert(String::from("ruin"), action_set());

    cranium_core::context_fetchers::reinit_cf_queries(app.world_mut());
    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    app.add_systems(
        Update,
        (
            drain_decision_requests_into_buffer,
            select_decision_batch,
            decision_engine,
            maintain_decision_requests_buffer,
        )
            .chain(),
    );

    app
}

fn spawn_ai(app: &mut App) -> Entity {
    app.world_mut()
        .spawn((AIController {}, smart_objects()))
        .id()
}

fn request(app: &mut App, ai: Entity) {
    app.world_mut()
        .write_message(AiDecisionRequestedMessage::new(ai, None, Some(smart_objects()), None));
}

#[test]
fn a_focused_decision_records_a_trace_and_an_unfocused_one_does_not() {
    let mut app = harness();

    let focused = spawn_ai(&mut app);
    let other = spawn_ai(&mut app);

    app.world()
        .resource::<DecisionTraces>()
        .set_focus(TraceFocus::focused_on(focused, 1));

    request(&mut app, focused);
    request(&mut app, other);

    app.update();

    let traces = app.world().resource::<DecisionTraces>();

    let trace = traces.get(focused).expect("the focused AI is traced");
    assert!(trace.winner.is_some(), "a decision was recorded");

    assert!(traces.get(other).is_none(), "nothing else is recorded");
}
