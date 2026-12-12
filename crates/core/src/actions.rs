/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Actions and ActionTemplates. Action = ActionTemplate + Context (from a ContextFetcher).
//! 
//! An Action is the ultimate output of the AI engine - it is largely what it sounds like, 
//! a generic behavior of some sort, for example moving, attacking, using items, etc., 
//! possibly taking multiple ticks to conclude (as opposed to a one-off trigger only).
//! 
//! The first caveat is that Actions are independent of their implementation - AI code cares 
//! not about how you implement your movement or combat systems, an Action is merely a request 
//! to run some code that will implement it properly (with hooks to signal when it's done running).
//! 
//! The second caveat is that we are not necessarily only talking about individual NPCs!
//!  
//! A single AI can be the 'brain' of a single NPC, but we can also have 'Commander' AIs 
//! driving whole teams or crowds, 'Director' AIs whose target (Pawn) is 'the game world'
//! (e.g. running spawners, or coordinating other AIs goals to drive story progression), 
//! and conversely, a single NPC or Faction can be run by multiple AIs working together.
//! 
//! An Action is composed of two parts: an ActionTemplate and an ActionContext. 
//! 
//! You can think of that as 'function' and 'parameters', more or less - the 
//! Template represents a capability, e.g. the ability to pick up items, while the 
//! Context represents what we're doing it *to* (e.g. which item to pick up). 
//! 
//! An Action will usually have multiple possible available Contexts to choose from. 
//! 
//! This is the core problem AI solves - given all ActionTemplates and all Contexts 
//! available for them at a given moment, which combination to choose for execution?
use bevy::prelude::*;

#[cfg(any(feature = "actionset_loader"))]
use serde::{Serialize, Deserialize};

use crate::considerations::ConsiderationData;
use crate::types::{self, ActionContextRef, CraniumKvMap, CraniumList};
use crate::identifiers::{ContextFetcherIdentifier};

pub type ActionKey = String;

/// An Action is effectively an ActionTemplate + a selected ActionContext. 
#[derive(Clone, Reflect, Debug)]
pub struct Action {
    pub name: String,
    pub context: ActionContextRef,
    pub action_key: ActionKey,
}

#[derive(Clone, Reflect, Debug)]
pub struct ScoredAction {
    /// 
    pub action: Action,
    pub score: types::ActionScore,
}

/// Where a template definition came from.
/// 
/// Distinct from [`ActionId`](crate::identifiers::ActionId), which names the Action: this says
/// which ActionSet published that definition, so a decision can be traced back to its source.
/// Baked in by the raw bridge, which is the only stage that knows the parent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActionSetOrigin {
    /// The name of the ActionSet, which is also the key it is stored under.
    pub action_set: String,

    /// The pack its ids declare, if they declare one.
    pub pack: Option<String>,
}


