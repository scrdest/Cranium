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
/// Ten on a fifty-four by twenty-six grid: one per sector and four sectors doubled up, which is the
/// density six had on the old 40x20 map. Enough that a patrol is a sweep of the squad's own ground,
/// few enough that walking to the next one still means crossing some of it.
pub const COUNT: usize = 10;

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

/// The sectors the waypoints of this round are drawn from, in the order they are placed.
///
/// One waypoint per sector before any sector gets a second. Random placement across the whole map
/// looked fair and was not: six draws can all land in one half, and a squad whose every patrol
/// target is in its own bucket has nowhere to go. That is not a hypothetical - it is a round where
/// both teams stand in their corners until the tick limit.
pub(crate) fn spread(
    rng: &mut Rng,
    count: usize,
    width: i32,
    height: i32,
) -> Vec<crate::agents::Sector> {
    let mut all = crate::agents::sectors();

    // Fisher-Yates over the six sectors, so "which sector gets the first waypoint" is a draw rather
    // than a fixed order. Deterministic for a seed, varied across seeds.
    for index in (1..all.len()).rev() {
        let other = rng.below(index as u64 + 1) as usize;

        all.swap(index, other);
    }

    let _ = (width, height);

    (0..count).map(|index| all[index % all.len()]).collect()
}

/// Places the waypoints on free cells and returns them.
pub fn spawn_waypoints(
    commands: &mut Commands,
    arena: &Arena,
    rng: &mut Rng,
    taken: &mut Vec<(i32, i32)>,
) -> Vec<(i32, i32)> {
    let mut placed = Vec::with_capacity(COUNT);

    for sector in spread(rng, COUNT, arena.width(), arena.height()) {
        // Inside the sector first; anywhere free only if the sector is walled off or already
        // crowded. The fallback keeps the count honest on a hostile map instead of spawning five
        // waypoints and silently dropping the sixth.
        let mut cells: Vec<(i32, i32)> = crate::agents::sector_cells(arena, sector)
            .into_iter()
            .filter(|cell| !taken.contains(cell))
            .collect();

        if cells.is_empty() {
            cells = (1..(arena.height() - 1))
                .flat_map(|y| (1..(arena.width() - 1)).map(move |x| (x, y)))
                .filter(|cell| arena.is_free(cell.0, cell.1) && !taken.contains(cell))
                .collect();
        }

        if cells.is_empty() {
            break;
        }

        let cell = cells[rng.below(cells.len() as u64) as usize];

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
pub fn waypoint_dice(
    inputs: ConsiderationInputs,
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    slots: Query<&crate::agents::Slot>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    // Hash *stable* things only. The first version hashed the asking entity's bits and the
    // absolute clock tick, and both change every time a round starts: entity ids are recycled
    // with a new generation, and the tick keeps counting across rounds. So the same seed gave a
    // different waypoint depending on whether the round was played through to or jumped to -
    // which is the whole difference between a replayable run and a story.
    //
    // The slot is the agent's name, the cell is the waypoint's identity, and the tick is measured
    // from the round's own start. Nothing here knows what round it is.
    let slot = slots.get(ai).ok()?.0;
    let cell = *ctx.map.get::<crate::cover::CellMarker>(crate::cover::COVER_KEY.into())?;

    // The roll is re-thrown on every decision, and a decision is every half second - far more
    // often than it takes to walk to a waypoint. Read raw, the winner changed while the agent
    // was still on its way to the last one, the route was replanned, and the agent paced between
    // the two waypoints that happened to win in turn. Quantising the tick is the commitment: the
    // roll only changes every `PATROL_LEG_TICKS`, which is long enough to get there.
    let tick = clock.tick().saturating_sub(epoch.0) / PATROL_LEG_TICKS;

    Some(dice(slot, cell, tick))
}

/// How long a patrol rolls with one waypoint before re-rolling, in ticks.
///
/// Four seconds: a walk across the arena takes about that, and the point of a patrol is to
/// arrive somewhere it did not choose last time. Shorter and the agent never gets there; longer
/// and a round stalls on a waypoint nobody is near.
pub(crate) const PATROL_LEG_TICKS: u64 = 256;

/// The roll itself: splitmix64's finaliser, cheap, and good enough to look like a shuffle.
///
/// Pure in its three arguments, and they are all round-relative, so two agents on the same tick
/// asking about the same waypoint always get the same answer - in any round, any run, any process.
fn dice(slot: u8, cell: u32, tick: u64) -> f32 {
    let mut hash = (slot as u64) ^ ((cell as u64) << 1) ^ (tick << 7);

    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ceb9fe1a85ec53);
    hash ^= hash >> 33;

    (hash >> 40) as f32 / (1u32 << 24) as f32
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

#[cfg(test)]
mod test {
    use super::{dice, spread, COUNT};
    use crate::grid::Rng;

    #[test]
    fn every_sector_gets_a_waypoint_before_any_gets_two() {
        // The failure this prevents: a round where every waypoint landed in one half of the map, so
        // both squads had nothing to patrol towards outside their own corner.
        let mut rng = Rng::new(11);
        let plan = spread(&mut rng, COUNT, 54, 26);

        let mut unique = plan.clone();
        unique.sort_by_key(|sector| (sector.column, sector.row));
        unique.dedup();

        assert_eq!(plan.len(), COUNT);
        assert_eq!(unique.len(), 6, "six sectors, all of them covered");
    }

    #[test]
    fn a_short_draw_never_repeats_a_sector() {
        let mut rng = Rng::new(7);
        let plan = spread(&mut rng, 3, 40, 30);

        assert_eq!(plan.len(), 3);
        assert_ne!(plan[0], plan[1]);
        assert_ne!(plan[1], plan[2]);
        assert_ne!(plan[0], plan[2]);
    }

    #[test]
    fn the_same_roll_comes_up_twice() {
        assert_eq!(dice(3, 42, 96), dice(3, 42, 96));
    }

    #[test]
    fn every_input_moves_the_roll() {
        let base = dice(3, 42, 96);

        assert_ne!(base, dice(4, 42, 96));
        assert_ne!(base, dice(3, 43, 96));
        assert_ne!(base, dice(3, 42, 97));
    }
}
