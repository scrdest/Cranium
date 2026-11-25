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

pub mod impls;
pub mod plugin;
pub mod optins;

// Convenience reexports. Optins left as a module to clarify they need extra attention.
pub use impls::*;
pub use plugin::BasicReflectTypemarkersPlugin;
