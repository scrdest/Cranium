/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Waypoints: shared places to be, and the demo's first SmartObject.
//!
//! A waypoint is an entity that does nothing except advertise an ActionSet. That is the whole
//! definition of a SmartObject in this library: something that hands an AI a menu. The agents own
//! `arena::ArenaActions`; a waypoint owns `arena::PatrolActions`, and because the demo grants the
//! waypoints' menus to everyone, Patrol appears in every agent's list of options.
//!
//! The grant is deliberately global rather than proximity-based. Two survivors sweeping the same
//! set of waypoints from opposite corners are bound to meet; two survivors sweeping their own
//! private sets may not, which is the bug this exists to fix.
//!
//! The fetcher picks one waypoint by dice rather than by distance, so the two teams do not
//! converge on the same corner by construction - and so a squad does not walk in lockstep.

use bevy::prelude::*;

use cranium_core::actions::ActionHandlerInputs;
use cranium_core::considerations::ConsiderationInputs;
use cranium_core::context::Context;
use cranium_core::context_fetchers::ContextFetcherInputs;
use cranium_core::clock::CraniumClock;
use cranium_core::reflectmap::ReflectMap;
use cranium_core::smart_object::SmartObjects;
use cranium_core::types::{CraniumList, ThreadSafeRef};

use crate::agents::Position;
use crate::brain::{TargetMarker, TARGET_KEY};
use crate::cover::{self, CellMarker, COVER_KEY};
use crate::grid::{Arena, Rng};
use crate::render;

/// The menu waypoints advertise.
pub const PATROL_ACTIONSET: &str = "arena::PatrolActions";

/// How many waypoints a round gets.
///
/// Six on a forty by twenty grid: enough that a lone survivor has to cross the arena to find the
/// next one, few enough that the crossing usually puts it somewhere useful.
pub const COUNT: usize = 6;

/// A shared point of interest.
#[derive(Component, Debug)]
pub struct Waypoint;

/// The ActionSet a waypoint advertises, as the component the library looks for.
pub fn menu() -> SmartObjects {
    SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from([ThreadSafeRef::new(
            PATROL_ACTIONSET.to_string(),
        )])),
    }
}

/// Places the waypoints on free cells and returns them.
pub fn spawn_waypoints(
    commands: &mut Commands,
    arena: &Arena,
    rng: &mut Rng,
    taken: &mut Vec<(i32, i32)>,
) -> Vec<(i32, i32)> {
    let mut placed = Vec::with_capacity(COUNT);

    for _ in 0..COUNT {
        let mut choice = None;

        for _ in 0..64 {
            let x = 1 + rng.below((arena.width() - 2).max(1) as u64) as i32;
            let y = 1 + rng.below((arena.height() - 2).max(1) as u64) as i32;

            if !arena.is_free(x, y) || taken.contains(&(x, y)) {
                continue;
            }

            choice = Some((x, y));
            break;
        }

        let Some(cell) = choice else {
            break;
        };

        taken.push(cell);
        placed.push(cell);

        commands.spawn((
            Waypoint,
            Position::at(cell),
            menu(),
            // Under the agents, over the floor: a waypoint is scenery an agent walks onto.
            Sprite::from_color(Color::srgb(0.55, 0.5, 0.2), Vec2::splat(render::CELL * 0.35)),
            Transform::from_translation(
                render::cell_to_world(arena, cell) + Vec3::new(0.0, 0.0, 0.5),
            ),
        ));
    }

    placed
}

/// Hands the decision loop one waypoint, chosen by the dice.
///
/// The cell travels in the same packed form the cover candidates use, so the handler needs no
/// queries - an ActionHandler only gets the decision inputs and `Commands`, which is exactly why
/// the Context has to carry everything the handler will need.
pub fn waypoint_context(
    _inputs: ContextFetcherInputs,
    waypoints: Query<(Entity, &Position), With<Waypoint>>,
) -> Vec<ThreadSafeRef<Context>> {
    let mut contexts = Vec::new();

    for (entity, position) in waypoints.iter() {
        let mut map = ReflectMap::default();

        map.insert::<TargetMarker>(TARGET_KEY.into(), entity);
        map.insert::<CellMarker>(COVER_KEY.into(), cover::pack(position.cell()));

        contexts.push(ThreadSafeRef::new(Context { map }));
    }

    contexts
}

/// Scores a waypoint by dice rather than by distance.
///
/// Randomising the *score* rather than the candidate list keeps the choice inside the library's
/// model: six candidates come in, six scores go out, and the highest wins like every other
/// Action. It also means the pick re-rolls on every decision with no state to keep - the scramble
/// reads who is asking, what they are asking about, and the current tick.
///
/// Reproducible for a given seed, because it is a hash and not a generator: the same agent on the
/// same tick always rolls the same way, which is what makes a failed run worth re-running.
pub fn waypoint_dice(inputs: ConsiderationInputs, clock: Res<CraniumClock>) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let mut hash = ai.to_bits() ^ (target.to_bits() << 1) ^ (clock.tick() << 7);

    // splitmix64's finaliser: cheap, and good enough to make the ordering look like a shuffle.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ceb9fe1a85ec53);
    hash ^= hash >> 33;

    Some((hash >> 40) as f32 / (1u32 << 24) as f32)
}

/// Walk to that waypoint.
#[derive(Component, Debug, Clone, Copy)]
pub struct CruiseTo {
    pub cell: (i32, i32),
}

/// Turns the chosen waypoint into a walk.
pub fn patrol_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(CruiseTo { cell: cover::unpack(*packed) });
}
