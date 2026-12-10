/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Wiring the validator to Bevy assets.
//! 
//! The loader can only reject a file it cannot parse - it runs off-thread with no World and no
//! registries - so the cross-referential checks happen here, reacting to asset events.
//! 
//! A failing ActionSet is never committed. If it was already committed from an earlier, valid
//! version, that committed copy stays: a modder saving a half-written file must not break a
//! running game. The report records the failure either way, so a mod screen can show exactly why
//! the file on disk did not take.

use bevy::prelude::*;
use bevy::asset::{AssetEvent, AssetId};

use crate::actionset::ActionSet;
use crate::considerations::ConsiderationKeyToSystemMap;
use crate::context_fetchers::ContextFetcherKeyToSystemMap;
use crate::curves::{resolve_curve_from_name, UtilityCurveRegistry};
use crate::identifiers::{
    ConsiderationIdentifier, ContextFetcherIdentifier, CurveIdentifier,
};
use crate::smart_object::ActionSetStore;
use crate::manifest::{
    manifest_entry_for, ActionSetManifest, ActionSetManifestChanged, ManifestChange,
};
use crate::types::CraniumKvMap;
use crate::validation::
    {validate_action_set, validate_claims, ClaimKind, ClaimLedger, ValidationContext, ValidationReport};

/// What the app can resolve right now, borrowed rather than copied.
pub struct RegistrySnapshot<'a> {
    fetchers: &'a ContextFetcherKeyToSystemMap,
    considerations: &'a ConsiderationKeyToSystemMap,
    curves: Option<&'a UtilityCurveRegistry>,
}

impl<'a> RegistrySnapshot<'a> {
    /// Builds a snapshot from the registries the engine actually consults.
    pub fn new(
        fetchers: &'a ContextFetcherKeyToSystemMap,
        considerations: &'a ConsiderationKeyToSystemMap,
        curves: Option<&'a UtilityCurveRegistry>,
    ) -> Self {
        Self {
            fetchers: fetchers,
            considerations: considerations,
            curves: curves,
        }
    }
}

impl<'a> ValidationContext for RegistrySnapshot<'a> {
    fn has_context_fetcher(&self, key: &ContextFetcherIdentifier) -> bool {
        self.fetchers.mapping.contains_key(key)
    }

    fn has_consideration(&self, key: &ConsiderationIdentifier) -> bool {
        self.considerations.mapping.contains_key(key)
    }

    fn has_curve(&self, key: &CurveIdentifier) -> bool {
        // Asked the same way the decision loop asks it: built-ins resolve without registration,
        // so checking the registry alone would flag content that runs perfectly well.
        resolve_curve_from_name(key.as_str()).is_some()
            || self
                .curves
                .map(|registry| registry.get_curve_by_name(key.as_str()).is_some())
                .unwrap_or(false)
    }

    fn context_fetcher_keys(&self) -> Vec<String> {
        self.fetchers
            .mapping
            .keys()
            .map(|key| String::from(key.as_str()))
            .collect()
    }

    fn consideration_keys(&self) -> Vec<String> {
        self.considerations
            .mapping
            .keys()
            .map(|key| String::from(key.as_str()))
            .collect()
    }

