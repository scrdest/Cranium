/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Considerations - registerable Systems that score Actions.

use bevy::platform::prelude::{String, ToOwned};

use bevy::prelude::*;
use bevy::platform::sync::Arc;

use crate::reinit::world_structure_changed;
use crate::schedule;
use crate::types::{self, ActionContextRef, ActionScore, AiEntity, CraniumKvMap, CraniumRwLock, PawnEntityRef};
use crate::identifiers::{ConsiderationIdentifier, CurveIdentifier};

#[cfg(any(feature = "actionset_loader"))]
use serde::{Serialize, Deserialize};

/// A value an Action can pass to one of its Considerations.
/// 
/// Deliberately a small, closed set rather than a reflection map: these are authored by hand
/// in ActionSet files, so every variant has to be expressible as a bare JSON literal, and a
/// Consideration reading one has to know what it is asking for.
/// 
/// Untagged on the wire, so a parameter reads as `"weight": 2.5` rather than
/// `"weight": {"Float": 2.5}`. Declaration order carries meaning: a bare `3` matches `Int`
/// before `Float` is tried, which is what keeps an authored tick count an integer.
#[derive(Clone, Debug, PartialEq, Reflect)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(untagged))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ParamValue {
    /// A whole number: a tick count, a repeat limit, a threshold.
    Int(i64),

    /// A number with a fraction: a margin, a multiplier, a weight.
    Float(f32),

    /// A flag.
    Bool(bool),

    /// Free text: a curve key, a tag, an identifier the pack owns.
    Text(String),
}

impl ParamValue {
    /// The value as a score, if it is numeric.
    /// 
    /// This is the accessor most Considerations want, and it is deliberately lossy in one
    /// direction only: a window authored as `2` reads the same as one authored as `2.0`.
    pub fn as_score(&self) -> Option<types::ActionScore> {
        match self {
            Self::Float(value) => Some(*value),
            Self::Int(value) => Some(*value as types::ActionScore),
            Self::Bool(_) | Self::Text(_) => None,
        }
    }

    /// The value as an integer, if it is one and fits.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::Float(value) if value.fract() == 0.0 => Some(*value as i64),
            Self::Float(_) | Self::Bool(_) | Self::Text(_) => None,
        }
    }

    /// The value as a flag, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::Int(_) | Self::Float(_) | Self::Text(_) => None,
        }
    }

    /// The value as text, if it is text.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value.as_str()),
            Self::Int(_) | Self::Float(_) | Self::Bool(_) => None,
        }
    }
}

impl From<i64> for ParamValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<f32> for ParamValue {
    fn from(value: f32) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for ParamValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for ParamValue {
    fn from(value: &str) -> Self {
        Self::Text(String::from(value))
    }
}

impl From<String> for ParamValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

/// Parameters an Action attached to one of its Considerations, keyed by name.
/// 
/// Held behind a refcounted pointer because this is passed by value into every Consideration
/// invocation: a clone is a refcount bump rather than a map copy.
pub type ConsiderationParams = crate::thread_safe_wrapper::ThreadSafeRef<
    crate::types::CraniumKvMap<String, ParamValue>
>;

/// Serde bridge for [`ConsiderationParams`], so ActionSets author a plain map.
#[cfg(any(feature = "actionset_loader"))]
pub(crate) mod params_serde {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        params: &ConsiderationParams,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        (**params).serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ConsiderationParams, D::Error> {
        let map = crate::types::CraniumKvMap::<String, ParamValue>::deserialize(deserializer)?;

        Ok(ConsiderationParams::new(map))
    }
}
#[derive(Clone, Debug, Reflect)]
#[cfg_attr(feature = "actionset_loader", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConsiderationData {
    #[cfg_attr(any(feature = "actionset_loader"), serde(rename="consideration"))]
    pub consideration_name: ConsiderationIdentifier,

    #[cfg_attr(any(feature = "actionset_loader"), serde(rename="curve"))]
    pub curve_name: CurveIdentifier,

    pub min: types::ActionScore,
    pub max: types::ActionScore,

