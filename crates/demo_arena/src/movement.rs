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

impl Route {
    /// The cell this walk steps to next, if it has one left.
    ///
    /// Read by the bounding rule in `brain::read_watch`: a mate is only "on the move" in the
    /// sense that needs covering if his next step takes him towards the fight.
    pub(crate) fn next_step(&self) -> Option<(i32, i32)> {
        self.steps.first().copied()
    }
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
    movers: Query<(Entity, &Position, &MoveToward, &crate::agents::Team), Without<Route>>,
    agents: Query<(Entity, &Position), (With<Agent>, Without<MoveToward>)>,
    targets: Query<&Position, With<Agent>>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, goal, team) in movers.iter() {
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

        // Walked at threat prices: `MoveToward` is the "go at him" intent, and going at him in a
        // straight line through his own line of fire is the charge this replaced.
        match arena.route(position.cell(), step, &blocked, threat.for_team(team.0)) {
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
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    run: Res<crate::RunSeed>,
    seed: Res<crate::Seed>,
    last: Res<crate::brain::LastPicks>,
    intents: Query<(
        Option<&crate::brain::MoveToward>,
        Option<&crate::cover::SeekCover>,
        Option<&crate::combat::ShootAt>,
    )>,
    mut tries: Local<std::collections::HashMap<u8, u32>>,
    mut seen_round: Local<u64>,
    mut walkers: Query<(
        Entity,
        &mut Position,
        &mut Facing,
        &mut Route,
        &mut crate::agents::Jitter,
        &crate::agents::Slot,
        Option<&crate::brain::FaceTarget>,
    ), With<Agent>>,
    // Standing still is not the same as not being there. Every agent that is *not* walking has to
    // be in the claims too, or a walker steps onto it: a claim set built only from the walkers
    // protects the agents that move and abandons the ones that do not.
    standers: Query<(Entity, &Position), (With<Agent>, Without<Route>)>,
    // Every agent's slot, for naming them in the failure report. Separate from `walkers` because
    // the report has to identify agents that are not walking - at tick 1, that is all of them.
    slots: Query<(Entity, &crate::agents::Slot)>,
) {
    // Claims, not just the snapshot: two agents can otherwise find the same cell free in the same
    // tick and step into it together, which is the stacking bug this exists to prevent.
    //
    // Blocked-step counters are keyed by entity, and entity indices are reused by the next round's
    // agents. Carrying the map over means a fresh agent can inherit another agent's frustration
    // and have its route dropped on its first blocked step - which is both wrong and a way for
    // one round's history to leak into the next.
    if *seen_round != epoch.0 {
        *seen_round = epoch.0;
        tries.clear();
    }

    // Seeded from the walkers' own positions rather than from the `Occupancy` resource, because
    // this loop needs a claim for every entity it can move. The resource is a query with its own
    // filters; the moment the two sets differ, an agent steps without a claim - and a claim that
    // is missing is a cell nobody defends.
    let mut claims: Vec<(Entity, (i32, i32))> = walkers
        .iter()
        .map(|(entity, position, ..)| (entity, position.cell()))
        .chain(
            standers
                .iter()
                .map(|(entity, position)| (entity, position.cell())),
        )
        .collect();

    // Stepping order is by entity, not by query. Two agents wanting one cell is resolved by
    // who asks first, and query iteration follows archetype order - which is assigned by every
    // component insertion and removal in the world, presentation included. That is not something
    // the rules should be able to see, so the order is pinned here.
    // By slot, not by entity index. Two agents wanting one cell is decided by who asks first, and
    // entity indices are recycled between rounds - so ordering by index decides the same contest
    // differently in each run.
    let mut order: Vec<(u8, Entity)> = walkers
        .iter()
        .map(|(entity, _, _, _, _, slot, _)| (slot.0, entity))
        .collect();

    order.sort();

    for &(_, entity) in &order {
        let Ok((entity, mut position, mut facing, mut route, mut jitter, slot, turned)) =
            walkers.get_mut(entity)
        else {
            continue;
        };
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
            debug!("step-blocked t{} slot {} at {:?} wants {:?}", clock.tick(), slot.0, position.cell(), route.steps.first());
            route.wait = FRAMES_PER_STEP - 1;

            let attempts = tries.entry(slot.0).or_insert(0);
            *attempts += 1;

            if *attempts > MAX_BLOCKED_STEPS {
                debug!("route-blocked-out t{} slot {}", clock.tick(), slot.0);
                tries.remove(&slot.0);

                if let Some(mut target) = commands.if_alive(entity) { target.remove::<Route>(); }
            }

            continue;
        }

        tries.remove(&slot.0);

        route.wait = 0;

        match route.steps.first().copied() {
            Some(next) => {
                // The body turns with the step, and the view cone turns with the body - unless a
                // Turn is in flight. An agent that has just decided to face something walks
                // there while looking at it: without this the next step turns it away again
                // inside ten ticks, so a turn made on the move never survives the move, and two
                // agents passing each other are decided by who next stops to look.
                //
                // A step is otherwise the only thing that changes a facing, which is what makes
                // looking somewhere else cost something.
                let holding = turned.is_some_and(|intent| {
                    clock.tick().saturating_sub(intent.since) <= crate::brain::FACE_HOLD_TICKS
                });

                if !holding {
                    if let Some(direction) =
                        Dir::from_step((next.0 - position.x, next.1 - position.y))
                    {
                        facing.0 = direction;
                    }
                }

                debug!("step t{} slot {} {:?} -> {next:?} ({} left)", clock.tick(), slot.0, position.cell(), route.steps.len() - 1);
                position.x = next.0;
                position.y = next.1;
                route.steps.remove(0);

                // A step spoils this agent's aim. The turn is part of the step and is charged
                // with it, not twice.
                jitter.moved();

                // And the cell is claimed, so nobody else enters it on this tick. A claim that
                // does not already exist is *added* rather than skipped: silently doing nothing
                // here leaves the cell undefended, which is how two agents end up on one cell.
                match claims.iter_mut().find(|(other, _)| *other == entity) {
                    Some(claim) => claim.1 = next,
                    None => claims.push((entity, next)),
                }
            }
            None => {
                debug!("route-done t{} slot {} at {:?}", clock.tick(), slot.0, position.cell());
                // Arrived: the walk is over, and the intent that caused it is spent. The next
                // decision is free to pick something else.
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<Route>(); }
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<MoveToward>(); }
            }
        }
    }

    // Two claims on one cell is the stacking this system exists to prevent, and a run that
    // produces it has produced a bug. It fails the run rather than logging: a warning is a thing
    // you scroll past, and the report is only useful if it is impossible to miss.
    if let Some((first, second, cell)) = stacked_pair(&claims) {
        panic!(
            "{}",
            clash_report(
                first,
                second,
                cell,
                &run,
                &seed,
                clock.tick().saturating_sub(epoch.0),
                &claims,
                &order,
                &slots,
                &intents,
                &last,
            )
        );
    }
}

/// The first pair of agents claiming one cell, if there is one.
///
/// Split out from the system so it can be tested: an assertion whose logic is only reachable by
/// running the game is an assertion nobody has ever seen work.
fn stacked_pair(claims: &[(Entity, (i32, i32))]) -> Option<(Entity, Entity, (i32, i32))> {
    for (index, (first, cell)) in claims.iter().enumerate() {
        for (second, other) in claims.iter().skip(index + 1) {
            if cell == other {
                return Some((*first, *second, *cell));
            }
        }
    }

    None
}

