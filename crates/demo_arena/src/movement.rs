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

        match arena.route(here, step, &blocked, threat.for_team(team.0)) {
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
) {
    for (entity, position, intent, team) in advancers.iter() {
        let here = position.cell();
        let step = intent.cell;

        if Arena::distance(here, step) <= 1 {
            if let Some(mut target) = commands.if_alive(entity) {
                target.remove::<crate::brain::AdvanceTo>();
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
        let route = arena.route(here, step, &blocked, threat.for_team(team.0));

        // No path means no intent: leaving it in place would ask the same question every tick and
        // never get a different answer, so the agent re-decides instead of milling about.
        let Some(mut target) = commands.if_alive(entity) else {
            continue;
        };

        match route {
            Some(steps) => {
                debug!("plan_advance_routes: {entity:?} to {step:?} ({} steps)", steps.len());

                target.insert(Route { steps, wait: 0 });
                target.remove::<crate::brain::AdvanceTo>();
            }
            None => {
                debug!("plan_advance_routes: no path for {entity:?} to {step:?}");

                target.remove::<crate::brain::AdvanceTo>();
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

        let current = crate::vision::openness_avoiding(&arena, here, facing.0, &friends);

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

        let Some((best, threat, best_score)) =
            best_heading(&arena, here, facing.0, &known, &friends, &watchers)
        else {
            continue;
        };

        // The 40% rule is for widening the cone, not for facing a threat: an agent that can see a
        // known enemy from a heading it is not using - or can watch the flank of the wall hiding
        // it - should take that heading even if the view is narrower.
        if threat == 0 && current > 0. && best_score < current * LOOK_IMPROVEMENT {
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
/// prefer it. Half: a heading down a corridor or round the end of a wall is still a side worth
/// watching, a heading into the wall an enemy is hiding behind is not.
const CLEAR_SHARE: f32 = 0.5;

/// The lean of a heading that is pressed against a blocker, i.e. never a reason to turn. Any
/// finite negative number works; it has to be a number, because the comparisons subtract it.
const NO_LEAN: f32 = -1e9;

pub(crate) fn best_heading(
    arena: &Arena,
    here: (i32, i32),
    facing: Dir,
    known: &[(i32, i32)],
    friends: &[(i32, i32)],
    watchers: &[((i32, i32), Dir)],
) -> Option<(Dir, usize, f32)> {
    // What this heading can actually see, and that includes not seeing *through* a squad-mate:
    // an enemy behind a friend is not a target this cone can shoot, so a heading that only holds
    // him through the friend's back must not outscore one that really has him.
    let coverage = |dir: Dir| {
        known
            .iter()
            .filter(|cell| crate::vision::sees_avoiding(arena, here, dir, **cell, friends))
            .count()
    };

    // The ones behind masonry: visible from no heading, so what has to be watched is the way
    // round.
    let hidden: Vec<(i32, i32)> = known
        .iter()
        .copied()
        .filter(|cell| !arena.has_line_of_sight(here, *cell))
        .collect();

    // How many known enemies are hidden behind masonry that is side-on to this heading. Zero for
    // the direction they lie in (that is a face full of wall) and for the one opposite it (that
    // is looking away).
    let flank = |dir: Dir| {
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
    // the wall face in front of the agent. A heading whose cone gets less than half the reach of
    // the widest one available is not a candidate for the lean at all: it is not a view.
    let openness = |dir: Dir| crate::vision::openness_avoiding(arena, here, dir, friends);
    let widest = Dir::ALL.iter().map(|dir| openness(*dir)).fold(openness(facing), f32::max);

    // And the tie-break: of two headings that are worth the same, take the one whose view is
    // the squad's, not a second copy of a mate's cone. This is the whole of the formation rule -
    // nothing assigns sectors, the ground a mate already has in his cone simply is not worth
    // turning for.
    let share = |dir: Dir| crate::vision::unwatched_ground(arena, here, dir, friends, watchers);

    let lean = |dir: Dir| -> f32 {
        if openness(dir) < widest * CLEAR_SHARE {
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

    let mut best = facing;
    let mut best_seen = coverage(facing);
    let mut best_flank = flank(facing);
    let mut best_lean = lean(facing);
    let mut best_score = openness(facing);
    let mut best_share = share(facing);

    for dir in Dir::ALL {
        let seen = coverage(dir);
        let around = flank(dir);
        let leaning = lean(dir);
        let score = openness(dir);
        let spreading = share(dir);

        // More known enemies in the cone wins outright; then more hidden ones faced side-on;
        // then the flank on the hidden enemy's own side; then the ground a mate is not already
        // watching; and only then raw open air, for two headings that see the same new ground.
        // A heading that ties the current one stays put.
        let better = seen > best_seen
            || (seen == best_seen
                && (around > best_flank
                    || (around == best_flank
                        && (leaning > best_lean + LEAN_MARGIN
                            || ((leaning - best_lean).abs() <= LEAN_MARGIN
                                && (spreading > best_share + 0.02
                                    || ((spreading - best_share).abs() <= 0.02
                                        && score > best_score)))))));

        if better {
            best_seen = seen;
            best_flank = around;
            best_lean = leaning;
            best_score = score;
            best_share = spreading;
            best = dir;
        }
    }

    // The threat weight is both terms together: a heading chosen for the flank of a wall is a
    // threat turn as much as one chosen because it can see the enemy, and the caller's
    // improvement rule must not overrule it for being a narrower view.
    (best != facing).then_some((best, best_seen + best_flank, best_score))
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
                (now < look.until).then_some(look.cell),
                look.until,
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
    use super::{best_heading, look_at_turn, stacked_pair};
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

        assert_eq!(chosen.map(|(dir, _, _)| dir), Some(Dir::East));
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

        assert!(matches!(chosen.map(|(dir, _, _)| dir), Some(Dir::East | Dir::North | Dir::South)));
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

        assert!(matches!(chosen.map(|(dir, _, _)| dir), Some(Dir::North | Dir::South)));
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

        assert_eq!(chosen.map(|(dir, _, _)| dir), Some(Dir::North));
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
            chosen.map(|(dir, _, _)| dir),
            Some(Dir::North),
            "the lean chose a side that is looking at masonry: {chosen:?}"
        );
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
            chosen.is_some_and(|(dir, _, _)| dir != Dir::East),
            "kept a duplicate of the mate's cone: {chosen:?}"
        );
    }

    #[test]
    fn a_squad_mate_in_front_is_not_aimed_at() {
        // Stacked side by side, the rear man of a pair used to keep the heading its last step gave
        // it - straight into his leader's back - because that direction is "open" if only the
        // map is asked. A friend is as solid as a pillar for the purpose of where to look.
        let arena = Arena::new(21, 21);

        let chosen = best_heading(&arena, (10, 10), Dir::East, &[], &[(11, 10)], &[]);

        assert!(
            chosen.is_some_and(|(dir, _, _)| dir != Dir::East),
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

        assert_eq!(clear.map(|(dir, _, _)| dir), Some(Dir::East));
        assert!(
            through.is_none_or(|(dir, _, _)| dir != Dir::East),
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

        assert_eq!(chosen.map(|(dir, _, _)| dir), Some(Dir::South));
    }

    use crate::brain::{backed_score, ward_score, SquadWatch};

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
