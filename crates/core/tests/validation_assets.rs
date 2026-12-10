/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! What happens to an ActionSet when it arrives, and when it arrives broken.

#![cfg(feature = "actionset_loader")]

use cranium_core::bevy::asset::AssetEvent;
use cranium_core::bevy::prelude::*;

use cranium_core::actions::ActionTemplate;
use cranium_core::actionset::ActionSet;
use cranium_core::considerations::ConsiderationKeyToSystemMap;
use cranium_core::context_fetchers::{
    AcceptsContextFetcherRegistrations, ContextFetcherInputs, ContextFetcherKeyToSystemMap,
    ContextFetcherOutputs,
};
use cranium_core::smart_object::ActionSetStore;
use cranium_core::manifest::{
    content_hash, ActionSetManifest, ActionSetManifestChanged, ManifestChange,
};
use cranium_core::types::CraniumList;
use cranium_core::validation::{
    validate_action_set, ClaimKind, DiagnosticCode,
};
use cranium_core::validation_assets::{
    validate_loaded_action_sets, RegistrySnapshot, ValidationReports,
};

fn targets(_inputs: ContextFetcherInputs) -> ContextFetcherOutputs {
    CraniumList::new()
}

fn action_set(name: &str, fetcher: &str, action: &str) -> ActionSet {
    ActionSet::new_raw(
        String::from(name),
        vec![ActionTemplate::new(
            String::from("Burn Mill"),
            String::from(fetcher),
            CraniumList::new(),
            1.0,
            String::from("BurnHandler"),
            None,
            None,
        )
        .with_id(action)],
    )
}

/// The manifest messages the validator emitted, in order.
#[derive(Resource, Default)]
struct SeenManifestChanges(Vec<ActionSetManifestChanged>);

fn collect_manifest_changes(
    mut reader: MessageReader<ActionSetManifestChanged>,
    mut seen: ResMut<SeenManifestChanges>,
) {
    for change in reader.read() {
        seen.0.push(change.clone());
    }
}

/// An app that runs the validator over ActionSets handed to it.
fn harness() -> App {
    let mut app = App::new();

    app.register_context_fetcher(targets, "test::Targets");

    app.add_message::<AssetEvent<ActionSet>>()
        .add_message::<ActionSetManifestChanged>()
        .init_resource::<Assets<ActionSet>>()
        .init_resource::<ActionSetStore>()
        .init_resource::<ValidationReports>()
        .init_resource::<ActionSetManifest>()
        .init_resource::<ConsiderationKeyToSystemMap>()
        .init_resource::<SeenManifestChanges>()
        .add_systems(
            Update,
            (validate_loaded_action_sets, collect_manifest_changes).chain(),
        );

    app
}

/// Hands an ActionSet to the app the way the asset server would.
fn deliver(app: &mut App, set: ActionSet) -> AssetId<ActionSet> {
    let handle = app
        .world_mut()
        .resource_mut::<Assets<ActionSet>>()
        .add(set)
    ;

    app.world_mut()
        .write_message(AssetEvent::Added { id: handle.id() });

    app.update();

    handle.id()
}

#[test]
fn a_valid_action_set_is_committed() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));

    let reports = app.world().resource::<ValidationReports>();
    assert!(reports.get("ruin").expect("a report").is_ok());

    let store = app.world().resource::<ActionSetStore>();
    assert!(store.map_by_name.contains_key("ruin"));

    // The manifest pins what was committed, fingerprinted by content.
    let committed = store.map_by_name.get("ruin").expect("the committed set");
    let manifest = app.world().resource::<ActionSetManifest>();
    let entry = manifest.get("ruin").expect("a pinned entry");

    assert_eq!(entry.pack.as_deref(), Some("ruin"));
    assert_eq!(entry.version, cranium_core::actionset::DEFAULT_ACTION_SET_VERSION);
    assert_eq!(entry.action_count, 1);
    assert_eq!(entry.content_hash, content_hash(committed));
}

#[test]
fn an_invalid_action_set_is_reported_and_not_committed() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Missing", "ruin:burn_mill"));

    let reports = app.world().resource::<ValidationReports>();
    let report = reports.get("ruin").expect("a report");

    assert!(!report.is_ok());
    assert_eq!(report.errors(), 1);

    let store = app.world().resource::<ActionSetStore>();
    assert!(!store.map_by_name.contains_key("ruin"));
}