/// An ActionTemplate is a 'partial' Action (in the sense of a partial function).
/// It represents an abstract activity an AI may undertake without a specific target.
/// 
/// For example, OpenDoor is an ActionTemplate - it becomes an Action when we specify 
/// WHICH door to open, which we'll refer to by the quasi-generic syntax `OpenDoor<SomeDoor>`. 
/// 
/// The square-bracketed value(s) are what the library calls an ActionContext.
/// 
/// In total, an ActionTemplate is: 
/// 1) a String key identifying the Action executor e.g. 'OpenDoorHandler'.
/// 2) a String key identifying a System that returns possible Contexts (e.g. 'GetAdjacentDoors').
/// 3) a sequence of Consideration System String keys that will be used to score all of these (e.g. ['DistanceToPawn']).
/// 4) a Priority multiplier for the final score to make certain activities intrinsically higher priority (e.g. 1.5).
#[derive(Debug, Clone, Reflect)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActionTemplate {
    // 
    // name = identifier. Two ActionTemplates may share the same function (as an implementation detail), 
    //                    but represent very different logical activities. This helps AI designers not go mad.

    /// Human-readable identifier of the Action; as a general rule, should be 
    pub name: String, 

    /// 
    #[cfg_attr(any(feature = "actionset_loader"), serde(rename="context_fetcher"))]
    pub context_fetcher_name: ContextFetcherIdentifier,

    /// Parameters this Action passes to its ContextFetcher, keyed by name.
    /// 
    /// A ContextFetcher otherwise sees only the AI and its Pawn, so this is how an ActionSet tunes
    /// one without the library knowing what that fetcher reads.
    #[cfg_attr(any(feature = "actionset_loader"), serde(default, with = "crate::considerations::params_serde"))]
    #[cfg_attr(feature = "schema", schemars(with = "alloc::collections::BTreeMap<String, crate::considerations::ParamValue>"))]
    pub context_fetcher_params: crate::context_fetchers::ContextFetcherParams,

    /// Pack-qualified identity of this Action, e.g. `ruin:burn_mill`.
    /// 
    /// `name` is prose for humans and `action_key` names the Rust handler, so neither identifies
    /// a *definition* of an Action; this is the handle anything that cites one uses. Authored ids
    /// are validated at load, and an ActionSet that predates ids derives its own from the name
    /// via [`ActionId::from_name`](crate::identifiers::ActionId::from_name).
    #[cfg_attr(any(feature = "actionset_loader"), serde(default))]
    pub id: crate::identifiers::ActionId,
    pub considerations: CraniumList<ConsiderationData>,
    pub priority: types::ActionScore,
    pub action_key: ActionKey,
    // AI LODs: 
    pub lod_min: Option<types::AiLodLevelPrimitive>,
    pub lod_max: Option<types::AiLodLevelPrimitive>,

    /// Declares that this Action's Context carries a single value, so consumers may take a cheaper 
    /// single-value path for it instead of walking a keyed map.
    /// 
    /// This is an OPT-IN assertion, not an inference: it is the Action author saying "this context 
    /// has exactly one slot, and I accept the cheaper representation". Consumers that honour it take 
    /// responsibility for the claim, much like an opt-in compiler flag. Cranium never trusts it 
    /// blindly — if the declaration does not hold at encode time (several slots, a dropped slot, a 
    /// value with no faithful text form) it falls back to the full keyed representation and flags 
    /// the mismatch rather than emitting a misleading payload.
    /// 
    /// Defaults to `false`, so existing ActionSets are unaffected and `Multi` stays the default.
    #[cfg_attr(any(feature = "actionset_loader"), serde(default))]
    pub single_valued_context: bool,

    /// The ActionSet this template was loaded from.
    /// 
    /// Excluded from reflection: it is derived provenance, not authored content, and it would
    /// otherwise show up in every diff of the asset.
    #[reflect(ignore)]
    #[cfg_attr(any(feature = "actionset_loader"), serde(skip))]
    pub origin: Option<ActionSetOrigin>,
}

impl ActionTemplate {
    pub fn new<
        INS: Into<String>,
        CFN: Into<ContextFetcherIdentifier>,
        IAK: Into<String>,
    >(
        name: INS,
        context_fetcher_name: CFN,
        considerations: CraniumList<ConsiderationData>,
        priority: types::ActionScore, 
        action_key: IAK, 
        lod_min: Option<types::AiLodLevelPrimitive>,
        lod_max: Option<types::AiLodLevelPrimitive>,
    ) -> Self {
        let name: String = name.into();
        let id = crate::identifiers::ActionId::from_name(name.as_str());

        Self {
            name: name,
            id: id,
            context_fetcher_name: context_fetcher_name.into(),
            context_fetcher_params: crate::thread_safe_wrapper::ThreadSafeRef::new(
                crate::types::CraniumKvMap::default(),
            ),
            considerations: considerations,
            priority: priority,
            action_key: action_key.into(),
            lod_min: lod_min,
            lod_max: lod_max,
            single_valued_context: false,
            origin: None,
        }
    }

    /// Replaces this Action's derived id with an authored one.
    /// 
    /// Authored ids are `pack:name`. The derived one is a slug of the human-readable name, which
    /// is only adequate as a legacy fallback: distinct names can slug to the same value.
    pub fn with_id<AI: Into<crate::identifiers::ActionId>>(mut self, id: AI) -> Self {
        self.id = id.into();
        self
    }

