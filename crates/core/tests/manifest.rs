/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! What a content pin is made of, and what must not be able to move it.

use cranium_core::actions::ActionTemplate;
use cranium_core::actionset::ActionSet;
use cranium_core::considerations::ConsiderationData;
use cranium_core::manifest::{
    content_hash, manifest_entry_for, pack_of, ActionSetManifest, ActionSetManifestEntry,
};

fn action(id: &str, priority: f32, considerations: Vec<ConsiderationData>) -> ActionTemplate {
    ActionTemplate::new(
        String::from("Burn Mill"),
        String::from("test::Targets"),
        considerations,
        priority,
        String::from("BurnHandler"),
        None,
        None,
    )
    .with_id(id)
}

fn set(name: &str, actions: Vec<ActionTemplate>) -> ActionSet {
    ActionSet::new_raw(String::from(name), actions)
}

fn hysteresis(margin: f32, window: i64) -> ConsiderationData {
    ConsiderationData::new("test::Hysteresis", "linear", 0.0, 1.0)
        .with_param("margin", margin)
        .with_param("window", window)
}

/// A set with something of everything the hash covers.
fn fixture() -> ActionSet {
    set(
        "ruin",
        vec![
            action(
                "ruin:burn_mill",
                2.0,
                vec![
                    ConsiderationData::new("test::Distance", "linear", 0.0, 10.0),
                    hysteresis(0.15, 40),
                ],
            ),
            action("ruin:loot_store", 1.5, vec![]),
        ],
    )
}

#[test]
fn the_hash_is_stable_across_builds() {
    // A save pins this value, so changing it is a deliberate act rather than a side effect of a
    // refactor. If this fails, either the canonical form changed (and every existing save now
    // reports different content) or the hash function did - both deserve a decision, not a shrug.
    assert_eq!(content_hash(&fixture()), 14110609472214056465u64);
}

#[test]
fn parameter_order_does_not_change_the_hash() {
    let forward = set(
        "ruin",
        vec![action("ruin:burn_mill", 2.0, vec![hysteresis(0.15, 40)])],
    );

    let backward = set(
        "ruin",
        vec![action(
            "ruin:burn_mill",
            2.0,
            vec![ConsiderationData::new("test::Hysteresis", "linear", 0.0, 1.0)
                .with_param("window", 40i64)
                .with_param("margin", 0.15f32)],
        )],
    );

    // A hash map has no iteration order to speak of; hashing it verbatim would make identical
    // content fingerprint differently between two runs of the same build.
    assert_eq!(content_hash(&forward), content_hash(&backward));
}

#[test]
fn consideration_order_is_content() {
    let distance = ConsiderationData::new("test::Distance", "linear", 0.0, 10.0);
    let hysteria = ConsiderationData::new("test::Hysteresis", "linear", 0.0, 1.0);

    let first = set(
        "ruin",
        vec![action(
            "ruin:burn_mill",
            2.0,
            vec![distance.clone(), hysteria.clone()],
        )],
    );

    let second = set(
        "ruin",
        vec![action("ruin:burn_mill", 2.0, vec![hysteria, distance])],
    );

    // Order is the gauntlet order: it decides cost, and which refusal a candidate reports.
    assert_ne!(content_hash(&first), content_hash(&second));
}

#[test]
fn retuning_priority_changes_the_pin() {
    let before = set("ruin", vec![action("ruin:burn_mill", 2.0, vec![])]);
    let after = set("ruin", vec![action("ruin:burn_mill", 2.5, vec![])]);

    assert_ne!(content_hash(&before), content_hash(&after));
}

#[test]
fn retuning_a_parameter_changes_the_pin() {
    let before = set(
        "ruin",
        vec![action("ruin:burn_mill", 2.0, vec![hysteresis(0.15, 40)])],
    );

    let after = set(
        "ruin",
        vec![action("ruin:burn_mill", 2.0, vec![hysteresis(0.15, 12)])],
    );

    assert_ne!(content_hash(&before), content_hash(&after));
}

#[test]
fn a_renamed_action_is_different_content() {
    let named = |id: &str| set("ruin", vec![action(id, 2.0, vec![])]);

    assert_ne!(content_hash(&named("ruin:burn_mill")), content_hash(&named("ruin:torch_mill")));
}

