/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! The memory slots a host writes through the FFI.
//!
//! Memories are generic: any type with a [`MemorySlotMarker`] can be stored, including types the
//! application defines. A host calling in through C has no generics available, so these are the
//! concrete types its entry points carry, each with the slot that stores it.
//!
//! They live in core rather than beside the FFI shims because anything that reads a memory has to be
//! compiled into the engine - a ContextFetcher or a Consideration naming one of these slots cannot
//! live in a crate that core cannot depend on.
//!
//! The persisted names carry a `CraniumHost` prefix. Changing one makes every saved memory of that
//! slot type unreadable, so they are treated as part of the save format.

use alloc::string::String;
use alloc::vec::Vec;

use bevy::reflect::TypePath;
use bevy::prelude::*;

use crate::ids::CraniumId;
use crate::memories::{MemorySlot, MemorySlotMarker, RegisterMemorySlot};
use crate::reflectmap::ReflectMapTypeMarker;

/// Defines one slot type for a value the FFI can carry.
macro_rules! host_memory_slot {
    ($marker:ident, $base:ty, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Debug, TypePath)]
        pub struct $marker;

        impl ReflectMapTypeMarker for $marker {
            type Value = MemorySlot<$base>;
            const NAME: &'static str = concat!("CraniumHost", stringify!($marker));
        }

        impl MemorySlotMarker for $marker {
            type Base = $base;
        }
    };
}

host_memory_slot!{I64Slot, i64, "A memory slot holding an [`i64`] the host wrote."}
host_memory_slot!{U64Slot, u64, "A memory slot holding a [`u64`] the host wrote."}
host_memory_slot!{F32Slot, f32, "A memory slot holding an [`f32`] the host wrote."}
host_memory_slot!{F64Slot, f64, "A memory slot holding an [`f64`] the host wrote."}
host_memory_slot!{BoolSlot, bool, "A memory slot holding a [`bool`] the host wrote."}
host_memory_slot!{StringSlot, String, "A memory slot holding a [`String`] the host wrote."}
host_memory_slot!{StringListSlot, Vec<String>, "A memory slot holding a list of [`String`]s the host wrote."}
host_memory_slot!{CraniumIdSlot, CraniumId, "A memory slot holding the [`CraniumId`] a host id resolved to."}
host_memory_slot!{CraniumIdListSlot, Vec<CraniumId>, "A memory slot holding the [`CraniumId`]s a list of host ids resolved to."}

/// Registers the slots the FFI can write.
///
/// Without this an app can still write these beliefs, but nothing sweeps them once they expire, so
/// an AI accumulates every value it was ever told. Registering the base types inside the slots
/// matters for the same reason: rehydration resolves them through the app type registry, which does
/// not close over fields.
pub fn register_host_memory_slots(app: &mut App) {
    app
    .register_type::<i64>()
    .register_type::<u64>()
    .register_type::<f32>()
    .register_type::<f64>()
    .register_type::<bool>()
    .register_type::<String>()
    .register_type::<Vec<String>>()
    .register_type::<CraniumId>()
    .register_type::<Vec<CraniumId>>()
    ;

    app
    .register_memory_slot::<I64Slot>()
    .register_memory_slot::<U64Slot>()
    .register_memory_slot::<F32Slot>()
    .register_memory_slot::<F64Slot>()
    .register_memory_slot::<BoolSlot>()
    .register_memory_slot::<StringSlot>()
    .register_memory_slot::<StringListSlot>()
    .register_memory_slot::<CraniumIdSlot>()
    .register_memory_slot::<CraniumIdListSlot>()
    ;
}
