/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! ContextFetchers - registerable Systems that find inputs (Contexts) for ActionTemplates.

use bevy::prelude::*;
use bevy::platform::prelude::{String, ToOwned};
use bevy::platform::sync::Arc;
use crate::reinit::world_structure_changed;
use crate::schedule;
use crate::types::{self, AiEntity, CraniumKvMap, CraniumRwLock, PawnEntityRef};
use crate::identifiers::ContextFetcherIdentifier;


/// The parameters an Action attached to a ContextFetcher, keyed by name.
/// 
/// Same shape as [`ConsiderationParams`](crate::considerations::ConsiderationParams), so an author
/// writes both kinds of parameter the same way and a helper written for one works for the other.
pub type ContextFetcherParams = crate::considerations::ConsiderationParams;

/// Convenience type-alias for generic inputs piped into each ContextFetcher. 
/// 
/// You can use it to simply write `fn your_context_fetcher(params: ContextFetcherInputs, your_query:...`
/// instead of having to memorize the specific interface required by the library.
/// 
/// This currently comprises:
/// - Requesting AI - as Entity
/// - Requesting AI's Pawn (controlled Entity) - as Entity
/// - The parameters this Action attached to this ContextFetcher in its ActionSet
/// 
/// Changes to this interface will be considered semver-breaking once the core lib stabilizes.
/// 
/// Note that ContextFetchers are Plain Old (Read-Only!) Systems, so you can use `Queries`, 
/// `Resources` and all the other Bevy goodness to write your ContextFetcher logic - but you 
/// must ALSO include these inputs as a parameter.
/// 
/// The point of those inputs is to let the World inject metadata about the AI query 
/// into your ContextFetchers so that you can use them in your own logic. 
/// 
/// The key Entities in play in particular are included to enable no-fuss fast 
/// retrieval of data about them in your custom Queries (using `Query::get()`). 
pub type ContextFetcherInputs = bevy::prelude::In<(
    AiEntity, 
    PawnEntityRef,
    ContextFetcherParams,
)>;

/// Convenience type-alias for the output type required from a ContextFetcher System. 
pub type ContextFetcherOutputs = crate::types::ActionContextList;

/// A specialization of Bevy's `System` trait (or more precisely, `ReadOnlySystem`) 
/// that can be used as a Cranium ContextFetcher.
/// 
/// Note that the associated `In` type only adds the restriction that your custom 
/// functions must *at least* accept the metadata piped into them; you can add any 
/// number of Queries, Resource accesses, etc. - as long as they are read-only.
pub trait ContextFetcherSystem: bevy::ecs::system::ReadOnlySystem<
    In = ContextFetcherInputs, 
    Out = ContextFetcherOutputs,
> {}

impl<
    ROS: bevy::ecs::system::ReadOnlySystem<
        In = ContextFetcherInputs, 
        Out = ContextFetcherOutputs,
    >
> ContextFetcherSystem for ROS {}


/// A specialization of Bevy's `IntoSystem` trait that defines any function 
/// that can be turned into a valid Cranium ContextFetcher System.
pub trait IntoContextFetcherSystem<Marker>: IntoSystem<
    ContextFetcherInputs, 
    ContextFetcherOutputs, 
    Marker,
> {}

impl<
    CS: ContextFetcherSystem, 
    Marker, 
    IS: IntoSystem<
        ContextFetcherInputs,
        ContextFetcherOutputs, 
        Marker,
        System = CS
    >
> IntoContextFetcherSystem<Marker> for IS {}


#[derive(Clone)]
pub struct ContextFetcherMappedToSystem {
    pub context_fetcher_system: Result<Arc<CraniumRwLock<dyn ContextFetcherSystem>>, ()>,
}

#[derive(Resource, Default)]
pub struct ContextFetcherKeyToSystemMap {
    pub mapping: CraniumKvMap<
        types::ContextFetcherKey, 
        Arc<CraniumRwLock<dyn ContextFetcherSystem>>
    >,
}


/// Something that allows us to register a ContextFetcher to the World. 
/// 
/// Note that for convenience, the first registration attempt 
/// will initialize *an empty registry* if one does not exist yet, so
/// you don't need to use `app.initialize_resource::<UtilityCurveRegistry>()` 
/// unless you want to be explicit about it.
pub trait AcceptsContextFetcherRegistrations {
    fn register_context_fetcher<
        CS: ContextFetcherSystem, 
        Marker, 
        F: IntoContextFetcherSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        context_fetcher: F, 
        key: IS,
    ) -> &mut Self;
}

impl AcceptsContextFetcherRegistrations for App {
    fn register_context_fetcher<
        CS: ContextFetcherSystem, 
        Marker, 
        F: IntoContextFetcherSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        context_fetcher: F, 
        key: IS,
    ) -> &mut Self {
        self.world_mut().register_context_fetcher(context_fetcher, key);
        self
    }
}

impl AcceptsContextFetcherRegistrations for World {
    fn register_context_fetcher<
        CS: ContextFetcherSystem, 
        Marker, 
        F: IntoContextFetcherSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        context_fetcher: F, 
        key: IS,
    ) -> &mut Self {
        let system = F::into_system(context_fetcher);
        let system_key = ContextFetcherIdentifier::from(key);
        // Registration is adjudicated before the insert: the tier each key claims decides whether
        // this one may take it, so the loser is named in the log rather than silently ejecting.
        #[allow(unused_variables)]
        let (allowed, tier, existing) = crate::identifiers::adjudicate_key_claim(
            self,
            crate::identifiers::RegistryKind::ContextFetchers,
            system_key.as_str(),
        );

        if !allowed {
            #[cfg(feature = "logging")]
            bevy::log::warn!(
                "Rejected registration for key {:?}: {:?} is outranked by {:?}.",
                system_key, tier, existing
            );

            return self;
        }

        let mut system_registry = self.get_resource_or_init::<ContextFetcherKeyToSystemMap>();            
        
        let old = system_registry.mapping.insert(
            system_key.to_owned(), 
            Arc::new(CraniumRwLock::new(
                system
            )));
        
        match old {
            None => {},
            Some(_) => {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "Detected a key collision for key {:?}. Ejecting previous registration...",
                    system_key
                );
            } 
        }
        self
    }
}

pub fn reinit_cf_queries(world: &mut World) {
    // Clone handles out so no borrow of world-held resources is live during init.
    let cfs: Vec<_> = world
        .resource::<crate::context_fetchers::ContextFetcherKeyToSystemMap>()
        .mapping
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
    ;

    crate::reinit::initialize_registered_systems(world, "CF", cfs);
}

pub struct ContextFetcherPlugin;

impl Plugin for ContextFetcherPlugin {
    fn build(&self, app: &mut App) {
        // The memory readers ship with the engine: an ActionTemplate naming one has to resolve
        // without the application registering anything.
        crate::memory_fetchers::register_memory_fetchers(app);

        app
            .init_resource::<ContextFetcherKeyToSystemMap>()
            .add_systems(Startup, reinit_cf_queries.in_set(schedule::CraniumSet::AiInit))
            .add_systems(
                FixedUpdate, 
                reinit_cf_queries
                            .in_set(schedule::CraniumSet::Preflights)
                            .run_if(world_structure_changed)
            )
        ;
    }
}
