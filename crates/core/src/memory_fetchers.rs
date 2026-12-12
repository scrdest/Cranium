/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! ContextFetchers that read an AI's memory.
//!
//! These are the consumers memories never had: each fetcher walks the beliefs of one slot type and
//! turns them into Contexts an ActionTemplate can take parameters from. A belief is offered only
//! while it is still live - an expired belief is not a belief, so it produces nothing.
//!
//! # Names
//!
//! Every fetcher registers under a `cranium::` name, which is what an ActionTemplate puts in its
//! data to say which values it wants. The name carries the value type, so nothing has to be
//! inferred from the Action: `ReadMemoryF32` yields `f32`s, `ReadMemoryString` yields `String`s.
//!
//! # One Context per belief, or one per item
//!
//! A plural fetcher reads a slot holding a list, and the two readings are both useful:
//!
//! - `ReadMemoryStringList` puts the whole list in one Context, for an Action that wants the set.
//! - `ReadMemoryStringListItems` puts each element in its own Context, for an Action that wants to
//!   consider the members one at a time.
//!
//! Both readings put the value in the Context itself: the whole-list fetcher carries a `Vec<T>`, the
//! per-item fetcher carries a single `T` per Context. The Context is the candidate parameter, so its
//! identity - not a key inside it - is what distinguishes one candidate from another.

use bevy::platform::prelude::Vec;
use bevy::prelude::*;

use crate::clock::CraniumClock;
use crate::context::Context;
use crate::context_fetchers::{
    AcceptsContextFetcherRegistrations, ContextFetcherInputs, ContextFetcherOutputs,
    ContextFetcherParams,
};
use crate::memories::{MemoryComponent, MemorySlotMarker, MemoryTick};
use crate::memory_slots::{
    BoolSlot, CraniumIdListSlot, CraniumIdSlot, F32Slot, F64Slot, I64Slot, StringListSlot, StringSlot,
    U64Slot,
};
use crate::reflectmap::markers::impls::{
    BoolMarker, CraniumIdListMarker, CraniumIdMarker, F32Marker, F64Marker, I64Marker, StringListMarker,
    StringMarker, U64Marker,
};
use crate::reflectmap::ReflectMap;
use crate::thread_safe_wrapper::ThreadSafeRef;
use crate::types::ReflectMapKey;

/// The key a fetcher puts its payload under when the Action does not name one.
///
/// A fetcher does not know the argument name the ActionSet author chose, so the Action names it
/// through its `context_fetcher_params` (`key`); this is what it falls back to.
const PAYLOAD_KEY: &str = "value";

/// The key this invocation was told to put its payload under.
fn payload_key(params: &ContextFetcherParams) -> String {
    params
        .get("key")
        .and_then(|value| value.as_text())
        .map(String::from)
        .unwrap_or_else(|| String::from(PAYLOAD_KEY))
}

/// The live beliefs of `slot` in this AI's memory, as (key, value) pairs.
fn beliefs_of<M: MemorySlotMarker>(
    memories: &Query<&MemoryComponent>,
    ai: Entity,
    now: MemoryTick,
) -> Vec<(ReflectMapKey, M::Base)> {
    let Ok(component) = memories.get(ai) else {
        return Vec::new();
    };

    let mut beliefs = Vec::new();

    for key in component.0.keys::<M>() {
        if let Some(value) = component.0.read::<M>(key.clone(), now) {
            beliefs.push((key, value));
        }
    }

    beliefs
}

/// One Context per belief, carrying that belief's value under the key it was stored under.
macro_rules! memory_fetcher {
    ($fn_name:ident, $slot:ty, $marker:ty) => {
        fn $fn_name(
            input: ContextFetcherInputs,
            memories: Query<&MemoryComponent>,
            clock: Res<CraniumClock>,
        ) -> ContextFetcherOutputs {
            let (ai, _pawn, params) = input.0;
            let now = MemoryTick(clock.tick());
            let key = payload_key(&params);
            let mut contexts = Vec::new();

            for (_key, value) in beliefs_of::<$slot>(&memories, ai, now) {
                let mut map = ReflectMap::default();

                map.insert::<$marker>(key.clone().into(), value);

                contexts.push(ThreadSafeRef::new(Context { map }));
            }

            contexts
        }
    };
}

/// One Context per item of every belief, for Actions that consider the members one at a time.
macro_rules! memory_item_fetcher {
    ($fn_name:ident, $slot:ty, $marker:ty) => {
        fn $fn_name(
            input: ContextFetcherInputs,
            memories: Query<&MemoryComponent>,
            clock: Res<CraniumClock>,
        ) -> ContextFetcherOutputs {
            let (ai, _pawn, params) = input.0;
            let now = MemoryTick(clock.tick());
            let key = payload_key(&params);
            let mut contexts = Vec::new();

            for (_key, items) in beliefs_of::<$slot>(&memories, ai, now) {
                for item in items {
                    let mut map = ReflectMap::default();

                    map.insert::<$marker>(key.clone().into(), item);

                    contexts.push(ThreadSafeRef::new(Context { map }));
                }
            }

            contexts
        }
    };
}

