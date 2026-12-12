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
//! that is what it is - the host telling Cranium what it knows.
//!
//! # Two shapes, on purpose
//!
//! [`cranium_ffi::MemoryWriteValue`] is what crosses the channel. [`MemoryValue`] is what gets
//! stored, and it deliberately cannot express a host id. A host may name an entity by its own id,
//! but Cranium resolves that to a [`CraniumId`] on the way in and stores only that: a memory that
//! remembered host ids would turn every host-side rename into a stale reference inside a save.

use alloc::string::String;
use alloc::vec::Vec;

use cranium_core::bevy::prelude::*;
use cranium_core::bevy::reflect::TypePath;
use cranium_core::ids::CraniumId;
use cranium_core::memories::{
    Credence, Memory, MemorySlot, MemorySlotMarker, MemorySource, MemoryTick, MemoryTtl,
    RegisterMemorySlot,
};
use cranium_core::reflectmap::ReflectMapTypeMarker;
use cranium_core::types::ReflectMapKey;
use cranium_ffi::{MemoryWriteValue, NativeHostIdType};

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
host_memory_slot!{CraniumIdSlot, CraniumId, "A memory slot holding the [`CraniumId`] a host id resolved to."}
host_memory_slot!{CraniumIdListSlot, Vec<CraniumId>, "A memory slot holding the [`CraniumId`]s a list of host ids resolved to."}

/// A value on its way into a memory: the wire shapes, minus the host's own vocabulary.
///
/// The host can address an entity, but it cannot make Cranium *remember* a host id - by the time a
/// value reaches [`apply_write`] it is a [`CraniumId`] or it is one of the plain values.
#[derive(Clone, Debug, PartialEq)]
pub enum MemoryValue {
    /// A signed integer.
    Integer(i64),
    /// An unsigned integer.
    Unsigned(u64),
    /// A float.
    Float(f64),
    /// A flag.
    Bool(bool),
    /// A string.
    Text(String),
    /// A list of strings.
    TextList(Vec<String>),
    /// The entity a host id named, as Cranium knows it.
    Identity(CraniumId),
    /// The entities a list of host ids named, as Cranium knows them.
    IdentityList(Vec<CraniumId>),
}

/// Converts a write the host sent into the value that gets stored.
///
/// `resolve` is how a host id becomes a [`CraniumId`]; it returns `None` for an id Cranium does not
/// know, and the write is then dropped rather than stored pointing at nothing.
pub fn resolve(
    write: &MemoryWriteValue,
    resolve: impl Fn(&NativeHostIdType) -> Option<CraniumId>,
) -> Option<MemoryValue> {
    let value = match write {
        MemoryWriteValue::Integer(value) => MemoryValue::Integer(*value),
        MemoryWriteValue::Unsigned(value) => MemoryValue::Unsigned(*value),
        MemoryWriteValue::Float(value) => MemoryValue::Float(*value),
        MemoryWriteValue::Bool(value) => MemoryValue::Bool(*value),
        MemoryWriteValue::Text(value) => MemoryValue::Text(value.clone()),
        MemoryWriteValue::TextList(values) => MemoryValue::TextList(values.clone()),
        MemoryWriteValue::HostId(host_id) => MemoryValue::Identity(resolve(host_id)?),
        MemoryWriteValue::HostIds(host_ids) => {
            // All or nothing: a list is one belief, and recording only the ids that happened to
            // resolve would state a set the host never sent.
            let mut identities = Vec::with_capacity(host_ids.len());

            for host_id in host_ids {
                identities.push(resolve(host_id)?);
            }

            MemoryValue::IdentityList(identities)
        }
    };

    Some(value)
}

