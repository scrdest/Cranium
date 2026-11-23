//! A *Context* is one of the key foundational concepts in IAUS Utility (and therefore, in Cranium).
//! 
//! Where an ActionTemplate represents the Verb, such as "Attack" or "Heal" or "OpenDoor" or "UseItem", 
//! the Context supplies the Nouns - who/where/with what/etc. - the friendly healed, the door opened, the 
//! item used.
//! 
//! A Context may have zero or more items in it - some Actions do not require any extra details, while some 
//! require multiple (e.g. OpenDoorWithKey - we may have to consider both multiple doors AND multiple keys).
//! 
//! A simple analogy is that what an `Action` is to a *function*, the `Context` is to function *parameters*.
//! 
//! In practical terms, a Context is a [`ReflectMap`] - i.e. a `HashMap` of heterogenous values. 
//! 
//! Like a normal `HashMap`, you access it by querying a key and get back an Option<&T> - which may be None 
//! if the key is not populated.
//! 
//! Unlike a normal Rust `HashMap`, the key consists of two pieces - a type-marker + a slot key. 
//! The latter is your standard hashmap key; the former is a [`ReflectMapTypeMarker`] impl that 
//! declares what type the value stored is - for example, a fieldless StringMarker struct marking 
//! the value as being a [`String`] (go figure), or an Int8Marker marking it as an [`i8`].
//! 
//! These are designed to be fully extensible - you can and most likely should define custom impls 
//! for your own custom value types and the map will handle it for you. 
//! 
//! See [`ReflectMap`] for more details on that.
//! 
//! Aside from the type wizardry, if you ever saw Python's `**kwargs` in action, you will recognize this 
//! as pretty much the exact same pattern.
 
use crate::reflectmap::*;
use bevy::prelude::*;


#[repr(C)]
#[derive(Debug, Clone, TypePath)]
pub struct Context {
    pub map: ReflectMap
}

