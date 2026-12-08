/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! ActionSets - bundles of Actions, typically all the affordances of a SmartObject or an NPC.

use bevy::prelude::*;
use crate::{actions::ActionTemplate, types::ThreadSafeRef};

#[cfg(feature = "actionset_loader")]
use serde::{Serialize, Deserialize};

/// This is the purely technical bridge between a SerDe-friendly storage format
/// and the more efficient runtime representation (using fat pointers etc.)
/// 
/// This *is* the storage shape, so it derives plain `Serialize`/`Deserialize`. The
/// `serde(from/into)` conversion belongs on [`ActionSet`], which is what the loaders hand out;
/// repeating it here would make these derives call themselves, and a self-referential
/// `Deserialize` is an infinite recursion rather than a compile error.
/// 
/// The wire name is `ActionSet`, not `ActionSetRaw`: this type is an implementation detail of the
/// conversion, and RON checks struct names against what the deserializer was asked for - so an
/// ActionSet written to a RON file has to read back as one.
#[derive(Debug, Clone, Reflect)]
#[cfg_attr(
    any(feature = "actionset_loader"), 
    derive(Serialize, Deserialize), 
    serde(rename = "ActionSet")
)]
pub struct ActionSetRaw {
    name: String,
    actions: crate::types::CraniumList<ActionTemplate>,
}

#[derive(Debug, Clone, Reflect)]
#[cfg_attr(
    any(feature = "actionset_loader"), 
    derive(Serialize, Deserialize, Asset), 
    serde(from = "ActionSetRaw", into = "ActionSetRaw")
)]
pub struct ActionSet {
    pub name: String,
    pub actions: crate::types::CraniumList<ThreadSafeRef<ActionTemplate>>,
}

impl ActionSet {
    /// Construct an ActionSet from a name and a list of ActionTemplate values (refcounted)
    pub fn new<IS: Into<String>>(name: IS, actions: crate::types::CraniumList<ThreadSafeRef<ActionTemplate>>) -> Self {
        Self {
            name: name.into(),
            actions: actions,
        }
    }

    /// Construct an ActionSet from a name and a list of raw ActionTemplate values (non-refcounted, owned)
    pub fn new_raw<IS: Into<String>>(name: IS, actions: crate::types::CraniumList<ActionTemplate>) -> Self {
        Self {
            name: name.into(),
            actions: actions.into_iter().map(|act| ThreadSafeRef::new_from_ref(act.into())).collect(),
        }
    }
}

impl From<ActionSetRaw> for ActionSet {
    /// Promotes the serialized form into runtime state, filling in any id the content omitted.
    /// 
    /// This is the only place the two representations meet, which makes it the only place a
    /// missing id can be repaired before anything downstream resolves one.
    fn from(value: ActionSetRaw) -> Self {
        Self {
            name: value.name,
            actions: value
                .actions
                .into_iter()
                .map(|mut act| {
                    act.ensure_id();

                    ThreadSafeRef::new_from_ref(act.into())
                })
                .collect(),
        }
    }
}

impl From<ActionSet> for ActionSetRaw {
    fn from(value: ActionSet) -> Self {
        Self {
            name: value.name,
            actions: value.actions.into_iter().map(|act| act.wrapped.as_ref().clone()).collect()
        }
    }
}
