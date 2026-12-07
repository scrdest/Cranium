use bevy::prelude::*;
use bevy::ecs::archetype::ArchetypeGeneration; 
use bevy::platform::sync::Arc;

use crate::types::CraniumRwLock;

/// The World's archetype generation as of the last registry refresh.
/// One value replaces `ShouldReinitCfQueries` + `ShouldReinitConsiderationQueries`:
/// staleness is a property of the WORLD's structure, not of a decision having run.
#[derive(Resource, Debug, Clone, Copy)]
pub struct CraniumWorldStructureVersion(pub ArchetypeGeneration);

impl FromWorld for CraniumWorldStructureVersion {
    fn from_world(world: &mut World) -> Self {
        Self(world.archetypes().generation())
    }
}

/// Run condition: archetypes were created since the last refresh.
pub fn world_structure_changed(world: &World) -> bool {
    world.archetypes().generation() != world.resource::<CraniumWorldStructureVersion>().0
}

/// Records the World's current archetype generation as "refreshed".
/// 
/// See [`initialize_registered_systems`], which is where this is called from and why it happens twice.
fn stamp_world_structure_version(world: &mut World) {
    let generation = world.archetypes().generation();

    match world.get_resource_mut::<CraniumWorldStructureVersion>() {
        Some(mut version) => version.0 = generation,

        None => {
            let mut version = CraniumWorldStructureVersion::from_world(world);
            version.0 = generation;
            world.insert_resource(version);
        }
    }
}

/// Re-initializes every System in `systems` against the current World.
/// 
/// Generic over the System trait because the two registries - ContextFetchers and Considerations -
/// hold different trait objects but need identical treatment. `label` names the kind of System in the
/// log message for a lock that was poisoned by a previous panic.
/// 
/// The structure version is stamped *twice*, and both are load-bearing:
/// 
/// - **Before**, so a refresh that panics partway is not re-entered forever on the next tick.
/// - **After**, because initializing a System registers the components its queries mention, and that
///   can create archetypes. Stamping only beforehand leaves the World looking stale again the moment
///   the refresh finishes, so every app would pay a second full refresh on its first fixed tick.
/// 
/// A refresh therefore ends with the registries matching the World, which is what the run condition
/// asks them for.
pub(crate) fn initialize_registered_systems<K, S>(
    world: &mut World,
    label: &'static str,
    systems: Vec<(K, Arc<CraniumRwLock<S>>)>,
) where
    K: core::fmt::Debug,
    S: ?Sized + System + 'static,
{
    stamp_world_structure_version(world);

    // Handles are cloned into `systems` by the caller, so no borrow of a World-held resource is live
    // while the Systems are initialized against it.
    #[cfg(not(feature = "logging"))]
    let _ = label;

    let cell = world.as_unsafe_world_cell();

    // SAFETY: Callers hold exclusive World access, and each System is locked exclusively for the
    //         duration of its initialization, so no other reader or writer can observe it halfway.
    unsafe {
        for (_key, system) in systems {
            match system.write() {
                Ok(mut initialized) => {
                    initialized.initialize(cell.world_mut());
                }

                Err(_e) => {
                    #[cfg(feature = "logging")]
                    bevy::log::error!("{} {:?} lock poisoned, skipping ({:?})", label, _key, _e);
                }
            }
        }
    }

    stamp_world_structure_version(world);
}

