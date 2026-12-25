/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Type aliases and 'abstracting' newtypes.

// NOTE: Some of the feature-branches may resolve to the same types. 
//       This is deliberate; it leaves room for changing implementations later, 
//       e.g. for cases where a std-only library can be used as an optimization in an std env.

use bevy::platform::prelude::String;

pub use crate::thread_safe_wrapper::ThreadSafeRef;
pub use crate::reflectmap::{ReflectMap, ReflectMapTypeMarker};

#[cfg(all(feature = "std", not(feature = "nostd_support")))]
mod std_types {
    extern crate std;
    
    /// A standardized Cranium type for Read-Write Locks (i.e. std::sync::RwLock<T> or similar)
    pub type CraniumRwLock<T> = bevy::platform::sync::RwLock<T>;

    /// A standardized Cranium type for Mutexes. Stuff like query reinit is guaranteed-singlethreded, 
    /// which means that the RwLock is unnecessary overhead.
    pub type CraniumMutex<T> = bevy::platform::sync::Mutex<T>;

    /// A standardized Cranium type for dynamic arrays (i.e. Vec<T> or equivalents)
    pub type CraniumList<T> = bevy::platform::prelude::Vec<T>;

    /// A standardized Cranium type for key-value maps (generally hashmaps; HashMap or equivalent)
    pub type CraniumKvMap<K, V> = bevy::platform::collections::HashMap<K, V>;

    /// A standardized Cranium type for Copy-on-Write pointers
    pub type CraniumCow<'a, T> = std::borrow::Cow<'a, T>;

    /// The actual key (not type marker) for ReflectMaps. 
    pub type ReflectMapKey = CraniumCow<'static, str>;
}

#[cfg(all(any(feature = "nostd_support")))]
mod nostd_types {
    //! std-free implementations 
    extern crate alloc;

    /// A standardized Cranium type for Read-Write Locks (i.e. std::sync::RwLock<T> or similar)
    pub type CraniumRwLock<T> = bevy::platform::sync::RwLock<T>;

    /// A standardized Cranium type for Mutexes. Stuff like query reinit is guaranteed-singlethreded, 
    /// which means that the RwLock is unnecessary overhead.
    pub type CraniumMutex<T> = bevy::platform::sync::Mutex<T>;

    /// A standardized Cranium type for dynamic arrays (i.e. Vec<T> or equivalents)
    pub type CraniumList<T> = bevy::platform::prelude::Vec<T>;

    /// A standardized Cranium type for key-value maps (generally hashmaps; HashMap or equivalent)
    pub type CraniumKvMap<K, V> = bevy::platform::collections::HashMap<K, V>;

    /// A standardized Cranium type for Copy-on-Write pointers
    pub type CraniumCow<'a, T> = alloc::borrow::Cow<'a, T>;

    /// The actual key (not type marker) for ReflectMaps. 
    pub type ReflectMapKey = CraniumCow<'static, str>;
}

// If nostd_support is enabled, it takes precedence over std. 
// This is to ensure that libs downstream that build for maybe-no_std 
// using both features don't get a surprise std-only datastructure.
#[cfg(all(feature = "std", not(feature = "nostd_support")))]
pub use std_types::*;  

#[cfg(feature = "nostd_support")]
pub use nostd_types::*;

/// 
pub type ContextFetcherKey = crate::identifiers::ContextFetcherIdentifier;
pub type UtilityCurveKey = String;

/// Type alias to make it easier to switch out what datatypes are used for Actions. 
/// Action Keys are effectively IDs, so they do not need to be human-readable.
pub type ActionKey = String;

pub type ActionScore = f32;
pub use crate::action_state::ActionState;

pub const MIN_CONSIDERATION_SCORE: ActionScore = 0.;
pub const MAX_CONSIDERATION_SCORE: ActionScore = 1.;

pub type ActionTemplate = crate::actions::ActionTemplate;
pub type ActionTemplateRef = ThreadSafeRef<ActionTemplate>;

pub type ActionContext = crate::context::Context;
pub type ActionContextRef = ThreadSafeRef<ActionContext>; 
pub type ActionContextList = CraniumList<ActionContextRef>;

// Type aliases - to express intent better.
pub type AiEntity = bevy::prelude::Entity;
pub type PawnEntity = bevy::prelude::Entity;
pub type PawnEntityRef = Option<PawnEntity>;

pub use crate::context::Context;

pub use crate::context_fetchers::ContextFetcherInputs;
pub use crate::context_fetchers::ContextFetcherOutputs;
pub use crate::context_fetchers::ContextFetcherSystem;
pub use crate::context_fetchers::IntoContextFetcherSystem;

pub use crate::considerations::ConsiderationInputs;
pub use crate::considerations::ConsiderationOutputs;
pub use crate::considerations::ConsiderationSystem;
pub use crate::considerations::IntoConsiderationSystem;

pub type SmartObjects = crate::smart_object::SmartObjects;

pub type RawActionSetRef = String;
pub type ActionSetRef = ThreadSafeRef<RawActionSetRef>;
pub type ActionSetsRef = ThreadSafeRef<CraniumList<ActionSetRef>>;

pub type EntityIdentifier = crate::entity_identifier::EntityIdentifier;

pub type AiLodLevelPrimitive = u8;

pub type RequestKey = u64;

/// A key used to provide a canonical ordering to decision messages based on *request* time, 
/// rather than *response* time - to re-serialize the results of parallelized decisions downstream.
///
/// The first element is the Cranium tick whose batch the request was scored in; the second is the
/// request's own index within that batch. Unique per request, and monotonic in request order - so
/// sorting by this key alone restores the order the decisions were *asked for*, whatever order the
/// workers answered in.
///
/// A message that did not come out of the decision loop at all (hand-built, or raised by a host)
/// carries `(u64::MAX, 0)` and therefore sorts after every real pick.
pub type MessageOrderKey = (u64, usize);