memory_fetcher!{read_memory_f32, F32Slot, F32Marker}
memory_fetcher!{read_memory_f64, F64Slot, F64Marker}
memory_fetcher!{read_memory_i64, I64Slot, I64Marker}
memory_fetcher!{read_memory_u64, U64Slot, U64Marker}
memory_fetcher!{read_memory_bool, BoolSlot, BoolMarker}
memory_fetcher!{read_memory_string, StringSlot, StringMarker}
memory_fetcher!{read_memory_string_list, StringListSlot, StringListMarker}
memory_fetcher!{read_memory_cranium_id, CraniumIdSlot, CraniumIdMarker}
memory_fetcher!{read_memory_cranium_id_list, CraniumIdListSlot, CraniumIdListMarker}

memory_item_fetcher!{read_memory_string_list_items, StringListSlot, StringMarker}
memory_item_fetcher!{read_memory_cranium_id_list_items, CraniumIdListSlot, CraniumIdMarker}

/// Registers every memory fetcher under its `cranium::` name.
pub fn register_memory_fetchers(app: &mut App) {
    app
    .register_context_fetcher(read_memory_f32, "cranium::ReadMemoryF32")
    .register_context_fetcher(read_memory_f64, "cranium::ReadMemoryF64")
    .register_context_fetcher(read_memory_i64, "cranium::ReadMemoryI64")
    .register_context_fetcher(read_memory_u64, "cranium::ReadMemoryU64")
    .register_context_fetcher(read_memory_bool, "cranium::ReadMemoryBool")
    .register_context_fetcher(read_memory_string, "cranium::ReadMemoryString")
    .register_context_fetcher(read_memory_string_list, "cranium::ReadMemoryStringList")
    .register_context_fetcher(read_memory_cranium_id, "cranium::ReadMemoryCraniumId")
    .register_context_fetcher(read_memory_cranium_id_list, "cranium::ReadMemoryCraniumIdList")
    .register_context_fetcher(read_memory_string_list_items, "cranium::ReadMemoryStringListItems")
    .register_context_fetcher(
        read_memory_cranium_id_list_items,
        "cranium::ReadMemoryCraniumIdListItems",
    )
    ;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memories::MemoryTtl;

    fn world_with_memory() -> (World, Entity) {
        let mut world = World::new();
        let ai = world.spawn_empty().id();

        world.entity_mut(ai).insert(MemoryComponent(
            crate::memories::Memory::new(),
        ));

        (world, ai)
    }

    /// A belief that has expired is not offered: a fetcher must not hand an Action something the AI
    /// no longer believes.
    #[test]
    fn only_live_beliefs_are_fetched() {
        let (mut world, ai) = world_with_memory();

        let memory = world.get::<MemoryComponent>(ai).unwrap().0.clone();
        memory.write::<F32Slot>("heat".into(), 0.5, MemoryTtl(2), MemoryTick(1));

        let mut query = world.query::<&MemoryComponent>();
        let memories = query.query(&world);

        assert_eq!(
            beliefs_of::<F32Slot>(&memories, ai, MemoryTick(2)).len(),
            1
        );
        assert!(beliefs_of::<F32Slot>(&memories, ai, MemoryTick(3)).is_empty());
    }

    /// An AI that was never told anything contributes no contexts rather than a default one.
    #[test]
    fn an_ai_with_no_memory_yields_nothing() {
        let mut world = World::new();
        let ai = world.spawn_empty().id();
        let mut query = world.query::<&MemoryComponent>();
        let memories = query.query(&world);

        assert!(beliefs_of::<F32Slot>(&memories, ai, MemoryTick(0)).is_empty());
    }

    /// The key an Action names wins over the default, which is what lets two Actions share one
    /// fetcher and disagree about what the value is called.
    #[test]
    fn the_payload_key_comes_from_the_action_params() {
        use crate::considerations::ParamValue;

        let unset = ContextFetcherParams::new(
            crate::types::CraniumKvMap::<String, ParamValue>::default(),
        );

        assert_eq!(payload_key(&unset), PAYLOAD_KEY);

        let mut map = crate::types::CraniumKvMap::<String, ParamValue>::default();
        map.insert(String::from("key"), ParamValue::from("target"));

        assert_eq!(payload_key(&ContextFetcherParams::new(map)), "target");
    }

    /// Every name an ActionTemplate may use has to exist, or the manifest validation fails with an
    /// unknown-fetcher error at load rather than at decision time.
    #[test]
    fn every_fetcher_registers_under_its_name() {
        let mut app = App::new();

        register_memory_fetchers(&mut app);

        let map = app
            .world()
            .resource::<crate::context_fetchers::ContextFetcherKeyToSystemMap>();

        for name in [
            "cranium::ReadMemoryF32",
            "cranium::ReadMemoryF64",
            "cranium::ReadMemoryI64",
            "cranium::ReadMemoryU64",
            "cranium::ReadMemoryBool",
            "cranium::ReadMemoryString",
            "cranium::ReadMemoryStringList",
            "cranium::ReadMemoryCraniumId",
            "cranium::ReadMemoryCraniumIdList",
            "cranium::ReadMemoryStringListItems",
            "cranium::ReadMemoryCraniumIdListItems",
        ] {
            assert!(map.mapping.contains_key(name), "missing {}", name);
        }
    }
}
