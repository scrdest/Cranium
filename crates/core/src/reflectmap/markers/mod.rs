//! Basic marker types that allow you to store essential types (integers from 8- to 128-bit, 
//! floats both single and double precision, strings, etc.) in ReflectMaps. 
//! 
//! All markers defined here use a "Cranium" prefix as the NAME to minimize the risk of 
//! collisions with any custom types you may want to define in your own code.
//! 
//! This is intended as a convenience to save you time on boilerplate marker definitions; 
//! it is NOT guaranteed to be exhaustive, and in particular, Bevy's `Entity` type is very 
//! deliberately not included - ReflectMaps can be serialized and deserialized, and using 
//! Entity in this scenario is a potential footgun, so having to define this yourself is 
//! a guardrail against users who may not understand the risks.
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
