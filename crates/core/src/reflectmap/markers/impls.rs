/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! The actual implementations for basic, universally-useful types.

use bevy::ecs::entity::Entity;
use bevy::{platform::prelude::*, reflect::TypePath};
use crate::ids::CraniumId;
use crate::reflectmap::runtime::ReflectMapTypeMarker;
use crate::types::*;

macro_rules! cranium_builtin_simple_type_marker {
    ($typename:ident, $ty:ty) => {
        #[doc = concat!(
            "A ReflectMap type marker indicating the associated stored value is of type [`", 
            stringify!($ty),
            "`]. Its [`ReflectMapMarkerRegistry`] name is `",
            concat!("Cranium", stringify!($typename)),
            "`. ",
        )]
        #[derive(Clone, TypePath)]
        pub struct $typename;

        impl ReflectMapTypeMarker for $typename {
            type Value = $ty;
            const NAME: &'static str = concat!("Cranium", stringify!($typename));
        }
    }
}

// Generate markers for basic Rust types
cranium_builtin_simple_type_marker!{UnitMarker, ()}
cranium_builtin_simple_type_marker!{BoolMarker, bool}
cranium_builtin_simple_type_marker!{U8Marker, u8}
cranium_builtin_simple_type_marker!{I8Marker, i8}
cranium_builtin_simple_type_marker!{U16Marker, u16}
cranium_builtin_simple_type_marker!{I16Marker, i16}
cranium_builtin_simple_type_marker!{U32Marker, u32}
cranium_builtin_simple_type_marker!{I32Marker, i32}
cranium_builtin_simple_type_marker!{U64Marker, u64}
cranium_builtin_simple_type_marker!{I64Marker, i64}
cranium_builtin_simple_type_marker!{U128Marker, u128}
cranium_builtin_simple_type_marker!{I128Marker, i128}
cranium_builtin_simple_type_marker!{UsizeMarker, usize}
cranium_builtin_simple_type_marker!{IsizeMarker, isize}
cranium_builtin_simple_type_marker!{F32Marker, f32}
cranium_builtin_simple_type_marker!{F64Marker, f64}

// More complex standard types
cranium_builtin_simple_type_marker!{StringMarker, String}
cranium_builtin_simple_type_marker!{CraniumCowStrMarker, CraniumCow<'static, str>}

// Common Bevy types
cranium_builtin_simple_type_marker!{EntityMarker, Entity}

// Collections of the above. A marker names one concrete type, so a list needs its own: a
// `Vec<Entity>` and a `Vec<String>` are different storage shapes with different values inside.
cranium_builtin_simple_type_marker!{EntityListMarker, Vec<Entity>}
cranium_builtin_simple_type_marker!{StringListMarker, Vec<String>}
cranium_builtin_simple_type_marker!{CraniumIdMarker, CraniumId}
cranium_builtin_simple_type_marker!{CraniumIdListMarker, Vec<CraniumId>}