/// Describes a stacked pair well enough to replay it.
///
/// Chosen to answer "why were these two on one cell", not "what happened": the round and the
/// round seed so `arena <base> <round>` reproduces it; the claims in the order the stepping loop
/// consulted them and the order it stepped them in, so the arbitration is visible; and each
/// agent's intent and last decision, so the rules that produced the contest can be read directly.
#[allow(clippy::too_many_arguments)]
fn clash_report(
    first: Entity,
    second: Entity,
    cell: (i32, i32),
    run: &crate::RunSeed,
    seed: &crate::Seed,
    tick: u64,
    claims: &[(Entity, (i32, i32))],
    order: &[(u8, Entity)],
    slots: &Query<(Entity, &crate::agents::Slot)>,
    intents: &Query<(
        Option<&crate::brain::MoveToward>,
        Option<&crate::cover::SeekCover>,
        Option<&crate::combat::ShootAt>,
    )>,
    last: &crate::brain::LastPicks,
) -> String {
    // By slot, always: naming an agent by entity index in the one report that exists to catch a
    // bug would put the recycled id back in the reader's hands.
    let slot_of = |entity: Entity| match slots.get(entity) {
        Ok((_, slot)) => format!("slot {}", slot.0),
        Err(_) => format!("entity {} (despawning)", entity.index()),
    };

    let mut lines = vec![
        format!("STACKED: two agents claim cell {:?}", cell),
        format!(
            "  round {} of run {} (round seed {}), tick {}",
            run.round, run.base, seed.0, tick
        ),
        format!("  replay: arena {} {}", run.base, run.round),
        format!("  occupants: {} and {}", slot_of(first), slot_of(second)),
    ];

    let mut line = String::from("  claim order: ");

    for (index, (entity, claimed)) in claims.iter().enumerate() {
        line.push_str(&format!("[{index}] {} @ {:?}  ", slot_of(*entity), claimed));
    }

    lines.push(line);

    let mut line = String::from("  step order: ");

    for (slot, _) in order {
        line.push_str(&format!("{slot} "));
    }

    lines.push(line);

    for entity in [first, second] {
        lines.push(format!("  {}", slot_of(entity)));

        let slot = slots.get(entity).map(|(_, slot)| slot.0).unwrap_or(u8::MAX);

        let decided = last.0.get(&slot).cloned().unwrap_or_else(|| "<none>".to_string());

        lines.push(format!("    last picked action: {decided}"));

        match intents.get(entity) {
            Ok((move_to, cover, shoot_at)) => {
                lines.push(format!(
                    "    move toward: {}",
                    move_to
                        .map(|target| slot_of(target.0))
                        .unwrap_or_else(|| "<nothing>".to_string())
                ));

                lines.push(format!(
                    "    shooting at: {}",
                    shoot_at
                        .map(|target| slot_of(target.0))
                        .unwrap_or_else(|| "<nothing>".to_string())
                ));

                lines.push(format!(
                    "    seeking cover: {:?}",
                    cover.map(|cover| cover.cell)
                ));
            }
            Err(_) => lines.push(String::from("    intent: unavailable")),
        }
    }

    format!("\n{}\n", lines.join("\n"))
}

