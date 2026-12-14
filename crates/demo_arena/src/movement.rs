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

use crate::agents::{Agent, Facing, Position};
use crate::brain::MoveToward;
use crate::cover::SeekCover;
use crate::grid::{Arena, Dir};
use cranium_core::clock::CraniumClock;
use cranium_core::memories::MemoryComponent;

use crate::IfAlive;

/// Frames between one cell and the next.
/// 
/// The grid is stepped, not continuous: an agent is always on a cell, and the time between steps is
/// what makes the fight readable. Ten frames at 60Hz is six cells a second.
const FRAMES_PER_STEP: u32 = 10;

/// How many blocked steps in a row before a route is abandoned and replanned.
const MAX_BLOCKED_STEPS: u32 = 4;

/// Who is standing where, refreshed once a frame.
///
/// A resource rather than a second query inside `advance_routes`: the same system cannot read
/// positions both mutably and immutably, and the step check only needs last frame's answer.
#[derive(Resource, Default)]
pub struct Occupancy {
    pub cells: Vec<(Entity, (i32, i32))>,
}

/// Fills the occupancy snapshot.
pub fn note_occupancy(mut occupancy: ResMut<Occupancy>, agents: Query<(Entity, &Position), With<Agent>>) {
    occupancy.cells.clear();

    for (entity, position) in agents.iter() {
        // Two agents on one cell should no longer happen - `advance_routes` refuses a step onto
        // an occupied cell - so this is now a diagnostic rather than a symptom.
        if occupancy.cells.iter().any(|(_, cell)| *cell == position.cell()) {
            debug!("stacked: {entity:?} on {:?}", position.cell());
        }

        occupancy.cells.push((entity, position.cell()));
    }
}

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
            if let Some(mut target) = commands.if_alive(entity) { target.remove::<MoveToward>(); }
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
            if let Some(mut target) = commands.if_alive(entity) { target.remove::<MoveToward>(); }
            continue;
        };

        match arena.path(position.cell(), step, &blocked) {
            Some(steps) => {
                debug!("plan_routes: {entity:?} walking {} steps from {:?} to {step:?}", steps.len(), position.cell());
                if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
            }
            None => {
                debug!("plan_routes: no path for {entity:?} from {:?} to {step:?}", position.cell());
                // retrying the same failed search every frame.
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<MoveToward>(); }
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
    occupancy: Res<Occupancy>,
    mut tries: Local<std::collections::HashMap<Entity, u32>>,
    mut walkers: Query<(Entity, &mut Position, &mut Facing, &mut Route, &mut crate::agents::Jitter)>,
) {
    // Claims, not just the snapshot: two agents can otherwise find the same cell free in the same
    // frame and step into it together, which is the stacking bug this exists to prevent.
    let mut claims = occupancy.cells.clone();

    for (entity, mut position, mut facing, mut route, mut jitter) in walkers.iter_mut() {
        route.wait += 1;

        if route.wait < FRAMES_PER_STEP {
            continue;
        }

        // Two agents on one cell read as one blob, and a blob cannot be seen to have a plan, so
        // the step is refused rather than shared. If the blocker will not move, the route goes
        // away and the planner gets a fresh chance to walk around it.
        let blocked = route.steps.first().copied().is_some_and(|next| {
            claims
                .iter()
                .any(|(other, cell)| *other != entity && *cell == next)
        });

        if blocked {
            // Keep the step due so this is retried next frame, and give up after a moment.
            route.wait = FRAMES_PER_STEP - 1;

            let attempts = tries.entry(entity).or_insert(0);
            *attempts += 1;

            if *attempts > MAX_BLOCKED_STEPS {
                tries.remove(&entity);

                if let Some(mut target) = commands.if_alive(entity) { target.remove::<Route>(); }
            }

            continue;
        }

        tries.remove(&entity);

        route.wait = 0;

        match route.steps.first().copied() {
            Some(next) => {
                // The body turns with the step, and the view cone turns with the body. A step is
                // the only thing that changes a facing, which is what makes looking somewhere
                // else cost something.
                if let Some(direction) = Dir::from_step((next.0 - position.x, next.1 - position.y)) {
                    facing.0 = direction;
                }

                position.x = next.0;
                position.y = next.1;
                route.steps.remove(0);

                // A step spoils this agent's aim. The turn is part of the step and is charged
                // with it, not twice.
                jitter.moved();

                // And the cell is claimed, so nobody else enters it on this frame.
                if let Some(claim) = claims.iter_mut().find(|(other, _)| *other == entity) {
                    claim.1 = next;
                }
            }
            None => {
                // Arrived: the walk is over, and the intent that caused it is spent. The next
                // decision is free to pick something else.
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<Route>(); }
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<MoveToward>(); }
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
/// Walks an agent towards the cell its cover decision picked.
///
/// The scoring happened in Cranium: a `ContextFetcher` offered every remembered candidate, three
/// `Consideration`s scored them, and the winner is here as a cell. What is left is a path - and
/// deliberately not a commitment. The route ends on the chosen cell, the intent is dropped when
/// it arrives, and the next decision picks again from what the agent can see by then.
///
/// "Towards" is the important word: cover that is blocked off is still worth walking at, because
/// the ground covered is progress towards the fight and the next decision gets a shorter path.
pub fn plan_cover_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    seekers: Query<(Entity, &Position, &SeekCover, &MemoryComponent), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
) {
    for (entity, position, intent, memory) in seekers.iter() {
        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let here = position.cell();
        let step = intent.cell;

        if Arena::distance(here, step) <= 1 {
            // Close enough to count as arrived, and worth remembering: this is the moment the
            // agent is standing in the defensible spot rather than heading for it, so it is the
            // moment the spot becomes a place it can go back to.
            crate::cover::remember_visited(
                &memory.0,
                step,
                arena.cover_mask(step),
                clock.tick(),
            );
            if let Some(mut target) = commands.if_alive(entity) { target.remove::<SeekCover>(); }
            continue;
        }

        match arena.path(here, step, &blocked) {
            Some(steps) => {
                debug!("plan_cover_routes: {entity:?} to {step:?} ({} steps)", steps.len());
                if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<SeekCover>(); }
            }
            None => {
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<SeekCover>(); }
            }
        }
    }
}

