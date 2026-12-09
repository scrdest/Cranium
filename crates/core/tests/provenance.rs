/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Every ActionTemplate knows which ActionSet published it.

use cranium_core::actions::ActionTemplate;
use cranium_core::actionset::ActionSet;
use cranium_core::types::CraniumList;

fn template(id: &str) -> ActionTemplate {
    ActionTemplate::new(
        "Burn Mill",
        "GetAdjacentThings",
        CraniumList::new(),
        1.0,
        "BurnHandler",
        None,
        None,
    )
    .with_id(id)
}

#[test]
fn a_template_records_the_action_set_that_published_it() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![template("ruin:burn_mill"), template("ruin:burn_village")],
    );

    for action in set.actions.iter() {
        let origin = action.origin.as_ref().expect("provenance is baked in");

        assert_eq!(origin.action_set, "ruin");
        assert_eq!(origin.pack.as_deref(), Some("ruin"));
    }
}

#[test]
fn an_unscoped_id_records_no_pack() {
    let set = ActionSet::new_raw("locals", vec![template("burn_mill")]);

    let origin = set.actions[0].origin.as_ref().expect("provenance is baked in");

    assert_eq!(origin.action_set, "locals");
    assert_eq!(origin.pack, None);
}
