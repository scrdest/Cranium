/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Walking: turning an intent into a route, and a route into steps.
//! 
//! Kept apart from `brain` on purpose. `brain` is Cranium's half - contexts, considerations,
//! handlers - and knows nothing about paths. This is the game's half: it decides what "go there"
//! means on a grid with walls, and it would exist unchanged if the decisions came from a script.

use bevy::prelude::*;

use crate::agents::{Agent, Position, Team};
use crate::brain::MoveToward;
use crate::combat::SeekCover;
use crate::grid::Arena;

/// Frames between one cell and the next.
/// 
/// The grid is stepped, not continuous: an agent is always on a cell, and the time between steps is
/// what makes the fight readable. Ten frames at 60Hz is six cells a second.
const FRAMES_PER_STEP: u32 = 10;

/// A planned walk, already resolved to cells.
#[derive(Component, Debug, Default)]
pub struct Route {
    steps: Vec<(i32, i32)>,
    wait: u32,
}

/// Plots a route for every agent that wants to go somewhere and has not been given one.
/// 
/// Routes are planned once per intent rather than once per frame: a replanned route every frame
/// would spend the whole budget in the breadth-first search and would jitter the agent in place
/// whenever two possible first steps scored equally.
/// 
/// Every other agent's cell counts as blocked, so a walk-through never means walking through a
/// teammate. It does not reserve the cells *along* the way, so two agents can still race for the
/// same square - accepted here, visible in the demo, and exactly the kind of thing an Action would
/// fix if this were a real game.
pub fn plan_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    movers: Query<(Entity, &Position, &MoveToward), Without<Route>>,
    agents: Query<(Entity, &Position), (With<Agent>, Without<MoveToward>)>,
    targets: Query<&Position, With<Agent>>,
) {
    for (entity, position, goal) in movers.iter() {
        let Ok(destination) = targets.get(goal.0) else {
            // The target is gone: the intent is stale, so it is dropped rather than pursued.
            commands.entity(entity).remove::<MoveToward>();
            continue;
        };

        let blocked: Vec<(i32, i32)> = agents
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        // The destination is a cell *beside* the target, never the target's own cell: agents do
        // not share a square, so an occupied goal is a route that can never be walked. The nearest
        // free neighbour is also what "getting in range" means on a grid.
        let Some(step) = approach_cell(&arena, destination.cell(), &blocked) else {
            commands.entity(entity).remove::<MoveToward>();
            continue;
        };

        match arena.path(position.cell(), step, &blocked) {
            Some(steps) => {
                debug!("plan_routes: {entity:?} walking {} steps from {:?} to {step:?}", steps.len(), position.cell());
                commands.entity(entity).insert(Route { steps, wait: 0 });
            }
            None => {
                debug!("plan_routes: no path for {entity:?} from {:?} to {step:?}", position.cell());
                // retrying the same failed search every frame.
                commands.entity(entity).remove::<MoveToward>();
            }
        }
    }
}

/// Steps every routed agent along its route.
/// 
/// One cell at a time, on a counter, so `Position` is always a real cell and the renderer never has
/// to draw an agent between two of them.
pub fn advance_routes(
    mut commands: Commands,
    mut walkers: Query<(Entity, &mut Position, &mut Route)>,
) {
    for (entity, mut position, mut route) in walkers.iter_mut() {
        route.wait += 1;

        if route.wait < FRAMES_PER_STEP {
            continue;
        }

        route.wait = 0;

        match route.steps.first().copied() {
            Some(next) => {
                position.x = next.0;
                position.y = next.1;
                route.steps.remove(0);
            }
            None => {
                // Arrived: the walk is over, and the intent that caused it is spent. The next
                // decision is free to pick something else.
                commands.entity(entity).remove::<Route>();
                commands.entity(entity).remove::<MoveToward>();
            }
        }
    }
}

/// The nearest free cell from which to engage something standing on `target`.
/// 
/// Rings outward from the target so "closer" wins over "anywhere that is not the target", and
/// returns `None` if everything nearby is taken - in which case advancing is not an option for
/// this agent, and the decision is better spent elsewhere.
fn approach_cell(arena: &Arena, target: (i32, i32), blocked: &[(i32, i32)]) -> Option<(i32, i32)> {
    if arena.is_free(target.0, target.1) && !blocked.contains(&target) {
        return Some(target);
    }

    for ring in 1..=3 {
        let mut best: Option<(i32, i32)> = None;
        let mut best_distance = i32::MAX;

        for y in target.1 - ring..=target.1 + ring {
            for x in target.0 - ring..=target.0 + ring {
                if Arena::distance((x, y), target) != ring {
                    continue;
                }

                if !arena.is_free(x, y) || blocked.contains(&(x, y)) {
                    continue;
                }

                let distance = Arena::distance((x, y), target);

                if distance < best_distance {
                    best_distance = distance;
                    best = Some((x, y));
                }
            }
        }

        if best.is_some() {
            return best;
        }
    }

    None
}
/// Routes an agent to the nearest cell the threat cannot see.