    /// Parameters this Action passes to the Consideration, keyed by name.
    #[cfg_attr(any(feature = "actionset_loader"), serde(default, with = "params_serde"))]
    #[cfg_attr(feature = "schema", schemars(with = "alloc::collections::BTreeMap<String, ParamValue>"))]
    pub params: ConsiderationParams,
}

impl ConsiderationData {
    pub fn new<CNN: Into<ConsiderationIdentifier>, CRN: Into<CurveIdentifier>>(
        consideration_name: CNN,
        curve_name: CRN,
        min: types::ActionScore,
        max: types::ActionScore,
    ) -> Self {
        Self {
            consideration_name: consideration_name.into(),
            curve_name: curve_name.into(),
            min: min, 
            max: max, 
            params: ConsiderationParams::default(),
        }
    }
}

impl ConsiderationData {
    /// Attaches one authored parameter.
    /// 
    /// Parameters are addressed by name so an ActionSet can tune a stock Consideration
    /// without the library knowing what that Consideration reads.
    pub fn with_param<KS: Into<String>, PV: Into<ParamValue>>(mut self, key: KS, value: PV) -> Self {
        let mut params =
            crate::types::CraniumKvMap::<String, ParamValue>::default();

        for (name, existing) in self.params.iter() {
            params.insert(name.clone(), existing.clone());
        }

        params.insert(key.into(), value.into());
        self.params = ConsiderationParams::new(params);
        self
    }
}

/// Convenience type-alias for generic inputs piped into each Consideration. 
/// 
/// You can use it to simply write `fn your_consideration(params: ConsiderationInputs, your_query:...`
/// instead of having to memorize the specific interface required by the library.
/// 
/// This currently comprises:
/// - Requesting AI - as Entity
/// - Requesting AI's Pawn (controlled Entity) - as Entity
/// - The full Context this Consideration is scoring
/// - The ActionTemplate being scored, so a Consideration can tell which Action it is
///   scoring; its `id` is the stable handle across packs and saves
/// - The parameters this Action attached to this Consideration in its ActionSet
/// 
/// Changes to this interface will be considered semver-breaking once the core lib stabilizes.
/// 
/// Note that Considerations are Plain Old Systems, so you can use `Query`, `Commands`, 
/// and all the other Bevy goodness to write your Consideration logic - but you must 
/// also include these inputs as a parameter.
/// 
/// The point of those inputs is to let the World inject metadata about the AI query 
/// into your Considerations so that you can use them in your own logic. 
/// 
/// The key Entities in play in particular are included to enable no-fuss fast 
/// retrieval of data about them in your custom Queries (using `Query::get()`). 
pub type ConsiderationInputs = bevy::prelude::In<(
    AiEntity, 
    PawnEntityRef,
    ActionContextRef, 
    crate::types::ActionTemplateRef,
    ConsiderationParams,
)>;

/// Convenience type-alias for the output type a Consideration must return.
pub type ConsiderationOutputs = Option<ActionScore>;


/// A specialization of Bevy's `System` trait (or more precisely, `ReadOnlySystem`) 
/// that can be used as a Cranium Consideration.
/// 
/// Note that the associated `In` type only adds the restriction that your custom 
/// functions must *at least* accept the metadata piped into them; you can add any 
/// number of Queries, Resource accesses, etc. - as long as they are read-only.
pub trait ConsiderationSystem: bevy::ecs::system::ReadOnlySystem<
    In = ConsiderationInputs, 
    Out = ConsiderationOutputs
> {}

impl<
    ROS: bevy::ecs::system::ReadOnlySystem<
        In = ConsiderationInputs, 
        Out = ConsiderationOutputs
    >
> ConsiderationSystem for ROS {}


/// A specialization of Bevy's `IntoSystem` trait that defines any function 
/// that can be turned into a valid Cranium Consideration System.
pub trait IntoConsiderationSystem<Marker>: IntoSystem<
    ConsiderationInputs, 
    ConsiderationOutputs, 
    Marker,
> {}

impl<
    Marker, 
    CS: ConsiderationSystem, 
    IS: IntoSystem<
        ConsiderationInputs,
        ConsiderationOutputs, 
        Marker,
        System = CS
    >