/// A route to `goal`, or to the cell beside it when somebody is standing on it.
///
/// Agents do not share a square, so a goal somebody is standing on is a goal nobody else can walk
/// to: `route` treats an occupied cell as impassable, the goal included, and answers `None` with
/// nothing to say about it. The consequence was not a single failed walk - a pick's handler
/// re-asserts its intent every tick, so an agent whose chosen cell was a friend's feet asked for
/// the same impossible path every tick until the next decision, and the next decision scored the
/// same cell best again and asked for it again. On screen: an agent picking Search (or Advance,
/// or TakeCover) in the middle of a fight and not moving at all.
///
/// So the walk is to the cell beside the goal instead, which on a grid is what arriving means.
/// An empty route is returned when this agent is already standing there - the caller's own
/// arrival rule takes it from there.
fn route_beside(
    arena: &Arena,
    from: (i32, i32),
    goal: (i32, i32),
    blocked: &[(i32, i32)],
    extra: &[u32],
) -> Option<Vec<(i32, i32)>> {
    let goal = match blocked.contains(&goal) {
        true => approach_cell(arena, goal, blocked)?,
        false => goal,
    };

    if goal == from {
        return Some(Vec::new());
    }

    arena.route(from, goal, blocked, extra)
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
    seekers: Query<(Entity, &Position, &SeekCover, &MemoryComponent, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, intent, memory, team) in seekers.iter() {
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

        match route_beside(&arena, here, step, &blocked, threat.for_team(team.0)) {
            Some(steps) if steps.is_empty() => {
                // Already beside the cover cell: the walk is over before it starts.
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<SeekCover>(); }
            }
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

/// Walks an agent to an assault position.
///
/// The sibling of `plan_cover_routes`, and deliberately not the same system: arriving here is not
/// "I am in cover", it is "I am where the fight is", and the next decision - Shoot, TakeCover
/// from this cell, or another Advance - is taken from there. Nothing is filed in the cover memory,
/// because the agent did not pick this cell for its mask.
///
/// Lived in `brain` until `Route`'s fields proved private here, which is the right answer anyway:
/// every other walk planner is in this file, and a second one that reached into another module's
/// component would be the odd one out.
pub fn plan_advance_routes(
    mut commands: Commands,
    arena: Res<Arena>,
    advancers: Query<(Entity, &Position, &crate::brain::AdvanceTo, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    threat: Res<crate::threat::Threat>,
    mut histories: Query<&mut cranium_core::hysteresis::ActionHistory>,
    search_id: Res<crate::brain::SearchIdentity>,
    advance_id: Res<crate::brain::AdvanceIdentity>,
) {
    for (entity, position, intent, team) in advancers.iter() {
        let here = position.cell();
        let step = intent.cell;

        if Arena::distance(here, step) <= 1 {
            debug!("plan_advance_routes: {entity:?} already at {step:?} (from {here:?})");

            if let Some(mut target) = commands.if_alive(entity) {
                target.remove::<crate::brain::AdvanceTo>();
            }

            // Arriving ends the Action that asked for this walk - Advance or Search, by id, not
            // "whatever is running": a Turn or a Shoot picked on the way is the incumbent by now
            // and is still in place, and closing that as succeeded would have the half-second
            // after it refuse to turn again. Naming the walk also lets `cranium:recency_penalty`
            // stop the same cell being handed out again on the very next decision.
            if let Ok(mut history) = histories.get_mut(entity) {
                for action in [search_id.0.as_ref(), advance_id.0.as_ref()].into_iter().flatten() {
                    history.conclude_action(action, cranium_core::hysteresis::Outcome::Succeeded);
                }
            }

            continue;
        }

        let blocked: Vec<(i32, i32)> = others
            .iter()
            .filter(|(other, _)| *other != entity)
            .map(|(_, other_position)| other_position.cell())
            .collect();

        // The charge is where the prices earn their keep: the shortest line is no longer the
        // cheapest one, so an assault route that would cross an enemy's sights pays for the
        // privilege and a route that hugs cover wins instead.
        let route = route_beside(&arena, here, step, &blocked, threat.for_team(team.0));

        // No path means no intent: leaving it in place would ask the same question every tick and
        // never get a different answer, so the agent re-decides instead of milling about.
        let Some(mut target) = commands.if_alive(entity) else {
            continue;
        };

        match route {
            Some(steps) if steps.is_empty() => {
                // Beside the goal already: nothing left to walk.
                target.remove::<crate::brain::AdvanceTo>();
            }
            Some(steps) => {
                debug!("plan_advance_routes: {entity:?} to {step:?} ({} steps)", steps.len());

                target.insert(Route { steps, wait: 0 });
                target.remove::<crate::brain::AdvanceTo>();
            }
            None => {
                debug!("plan_advance_routes: no path for {entity:?} to {step:?}");

                target.remove::<crate::brain::AdvanceTo>();

                // Failing to find a way there is the other way this walk ends, and it has to be
                // said for the same reason arriving is: a Search that keeps its claim on a cell
                // nobody can walk to would be committed to it forever (`arena::HoldGoal`).
                if let Ok(mut history) = histories.get_mut(entity) {
                    for action in [search_id.0.as_ref(), advance_id.0.as_ref()].into_iter().flatten() {
                        history.conclude_action(action, cranium_core::hysteresis::Outcome::Failed);
                    }
                }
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
    cruisers: Query<(Entity, &Position, &crate::waypoints::CruiseTo, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, intent, team) in cruisers.iter() {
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

        // Priced like every other walk: a sweep of the map is still a walk, and the way the sweep
        // got there used to be the unweighted shortest path - straight through the ground the
        // squad believes is held against it.
        match route_beside(&arena, here, step, &blocked, threat.for_team(team.0)) {
            Some(steps) if steps.is_empty() => {
                // Standing on (or beside) the waypoint: the walk is over before it starts.
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::waypoints::CruiseTo>(); }
            }
            Some(steps) => {
                debug!("plan_cruise_routes: {entity:?} {here:?} -> {step:?} ({} steps)", steps.len());
                if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
            }
            None => {
                debug!("plan_cruise_routes: no path for {entity:?} {here:?} -> {step:?}, blocked {blocked:?}");
                if let Some(mut target) = commands.if_alive(entity) { target.remove::<crate::waypoints::CruiseTo>(); }
            }
        }
    }
}

/// How often an idle agent reconsiders where its nose is pointing.
///
/// How many ticks between glances. A quarter second at 64 ticks to the second.
///
/// Ticks, not seconds, for the same reason as the decision cadence: the reflex should fire a fixed
/// number of times per round, not a number that depends on how fast the machine renders.
const LOOK_PERIOD_TICKS: u64 = 16;

/// How much better a heading has to be before turning to it is worth the flinch.
///
/// Strictly greater than one: agents should not dither between two headings of similar worth,
/// and a 40% gain in visible ground is a sightline worth having.
const LOOK_IMPROVEMENT: f32 = 1.4;

/// The absolute gain that also makes a turn worth it, in openness.
///
/// The ratio alone is a wall-stare in tight quarters: pressed against masonry the whole range of
/// openings is small, so a heading twice as good as the one in use can still be a third of what a
/// ratio demands - `0.22 -> 0.26` is a fifth more open and a fifth of nothing. A tenth of the range
/// is a view worth turning for however cramped the room is.
const LOOK_GAIN: f32 = 0.1;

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
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    mut last: Local<u64>,
    // One param set because the reflex turns agents it is also reading: the second query is the
    // whole squad's heading and gait, the first is the agents it may write to.
    mut queries: ParamSet<(
        Query<(
            Entity,
            &Position,
            &mut Facing,
            &mut crate::agents::Jitter,
            Option<&crate::brain::FaceTarget>,
            Option<&crate::combat::ShootAt>,
            Option<&crate::brain::LookAt>,
            &crate::agents::Slot,
            &crate::agents::Team,
        ), (With<Agent>, Without<Route>)>,
        Query<(&Position, &Facing, &crate::agents::Team, Option<&Route>), With<Agent>>,
    )>,
    targets: Query<&Position>,
    memories: Query<&cranium_core::memories::MemoryComponent>,
) {
    let now = crate::round_ticks(clock.tick(), epoch.0, &mut last);

    if now.saturating_sub(*last) < LOOK_PERIOD_TICKS {
        return;
    }

    *last = now;

    // Where everyone is, which way they are looking, and whether they are walking - read once,
    // before anyone is turned. The reflex is about the squad's coverage, so it has to see the
    // squad as it was when it started, not as it has just edited it.
    let everyone: Vec<((i32, i32), Dir, u8, bool)> = queries
        .p1()
        .iter()
        .map(|(position, facing, team, route)| (position.cell(), facing.0, team.0, route.is_some()))
        .collect();

    for (entity, position, mut facing, mut jitter, turned, shoot_at, looking, slot, team) in
        queries.p0().iter_mut()
    {
        let here = position.cell();

        // A squad-mate is an obstruction, not scenery. His back cuts a cone off exactly the way
        // a pillar does, and a heading that stares at it is watching nothing - which is the
        // "rear man aims between his leader's shoulder blades" bug. Passed into both the cone
        // width and the contact coverage below, so a heading that only *appears* to see an
        // enemy through a friend scores as the empty view it is.
        let friends: Vec<(i32, i32)> = everyone
            .iter()
            .filter(|(cell, _, other_team, _)| *other_team == team.0 && *cell != here)
            .map(|(cell, _, _, _)| *cell)
            .collect();

        // The mates whose cones are already on the ground: a man on the move is not watching
        // anything, his nose is on his next step.
        let watchers: Vec<((i32, i32), Dir)> = everyone
            .iter()
            .filter(|(cell, _, other_team, moving)| {
                *other_team == team.0 && *cell != here && !*moving
            })
            .map(|(cell, other_facing, _, _)| (*cell, *other_facing))
            .collect();

        // Same rule as `best_heading`: only a mate close enough to be in the way cuts the cone.
        let near: Vec<(i32, i32)> = friends
            .iter()
            .copied()
            .filter(|cell| Arena::distance(here, *cell) <= MATE_BLOCK_RANGE)
            .collect();

        let current = crate::vision::openness_avoiding(&arena, here, facing.0, &near);

        // Logged *before* the freshness gate, because the gate is exactly what hides the stuck
        // agents from this reflex: an agent that reached here is standing with no route, and the
        // only thing that can still bounce it is a `FaceTarget` written recently. Whether that
        // intent is *doing* anything is the question - it is written once per Turn pick and never
        // cleared, so its age is the whole story this line has to tell.
        // A tracking intent outranks the reflex: the agent has decided what to watch, and
        // wandering attention is exactly what it decided against. Everything below is for agents
        // with nothing to watch.
        if looking.is_some_and(|look| clock.tick() < look.until) {
            continue;
        }

        let hold = turned.map(|intent| clock.tick().saturating_sub(intent.since));

        if current < 0.35 {
            debug!(
                "look-wall t{} slot {} at {:?}: looking {:?} {:.2}, held by turn {:?}",
                now, slot.0, here, facing.0, current, hold
            );
        }

        if let Some(age) = hold {
            if age <= crate::brain::FACE_HOLD_TICKS {
                continue;
            }
        }

        // The threat comes first. Openness asks "where is there room to see", which is the right
        // question only when there is nothing to look at - an enemy that is visible from one
        // heading and not from this one is worth more than a wide cone over empty floor. Without
        // this, an agent that stopped picking Turn kept its back to a fight it was losing.
        if let Some(intent) = shoot_at {
            if let Ok(target) = targets.get(intent.0) {
                let cell = target.cell();

                if !crate::vision::sees(&arena, here, facing.0, cell) {
                    let dir = Dir::toward(here, cell);

                    if dir != facing.0 && crate::vision::sees(&arena, here, dir, cell) {
                        info!(
                            "look-threat t{} slot {} at {:?}: {:?} -> {:?} to see {:?}",
                            now, slot.0, here, facing.0, dir, cell
                        );

                        facing.0 = dir;
                        jitter.turned();

                        continue;
                    }
                }
            }
        }

        // What this agent knows about, as places to look at. The reflex below exists to keep the
        // cone off masonry, and it used to answer that question with "which heading is widest"
        // alone - which, from a corner or from behind cover, is very often the exact opposite of
        // where the agent last saw an enemy. An agent that had just identified a threat would turn
        // its back on it to admire an empty corridor, and then get shot from the direction it had
        // already worked out. Cone width is the tie-break, not the question.
        let known: Vec<(i32, i32)> = memories
            .get(entity)
            .map(|memory| {
                crate::hive::contacts(&memory.0, &clock)
                    .into_iter()
                    .map(|(_, contact)| contact.cell())
                    .filter(|cell| {
                        *cell != here && Arena::distance(here, *cell) <= crate::vision::RANGE
                    })
                    .collect()
            })
            .unwrap_or_default();

        let Some((best, threat, best_score, novel)) =
            best_heading(&arena, here, facing.0, &known, &friends, &watchers)
        else {
            continue;
        };

        // The 40% rule is for widening the cone, not for facing a threat: an agent that can see a
        // known enemy from a heading it is not using - or can watch the flank of the wall hiding
        // it - should take that heading even if the view is narrower. And a turn that opens up a
        // tenth of the range outright is worth it even when it is not 40% more than a view that
        // was nearly nothing.
        if threat == 0
            && !novel
            && current > 0.
            && best_score < current * LOOK_IMPROVEMENT
            && best_score < current + LOOK_GAIN
        {
            debug!(
                "look-skip t{} slot {} at {:?}: looking {:?} {:.2}, widest {:?} {:.2} is not {:.2}x better",
                now,
                slot.0,
                here,
                facing.0,
                current,
                best,
                best_score,
                LOOK_IMPROVEMENT
            );

            continue;
        }

        // Diagnostic: what a look actually turned towards, and where the threat it can see was at
        // the time. A reflex that keeps the cone open by pointing it away from the enemy is the
        // "staring at the wall" bug, and this is what tells them apart.
        let threat = shoot_at.and_then(|intent| match targets.get(intent.0) {
            Ok(target) => Some((intent.0, target.cell())),
            Err(_) => None,
        });

        match threat {
            Some((_, cell)) => info!(
                "look t{} slot {} at {:?}: {:?} -> {:?} openness {:.2} -> {:.2}; threat at {:?} \
                 ({:?} from here), cone now points {:?}",
                now,
                slot.0,
                here,
                facing.0,
                best,
                current,
                best_score,
                cell,
                Dir::toward(here, cell),
                best
            ),
            None => info!(
                "look t{} slot {} at {:?}: {:?} -> {:?} openness {:.2} -> {:.2}; no threat in view",
                now, slot.0, here, facing.0, best, current, best_score
            ),
        }

        facing.0 = best;

        // Looking around costs aim like any other turn. The reflex only fires while standing
        // still, which is what keeps it affordable.
        jitter.turned();
    }
}

/// Picks the heading an idle agent should take: the one that can see the most of what it already
/// knows about, then the one that faces the flank of a wall hiding it, then the widest cone.
///
/// `None` means stay as you are. Split out of the system so the choice can be tested without an
/// app - the geometry it depends on (which heading sees which cell) is exactly where a direction
/// bug would live, and "the agent turned its back on the enemy" deserves a test rather than an
/// eyeball.
///
/// The middle term is the flank. A known enemy that *no* heading can see is one behind masonry,
/// and for that enemy the widest cone is very often the heading directly away from it - the open
/// half of the map - which is the one heading that guarantees the enemy comes round the wall
/// without being watched. The wall is not going to move, so the thing to watch is its flank: the
/// heading perpendicular to the direction the enemy lies in. Both perpendicular headings count,
/// and between them the wider cone still decides.
///
/// Returned with the numbers it was chosen on: the second is the threat weight (`seen + flank`),
/// because the caller's 40%-improvement rule needs to know whether it was a threat turn or a
/// scenery turn.
/// How much a heading has to lean further towards a hidden enemy than the current one before the
/// difference is worth a turn. A lean is a sum of cosines, so ties between two flanks are common
/// for enemies dead on a compass line; this keeps an agent from dithering between two headings
/// that are leaning equally far.
const LEAN_MARGIN: f32 = 0.05;

/// How much of the widest heading's reach a heading has to keep before the lean is allowed to
/// prefer it.
///
/// Three fifths. Half was too kind: a heading at half the reach of the widest one is a face
/// mostly full of masonry, and an agent that turned to watch the "flank" of the wall its enemy
/// was behind spent seconds staring at that wall with a perfectly good view open to its side -
/// which is what anyone watching the arena sees as the wall-stare, whatever the reasoning. A
/// view down the end of a wall, or down a corridor, still passes; the wall face does not.
const CLEAR_SHARE: f32 = 0.6;

/// The lean of a heading that is pressed against a blocker, i.e. never a reason to turn. Any
/// finite negative number works; it has to be a number, because the comparisons subtract it.
const NO_LEAN: f32 = -1e9;

/// How much more squarely a heading has to point at the enemies it can see before that beats the
/// one it is fighting for.
///
/// Two headings can both hold the same enemy now that a body half in the cone counts as in view,
/// and between those the one with him dead ahead is the one that can shoot him.
const AIM_MARGIN: f32 = 0.05;

/// How much narrower a heading may be before no amount of novelty saves it.
///
/// The unwatched-ground term is a tie-break between views of similar width; it was never meant
/// to hold an agent on a cone twice as narrow as the one next door, which is what comparing it
/// ahead of openness did - a heading into a corner covers little ground and little of it is held
/// by a mate, so it "wins" on novelty and the agent stands there facing masonry while a view
/// half as blind again opens to its side. Fifteen percent of the range is the width of view a
/// heading has to give up before it is not a candidate at all.
const OPEN_MARGIN: f32 = 0.15;

/// How close a squad-mate has to be to count as blocking the view rather than merely standing in
/// it.
///
/// Three cells: the man at your shoulder, and the one a stride ahead. Further than that he is a
/// figure on the floor, not a wall, and a heading that runs over him is still a view.
const MATE_BLOCK_RANGE: i32 = 3;

/// How much more of the *unwatched* ground a heading has to offer before the novel-view term
/// prefers it.
///
/// A tie-break, and it has to stay one: at two percent any sliver of extra floor decided the
/// heading, and agents went for broad coverage at the cost of looking where the enemy was. Ten
/// percent is a view nobody is already holding, not a rounding difference.
const SHARE_MARGIN: f32 = 0.1;

/// A heading, scored on everything the choice is made of, in the order the choice is made in.
///
/// Kept as a value rather than a chain of comparisons in a loop body: the ordering is the whole
/// of the look reflex, and the margins - which are what stop it dithering - belong beside it.
#[derive(Clone, Copy, PartialEq)]
struct Heading {
    /// Known enemies this cone actually holds.
    seen: usize,
    /// How squarely it holds them: the sum of the cosines of their bearings.
    aim: f32,
    /// Hidden enemies this heading is side-on to.
    flank: usize,
    /// The side of the wall the hidden enemy is nearer to.
    lean: f32,
    /// Ground nobody else has in his cone.
    share: f32,
    /// Open air, for two headings that are worth the same.
    open: f32,
    /// Whether this heading is a view at all (at least `CLEAR_SHARE` of the widest one).
    clear: bool,
}

impl Heading {
    /// Whether this heading is worth turning to over `other`. A heading that ties stays put.
    fn better_than(&self, other: &Heading) -> bool {
        if self.seen != other.seen {
            return self.seen > other.seen;
        }

        if (self.aim - other.aim).abs() > AIM_MARGIN {
            return self.aim > other.aim;
        }

        if self.flank != other.flank {
            return self.flank > other.flank;
        }

        if (self.lean - other.lean).abs() > LEAN_MARGIN {
            return self.lean > other.lean;
        }

        // Novelty before width, but only between views: of two headings that are both real
        // views (each at least three fifths of the widest), the one holding ground no mate is
        // already watching is the one worth turning to. This is the whole of the fan-out rule -
        // two men at the same corner should not both stand behind the same cone - and comparing
        // width first killed it: two agents a cell apart almost always agree on the widest
        // heading, so the second one copied the first one's cone and the flank stayed blind.
        // A heading that is not a view is never preferred for novelty, which is what the width
        // rule was guarding against.
        if self.clear && other.clear && (self.share - other.share).abs() > SHARE_MARGIN {
            return self.share > other.share;
        }

        // Otherwise: width before novelty. A materially narrower view is not worth having
        // however unwatched it is.
        if (self.open - other.open).abs() > OPEN_MARGIN {
            return self.open > other.open;
        }

        if (self.share - other.share).abs() > SHARE_MARGIN {
            return self.share > other.share;
        }

        self.open > other.open
    }
}

pub(crate) fn best_heading(
    arena: &Arena,
    here: (i32, i32),
    facing: Dir,
    known: &[(i32, i32)],
    friends: &[(i32, i32)],
    watchers: &[((i32, i32), Dir)],
) -> Option<(Dir, usize, f32, bool)> {
    // What this heading can actually see, and that includes not seeing *through* a squad-mate:
    // an enemy behind a friend is not a target this cone can shoot, so a heading that only holds
    // him through the friend's back must not outscore one that really has him.
    let coverage = |dir: Dir| -> (usize, f32) {
        let mut count = 0;
        let mut aim = 0.;

        let (step_x, step_y) = dir.step();

        for cell in known {
            if !crate::vision::sees_avoiding(arena, here, dir, *cell, friends) {
                continue;
            }

            count += 1;

            // How dead ahead he is: the cosine of his bearing. A body half in the cone is in
            // view, but a cone with him down the middle is the one that can shoot him.
            let (dx, dy) = ((cell.0 - here.0) as f32, (cell.1 - here.1) as f32);
            let reach = (dx * dx + dy * dy).sqrt().max(1.);

            aim += (step_x as f32 * dx + step_y as f32 * dy) / reach;
        }

        (count, aim)
    };

    // The ones behind masonry: visible from no heading, so what has to be watched is the way
    // round.
    let hidden: Vec<(i32, i32)> = known
        .iter()
        .copied()
        .filter(|cell| !arena.has_line_of_sight(here, *cell))
        .collect();

    // A mate in the way is an obstruction; a mate across the room is scenery. The ray-march in
    // `openness_avoiding` stops at a friendly cell however far along the ray it is, so a squad
    // mate standing eight cells down the corridor used to close that whole heading off - and an
    // agent would stand facing a corner rather than the open ground its own friend happened to
    // be standing on, which is the wall-stare with a witness. Only mates close enough to be in
    // front of the agent count here; the visibility test above still sees every friend, because
    // a far one really does stand between a shooter and his target.
    let near: Vec<(i32, i32)> = friends
        .iter()
        .copied()
        .filter(|cell| Arena::distance(here, *cell) <= MATE_BLOCK_RANGE)
        .collect();

    let openness = |dir: Dir| crate::vision::openness_avoiding(arena, here, dir, &near);
    let widest = Dir::ALL.iter().map(|dir| openness(*dir)).fold(openness(facing), f32::max);

    // Is this heading a view at all, or a face full of masonry?
    let clear = |dir: Dir| openness(dir) >= widest * CLEAR_SHARE;

    // How many known enemies are hidden behind masonry that is side-on to this heading. Zero for
    // the direction they lie in (that is a face full of wall) and for the one opposite it (that
    // is looking away) - and zero too for a heading that is not a view to begin with. That last
    // gate is the whole wall-stare: `flank` is compared *before* openness, so without it a
    // heading at a third of the widest view outranked the open ground beside it just for being
    // side-on to the wall the enemy was behind, and the agent stood there watching masonry for
    // seconds. The flank rule picks which side of a wall to watch; it is not a reason to watch
    // the wall.
    let flank = |dir: Dir| {
        if !clear(dir) {
            return 0;
        }

        hidden
            .iter()
            .filter(|cell| {
                let toward = Dir::toward(here, **cell);

                dir != toward && dir != toward.opposite()
            })
            .count()
    };

    // Which side of the wall this heading watches. Facing the wall is useless and facing away is
    // worse, so `flank` counts the hidden enemies a heading is side-on to - but both ends of a
    // wall are side-on to an enemy behind it, and picking between them is the whole question of
    // "he went behind that wall, which way does he come out". The bearing does answer it: the
    // enemy will come round the end he is nearer to, so the flank his own cell leans towards is
    // the one that sees him first. The lean is that cosine: positive for the flank on his side,
    // negative for the far one, zero for an enemy dead on a compass line.
    //
    // It is a bias between *open* sides and nothing more. A hidden enemy pulls the cosine towards
    // the wall he is behind - which is the heading straight into that wall - and with two enemies
    // hidden on different bearings the flank counts tie at one apiece, so an ungated lean wins on
    // the wall face in front of the agent. A heading whose cone keeps less than three fifths of
    // the widest one available is not a candidate for the lean at all: it is not a view.
    //
    // And the tie-break: of two headings that are worth the same, take the one whose view is
    // the squad's, not a second copy of a mate's cone. This is the whole of the formation rule -
    // nothing assigns sectors, the ground a mate already has in his cone simply is not worth
    // turning for.
    let share = |dir: Dir| crate::vision::unwatched_ground(arena, here, dir, &near, watchers);

    let lean = |dir: Dir| -> f32 {
        if !clear(dir) {
            return NO_LEAN;
        }

        let (step_x, step_y) = dir.step();

        hidden
            .iter()
            .map(|cell| {
                let (dx, dy) = ((cell.0 - here.0) as f32, (cell.1 - here.1) as f32);
                let reach = (dx * dx + dy * dy).sqrt().max(1.);

                (step_x as f32 * dx + step_y as f32 * dy) / reach
            })
            .sum()
    };

    let score_of = |dir: Dir| -> Heading {
        let (seen, aim) = coverage(dir);

        Heading {
            seen,
            aim,
            flank: flank(dir),
            lean: lean(dir),
            share: share(dir),
            open: openness(dir),
            clear: clear(dir),
        }
    };

    // More known enemies in the cone wins outright; then the one with them most squarely in it;
    // then more hidden ones faced side-on; then the flank on the hidden enemy's own side; then
    // ground a mate is not already watching; and only then raw open air. A heading that ties the
    // current one stays put.
    let mut best = facing;
    let mut best_score = score_of(facing);

    for dir in Dir::ALL {
        let candidate = score_of(dir);

        if candidate.better_than(&best_score) {
            best_score = candidate;
            best = dir;
        }
    }

    // The threat weight is both terms together: a heading chosen for the flank of a wall is a
    // threat turn as much as one chosen because it can see the enemy, and the caller's
    // improvement rule must not overrule it for being a narrower view.
    //
    // The last flag says the same for the squad's coverage: a turn taken because the ground this
    // heading holds is already in a mate's cone, and the alternative is ground nobody is watching
    // yet, is worth making even though the new view is no wider than the old one. Without it the
    // caller's "only turn for a wider view" rule quietly undoes every fan-out the ordering above
    // decides - the first man keeps the widest cone and the second one turns back to match it.
    let novel = best_score.clear
        && best_score.share > score_of(facing).share + SHARE_MARGIN;

    (best != facing).then_some((best, best_score.seen + best_score.flank, best_score.open, novel))
}

/// How long a slice holds the heading it turned to look with.
///
/// A little over half a second: long enough to take in what the cone found and to be seen doing it,
/// short enough that an agent which has nothing more to slice is not left staring.
const SLICE_PIE_TICKS: u64 = 40;

/// The open side of this cell that the agent is not watching, as a cell to put its nose on.
///
/// For each direction with open ground, the neighbour is checked against the current cone - a side
/// already in view is not blind - and of the blind ones the widest is chosen, looking as far down
/// it as there is space. `None` when every open side is already in the cone: there is nothing to
/// slice.
pub(crate) fn unwatched_side(arena: &Arena, here: (i32, i32), facing: Dir) -> Option<(i32, i32)> {
    let mut best: Option<(f32, (i32, i32))> = None;

    for dir in Dir::ALL {
        let (step_x, step_y) = dir.step();
        let next = (here.0 + step_x, here.1 + step_y);

        if !arena.is_free(next.0, next.1) {
            continue;
        }

        if crate::vision::sees(arena, here, facing, next) {
            continue;
        }

        let mut peek = next;

        for reach in 2..=4 {
            let cell = (here.0 + step_x * reach, here.1 + step_y * reach);

            if !arena.is_free(cell.0, cell.1) {
                break;
            }

            peek = cell;
        }

        let score = crate::vision::openness(arena, here, dir);

        if best.is_none_or(|(widest, _)| score > widest) {
            best = Some((score, peek));
        }
    }

    best.map(|(_, peek)| peek)
}

/// Slices the pie: an agent that picked Slice and has arrived at its corner turns to look down the
/// side of it that it cannot see.
///
/// The walking half of the pick is an `AdvanceTo`, which the router has already spent and dropped
/// by the time this runs; what is left is the geometric question - which open side of this cell is
/// outside my cone - asked while standing still, and answered with a `LookAt` like any other.
/// Nothing counts turns or corners: the agent looked, the cone now holds that ground, and the next
/// decision starts from what it can see.
pub fn slice_the_pie(
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    slice_id: Res<crate::brain::SliceIdentity>,
    mut histories: Query<&mut cranium_core::hysteresis::ActionHistory>,
    mut agents: Query<
        (
            Entity,
            &Position,
            &Facing,
            &mut crate::brain::LookAt,
            &crate::brain::SliceTo,
            Option<&MemoryComponent>,
        ),
        (With<Agent>, Without<Route>),
    >,
) {
    for (entity, position, facing, mut look, slice, memory) in agents.iter_mut() {
        let here = position.cell();

        // Still walking, or not at the corner yet: the turn is what happens on arrival.
        if Arena::distance(here, slice.cell) > 1 {
            continue;
        }

        // Arrival is the end of the Slice, whether or not there turns out to be anything to look
        // at from here. The walk was the substance of the pick; closing it out on arrival - not
        // on the turn, which is two ticks later and may never happen at all - is what makes
        // `cranium:recency_penalty` bite: after this the same corner scores zero for the window,
        // so the next decision has to find somewhere else to be. Without it the two ticks
        // between arriving and turning are a window in which the pick is re-scored, still wins,
        // and the agent sits at one corner being handed it again every decision. Same reasoning
        // as `face_targets` and the end of a Turn.
        if let (Some(slice), Ok(mut history)) = (slice_id.0.as_ref(), histories.get_mut(entity)) {
            history.conclude_action(slice, cranium_core::hysteresis::Outcome::Succeeded);
        }

        // And the corner is filed as looked round, which is the other half of the hysteresis: the
        // pick itself is penalised for the window, but the Action as a whole is what has to stop
        // being chosen - every corner within reach has a blind side, so `arena::Slicing` would
        // otherwise hand this agent the next one down the wall for as long as it stood there.
        if let Some(memory) = memory {
            crate::brain::remember_cleared(&memory.0, slice.cell, clock.tick());
        }

        if clock.tick() < look.until {
            continue;
        }

        let Some(peek) = unwatched_side(&arena, here, facing.0) else {
            continue;
        };

        look.cell = peek;
        look.until = clock.tick() + SLICE_PIE_TICKS;
    }
}

/// Keeps the nose on a chosen map point for as long as that intent holds.
///
/// Runs after the router, which is the whole point: a step sets the heading to the step, and this
/// sets it back to the point, so an agent walking a square around something it is watching turns at
/// every vertex and keeps the point in its cone the entire way. That is strafing, and it is what
/// makes an ambush - "walk to this doorway, keep the road covered" - a one-line intent instead of
/// a special case. With no intent holding, nothing here runs and facing falls back to the old rule:
/// the agent turns with its step.
pub fn face_look_at(
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    mut agents: Query<
        (
            &Position,
            &mut Facing,
            &mut crate::agents::Jitter,
            &crate::brain::LookAt,
            &crate::agents::Slot,
        ),
        With<Agent>,
    >,
) {
    let now = clock.tick();

    for (position, mut facing, mut jitter, look, slot) in agents.iter_mut() {
        // Expired intents are not removed, only ignored: the component is always present, so
        // nothing here depends on a deferred command landing on the right generation.
        if now >= look.until {
            continue;
        }

        let here = position.cell();
        let (dx, dy) = Dir::toward(here, look.cell).step();
        let blocked = !arena.is_free(here.0 + dx, here.1 + dy);

        if let Some(wanted) = look_at_turn(here, look.cell, facing.0, blocked) {
            debug!(
                "look-at t{} slot {} at {:?}: {:?} -> {:?}, onto {:?}",
                now, slot.0, here, facing.0, wanted, look.cell
            );

            facing.0 = wanted;

            // A deliberate turn, as opposed to a step that happens to face somewhere. Charged
            // once per change of heading, which is why tracking costs aim at the corners and
            // nothing in between.
            jitter.turned();
        }
    }
}

/// Whether tracking a point means turning, given that the way there may be a wall.
///
/// The `blocked` case is the wall-stare guard: a point on the far side of the masonry in front of
/// the agent is not a reason to press its nose into that masonry. The agent keeps its heading until
/// it has walked clear - and because a tracking intent is refreshed by re-deciding rather than by
/// a tracker left running, "walked clear" is a thing that actually happens.
pub(crate) fn look_at_turn(
    here: (i32, i32),
    cell: (i32, i32),
    facing: Dir,
    blocked: bool,
) -> Option<Dir> {
    if cell == here || blocked {
        return None;
    }

    let wanted = Dir::toward(here, cell);

    (wanted != facing).then_some(wanted)
}

/// What every agent is looking at, once every `LOOK_PERIOD_TICKS` ticks.
///
/// "Staring at the wall" is a *state*, not an event: an agent that is standing still and never
/// picks Turn keeps whatever heading its last step or turn gave it, which may point at masonry -
/// and the look reflex that exists to fix this only fires when it can improve on the current cone.
/// So this dumps the state the reflex is judging: heading, how open the cone is, whether a turn is
/// in flight, and whether the thing it is shooting at is even inside the cone.
pub fn report_facing(
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    mut last: Local<u64>,
    agents: Query<(
        &Position,
        &Facing,
        &crate::agents::Slot,
        Option<&Route>,
        Option<&crate::brain::FaceTarget>,
        Option<&crate::combat::ShootAt>,
        &crate::brain::LookAt,
        &crate::agents::Team,
        &crate::agents::Health,
        Option<&crate::brain::PointMan>,
    ), With<Agent>>,
    targets: Query<&Position>,
) {
    let now = crate::round_ticks(clock.tick(), epoch.0, &mut last);

    if now.saturating_sub(*last) < LOOK_PERIOD_TICKS {
        return;
    }

    *last = now;

    // Snapshot first: each sample wants to know where the agent's squad is, and iterating the
    // query while asking it about other rows is not a thing a Bevy query lets us do.
    let squad: Vec<(u8, (i32, i32))> = agents
        .iter()
        .filter(|(_, _, _, _, _, _, _, _, health, _)| health.is_alive())
        .map(|(position, _, _, _, _, _, _, team, _, _)| (team.0, position.cell()))
        .collect();

    for (position, facing, slot, route, turned, shoot_at, look, team, _health, point_man) in agents.iter() {
        let here = position.cell();

        // How far the nearest living squad-mate is, which is the number the cohesion
        // consideration exists to move.
        let mate = squad
            .iter()
            .filter(|(other_team, cell)| *other_team == team.0 && *cell != here)
            .map(|(_, cell)| Arena::distance(here, *cell))
            .min();
        let openness = crate::vision::openness(&arena, here, facing.0);

        let mut best = (facing.0, openness);

        for dir in Dir::ALL {
            let score = crate::vision::openness(&arena, here, dir);

            if score > best.1 {
                best = (dir, score);
            }
        }

        let turning = match turned {
            Some(intent) => clock.tick().saturating_sub(intent.since) <= crate::brain::FACE_HOLD_TICKS,
            None => false,
        };

        let quarry = shoot_at
            .and_then(|intent| targets.get(intent.0).ok())
            .map(|target| target.cell());

        // Both sides of the comparison in the same units: `now` is the tick within the round,
        // the intent's expiry is on the absolute clock. Comparing the two directly made every
        // LookAt read as tracking for hundreds of ticks longer than it really was.
        match quarry {
            Some(cell) => debug!(
                "face t{} slot {} at {:?}: looking {:?} (openness {:.2}, widest {:?} {:.2}), \
                 walking {}, turn in flight {}; tracking {:?} until {}; mate {:?} point man {}; quarry {:?} {:?}, in the cone: {} (visible from {} of 4)",
                now,
                slot.0,
                here,
                facing.0,
                openness,
                best.0,
                best.1,
                route.is_some(),
                turning,
                (clock.tick() < look.until).then_some(look.cell),
                look.until.saturating_sub(epoch.0),
                mate,
                point_man.is_some(),
                cell,
                Dir::toward(here, cell),
                crate::vision::sees(&arena, here, facing.0, cell),
                Dir::ALL
                    .iter()
                    .filter(|dir| crate::vision::sees(&arena, here, **dir, cell))
                    .count()
            ),
            None => debug!(
                "face t{} slot {} at {:?}: looking {:?} (openness {:.2}, widest {:?} {:.2}), \
                 walking {}, turn in flight {}; no quarry",
                now, slot.0, here, facing.0, openness, best.0, best.1, route.is_some(), turning
            ),
        }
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
    walkers: Query<(Entity, &Position, &crate::brain::PatrolTo, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    mut chaos: ResMut<crate::brain::SearchChaos>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, patrol, team) in walkers.iter() {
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

        // A search walks towards a report, not towards the enemy: the point is to look around the
        // last known cell, not to arrive at it by the shortest, most exposed line.
        if let Some(steps) = arena.route(here, destination, &blocked, threat.for_team(team.0)) {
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
    walkers: Query<(Entity, &Position, &crate::brain::WanderTo, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, _wander, team) in walkers.iter() {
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

        if let Some(steps) = arena.route(here, destination, &blocked, threat.for_team(team.0)) {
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
    walkers: Query<(Entity, &Position, &crate::brain::Regrouping, &crate::agents::Team), Without<Route>>,
    others: Query<(Entity, &Position), With<Agent>>,
    threat: Res<crate::threat::Threat>,
) {
    for (entity, position, _regrouping, team) in walkers.iter() {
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

        if let Some(steps) = arena.route(here, destination, &blocked, threat.for_team(team.0)) {
            debug!("plan_regroup_routes: {entity:?} answering a call at {destination:?}");
            if let Some(mut target) = commands.if_alive(entity) { target.insert(Route { steps, wait: 0 }); }
        }
    }
}

/// Fails the run if two agents *are* on one cell, whatever the claims believe.
///
/// `advance_routes` asserts on its own claim set, which catches the arbitration going wrong. This
/// catches everything the claims cannot see: a second writer of `Position`, a spawn on a busy
/// cell, an agent that appears from somewhere. Two different failure modes, two different checks -
/// and this one is deliberately the dumb one, so it has nothing to be wrong about.
pub fn assert_no_stacking(
    agents: Query<(Entity, &Position, &crate::agents::Slot), With<Agent>>,
    run: Res<crate::RunSeed>,
    seed: Res<crate::Seed>,
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
) {
    let mut seen: Vec<((i32, i32), &crate::agents::Slot)> = Vec::new();

    for (_, position, slot) in agents.iter() {
        let cell = position.cell();

        if let Some((_, other)) = seen.iter().find(|(seen_cell, _)| *seen_cell == cell) {
            panic!(
                "\nSTACKED (position check): slots {} and {} are both on cell {:?}\n  round {} of run {}, round seed {}, tick {}\n  replay with: arena {} {}\n",
                slot.0,
                other.0,
                cell,
                run.round,
                run.base,
                seed.0,
                clock.tick().saturating_sub(epoch.0),
                run.base,
                run.round
            );
        }

        seen.push((cell, slot));
    }
}

#[cfg(test)]
mod test {
    use super::{best_heading, look_at_turn, route_beside, stacked_pair, unwatched_side, Heading};
    use crate::grid::{Arena, Dir};

    #[test]
    fn a_known_enemy_beats_an_open_corridor() {
        // The bug this replaces: a standing agent picked the heading with the widest cone, so from
        // behind cover it turned its back on a threat it had just identified and admired the open
        // ground instead. Here the enemy is east and the only open ground is west.
        let mut arena = Arena::new(21, 21);

        // A pinch of masonry either side of the eastward line: the cone narrows to a slit, and the
        // view west stays wide open.
        for y in [3, 4, 5, 7, 8, 9] {
            arena.set_wall(8, y);
        }

        let chosen = best_heading(&arena, (5, 6), Dir::North, &[(12, 6)], &[], &[]);

        assert_eq!(chosen.map(|(dir, _, _, _)| dir), Some(Dir::East));
    }

    #[test]
    fn an_agent_already_watching_its_enemy_stays_put() {
        let mut arena = Arena::new(21, 21);

        for y in [3, 4, 5, 7, 8, 9] {
            arena.set_wall(8, y);
        }

        assert_eq!(best_heading(&arena, (5, 6), Dir::East, &[(12, 6)], &[], &[]), None);
    }

    #[test]
    fn with_nothing_known_the_widest_heading_wins() {
        // The old behaviour, still correct when there is nothing to look at: from beside a wall, a
        // standing agent turns to the side that is open.
        let mut arena = Arena::new(21, 21);

        for y in 0..21 {
            arena.set_wall(0, y);
        }

        let chosen = best_heading(&arena, (2, 10), Dir::West, &[], &[], &[]);

        assert!(matches!(chosen.map(|(dir, _, _, _)| dir), Some(Dir::East | Dir::North | Dir::South)));
    }

    #[test]
    fn an_enemy_behind_a_wall_is_watched_by_facing_along_it() {
        // The bug this replaces: an enemy behind masonry is visible from no heading, so the widest
        // cone decided - and the widest cone is the open ground away from the enemy. The wall
        // does not move; what has to be watched is the way round it, which is the heading
        // parallel to the wall, perpendicular to the direction the enemy lies in.
        let mut arena = Arena::new(21, 21);

        for y in 0..21 {
            arena.set_wall(8, y);
        }

        // Enemy east of the wall, agent west of it, facing away down the open floor.
        let chosen = best_heading(&arena, (5, 6), Dir::West, &[(12, 6)], &[], &[]);

        assert!(matches!(chosen.map(|(dir, _, _, _)| dir), Some(Dir::North | Dir::South)));
    }

    #[test]
    fn the_end_of_the_wall_an_enemy_is_nearest_is_the_one_watched() {
        // Both ends of a wall are side-on to an enemy behind it, so facing along the wall alone
        // cannot tell them apart - and openness picks whichever end of the room looks bigger,
        // which is the end he is *not* coming round. The enemy here lies to the north-east of the
        // agent: north is the flank he comes out of, south is the far one.
        let mut arena = Arena::new(21, 21);

        for y in 0..21 {
            arena.set_wall(8, y);
        }

        let chosen = best_heading(&arena, (5, 10), Dir::West, &[(12, 5)], &[], &[]);

        assert_eq!(chosen.map(|(dir, _, _, _)| dir), Some(Dir::North));
    }

    #[test]
    fn the_lean_never_picks_the_wall_face_an_enemy_is_hiding_behind() {
        // Two enemies hidden on different bearings: each heading is side-on to one of them, so
        // every flank count ties at one - and the lean then points straight at the wall face in
        // front of the agent, because an enemy behind a wall is exactly what the cosine is
        // pulled towards. A blocked side must not become available on the strength of a bias.
        let mut arena = Arena::new(21, 21);

        for y in 0..21 {
            arena.set_wall(8, y);
        }

        let chosen = best_heading(&arena, (5, 10), Dir::West, &[(12, 2), (12, 10)], &[], &[]);

        assert_eq!(
            chosen.map(|(dir, _, _, _)| dir),
            Some(Dir::North),
            "the lean chose a side that is looking at masonry: {chosen:?}"
        );
    }

    #[test]
    fn a_goal_somebody_is_standing_on_is_walked_to_beside() {
        // A goal that is occupied cannot be walked to - not by a detour, at all - and the walk is
        // to the cell next to it instead. This is what keeps a pick whose cell is a friend's feet
        // from being a pick that never moves.
        let arena = Arena::new(21, 21);

        let blocked = [(10, 10)];

        let route = route_beside(&arena, (5, 10), (10, 10), &blocked, &[]).expect("a way there");

        let last = route.last().copied().expect("a last step");

        assert_eq!(Arena::distance(last, (10, 10)), 1, "ended at {last:?}");

        // The route itself may not walk through the occupied cell either.
        assert!(!route.contains(&(10, 10)));

        // With the goal free the route ends on it, like any other walk.
        let route = route_beside(&arena, (5, 10), (10, 10), &[], &[]).expect("a way there");

        assert_eq!(route.last().copied(), Some((10, 10)));

        // Already on the cell it would walk to instead: nothing to walk.
        assert_eq!(route_beside(&arena, (9, 9), (10, 10), &blocked, &[]), Some(Vec::new()));
    }

    #[test]
    fn a_heading_that_has_him_squarely_in_view_beats_one_that_only_clips_him() {
        // A body half in the cone counts as in view, so a target on a rim can be "seen" from
        // two headings at once. Between those the one with him down the middle is the one that
        // can shoot him; and the novel-view term is a tie-break, not a rival - a sliver of extra
        // unwatched floor does not buy turning away from him.
        let rim = Heading { seen: 1, aim: 0.3, flank: 0, lean: 0., share: 0.5, open: 0.5, clear: true };
        let squarely = Heading { aim: 0.9, ..rim };

        assert!(squarely.better_than(&rim));
        assert!(!rim.better_than(&squarely));

        // Same aim, a little more novel ground: not enough to turn for.
        let sliver = Heading { share: 0.56, ..rim };

        assert!(!sliver.better_than(&rim));

        // A view nobody else is holding is worth turning for.
        let new_ground = Heading { share: 0.75, ..rim };

        assert!(new_ground.better_than(&rim));
    }

    #[test]
    fn a_mates_sector_is_not_watched_twice() {
        // Two men at the same corner both facing the same way is one cone with a blind side.
        // With nothing to shoot at, the ground a squad-mate already has in his cone is not worth
        // turning for - so a man whose own heading is a copy of his mate's turns somewhere else.
        let arena = Arena::new(21, 21);

        let watchers = [((9, 10), Dir::East)];

        let chosen = best_heading(&arena, (10, 10), Dir::East, &[], &[], &watchers);

        assert!(
            chosen.is_some_and(|(dir, _, _, _)| dir != Dir::East),
            "kept a duplicate of the mate's cone: {chosen:?}"
        );
    }

    #[test]
    fn a_clear_view_nobody_is_watching_beats_the_widest_one_a_mate_already_holds() {
        // The fan-out when the views are not the same width: between two real views, the one
        // holding ground no mate is watching wins even though it is the narrower of the two.
        // Comparing width first is what let the second man at a corner copy the first one's
        // cone - from adjacent cells the widest heading is almost always the same one.
        let base = Heading { seen: 0, aim: 0., flank: 0, lean: 0., share: 0.5, open: 0.5, clear: true };

        let watched = Heading { share: 0.2, open: 0.8, ..base };
        let fresh = Heading { share: 0.7, open: 0.55, ..base };

        assert!(fresh.better_than(&watched));
    }

    #[test]
    fn a_heading_that_is_not_a_view_is_not_preferred_for_novelty() {
        // ...but the wall-stare guard holds: a heading under CLEAR_SHARE of the widest one is
        // not a candidate for the novelty preference however unwatched it is.
        let base = Heading { seen: 0, aim: 0., flank: 0, lean: 0., share: 0.5, open: 0.5, clear: true };

        let corner = Heading { share: 0.9, open: 0.3, clear: false, ..base };
        let widest = Heading { share: 0.1, open: 0.8, clear: true, ..base };

        assert!(!corner.better_than(&widest));
        assert!(widest.better_than(&corner));
    }

    #[test]
    fn a_squad_mate_in_front_is_not_aimed_at() {
        // Stacked side by side, the rear man of a pair used to keep the heading its last step gave
        // it - straight into his leader's back - because that direction is "open" if only the
        // map is asked. A friend is as solid as a pillar for the purpose of where to look.
        let arena = Arena::new(21, 21);

        let chosen = best_heading(&arena, (10, 10), Dir::East, &[], &[(11, 10)], &[]);

        assert!(
            chosen.is_some_and(|(dir, _, _, _)| dir != Dir::East),
            "the rear man kept aiming through his leader: {chosen:?}"
        );
    }

    #[test]
    fn an_enemy_behind_a_squad_mate_is_not_counted_as_seen() {
        // The enemy is in the cone and in the open, but the friend stands between: the heading
        // through the friend must not score as one that has the enemy.
        let arena = Arena::new(21, 21);

        let through = best_heading(&arena, (10, 10), Dir::North, &[(16, 10)], &[(12, 10)], &[]);
        let clear = best_heading(&arena, (10, 10), Dir::North, &[(16, 10)], &[], &[]);

        assert_eq!(clear.map(|(dir, _, _, _)| dir), Some(Dir::East));
        assert!(
            through.is_none_or(|(dir, _, _, _)| dir != Dir::East),
            "a friend's back counted as a view of the enemy: {through:?}"
        );
    }

    #[test]
    fn a_wall_flank_still_yields_to_an_enemy_in_sight() {
        // Flank is the second question, not the first: an enemy in the cone wins over one behind
        // a wall, even though only the hidden one scores on the flank term.
        let mut arena = Arena::new(21, 21);

        for y in 0..21 {
            arena.set_wall(8, y);
        }

        let chosen = best_heading(&arena, (5, 6), Dir::West, &[(12, 6), (5, 12)], &[], &[]);

        assert_eq!(chosen.map(|(dir, _, _, _)| dir), Some(Dir::South));
    }

    use crate::brain::{backed_score, slicing_score, ward_score, SquadWatch};

    #[test]
    fn a_corner_with_nothing_blind_about_it_is_not_worth_slicing() {
        let arena = Arena::new(21, 21);

        // From (10, 10) facing east, the ground beside (11, 12) - south and out of the 90-degree
        // east cone - is not in view from here: worth walking over to slice.
        assert!(slicing_score(&arena, (10, 10), Dir::East, (11, 12)) > 0.);

        // The cell it already stands on is not a corner to walk to.
        assert_eq!(slicing_score(&arena, (10, 10), Dir::East, (10, 10)), 0.);
    }

    #[test]
    fn the_pie_is_cut_down_the_side_not_in_view() {
        // A corner: masonry north and west, open ground east (in view) and south (not). The turn
        // goes south, as far down the lane as the reach allows.
        let mut arena = Arena::new(21, 21);

        arena.set_wall(10, 9);
        arena.set_wall(9, 10);

        assert_eq!(unwatched_side(&arena, (10, 10), Dir::East), Some((10, 14)));

        // Facing south there is nothing blind left downhill of the cone: a corner with every
        // open side in view has no pie to cut.
        arena.set_wall(10, 11);

        assert_eq!(unwatched_side(&arena, (10, 10), Dir::East), None);
    }

    #[test]
    fn the_hold_is_worth_something_only_while_somebody_is_bounding() {
        // Not a resting state: with nobody walking, there is nothing to cover, and a hold two
        // men will both pick is a stalemate.
        let idle = SquadWatch { squad: true, own: true, covered: false, bounding: false };
        let bounding = SquadWatch { bounding: true, ..idle };

        assert_eq!(ward_score(&bounding), 1.);
        assert_eq!(ward_score(&idle), 0.);
    }

    #[test]
    fn there_is_no_overwatch_without_a_target_or_a_squad() {
        let alone = SquadWatch { squad: false, own: true, covered: false, bounding: false };
        let blind = SquadWatch { squad: true, own: false, covered: false, bounding: true };

        assert_eq!(ward_score(&alone), 0.);
        assert_eq!(ward_score(&blind), 0.);
    }

    #[test]
    fn a_covered_bound_beats_an_uncovered_one_but_neither_is_vetoed() {
        let covered = SquadWatch { squad: true, own: false, covered: true, bounding: false };
        let bare = SquadWatch { covered: false, ..covered };

        assert_eq!(backed_score(&covered), 1.);
        assert_eq!(backed_score(&bare), 0.5);
    }

    #[test]
    fn dir_toward_points_from_the_eye_to_the_target() {
        // Pinned because everything about looking the wrong way would start here.
        assert_eq!(Dir::toward((5, 5), (9, 5)), Dir::East);
        assert_eq!(Dir::toward((9, 5), (5, 5)), Dir::West);
        assert_eq!(Dir::toward((5, 9), (5, 5)), Dir::North);
        assert_eq!(Dir::toward((5, 5), (5, 9)), Dir::South);
    }

    #[test]
    fn the_cone_is_drawn_on_the_side_the_agent_faces() {
        // The drawn shadow and the tested cone have to agree, or an agent that is watching its
        // enemy is *shown* watching the other way - which looks exactly like a flipped direction.
        let arena = Arena::new(41, 41);

        for facing in Dir::ALL {
            let (dx, dy) = facing.step();
            let ahead = (20 + dx * 6, 20 + dy * 6);
            let behind = (20 - dx * 6, 20 - dy * 6);

            assert!(crate::vision::sees(&arena, (20, 20), facing, ahead));
            assert!(!crate::vision::sees(&arena, (20, 20), facing, behind));

            let polygon = crate::vision::visible_polygon(&arena, (20, 20), facing);
            let tip = polygon[polygon.len() / 2];

            // World space: y is up, the grid's y is down.
            assert!(tip.x * dx as f32 - tip.y * dy as f32 > 0., "cone points away from {facing:?}");
        }
    }

    #[test]
    fn tracking_a_point_to_the_east_turns_an_agent_facing_north() {
        assert_eq!(look_at_turn((5, 5), (9, 5), Dir::North, false), Some(Dir::East));
    }

    #[test]
    fn an_agent_already_facing_its_point_is_left_alone() {
        assert_eq!(look_at_turn((5, 5), (9, 5), Dir::East, false), None);
    }

    #[test]
    fn a_point_underfoot_is_not_a_heading() {
        assert_eq!(look_at_turn((5, 5), (5, 5), Dir::North, false), None);
    }

    #[test]
    fn a_point_on_the_far_side_of_a_wall_does_not_turn_the_agent() {
        // The cell in that direction is masonry, so the agent keeps its own heading until it has
        // walked somewhere the way is clear. This is the difference between watching a doorway
        // and pressing a nose against the wall beside it.
        assert_eq!(look_at_turn((5, 5), (9, 5), Dir::North, true), None);
    }
    use bevy::prelude::Entity;

    fn entity(index: u32) -> Entity {
        Entity::from_bits(u64::from(index))
    }

    /// The assertion is only worth having if it can be shown to fire.
    #[test]
    fn two_agents_on_one_cell_is_a_clash() {
        let claims = vec![(entity(1), (3, 4)), (entity(2), (5, 6)), (entity(3), (3, 4))];

        assert_eq!(stacked_pair(&claims), Some((entity(1), entity(3), (3, 4))));
    }

    #[test]
    fn agents_on_separate_cells_are_not_a_clash() {
        let claims = vec![(entity(1), (3, 4)), (entity(2), (4, 4)), (entity(3), (3, 5))];

        assert_eq!(stacked_pair(&claims), None);
    }

    /// One agent with two claims would also be a clash in the set, but it never reaches the check:
    /// the stepping loop updates an agent's claim rather than adding a second one. Pinned here so
    /// the test above is not accidentally passing for the wrong reason.
    #[test]
    fn the_same_agent_twice_is_reported_by_entity() {
        let claims = vec![(entity(1), (3, 4)), (entity(1), (3, 4))];

        assert_eq!(stacked_pair(&claims), Some((entity(1), entity(1), (3, 4))));
    }
}