#[test]
fn a_broken_reload_leaves_the_previous_version_in_place() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));

    // The author saves a half-written file: same ActionSet name, broken references.
    deliver(&mut app, action_set("ruin", "test::Missing", "ruin:burn_village"));

    let reports = app.world().resource::<ValidationReports>();
    assert!(!reports.get("ruin").expect("a report").is_ok());

    // The committed copy is still the one that passed.
    let store = app.world().resource::<ActionSetStore>();
    let committed = store.map_by_name.get("ruin").expect("the good version stays");

    assert_eq!(committed.actions[0].id.as_str(), "ruin:burn_mill");

    // ...and the pin still describes that same version, not the broken file.
    let manifest = app.world().resource::<ActionSetManifest>();
    let entry = manifest.get("ruin").expect("the pin survives a rejected reload");

    assert_eq!(entry.content_hash, content_hash(committed));
    assert_eq!(entry.action_count, 1);
}

#[test]
fn a_contested_action_id_blocks_the_second_commit() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "shared:burn_mill"));
    deliver(&mut app, action_set("other", "test::Targets", "shared:burn_mill"));

    let reports = app.world().resource::<ValidationReports>();

    assert!(reports.get("ruin").expect("a report").is_ok());

    let contested = reports.get("other").expect("a report");
    assert!(!contested.is_ok());
    assert_eq!(contested.diagnostics[0].code, DiagnosticCode::ContestedKey);

    let store = app.world().resource::<ActionSetStore>();
    assert!(store.map_by_name.contains_key("ruin"));
    assert!(!store.map_by_name.contains_key("other"));

    // Refused content is not pinned either.
    assert!(app.world().resource::<ActionSetManifest>().get("other").is_none());
}

#[test]
fn a_rejected_reload_does_not_release_the_committed_keys() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));

    // Same pack, broken: the committed copy keeps its claim so nobody else can take the key.
    deliver(&mut app, action_set("ruin", "test::Missing", "ruin:burn_mill"));

    let reports = app.world().resource::<ValidationReports>();

    assert_eq!(
        reports
            .ledger()
            .owner_of(ClaimKind::ActionId, "ruin:burn_mill"),
        Some("ruin")
    );

    assert!(app
        .world()
        .resource::<ActionSetStore>()
        .map_by_name
        .contains_key("ruin"));
}

#[test]
fn stored_reports_match_a_full_revalidation() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));
    deliver(&mut app, action_set("other", "test::Missing", "other:burn_mill"));
    deliver(&mut app, action_set("third", "test::Targets", "third:burn_mill"));

    let world = app.world();

    let fetchers = world.resource::<ContextFetcherKeyToSystemMap>();
    let considerations = world.resource::<ConsiderationKeyToSystemMap>();
    let assets = world.resource::<Assets<ActionSet>>();
    let reports = world.resource::<ValidationReports>();

    let snapshot = RegistrySnapshot::new(fetchers, considerations, None);

    for (_id, set) in assets.iter() {
        let fresh = validate_action_set(set, &snapshot);
        let stored = reports.get(&set.name).expect("a stored report");

        assert_eq!(stored.diagnostics.len(), fresh.diagnostics.len());
        assert_eq!(stored.is_ok(), fresh.is_ok());
    }
}

#[test]
fn removing_the_asset_forgets_the_pin() {
    let mut app = harness();

    let id = deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));
    assert!(app.world().resource::<ActionSetManifest>().get("ruin").is_some());

    app.world_mut().write_message(AssetEvent::Removed { id });
    app.update();

    assert!(app.world().resource::<ActionSetManifest>().get("ruin").is_none());
}


#[test]
fn the_pin_records_the_version_the_content_declares() {
    let mut app = harness();

    let mut set = action_set("ruin", "test::Targets", "ruin:burn_mill");
    set.version = 7;

    deliver(&mut app, set);

    let manifest = app.world().resource::<ActionSetManifest>();
    assert_eq!(manifest.get("ruin").expect("a pinned entry").version, 7);
}

/// A consumer mirroring the manifest needs to know a pin happened, and what it pinned.
#[test]
fn committing_announces_a_pinned_change() {
    let mut app = harness();

    deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));

    let seen = app.world().resource::<SeenManifestChanges>();
    assert_eq!(seen.0.len(), 1, "one commit, one announcement");

    assert_eq!(seen.0[0].change, ManifestChange::Pinned);
    assert_eq!(seen.0[0].entry.action_set, "ruin");
    assert_eq!(seen.0[0].entry.action_count, 1);
}

/// The forgotten message carries the entry as it stood, so a consumer can un-write it.
#[test]
fn removing_the_asset_announces_a_forgotten_change() {
    let mut app = harness();

    let id = deliver(&mut app, action_set("ruin", "test::Targets", "ruin:burn_mill"));

    app.world_mut().write_message(AssetEvent::Removed { id });
    app.update();

    let seen = app.world().resource::<SeenManifestChanges>();
    assert_eq!(seen.0.len(), 2, "a pin and then a forget");

    assert_eq!(seen.0[1].change, ManifestChange::Forgotten);
    assert_eq!(seen.0[1].entry.action_set, "ruin");
    assert_eq!(seen.0[1].entry.action_count, 1, "the entry survives the removal");
}
