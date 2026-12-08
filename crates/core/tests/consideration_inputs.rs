/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! A Consideration receives the Action it is scoring, and the parameters that Action set.

use bevy::prelude::*;
use cranium_core::actions::ActionTemplate;
use cranium_core::considerations::{
    ConsiderationInputs, ConsiderationKeyToSystemMap, ConsiderationOutputs, ConsiderationParams,
};
use cranium_core::context::Context;
use cranium_core::reflectmap::ReflectMap;
use cranium_core::types::{ActionScore, ActionTemplateRef};
use cranium_core::considerations::AcceptsConsiderationRegistrations;

/// Scores the `weight` parameter, but only for the Action it was authored for.
/// 
/// Returning `None` for any other Action proves the identity reached the Consideration, and the
/// value proves the parameters did.
fn weight_for_burn_mill(inputs: ConsiderationInputs) -> ConsiderationOutputs {
    let (_ai, _pawn, _ctx, action, params) = inputs.0;

    if action.id.as_str() != "ruin:burn_mill" {
        return None;
    }

    params.get("weight").and_then(|value| value.as_score())
}

fn context() -> cranium_core::types::ActionContextRef {
    cranium_core::types::ActionContextRef::new(Context {
        map: ReflectMap::default(),
    })
}

fn template(id: &str) -> ActionTemplateRef {
    ActionTemplateRef::new(
        ActionTemplate::new("Burn Mill", "GetAdjacentThings", Vec::new(), 1.0, "BurnHandler", None, None)
            .with_id(id),
    )
}

fn score_against(world: &World, action: ActionTemplateRef, params: ConsiderationParams) -> Option<ActionScore> {
    let system = {
        let map = world.resource::<ConsiderationKeyToSystemMap>();
        map.mapping
            .iter()
            .next()
            .expect("a registered Consideration")
            .1
            .clone()
    };

    let mut guard = system.write().expect("Consideration lock");

    guard
        .run_readonly((Entity::PLACEHOLDER, None, context(), action, params), world)
        .expect("the Consideration should run")
}

fn params_with_weight() -> ConsiderationParams {
    let mut map = cranium_core::types::CraniumKvMap::<String, cranium_core::considerations::ParamValue>::default();
    map.insert(
        String::from("weight"),
        cranium_core::considerations::ParamValue::Float(2.5),
    );

    ConsiderationParams::new(map)
}

#[test]
fn a_consideration_sees_its_action_and_its_parameters() {
    let mut app = App::new();
    app.register_consideration(weight_for_burn_mill, "test::weight_for_burn_mill");

    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let world = app.world_mut();

    assert_eq!(
        score_against(world, template("ruin:burn_mill"), params_with_weight()),
        Some(2.5)
    );
}

#[test]
fn a_consideration_can_decline_a_different_action() {
    let mut app = App::new();
    app.register_consideration(weight_for_burn_mill, "test::weight_for_burn_mill");

    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let world = app.world_mut();

    // Same parameters, different Action identity: the Consideration declines.
    assert_eq!(
        score_against(world, template("ruin:burn_village"), params_with_weight()),
        None
    );
}

#[test]
fn a_consideration_without_that_parameter_declines_too() {
    let mut app = App::new();
    app.register_consideration(weight_for_burn_mill, "test::weight_for_burn_mill");

    cranium_core::considerations::reinit_consideration_queries(app.world_mut());

    let world = app.world_mut();

    assert_eq!(
        score_against(world, template("ruin:burn_mill"), Default::default()),
        None
    );
}

#[cfg(feature = "actionset_loader")]
#[test]
fn params_round_trip_with_their_kinds() {
    use cranium_core::considerations::ParamValue;

    // Authored by hand in an ActionSet, so the kinds have to survive a bare literal.
    let json = r#"{"count": 3, "weight": 2.5, "flag": true, "tag": "sin:greed"}"#;

    let parsed: cranium_core::types::CraniumKvMap<String, ParamValue> =
        serde_json::from_str(json).expect("authored params parse");

    // A bare integer stays an integer rather than being widened to a float.
    assert_eq!(parsed["count"], ParamValue::Int(3));
    assert_eq!(parsed["weight"], ParamValue::Float(2.5));
    assert_eq!(parsed["flag"], ParamValue::Bool(true));
    assert_eq!(parsed["tag"], ParamValue::Text(String::from("sin:greed")));

    // And the numeric accessor reads either authored form as a score.
    assert_eq!(parsed["count"].as_score(), Some(3.0));
    assert_eq!(parsed["tag"].as_score(), None);
}
