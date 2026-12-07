/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! The values used by the Action Runtime to track the state of AI Actions.

use bevy::prelude::*;
use bevy::{platform::collections::Equivalent, reflect::Reflect};

use crate::{types, action_runtime::{ActionTracker, ActionTrackerState, AiActionTrackers}};

#[cfg(any(feature = "actionset_loader"))]
use serde::{Deserialize, Serialize};

/// A lifecycle marker for ActionTrackers to indicate what the status of the tracked Action is. 
/// 
/// This is a state machine, more or less, with three layers:
/// 1) Initial
/// 2) Progressed
/// 3) Terminal
/// 
/// *As a general rule*, the progression through those layers should be non-increasing, i.e.:
/// - Terminal States should never change at all once reached, 
/// - Progressed states should only become Terminal or different Progressed States, and
/// - Initial states can become any other State.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Reflect)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
pub enum ActionState {
    // Note that we are NOT implementing Default for this on purpose; 
    // the default state is domain-specific (though probably just Ready most of the time).

    /// Initial state. Planned but not started and cannot start yet - waiting on something (likely other Actions).
    Queued, 
    /// Initial state. Can start now, hadn't done literally anything yet though.
    Ready, 
    
    /// Progressed state. Started but didn't finish yet, will continue.
    Running, 
    /// Progressed state. Started and can continue, but has been put on hold for now.
    Paused, 
    
    /// Terminal state. Did all it was supposed to and is no longer needed, yaaay.
    Succeeded, 
    
    /// Terminal state. 
    /// We gave up due to getting stuck/timeout/etc., naaay. 
    /// Generally implies the action should not be retried as-is 
    /// and may trigger failure callbacks.
    Failed, 
    
    /// Terminal state. 
    /// We gave up because of an 'external' decision that we should, 
    /// and NOT because something was wrong with the execution. 
    /// The Action may well be still valid, we just stopped pursuing it. 
    /// You can think of it as 'Paused, but forever'. 
    Cancelled, 
}

impl ActionState {
    /// A shorthand for checking if an Action is in one of the Initial states (e.g. Ready).
    pub fn is_initial(&self) -> bool {
        match self {
            Self::Queued => true,
            Self::Ready => true,
            _ => false,
        }
    }

    /// A shorthand for checking if an Action is in one of the Progressed states (e.g. Running).
    pub fn is_progressed(&self) -> bool {
        match self {
            Self::Running => true,
            Self::Paused => true,
            _ => false,
        }
    }

    /// A shorthand for checking if an Action is in one of the Terminal states (e.g. Succeeded).
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Succeeded => true,
            Self::Failed => true,
            Self::Cancelled => true,
            _ => false,
        }
    }

    /// A shorthand for checking if an Action should be processed/'ticked'. If false, we can skip it.
    pub fn should_process(&self) -> bool {
        match self {
            Self::Ready => true,
            Self::Running => true,
            _ => false,
        }
    }
}

impl Equivalent<ActionState> for &ActionState {
    fn equivalent(&self, key: &ActionState) -> bool {
        self == &key
    }
}

/// A request to move one of an AI's ActionTrackers to a new lifecycle state.
/// 
/// `entity` is the AI, not the tracker: the tracker is found by matching `action` against the
/// ActionKeys of the trackers in the AI's [`AiActionTrackers`] list. When several of an AI's
/// Actions are in flight at once, that key is what says which one this request is about.
#[derive(Message)]
pub struct AiActionStateChangeRequest {
    pub entity: Entity,
    pub action: types::ActionKey,
    pub to_state: crate::action_state::ActionState,
}

/// Signals that an Action has transitioned between two states: from_state -> to_state.
/// 
/// Targeted at the owning AI. `action_tracker` names the specific tracker Entity whose state
/// changed, because one AI may own several ActionTrackers concurrently.
#[derive(EntityEvent)]
pub struct AiActionStateChange {
    pub entity: Entity,
    pub action: types::ActionKey,
    pub action_tracker: Entity,
    pub from_state: Option<crate::action_state::ActionState>,
    pub to_state: crate::action_state::ActionState,
}

/// A System that processes all pending AiActionStateChangeRequest and applies them. 
/// Can be scheduled as a System or (via `action_state_update_handler_observer()`) as an Observer.
/// 
/// Requests name the AI rather than the tracker, so the request's [`ActionKey`](types::ActionKey) is
/// what picks the right tracker out of the AI's [`AiActionTrackers`] - an AI may own several at
/// once. An ActionHandler is registered per key, so it always knows the key it needs to send.
pub fn action_state_update_handler(
    mut request_reader: MessageReader<AiActionStateChangeRequest>,
    owners_qry: Query<&AiActionTrackers>,
    mut trackers_qry: Query<(&ActionTracker, &mut ActionTrackerState)>,
    mut commands: Commands,
) {
    request_reader.read().for_each(|msg| {
        // Walk the AI's own tracker list rather than scanning every tracker in the world - that
        // index is the reason the relationship exists.
        let maybe_owned = owners_qry.get(msg.entity).ok();

        for tracker_entity in maybe_owned.into_iter().flat_map(|owned| owned.iter()) {
            let Ok((tracker, mut state)) = trackers_qry.get_mut(tracker_entity) else {
                continue;
            };

            if tracker.0.action.action_key != msg.action {
                continue;
            }

            let current = state.get_state().clone();

            #[cfg(feature = "logging")]
            bevy::log::debug!(
                "action_state_update_handler: Action {:?} for AI {:?}: {:?} -> {:?}",
                &msg.action, msg.entity, current, msg.to_state
            );

            commands.trigger(AiActionStateChange {
                entity: msg.entity,
                action: msg.action.clone(),
                action_tracker: tracker_entity,
                from_state: Some(current), 
                to_state: msg.to_state.clone(),
            });

            state.set_state(msg.to_state);

            return;
        }

        // Nothing matched: either the Action is over already, or the caller sent a key that does
        // not belong to any of this AI's trackers. Either way there is nothing sensible to apply,
        // and inventing a state Component here is how the old code produced phantom trackers.
        #[cfg(feature = "logging")]
        bevy::log::warn!(
            "action_state_update_handler: no ActionTracker for Action {:?} is owned by AI {:?} - dropping the state change to {:?}",
            &msg.action, msg.entity, msg.to_state
        );
    });
}

/// An event that 
#[derive(Event)]
pub struct ProcessActionStateUpdatesSignal;

/// An Observer wrapper for `action_state_update_handler()`, triggered by ProcessActionStateUpdatesSignal. 
/// Can be used as a 'sparse' replacement for normal Schedule-based processing or in parallel to it as a 
/// way to force a flush of the buffered AiActionStateChangeRequests.
pub fn action_state_update_handler_observer(
    _trigger: On<ProcessActionStateUpdatesSignal>,
    request_reader: MessageReader<AiActionStateChangeRequest>,
    owners_qry: Query<&AiActionTrackers>,
    trackers_qry: Query<(&ActionTracker, &mut ActionTrackerState)>,
    commands: Commands,
) {
    action_state_update_handler(request_reader, owners_qry, trackers_qry, commands);
}

pub struct ActionStateUpdatesPlugin;

impl Plugin for ActionStateUpdatesPlugin {
    fn build(&self, app: &mut App) {
        app
        .add_message::<AiActionStateChangeRequest>()
        .add_observer(action_state_update_handler_observer)
        .add_systems(FixedUpdate, crate::action_state::action_state_update_handler)
        ;
    }
}
