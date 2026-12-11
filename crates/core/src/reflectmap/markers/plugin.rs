/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Basic marker types that allow you to store essential types (integers from 8- to 128-bit, 
//! floats both single and double precision, strings, etc.) in ReflectMaps. 
//! 
//! All markers defined here use a "Cranium" prefix as the NAME to minimize the risk of 
//! collisions with any custom types you may want to define in your own code.
//! 
//! This is intended as a convenience to save you time on boilerplate marker definitions; 
//! it is NOT guaranteed to be exhaustive. Note that the `Entity` marker IS provided, but 
//! treat it with care: ReflectMaps can be serialized and deserialized, and a raw `Entity` 
//! handle inside a saved map is a stale-reference footgun (the handle will not mean the 
//! same thing after a reload, if it resolves at all). Prefer an application-level ID type 
//! of your own for anything that may outlive the session.
//! 
//! The interface of the ReflectMapTypeMarker trait you need to implement for any custom type 
//! is (by design) very simple, so if you need anything added, you should be able to do so without 
//! much hassle. Just make sure you register the added marker type with your app (the easiest way 
//! to do that being the app.register_map_marker::<T>() added by the RegisterReflectMapMarker trait).
//! 
//! This is exposed as a Bevy Plugin, so you can opt-out of having these registered if, 
//! for whatever reason, you do not want to have them defined in your application.

use bevy::app::{App, Plugin};
use crate::reflectmap::registry::RegisterReflectMapMarker;
use super::impls::*;


/// A [`Plugin`] that registers a wide array of [`ReflectMapTypeMarker`]s for 
/// common simple Rust types for you into your [`App`].
/// 
/// This includes all stable signed and unsigned integers including [`usize`]/[`isize`], 
/// [`f32`] and [`f64`], [`bool`], [`()`], [`CraniumCow`] strings and regular [`String`]s.
/// 
/// To use, simply add with [`App::add_plugins()`] in your Bevy app build 
/// (or inside another Bevy [`Plugin`]).
pub struct BasicReflectTypemarkersPlugin;

impl Plugin for BasicReflectTypemarkersPlugin {
    fn build(&self, app: &mut App) {
        app
        .register_map_marker::<UnitMarker>()
        .register_map_marker::<BoolMarker>()
        .register_map_marker::<U8Marker>()
        .register_map_marker::<I8Marker>()
        .register_map_marker::<U16Marker>()
        .register_map_marker::<I16Marker>()
        .register_map_marker::<U32Marker>()
        .register_map_marker::<I32Marker>()
        .register_map_marker::<U64Marker>()
        .register_map_marker::<I64Marker>()
        .register_map_marker::<U128Marker>()
        .register_map_marker::<I128Marker>()
        .register_map_marker::<UsizeMarker>()
        .register_map_marker::<IsizeMarker>()
        .register_map_marker::<F32Marker>()
        .register_map_marker::<F64Marker>()
        .register_map_marker::<StringMarker>()
        .register_map_marker::<CraniumCowStrMarker>()
        .register_map_marker::<EntityMarker>()
        .register_map_marker::<EntityListMarker>()
        .register_map_marker::<StringListMarker>()
        ;
    }
}