/// Walks an agent to a waypoint.
///
/// The lowest-priority walk there is, and the one that stops a round from ending in two survivors
/// circling opposite corners: the waypoints are shared, so a patrol is not a search, it is a sweep
/// of ground the enemy is also sweeping.
///
/// Arriving drops the intent, which is what makes the agent re-decide - and re-roll for a new
/// waypoint - rather than standing on the one it already found.
pub fn plan_cruise_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    cruisers: Query<(Entity, &Position, &crate::waypoints::CruiseTo), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
) {
    for (entity, position, intent) in cruisers.iter() {
        let here = position.cell();
        let step = intent.cell;

        if Arena::distance(here, step) <= 1 {
            if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::waypoints::CruiseTo>(); }
            continue;
        }

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        match arena.path(here, step, &blocked) {
            Some(steps) => {
                if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
            }
            None => {
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::waypoints::CruiseTo>(); }
            }
        }
    }
}

/// How often an idle agent reconsiders where its nose is pointing, in seconds.
const LOOK_PERIOD: f32 = 0.25;

/// How much better a heading has to be before turning to it is worth the flinch.
///
/// Strictly greater than one: agents should not dither between two headings of similar worth,
/// and a 40% gain in visible ground is a sightline worth having.
const LOOK_IMPROVEMENT: f32 = 1.4;

