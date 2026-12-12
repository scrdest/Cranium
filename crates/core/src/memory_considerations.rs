/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! Considerations that score an AI's memory.
//!
//! Where the fetchers turn beliefs into Contexts an Action can take parameters from, these turn a
//! belief into a score directly. They exist for the common case: an AI judging an Action by a number
//! it remembers - how close the threat was, how much health it had left, how many enemies it saw.
//!
//! # Parameters
//!
//! - `key` - the memory key to read. Required: without it there is nothing to score, so the
//!   Consideration returns `None` rather than inventing a value.
//! - `default` - the score to use when the AI holds no live belief under that key. Optional, and
//!   `0.0` when absent.
//!
//! The score is the believed value itself, passed through the ActionSet's curve like any other raw
//! score. That makes the author responsible for choosing a curve that maps the value's range - which
//! is right, because only the ActionSet knows whether "40" means forty metres or forty degrees.
//!
//! A belief past its deadline is not a belief: the default is used instead, exactly as if the AI had
//! never been told.

use alloc::string::String;

use bevy::prelude::*;

use crate::clock::CraniumClock;
use crate::considerations::{
    AcceptsConsiderationRegistrations, ConsiderationInputs, ConsiderationOutputs, ConsiderationParams,
    ParamValue,
};
use crate::memories::{get_memory, MemoryComponent, MemoryTick};
use crate::memory_slots::{BoolSlot, CraniumIdListSlot, F32Slot, F64Slot, I64Slot, U64Slot};

/// The parameter naming the memory key to read.
const KEY_PARAM: &str = "key";

/// The parameter naming the score to use when there is no live belief.
const DEFAULT_PARAM: &str = "default";

/// The text of a named parameter, if the ActionSet supplied one as text.
fn param_text(params: &ConsiderationParams, name: &str) -> Option<String> {
    params.get(name).and_then(|value| value.as_text()).map(String::from)
}

/// The number a named parameter names, if the ActionSet supplied one as a number or a flag.
fn param_score(params: &ConsiderationParams, name: &str) -> Option<f32> {
    match params.get(name)? {
        ParamValue::Int(value) => Some(*value as f32),
        ParamValue::Float(value) => Some(*value),
        ParamValue::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        ParamValue::Text(_) => None,
    }
}

/// Scores an Action by the number this AI remembers under the Action's `key`.
macro_rules! memory_consideration {
    ($fn_name:ident, $slot:ty, $conv:expr) => {
        fn $fn_name(
            input: ConsiderationInputs,
            memories: Query<&MemoryComponent>,
            clock: Res<CraniumClock>,
        ) -> ConsiderationOutputs {
            let (ai, _pawn, _context, _template, params) = input.0;
            let key = param_text(&params, KEY_PARAM)?;
            let default = param_score(&params, DEFAULT_PARAM).unwrap_or(0.0);
            let now = MemoryTick(clock.tick());
            let memory = memories.get(ai).ok();

            Some(get_memory::<$slot>(memory, key, now).map_or(default, $conv))
        }
    };
}

/// Scores an Action by how long the list this AI remembers under the Action's `key` is.
macro_rules! memory_length_consideration {
    ($fn_name:ident, $slot:ty) => {
        fn $fn_name(
            input: ConsiderationInputs,
            memories: Query<&MemoryComponent>,
            clock: Res<CraniumClock>,
        ) -> ConsiderationOutputs {
            let (ai, _pawn, _context, _template, params) = input.0;
            let key = param_text(&params, KEY_PARAM)?;
            let default = param_score(&params, DEFAULT_PARAM).unwrap_or(0.0);
            let now = MemoryTick(clock.tick());
            let memory = memories.get(ai).ok();

            Some(get_memory::<$slot>(memory, key, now).map_or(default, |items| items.len() as f32))
        }
    };
}

memory_consideration!{memory_f32, F32Slot, |value: f32| value}
memory_consideration!{memory_f64, F64Slot, |value: f64| value as f32}
memory_consideration!{memory_i64, I64Slot, |value: i64| value as f32}
memory_consideration!{memory_u64, U64Slot, |value: u64| value as f32}
memory_consideration!{memory_bool, BoolSlot, |value: bool| if value { 1.0 } else { 0.0 }}
memory_length_consideration!{memory_cranium_id_list_length, CraniumIdListSlot}

/// Registers every memory Consideration under its `cranium::` name.
pub fn register_memory_considerations(app: &mut App) {
    app
    .register_consideration(memory_f32, "cranium::MemoryF32")
    .register_consideration(memory_f64, "cranium::MemoryF64")
    .register_consideration(memory_i64, "cranium::MemoryI64")
    .register_consideration(memory_u64, "cranium::MemoryU64")
    .register_consideration(memory_bool, "cranium::MemoryBool")
    .register_consideration(
        memory_cranium_id_list_length,
        "cranium::MemoryCraniumIdListLength",
    )
    ;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CraniumKvMap;

    fn params_of(pairs: &[(&str, ParamValue)]) -> ConsiderationParams {
        let mut map = CraniumKvMap::<String, ParamValue>::default();

        for (name, value) in pairs {
            map.insert(String::from(*name), value.clone());
        }

        ConsiderationParams::new(map)
    }

    #[test]
    fn the_key_parameter_is_read_as_text() {
        let params = params_of(&[("key", ParamValue::from("threat"))]);

        assert_eq!(param_text(&params, KEY_PARAM), Some(String::from("threat")));
        assert_eq!(param_text(&params, DEFAULT_PARAM), None);
    }

    /// A default may be authored as any small literal, because an ActionSet author should not have
    /// to care which of the three numeric spellings the type happens to want.
    #[test]
    fn a_default_may_be_a_number_or_a_flag() {
        assert_eq!(param_score(&params_of(&[("default", ParamValue::from(2i64))]), "default"), Some(2.0));
        assert_eq!(param_score(&params_of(&[("default", ParamValue::from(0.5f32))]), "default"), Some(0.5));
        assert_eq!(param_score(&params_of(&[("default", ParamValue::from(true))]), "default"), Some(1.0));
    }

    /// Text is not a score. Silently parsing it would hide an authoring mistake behind a plausible
    /// number; falling back to the caller's default makes the mistake visible as the default score.
    #[test]
    fn a_text_default_is_not_a_score() {
        assert_eq!(param_score(&params_of(&[("default", ParamValue::from("3"))]), "default"), None);
    }

    #[test]
    fn every_consideration_registers_under_its_name() {
        let mut app = App::new();

        register_memory_considerations(&mut app);

        let map = app
            .world()
            .resource::<crate::considerations::ConsiderationKeyToSystemMap>()
        ;

        for name in [
            "cranium::MemoryF32",
            "cranium::MemoryF64",
            "cranium::MemoryI64",
            "cranium::MemoryU64",
            "cranium::MemoryBool",
            "cranium::MemoryCraniumIdListLength",
        ] {
            assert!(map.mapping.contains_key(name), "missing {}", name);
        }
    }
}