    fn curve_keys(&self) -> Vec<String> {
        // Registered curves only: the built-ins have no enumeration, so they are resolvable but
        // cannot be suggested. Worth revisiting if a pack author ever needs the hint.
        self.curves
            .map(|registry| {
                registry
                    .keys()
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The findings for every ActionSet the app has seen, keyed by ActionSet name.
#[derive(Resource, Default)]
pub struct ValidationReports {
    by_name: CraniumKvMap<String, ValidationReport>,
    handles: CraniumKvMap<AssetId<ActionSet>, String>,
    ledger: ClaimLedger,
    generation: u64,
}

impl ValidationReports {
    /// The report for an ActionSet, if it has been seen.
    pub fn get(&self, action_set: &str) -> Option<&ValidationReport> {
        self.by_name.get(action_set)
    }

    /// Every report, by ActionSet name.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ValidationReport)> {
        self.by_name.iter()
    }

    /// How many ActionSets have been validated.
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Whether nothing has been validated yet.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// Which ActionSet owns which key.
    pub fn ledger(&self) -> &ClaimLedger {
        &self.ledger
    }

    /// Bumped whenever any commit or eviction happened, so a UI can tell its view is stale.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The reports that would stop content being trusted.
    pub fn failing(&self) -> Vec<&ValidationReport> {
        self.by_name
            .values()
            .filter(|report| !report.is_ok())
            .collect()
    }
}

/// Validates loaded ActionSets and commits the ones that pass.
/// 
/// A failing ActionSet leaves any previously committed copy alone, which is what keeps a
/// half-written file on disk from taking a running game down with it.
pub fn validate_loaded_action_sets(
    mut reader: MessageReader<AssetEvent<ActionSet>>,
    assets: Res<Assets<ActionSet>>,
    mut store: ResMut<ActionSetStore>,
    mut reports: ResMut<ValidationReports>,
    mut manifest: ResMut<ActionSetManifest>,
    mut manifest_changes: MessageWriter<ActionSetManifestChanged>,
    fetchers: Res<ContextFetcherKeyToSystemMap>,
    considerations: Res<ConsiderationKeyToSystemMap>,
    curves: Option<Res<UtilityCurveRegistry>>,
) {
    let mut changed = false;

    for event in reader.read() {
        match event {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => {
                let Some(set) = assets.get(*id) else {
                    continue;
                };

                let name = set.name.clone();

                let mut report = {
                    let snapshot = RegistrySnapshot::new(
                        &fetchers, 
                        &considerations, 
                        curves.as_deref(),
                    );

                    validate_action_set(set, &snapshot)
                };

                // Content that cannot be trusted keeps whatever it already had: its committed copy,
                // and the keys that copy owns.
                if report.is_ok() {
                    reports.ledger.release(&name);

                    let claims = validate_claims(set, &reports.ledger);
                    report.diagnostics.extend(claims.diagnostics);

                    if report.is_ok() {
                        for action in set.actions.iter() {
                            reports
                                .ledger
                                .claim(&name, ClaimKind::ActionId, action.id.as_str());
                        }

                        store.map_by_name.insert(name.clone(), set.clone());

                        // Pinned from what passed, not from what arrived: a rejected reload leaves
                        // the identity of the content that is actually running untouched.
                        let entry = manifest_entry_for(set);
                        manifest.set(entry.clone());

                        manifest_changes.write(ActionSetManifestChanged {
                            change: ManifestChange::Pinned,
                            entry,
                        });
                    } 
                    else if let Some(committed) = store.map_by_name.get(&name) {
                        // The rejected version must not release keys the committed one still owns.
                        let keys: Vec<String> = committed
                            .actions
                            .iter()
                            .map(|action| String::from(action.id.as_str()))
                            .collect()
                        ;

                        for key in keys {
                            reports.ledger.claim(&name, ClaimKind::ActionId, &key);
                        }
                    }
                }

                reports.handles.insert(*id, name.clone());
                reports.by_name.insert(name, report);
                changed = true;
            }

            AssetEvent::Removed { id } => {
                if let Some(name) = reports.handles.remove(id) {
                    // Captured before the removal, so the message says what the pin stood
                    // for: a consumer that mirrors the manifest needs the entry it is dropping.
                    if let Some(entry) = manifest.get(&name).cloned() {
                        manifest_changes.write(ActionSetManifestChanged {
                            change: ManifestChange::Forgotten,
                            entry,
                        });
                    }

                    store.map_by_name.remove(&name);
                    manifest.remove(&name);
                    reports.ledger.release(&name);
                    reports.by_name.remove(&name);
                    changed = true;
                }
            }

            _ => {}
        }
    }

    if changed {
        reports.generation = reports.generation.wrapping_add(1);
    }
}