/// Records `value` in `memory` under `key`, believed for `ttl` ticks from `now`.
///
/// The belief is attributed to [`MemorySource::Host`], and writing the same key again replaces the
/// previous belief of the same type.
pub fn apply_write(
    value: &MemoryValue,
    memory: &Memory,
    key: ReflectMapKey,
    ttl: MemoryTtl,
    now: MemoryTick,
) {
    let source = MemorySource::Host;
    let confidence = Credence::clamped(1.0);

    match value {
        MemoryValue::Integer(value) => {
            memory.write_sourced::<I64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryValue::Unsigned(value) => {
            memory.write_sourced::<U64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryValue::Float(value) => {
            memory.write_sourced::<F64Slot>(key, *value, source, confidence, ttl, now)
        }
        MemoryValue::Bool(value) => {
            memory.write_sourced::<BoolSlot>(key, *value, source, confidence, ttl, now)
        }
        MemoryValue::Text(value) => {
            memory.write_sourced::<StringSlot>(key, value.clone(), source, confidence, ttl, now)
        }
        MemoryValue::TextList(values) => memory.write_sourced::<StringListSlot>(
            key,
            values.clone(),
            source,
            confidence,
            ttl,
            now,
        ),
        MemoryValue::Identity(value) => {
            memory.write_sourced::<CraniumIdSlot>(key, *value, source, confidence, ttl, now)
        }
        MemoryValue::IdentityList(values) => memory.write_sourced::<CraniumIdListSlot>(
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
        .register_type::<Vec<String>>()
        .register_type::<CraniumId>()
        .register_type::<Vec<CraniumId>>();

    app.register_memory_slot::<I64Slot>()
        .register_memory_slot::<U64Slot>()
        .register_memory_slot::<F64Slot>()
        .register_memory_slot::<BoolSlot>()
        .register_memory_slot::<StringSlot>()
        .register_memory_slot::<StringListSlot>()
        .register_memory_slot::<CraniumIdSlot>()
        .register_memory_slot::<CraniumIdListSlot>();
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

    fn identified(index: u32) -> CraniumId {
        CraniumId::from_index_and_generation(index, 0)
    }

    /// A host write has to look like a host write: provenance is the whole reason the sourced
    /// variant exists, and a shim that quietly used the plain write would lose it.
    #[test]
    fn a_host_write_is_attributed_to_the_host_with_full_confidence() {
        let memory = Memory::new();
        let now = MemoryTick(3);

        apply_write(
            &MemoryValue::Text("hello".into()),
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
    fn every_stored_shape_lands_in_its_own_slot() {
        let memory = Memory::new();
        let now = MemoryTick(1);
        let ttl = MemoryTtl(10);

        apply_write(&MemoryValue::Integer(-2), &memory, "a".into(), ttl, now);
        apply_write(&MemoryValue::Unsigned(u64::MAX), &memory, "b".into(), ttl, now);
        apply_write(&MemoryValue::Float(0.5), &memory, "c".into(), ttl, now);
        apply_write(&MemoryValue::Bool(false), &memory, "d".into(), ttl, now);
        apply_write(&MemoryValue::Text("x".into()), &memory, "e".into(), ttl, now);
        apply_write(
            &MemoryValue::TextList(alloc::vec!["p".into(), "q".into()]),
            &memory,
            "f".into(),
            ttl,
            now,
        );
        apply_write(&MemoryValue::Identity(identified(7)), &memory, "g".into(), ttl, now);

        assert_eq!(memory.read::<I64Slot>("a".into(), now), Some(-2));
        assert_eq!(memory.read::<U64Slot>("b".into(), now), Some(u64::MAX));
        assert_eq!(memory.read::<F64Slot>("c".into(), now), Some(0.5));
        assert_eq!(memory.read::<BoolSlot>("d".into(), now), Some(false));
        assert_eq!(memory.read::<StringSlot>("e".into(), now), Some("x".to_string()));
        assert_eq!(
            memory.read::<StringListSlot>("f".into(), now),
            Some(alloc::vec!["p".to_string(), "q".to_string()])
        );
        assert_eq!(
            memory.read::<CraniumIdSlot>("g".into(), now),
            Some(identified(7))
        );
    }

    /// The boundary is where host ids stop: a value named by host id is stored as the Cranium
    /// identity it resolved to, and nothing host-side is kept.
    #[test]
    fn a_host_id_value_resolves_to_a_cranium_identity() {
        let write = MemoryWriteValue::HostId(9u64.into());

        let resolved = resolve(&write, |_| Some(identified(9)));

        assert_eq!(resolved, Some(MemoryValue::Identity(identified(9))));
    }

    /// An id Cranium does not know is not stored pointing at nothing.
    #[test]
    fn an_unknown_host_id_value_resolves_to_nothing() {
        let write = MemoryWriteValue::HostId(9u64.into());

        assert_eq!(resolve(&write, |_| None), None);
    }

    #[test]
    fn a_list_of_host_ids_resolves_to_identities() {
        let write = MemoryWriteValue::HostIds(alloc::vec![9u64.into(), 4u64.into()]);

        let resolved = resolve(&write, |_| Some(identified(9)));

        assert_eq!(
            resolved,
            Some(MemoryValue::IdentityList(alloc::vec![identified(9), identified(9)]))
        );
    }

    /// A list is one belief: a single unresolvable id refuses the whole write rather than storing
    /// a set the host never sent.
    #[test]
    fn a_list_with_one_unknown_host_id_resolves_to_nothing() {
        let write = MemoryWriteValue::HostIds(alloc::vec![9u64.into(), 4u64.into()]);

        let resolved = resolve(&write, |_| None);

        assert_eq!(resolved, None);
    }

    #[test]
    fn plain_values_pass_through_untouched() {
        assert_eq!(
            resolve(&MemoryWriteValue::Unsigned(4), |_| unreachable!()),
            Some(MemoryValue::Unsigned(4))
        );
    }

    #[test]
    fn a_host_belief_expires_like_any_other() {
        let memory = Memory::new();

        apply_write(
            &MemoryValue::Bool(true),
            &memory,
            "flag".into(),
            MemoryTtl(2),
            MemoryTick(1),
        );

        assert_eq!(memory.read::<BoolSlot>("flag".into(), MemoryTick(2)), Some(true));
        assert_eq!(memory.read::<BoolSlot>("flag".into(), MemoryTick(3)), None);
    }
}