///
/// Ring outward from where the agent stands rather than searching the whole arena: cover is a
/// step away or it is not cover, and the cheap search keeps a six-agent fight honest on a grid
/// this small.
pub fn plan_cover_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    seekers: Query<(Entity, &Position, &SeekCover), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    targets: Query<&Position, With<Agent>>,
) {
    for (entity, position, intent) in seekers.iter() {
        let Ok(threat) = targets.get(intent.0) else {
            commands.entity(entity).remove::<SeekCover>();
            continue;
        };

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let here = position.cell();
        let mut choice: Option<(i32, i32)> = None;

        for ring in 0..=3 {
            for y in here.1 - ring..=here.1 + ring {
                for x in here.0 - ring..=here.0 + ring {
                    if Arena::distance((x, y), here) != ring {
                        continue;
                    }

                    if !arena.is_free(x, y) || blocked.contains(&(x, y)) {
                        continue;
                    }

                    if !arena.has_line_of_sight((x, y), threat.cell()) {
                        choice = Some((x, y));
                        break;
                    }
                }

                if choice.is_some() {
                    break;
                }
            }

            if choice.is_some() {
                break;
            }
        }

        let Some(step) = choice else {
            // No cover within reach: drop the intent so the next decision can pick something else.
            commands.entity(entity).remove::<SeekCover>();
            continue;
        };
        match arena.path(here, step, &blocked) {
            Some(steps) => {
                debug!("plan_cover_routes: {entity:?} to {step:?} ({} steps)", steps.len());
                commands.entity(entity).insert(Route { steps, wait: 0 });
                commands.entity(entity).remove::<SeekCover>();
            }
            None => {
                commands.entity(entity).remove::<SeekCover>();
            }
        }
    }
}

/// How many cells of slack a search point gets at the moment of losing sight.
const SEARCH_BASE_RADIUS: f32 = 1.;

/// The widest a search gets, however stale the memory.
const SEARCH_MAX_RADIUS: f32 = 9.;

/// How many candidate points a search rolls before settling for the last known cell.
const SEARCH_SAMPLES: u32 = 8;

/// Walks an agent to a random point around where it last saw its quarry.
///
/// The radius grows with the age of the sighting, which is the honest shape of the problem: a
/// target lost a second ago is nearby, one lost ten seconds ago could be anywhere it could walk
/// to in ten seconds. Sampling rather than sweeping keeps agents from walking in lockstep.
pub fn plan_patrol_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    memory: Res<crate::brain::SightMemory>,
    clock: Res<Time>,
    mut chaos: ResMut<crate::brain::SearchChaos>,
    walkers: Query<(Entity, &Position, &crate::brain::PatrolTo), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
) {
    for (entity, position, patrol) in walkers.iter() {
        commands.entity(entity).remove::<crate::brain::PatrolTo>();

        let Some(sighting) = memory.entries.get(&(entity, patrol.0)) else {
            continue;
        };

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let age = (clock.elapsed_secs() - sighting.last_seen).max(0.);
        let radius = (SEARCH_BASE_RADIUS + age * crate::brain::SEARCH_WIDENING).min(SEARCH_MAX_RADIUS);

        let mut destination = sighting.cell;

        for _ in 0..SEARCH_SAMPLES {
            let dx = (chaos.signed() * radius).round() as i32;
            let dy = (chaos.signed() * radius).round() as i32;
            let candidate = (sighting.cell.0 + dx, sighting.cell.1 + dy);

            if !arena.is_free(candidate.0, candidate.1) || blocked.contains(&candidate) {
                continue;
            }

            destination = candidate;
            break;
        }

        let here = position.cell();

        if destination == here {
            continue;
        }

        if let Some(steps) = arena.path(here, destination, &blocked) {
            debug!(
                "plan_patrol_routes: {entity:?} searching {destination:?} within {radius:.1} of last sighting"
            );
            commands.entity(entity).insert(Route { steps, wait: 0 });
        }
    }
}
/// How far an idle agent may wander from where it stands.
const WANDER_RADIUS: f32 = 8.;

/// How many cells an idle agent considers before settling.
const WANDER_SAMPLES: u32 = 12;

/// Sends an agent with nothing better to do somewhere else.
///
/// This is the tie-breaker for two agents that cannot see each other through the same wall: no
/// amount of scoring resolves a stalemate neither side knows is happening, so one of them
/// eventually walks, and the fight resumes on its own.
pub fn plan_wander_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    mut chaos: ResMut<crate::brain::SearchChaos>,
    walkers: Query<(Entity, &Position, &crate::brain::WanderTo), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
) {
    for (entity, position, _wander) in walkers.iter() {
        commands.entity(entity).remove::<crate::brain::WanderTo>();

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let here = position.cell();
        let mut destination = None;

        for _ in 0..WANDER_SAMPLES {
            let dx = (chaos.signed() * WANDER_RADIUS).round() as i32;
            let dy = (chaos.signed() * WANDER_RADIUS).round() as i32;
            let candidate = (here.0 + dx, here.1 + dy);

            if candidate == here || !arena.is_free(candidate.0, candidate.1) {
                continue;
            }

            if blocked.contains(&candidate) {
                continue;
            }

            destination = Some(candidate);
            break;
        }

        let Some(destination) = destination else {
            continue;
        };

        if let Some(steps) = arena.path(here, destination, &blocked) {
            debug!("plan_wander_routes: {entity:?} wandering to {destination:?}");
            commands.entity(entity).insert(Route { steps, wait: 0 });
        }
    }
}