    /// Records where this template came from.
    pub fn with_origin(mut self, origin: ActionSetOrigin) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Fills in a missing id from this Action's name.
    /// 
    /// Content authored before ids existed deserializes with an empty id, so the raw bridge calls
    /// this to keep those ActionSets loading with a stable - if unscoped - identity. An id that
    /// is already present is left alone: authored content always wins over derivation.
    pub fn ensure_id(&mut self) {
        if self.id.is_empty() {
            self.id = crate::identifiers::ActionId::from_name(self.name.as_str());
        }
    }

    /// Opts this Action into the single-value fast path for its Context.
    /// 
    /// Only do this if the ContextFetcher this Action uses fills exactly one slot: the assertion is 
    /// trusted by consumers, and a violated one costs a fallback at encode time.
    pub fn with_single_valued_context(mut self) -> Self {
        self.single_valued_context = true;
        self
    }

    /// Attaches one parameter for this Action's ContextFetcher.
    /// 
    /// Same shape as [`ConsiderationData::with_param`], so an ActionSet tunes a fetcher and a
    /// Consideration the same way.
    pub fn with_context_fetcher_param<
        KS: Into<String>,
        PV: Into<crate::considerations::ParamValue>,
    >(
        mut self,
        key: KS,
        value: PV,
    ) -> Self {
        let mut params = crate::types::CraniumKvMap::<
            String,
            crate::considerations::ParamValue,
        >::default();

        for (name, existing) in self.context_fetcher_params.iter() {
            params.insert(name.clone(), existing.clone());
        }

        params.insert(key.into(), value.into());
        self.context_fetcher_params = crate::thread_safe_wrapper::ThreadSafeRef::new(params);
        self
    }

    /// Checks if this template should be processed at a given LOD.
    pub fn is_within_lod_range(&self, lod: &Option<crate::lods::AILevelOfDetailValue>) -> bool {
        let qry_lod = lod.map(|lv| lv.to_primitive()).unwrap_or(crate::lods::LOD_NORMAL);
        let min = self.lod_min.unwrap_or(crate::lods::LOD_ELEVATED);
        let max = self.lod_max.unwrap_or(crate::lods::LOD_MINIMAL);
        qry_lod >= min && qry_lod <= max
    }
}

impl core::hash::Hash for ActionTemplate {
    /// ActionTemplates are equal if their Id, Name and ActionKey are equal.
    /// All three are hashable, so we'll use them for hash keys as well.
    /// 
    /// The Id carries the identity; the Name and ActionKey are included so that a definition that
    /// is retitled or re-handled is treated as a different template rather than merged with the
    /// old one. Note that you may need to look up the canonical values of other fields from an
    /// Asset or w/e.
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.name.hash(state);
        self.action_key.hash(state);
    }
}

impl PartialEq for ActionTemplate {
    /// ActionTemplates are equal if their Id, Name and ActionKey are equal.
    /// 
    /// Strictly the Id alone identifies a definition; Name and ActionKey are folded in because a
    /// template that has been retitled or re-handled is a new definition, not the same one.
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.name == other.name && self.action_key == other.action_key
    }
}

impl Eq for ActionTemplate {}

/// Convenience type-alias for the input type required from an ActionHandler. 
pub type ActionHandlerInputs = (
    types::AiEntity,
    types::PawnEntityRef,
    types::ActionContextRef,
);

/// Convenience type-alias for the output type required from an ActionHandler. 
pub type ActionHandlerOutputs = ();

/// Convenience type-alias for register-able ActionHandlers
pub type ActionHandlerFn = dyn Send + Sync + FnMut(ActionHandlerInputs, Commands) -> ();

/// A 'guardrail' trait for Events that trigger your Action logic. 
/// 
/// This trait is not used as an actual bound in any Cranium code; 
/// the point of it is to give you an interface which, once implemented, 
/// will ensure you've got the basics covered for working with Actions 
/// and a solid base for building simple ActionHandler functions quickly.
pub trait ActionTriggerEvent: Event {
    /// The event should be buildable from just the standardized inputs.
    fn build_from_action_handler_inputs(inputs: ActionHandlerInputs) -> Self;

