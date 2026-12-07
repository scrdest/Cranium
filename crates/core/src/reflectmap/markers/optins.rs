/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! "Template" markers for generic types that you need to opt into for your own Apps.
//! 
//! Every distinct combination of generic types needs to be registered into the App; 
//! it's obviously not possible to register every possible type upfront and it would 
//! be insanely wasteful to even try - that's why you have to add those in yourself.
//! 
//! Simply grab the type from here and the RegisterReflectMapMarker trait and call
//! `app.register_map_marker::<T>()` in your App builder.
 
use crate::reflectmap::runtime::ReflectMapTypeMarker;
use crate::types::*;

/// A marker 'template' for Cranium's standard K/V hashmaps, whatever those are.
/// You can copy this for other HashMap implementations (or with tweaks for other maps like BTrees).
/// 
/// Example registration in your App builder/Plugin trait's `build()`:
/// 
/// `app.register_map_marker::<CraniumKvMapMarker::<u8, String>>();`
#[derive(Clone, bevy::reflect::TypePath)]
pub struct CraniumKvMapMarker<
    K: bevy::reflect::Reflect,
    V: bevy::reflect::Reflect,
> {
    key_type: core::marker::PhantomData<K>,
    value_type: core::marker::PhantomData<V>,
}

impl<
    K: bevy::reflect::GetTypeRegistration + bevy::reflect::TypePath + bevy::reflect::FromReflect + bevy::reflect::Typed + Clone + Eq + core::hash::Hash,
    V: bevy::reflect::GetTypeRegistration + bevy::reflect::TypePath + bevy::reflect::FromReflect + bevy::reflect::Typed + Clone,
> ReflectMapTypeMarker for CraniumKvMapMarker<K, V> {
    type Value = CraniumKvMap<K, V>;
    const NAME: &'static str = concat!("CraniumKvMapMarker ", stringify!(K), ":", stringify!(V));
}