/// Stops standing agents from facing the wall they are hiding behind.
///
/// Cover and facing are independent, which is the point of having a heading at all - but an
/// agent that walks to a wall to be safe and then looks *at* it has spent its entire cone on
/// one cell of masonry, and is safer than it meant to be and blind into the bargain. The fix is
/// not "never take cover", it is "hide behind the wall and watch the open side": of the four
/// headings, prefer one whose cone has somewhere to go.
///
/// Only while standing still, and only when no Turn is actually in flight: a walking agent's
/// heading is the step it just took, and a turn that fights the route would undo the facing rule
/// that makes a step mean something.
///
/// "In flight" is read from the intent's freshness, not from the component being present. A
/// `FaceTarget` is never removed (that would take a deferred command), so an agent that picked
/// Turn once would otherwise be excluded from this reflex for the rest of its life - which is
/// how an agent ended up parked in cover, nose to the wall, blind.
pub fn face_open_ground(
    arena: Res<Arena>,
    time: Res<Time>,
    clock: Res<CraniumClock>,
    mut since: Local<f32>,
    mut standing: Query<(
        &Position,
        &mut Facing,
        &mut crate::agents::Jitter,
        Option<&crate::brain::FaceTarget>,
    ), (With<Agent>, Without<Route>)>,
) {
    *since += time.delta_secs();

    if *since < LOOK_PERIOD {
        return;
    }

    *since = 0.;

    for (position, mut facing, mut jitter, turned) in standing.iter_mut() {
        if let Some(intent) = turned {
            if clock.tick().saturating_sub(intent.since) <= crate::brain::FACE_HOLD_TICKS {
                continue;
            }
        }

        let here = position.cell();

        let current = crate::vision::openness(&arena, here, facing.0);

        let mut best = facing.0;
        let mut best_score = current;

        for dir in Dir::ALL {
            let score = crate::vision::openness(&arena, here, dir);

            if score > best_score {
                best_score = score;
                best = dir;
            }
        }

        if best == facing.0 {
            continue;
        }

        if current > 0. && best_score < current * LOOK_IMPROVEMENT {
            continue;
        }

        facing.0 = best;

        // Looking around costs aim like any other turn. The reflex only fires while standing
        // still, which is what keeps it affordable.
        jitter.turned();
    }
}

/// How many cells of slack a search point gets at the moment of losing sight.
const SEARCH_BASE_RADIUS: f32 = 1.;

/// The widest a search gets, however stale the memory.
const SEARCH_MAX_RADIUS: f32 = 9.;

/// How many candidate points a search rolls before settling for the last known cell.
const SEARCH_SAMPLES: u32 = 8;

/// Walks an agent to a random point around the last report of its quarry.
///
/// The radius grows with the age of the report, which is the honest shape of the problem: a
/// target reported a second ago is nearby, one reported ten seconds ago could be anywhere it
/// could walk to in ten seconds. Sampling rather than sweeping keeps agents from walking in
/// lockstep, and two agents chasing one report pick different points.
pub fn plan_patrol_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    memories: Query<&MemoryComponent>,
    walkers: Query<(Entity, &Position, &crate::brain::PatrolTo), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    mut chaos: ResMut<crate::brain::SearchChaos>,
) {
    for (entity, position, patrol) in walkers.iter() {
        if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::brain::PatrolTo>(); }

        let Ok(memory) = memories.get(entity) else {
            continue;
        };

        let Some(contact) = crate::hive::contacts(&memory.0, &clock)
            .into_iter()
            .find(|(enemy, _)| *enemy == patrol.0)
            .map(|(_, contact)| contact)
        else {
            continue;
        };

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let age = contact.age_seconds(&clock);
        let radius = (SEARCH_BASE_RADIUS + age * crate::brain::SEARCH_WIDENING).min(SEARCH_MAX_RADIUS);
        let origin = contact.cell();

        let mut destination = origin;

        for _ in 0..SEARCH_SAMPLES {
            let dx = (chaos.signed() * radius).round() as i32;
            let dy = (chaos.signed() * radius).round() as i32;
            let candidate = (origin.0 + dx, origin.1 + dy);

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
            debug!("plan_patrol_routes: {entity:?} searching {destination:?} within {radius:.1} of a report {age:.1}s old");
            if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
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
        if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::brain::WanderTo>(); }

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
            if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
        }
    }
}

/// Walks an agent to the position named by the outstanding call for help.
///
/// The destination is the request, not the enemy live position: the squad knows what it was
/// told and nothing more. A stale call leads to a stale place, which is the honest outcome.
pub fn plan_regroup_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    memories: Query<&MemoryComponent>,
    walkers: Query<(Entity, &Position, &crate::brain::Regrouping), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
) {
    for (entity, position, _regrouping) in walkers.iter() {
        if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::brain::Regrouping>(); }

        let Ok(memory) = memories.get(entity) else {
            continue;
        };

        let Some(request) = crate::hive::request_of(&memory.0, &clock) else {
            continue;
        };

        if request.requester == entity.to_bits() {
            continue;
        }

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        let here = position.cell();
        let destination = request.cell();

        if destination == here || blocked.contains(&destination) {
            continue;
        }

        if let Some(steps) = arena.path(here, destination, &blocked) {
            debug!("plan_regroup_routes: {entity:?} answering a call at {destination:?}");
            if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
        }
    }
}