    /// The event should be buildable and triggerable in an ActionHandler function. 
    /// 
    /// The simplest impl is `commands.trigger(Self::build_from_action_handler_inputs(inputs))`, 
    /// but there's some extra bounds on Triggers that made it impossible to provide out of the box. 
    fn trigger_from_action_handler(inputs: ActionHandlerInputs, commands: Commands);
}

/// A thin wrapper over an ActionHandler function.
pub struct ActionPickCallback(Box<ActionHandlerFn>);

impl ActionPickCallback {
    pub fn new<F: Send + Sync + FnMut(ActionHandlerInputs, Commands) -> () + 'static>(func: F) -> Self {
        Self(Box::new(func))
    }

    pub fn call(&mut self, inputs: ActionHandlerInputs, commands: Commands) {
        self.0(inputs, commands)
    }
}

impl<F: 'static + Send + Sync + FnMut(ActionHandlerInputs, Commands)> From<F> for ActionPickCallback {
    fn from(value: F) -> Self {
        Self::new(value)
    }
}

#[derive(Default, Resource)]
pub struct ActionHandlerKeyToSystemMap {
    pub mapping: CraniumKvMap<
        types::ActionKey, 
        ActionPickCallback,
    >
}


/// Something that allows us to register a ActionHandler to the World. 
/// 
/// Note that for convenience, the first registration attempt 
/// will initialize *an empty registry* if one does not exist yet, so
/// you don't need to use `app.initialize_resource::<UtilityCurveRegistry>()` 
/// unless you want to be explicit about it.
pub trait AcceptsActionHandlerRegistrations {
    fn register_action_handler<
        ITF: Into<ActionPickCallback>, 
        IS: Into<String>,
    >(
        &mut self, 
        trigger_fn: ITF, 
        key: IS,
    ) -> &mut Self;
}

impl AcceptsActionHandlerRegistrations for App {
    fn register_action_handler<
        ITF: Into<ActionPickCallback>, 
        IS: Into<String>,
    >(
        &mut self, 
        trigger_fn: ITF, 
        key: IS,
    ) -> &mut Self{
        self.world_mut().register_action_handler(trigger_fn, key);
        self
    }
}

impl AcceptsActionHandlerRegistrations for World {
    fn register_action_handler<
        ITF: Into<ActionPickCallback>, 
        IS: Into<String>,
    >(
        &mut self, 
        trigger_fn: ITF, 
        key: IS,
    ) -> &mut Self {
        let system_key: ActionKey = key.into();
        let callback = trigger_fn.into();

        // Registration is adjudicated before the insert: the tier each key claims decides whether
        // this one may take it, so the loser is named in the log rather than silently ejecting.
        #[allow(unused_variables)]
        let (allowed, tier, existing) = crate::identifiers::adjudicate_key_claim(
            self,
            crate::identifiers::RegistryKind::ActionHandlers,
            system_key.as_str(),
        );

        if !allowed {
            #[cfg(feature = "logging")]
            bevy::log::warn!(
                "Rejected registration for key {:?}: {:?} is outranked by {:?}.",
                system_key, tier, existing
            );

            return self;
        }


        let mut system_registry = self.get_resource_or_init::<ActionHandlerKeyToSystemMap>();
        let old = system_registry.mapping.insert(
            system_key.to_owned(), 
            callback
        );
        match old {
            None => {},
            Some(_) => {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "Detected a key collision for key {:?}. Ejecting previous registration...",
                    system_key
                );
            } 
        }
        self
    }
}

pub struct ActionHandlerPlugin;

impl Plugin for ActionHandlerPlugin {
    fn build(&self, app: &mut App) {
        app
            // Technically unnecessary, but will give users saner error messages if we pre-initialize:
            .init_resource::<ActionHandlerKeyToSystemMap>()
        ;
    }
}