> IntoConsiderationSystem<Marker> for IS {}


#[derive(Clone)]
pub struct ConsiderationMappedToSystem {
    pub func_name: ConsiderationIdentifier,

    // NOTE: This is Result<T> as the registry lookup is fallible 
    //       and we will need to propagate these errors later on.
    // pub consideration_systemid: Result<types::ConsiderationSignature, ()>,
    pub consideration_system: Result<Arc<CraniumRwLock<dyn ConsiderationSystem>>, ()>,
    pub curve_name: CurveIdentifier,

    pub min: types::ActionScore,
    pub max: types::ActionScore,
}


#[derive(Resource, Default)]
pub struct ConsiderationKeyToSystemMap {
    pub mapping: CraniumKvMap<
        ConsiderationIdentifier, 
        Arc<CraniumRwLock<dyn ConsiderationSystem>>
    >,
}


/// Something that allows us to register a Consideration to the World. 
/// 
/// Note that for convenience, the first registration attempt 
/// will initialize *an empty registry* if one does not exist yet, so
/// you don't need to use `app.initialize_resource::<UtilityCurveRegistry>()` 
/// unless you want to be explicit about it.
pub trait AcceptsConsiderationRegistrations {
    fn register_consideration<
        CS: ConsiderationSystem, 
        Marker, 
        F: IntoConsiderationSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        consideration: F, 
        key: IS,
    ) -> &mut Self;
}

impl AcceptsConsiderationRegistrations for App {
    fn register_consideration<
        CS: ConsiderationSystem, 
        Marker, 
        F: IntoConsiderationSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        consideration: F, 
        key: IS
    ) -> &mut Self {
        self.world_mut().register_consideration(consideration, key);
        self
    }
}

impl AcceptsConsiderationRegistrations for &mut App {
    fn register_consideration<
        CS: ConsiderationSystem, 
        Marker, 
        F: IntoConsiderationSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        consideration: F, 
        key: IS
    ) -> &mut Self {
        self.world_mut().register_consideration(consideration, key);
        self
    }
}

impl AcceptsConsiderationRegistrations for World {
    fn register_consideration<
        CS: ConsiderationSystem, 
        Marker, 
        F: IntoConsiderationSystem<Marker, System = CS> + 'static,
        IS: Into<String>,
    >(
        &mut self, 
        consideration: F, 
        key: IS
    ) -> &mut Self {
        let system = F::into_system(consideration);
        let system_key = ConsiderationIdentifier::from(key);
        // Registration is adjudicated before the insert: the tier each key claims decides whether
        // this one may take it, so the loser is named in the log rather than silently ejecting.
        #[allow(unused_variables)]
        let (allowed, tier, existing) = crate::identifiers::adjudicate_key_claim(
            self,
            crate::identifiers::RegistryKind::Considerations,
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

        let mut system_registry = self.get_resource_or_init::<ConsiderationKeyToSystemMap>();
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

pub fn reinit_consideration_queries(world: &mut World) {
    // Clone handles out so no borrow of world-held resources is live during init.
    let cons: Vec<_> = world
        .resource::<crate::considerations::ConsiderationKeyToSystemMap>()
        .mapping
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
    ;

    crate::reinit::initialize_registered_systems(world, "Consideration", cons);
}

pub struct ConsiderationPlugin;

impl Plugin for ConsiderationPlugin {
    fn build(&self, app: &mut App) {
        // The memory scorers ship with the engine, for the same reason the memory fetchers do: an
        // ActionSet naming one has to resolve without the application registering anything.
        crate::memory_considerations::register_memory_considerations(app);
        
        app
            .init_resource::<ConsiderationKeyToSystemMap>()
            .add_systems(Startup, reinit_consideration_queries.in_set(schedule::CraniumSet::AiInit))
            .add_systems(
                FixedUpdate, 
                reinit_consideration_queries
                    .in_set(schedule::CraniumSet::Preflights)
                    .run_if(world_structure_changed)
            )
        ;
    }
}
