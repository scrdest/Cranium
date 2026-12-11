/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! The memory values a host can write through the FFI.
//!
//! Memories themselves are generic: any type with a [`MemorySlotMarker`] can be stored, including
//! types defined by the application. A host calling in through C has no generics available, so this
//! module names the handful of concrete types the C entry points can carry and nothing more. It is
//! a translation layer, not a restriction: a Rust caller that wants to store its own type
//! implements the same trait and ignores this module entirely.
//!
//! Everything written here is attributed to [`MemorySource::Host`] with full confidence, because
//! that is what it is - the host telling Cranium what it knows. A host that wants to record
//! something it made up rather than something it observed needs a different source, which is a
//! separate question from the shape of the value.

use alloc::string::String;
use alloc::vec::Vec;

use cranium_core::bevy::prelude::*;
use cranium_core::bevy::reflect::TypePath;
use cranium_core::memories::{
    Credence, Memory, MemorySlot, MemorySlotMarker, MemorySource, MemoryTick, MemoryTtl,
    RegisterMemorySlot,
};
use cranium_core::reflectmap::ReflectMapTypeMarker;
use cranium_core::types::ReflectMapKey;
use cranium_ffi::MemoryWriteValue;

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
host_memory_slot!{F64Slot, f64, "A memory slot holding an [`f64`] the host wrote."}
host_memory_slot!{BoolSlot, bool, "A memory slot holding a [`bool`] the host wrote."}
host_memory_slot!{StringSlot, String, "A memory slot holding a [`String`] the host wrote."}
host_memory_slot!{StringListSlot, Vec<String>, "A memory slot holding a list of [`String`]s the host wrote."}

/// Records `value` in `memory` under `key`, believed for `ttl` ticks from `now`.
///
/// The belief is attributed to [`MemorySource::Host`], and writing the same key again replaces the
/// previous belief of the same type.
pub fn apply_write(
    value: &MemoryWriteValue,
    memory: &Memory,
    key: ReflectMapKey,
    ttl: MemoryTtl,
    now: MemoryTick,
) {
    let source = MemorySource::Host;
    let confidence = Credence::clamped(1.0);

    match value {
        MemoryWriteValue::Integer(value) => {
            memory.write_sourced::<I64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryWriteValue::Unsigned(value) => {
            memory.write_sourced::<U64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryWriteValue::Float(value) => {
            memory.write_sourced::<F64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryWriteValue::Bool(value) => {
            memory.write_sourced::<BoolSlot>(key, *value, source, confidence, ttl, now)
        }
        MemoryWriteValue::Text(value) => {
            memory.write_sourced::<StringSlot>(key, value.clone(), source, confidence, ttl, now)
        }
        MemoryWriteValue::TextList(values) => memory.write_sourced::<StringListSlot>(
            key,
            values.clone(),
            source,
            confidence,
            ttl,
            now,
        ),
    }
}

/// Registers the slot types the FFI can write.
///
/// Without this an app can still write these beliefs, but nothing sweeps them once they expire, so
/// an AI accumulates every value it was ever told. Registering the types inside the slots matters
/// for the same reason: rehydration resolves them through the app type registry, which does not
/// close over fields.
pub fn register_host_memory_slots(app: &mut App) {
    app.register_type::<i64>()
        .register_type::<u64>()
        .register_type::<f64>()
        .register_type::<bool>()
        .register_type::<String>()
        .register_type::<Vec<String>>();

    app.register_memory_slot::<I64Slot>()
        .register_memory_slot::<U64Slot>()
        .register_memory_slot::<F64Slot>()
        .register_memory_slot::<BoolSlot>()
        .register_memory_slot::<StringSlot>()
        .register_memory_slot::<StringListSlot>();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribution<M: MemorySlotMarker>(
        memory: &Memory,
        key: &'static str,
        now: MemoryTick,
    ) -> Option<(MemorySource, Credence)> {
        memory
            .read_belief::<M>(key.into(), now)
            .and_then(|belief| belief.attribution())
    }

    /// A host write has to look like a host write: provenance is the whole reason the sourced
    /// variant exists, and a shim that quietly used the plain write would lose it.
    #[test]
    fn a_host_write_is_attributed_to_the_host_with_full_confidence() {
        let memory = Memory::new();
        let now = MemoryTick(3);

        apply_write(
            &MemoryWriteValue::Text("hello".into()),
            &memory,
            "greeting".into(),
            MemoryTtl(5),
            now,
        );

        assert_eq!(
            memory.read::<StringSlot>("greeting".into(), now),
            Some("hello".to_string())
        );
        assert_eq!(
            attribution::<StringSlot>(&memory, "greeting", now),
            Some((MemorySource::Host, Credence(1.0)))
        );
    }

    #[test]
    fn every_ffi_shape_lands_in_its_own_slot() {
        let memory = Memory::new();
        let now = MemoryTick(1);
        let ttl = MemoryTtl(10);

        apply_write(&MemoryWriteValue::Integer(-2), &memory, "a".into(), ttl, now);
        apply_write(&MemoryWriteValue::Unsigned(u64::MAX), &memory, "b".into(), ttl, now);
        apply_write(&MemoryWriteValue::Float(0.5), &memory, "c".into(), ttl, now);
        apply_write(&MemoryWriteValue::Bool(false), &memory, "d".into(), ttl, now);
        apply_write(&MemoryWriteValue::Text("x".into()), &memory, "e".into(), ttl, now);
        apply_write(
            &MemoryWriteValue::TextList(alloc::vec!["p".into(), "q".into()]),
            &memory,
            "f".into(),
            ttl,
            now,
        );

        assert_eq!(memory.read::<I64Slot>("a".into(), now), Some(-2));
        assert_eq!(memory.read::<U64Slot>("b".into(), now), Some(u64::MAX));
        assert_eq!(memory.read::<F64Slot>("c".into(), now), Some(0.5));
        assert_eq!(memory.read::<BoolSlot>("d".into(), now), Some(false));
        assert_eq!(memory.read::<StringSlot>("e".into(), now), Some("x".to_string()));
        assert_eq!(
            memory.read::<StringListSlot>("f".into(), now),
            Some(alloc::vec!["p".to_string(), "q".to_string()])
        );
    }

    #[test]
    fn a_host_belief_expires_like_any_other() {
        let memory = Memory::new();

        apply_write(
            &MemoryWriteValue::Bool(true),
            &memory,
            "flag".into(),
            MemoryTtl(2),
            MemoryTick(1),
        );

        assert_eq!(memory.read::<BoolSlot>("flag".into(), MemoryTick(2)), Some(true));
        assert_eq!(memory.read::<BoolSlot>("flag".into(), MemoryTick(3)), None);
    }
}