#[test]
fn negative_zero_and_zero_are_the_same_number() {
    let zero = set(
        "ruin",
        vec![action(
            "ruin:burn_mill",
            1.0,
            vec![ConsiderationData::new("test::Distance", "linear", 0.0, 10.0)],
        )],
    );

    let negative = set(
        "ruin",
        vec![action(
            "ruin:burn_mill",
            1.0,
            vec![ConsiderationData::new("test::Distance", "linear", -0.0, 10.0)],
        )],
    );

    // No Consideration can tell these apart, so neither should the pin.
    assert_eq!(content_hash(&zero), content_hash(&negative));
}

#[test]
fn parameter_variants_do_not_collide() {
    let with = |value: cranium_core::considerations::ParamValue| {
        set(
            "ruin",
            vec![action(
                "ruin:burn_mill",
                2.0,
                vec![ConsiderationData::new("test::A", "linear", 0.0, 1.0).with_param("v", value)],
            )],
        )
    };

    let int = content_hash(&with(3i64.into()));
    let float = content_hash(&with(3.0f32.into()));
    let text = content_hash(&with(String::from("3").into()));
    let flag = content_hash(&with(true.into()));

    assert_ne!(int, float);
    assert_ne!(int, text);
    assert_ne!(int, flag);
}

#[test]
fn pack_of_reads_the_ids() {
    assert_eq!(pack_of(&set("ruin", vec![action("ruin:burn", 1.0, vec![])])).as_deref(), Some("ruin"));

    // An unscoped id declares no pack.
    assert_eq!(pack_of(&set("ruin", vec![action("burn", 1.0, vec![])])), None);

    // Two packs in one set is an authoring mistake: report nothing rather than pick one.
    let mixed = set(
        "ruin",
        vec![action("ruin:burn", 1.0, vec![]), action("abbey:loot", 1.0, vec![])],
    );

    assert_eq!(pack_of(&mixed), None);
}

fn entry(name: &str, pack: Option<&str>, hash: u64) -> ActionSetManifestEntry {
    ActionSetManifestEntry {
        action_set: String::from(name),
        pack: pack.map(String::from),
        version: 1,
        content_hash: hash,
        action_count: 1,
    }
}

#[test]
fn the_manifest_keeps_entries_sorted_and_replaces_by_name() {
    let mut manifest = ActionSetManifest::default();

    manifest.set(entry("zulu", Some("zulu"), 10));
    manifest.set(entry("alpha", Some("alpha"), 20));

    let names: Vec<&str> = manifest.entries().iter().map(|item| item.action_set.as_str()).collect();
    assert_eq!(names, vec!["alpha", "zulu"]);

    manifest.set(entry("alpha", Some("alpha"), 30));

    assert_eq!(manifest.len(), 2);
    assert_eq!(manifest.get("alpha").expect("alpha").content_hash, 30);

    assert!(manifest.remove("alpha"));
    assert!(!manifest.remove("alpha"));
    assert_eq!(manifest.len(), 1);
}

#[test]
fn a_pack_hash_folds_its_sets_whatever_order_they_arrived_in() {
    let mut forward = ActionSetManifest::default();
    forward.set(entry("ruin_a", Some("ruin"), 1));
    forward.set(entry("ruin_b", Some("ruin"), 2));
    forward.set(entry("abbey", Some("abbey"), 3));

    let mut backward = ActionSetManifest::default();
    backward.set(entry("abbey", Some("abbey"), 3));
    backward.set(entry("ruin_b", Some("ruin"), 2));
    backward.set(entry("ruin_a", Some("ruin"), 1));

    assert_eq!(forward.pack_hash("ruin"), backward.pack_hash("ruin"));
    assert_eq!(forward.fingerprint(), backward.fingerprint());

    // A pack that changed one of its sets is a different pack.
    let mut retuned = ActionSetManifest::default();
    retuned.set(entry("ruin_a", Some("ruin"), 1));
    retuned.set(entry("ruin_b", Some("ruin"), 99));

    assert_ne!(forward.pack_hash("ruin"), retuned.pack_hash("ruin"));

    // A pack nobody committed has no hash to report.
    assert_eq!(forward.pack_hash("nothing"), None);
}

#[test]
fn an_entry_describes_the_set_it_pins() {
    let fixture = fixture();
    let entry = manifest_entry_for(&fixture);

    assert_eq!(entry.action_set, "ruin");
    assert_eq!(entry.pack.as_deref(), Some("ruin"));
    assert_eq!(entry.version, cranium_core::actionset::DEFAULT_ACTION_SET_VERSION);
    assert_eq!(entry.action_count, 2);
    assert_eq!(entry.content_hash, content_hash(&fixture));
}
