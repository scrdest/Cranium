/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! The part that makes this an example of Cranium rather than an example of Bevy.
//! 
//! One loop, four moving parts:
//! 
//! - a **ContextFetcher** answers "who could this agent act on?" - here, every enemy it can see,
//!   one `Context` per candidate;
//! - a **Consideration** scores each `(Action, Context)` pair in `0..1` from the agent's own state;
//! - the **ActionSet** is the menu: which Actions exist, which fetcher feeds them, and which
//!   Considerations weigh them up;
//! - an **ActionHandler**, once Cranium picks the winner, turns the chosen Context into something
//!   the game systems understand.
//! 
//! Everything Cranium does not decide - what a route is, what a shot does - belongs to the game.
//! That split is the point of the demo: the AI never touches movement or damage, it only picks.

use bevy::prelude::*;

use cranium_core::clock::CraniumClock;
use cranium_core::memories::{MemoryComponent, RegisterMemorySlot};
use crate::agents::Health;
use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs};
use cranium_core::ai::AIController;
use cranium_core::considerations::ConsiderationInputs;
use cranium_core::context_fetchers::ContextFetcherInputs;
use cranium_core::considerations::AcceptsConsiderationRegistrations;
use cranium_core::context::Context;
use cranium_core::context_fetchers::AcceptsContextFetcherRegistrations;
use cranium_core::events::AiDecisionRequested;
use cranium_core::reflectmap::{ReflectMap, ReflectMapTypeMarker, RegisterReflectMapMarker};
use cranium_core::smart_object::SmartObjects;
use cranium_core::types::{CraniumList, ThreadSafeRef};

use crate::agents::{Agent, Facing, Position, Team};
use crate::cover::{CellMarker, COVER_KEY};
use crate::grid::{Arena, Dir};
use crate::IfAlive;

/// Names are namespaced the way a library would: two plugins can both call a Consideration
/// "Distance" without one quietly replacing the other.
pub const ACTIONSET: &str = "arena::ArenaActions";
pub(crate) const FETCHER_NEAREST_ENEMY: &str = "arena::NearestEnemy";
pub(crate) const CONSIDERATION_COMMITMENT: &str = "arena::Commitment";
pub(crate) const CONSIDERATION_OFF_AXIS: &str = "arena::OffAxis";
pub(crate) const ACTION_TURN: &str = "arena::Turn";
pub(crate) const ACTION_PATROL: &str = "arena::Patrol";
pub(crate) const FETCHER_WAYPOINTS: &str = "arena::Waypoints";
pub(crate) const CONSIDERATION_WAYPOINT_DICE: &str = "arena::WaypointDice";
pub(crate) const CONSIDERATION_SUPPORT: &str = "arena::CoversTeammate";
pub(crate) const CONSIDERATION_POINT_MAN: &str = "arena::PointMan";
const CONSIDERATION_DISTANCE: &str = "arena::DistanceToTarget";
pub(crate) const CONSIDERATION_HUNTING: &str = "arena::Hunting";
pub(crate) const ACTION_SEARCH: &str = "arena::Search";
pub(crate) const FETCHER_REMEMBERED: &str = "arena::RememberedEnemies";
pub(crate) const FETCHER_IDLE: &str = "arena::IdleSelf";
pub(crate) const CONSIDERATION_ALWAYS: &str = "arena::Always";
pub(crate) const FETCHER_SQUAD: &str = "arena::SquadContext";
pub(crate) const CONSIDERATION_ANSWER: &str = "arena::AnswerCall";
pub(crate) const CONSIDERATION_CALL: &str = "arena::CallForHelp";
pub(crate) const ACTION_REQUEST: &str = "arena::RequestReinforce";
pub(crate) const ACTION_REINFORCE: &str = "arena::Reinforce";
pub(crate) const ACTION_WANDER: &str = "arena::Wander";
const ACTION_ADVANCE: &str = "arena::Advance";
pub(crate) const TARGET_KEY: &str = "target";

/// Marks a `Context` entry that holds the entity this Action would act on.
/// 
/// The demo defines its own marker rather than sharing one, because a marker is a *name* for a
/// slot in a context map: two codebases sharing a marker share a wire format, and nothing else in
/// this demo should be load-bearing for another game.
#[derive(TypePath)]
pub struct TargetMarker;

impl ReflectMapTypeMarker for TargetMarker {
    type Value = Entity;

    const NAME: &'static str = "ArenaTarget";
}

/// What an Action wants done, in the game's vocabulary.
/// 
/// Cranium hands the handler a `Context`; converting that into an intent component is the
/// handler's whole job. The systems downstream never know a decision was involved.
#[derive(Component, Debug, Clone, Copy)]
pub struct MoveToward(pub Entity);

/// Registers everything this demo contributes to Cranium.
/// 
/// Called once, from `main`, so the registration list reads as a table of contents for the AI.
pub fn register(app: &mut App) -> &mut App {
    app.register_memory_slot::<crate::hive::ContactSlot>();
    app.register_map_marker::<TargetMarker>()
        .register_context_fetcher(remembered_enemy_contexts, FETCHER_REMEMBERED)
        .register_consideration(hunting, CONSIDERATION_HUNTING)
        .register_action_handler(search_handler, ACTION_SEARCH)
        .register_context_fetcher(idle_context, FETCHER_IDLE)
        .register_consideration(always, CONSIDERATION_ALWAYS)
        .register_action_handler(wander_handler, ACTION_WANDER)
        .register_context_fetcher(squad_context, FETCHER_SQUAD)
        .register_consideration(answer_call, CONSIDERATION_ANSWER)
        .register_consideration(call_for_help, CONSIDERATION_CALL)
        .register_action_handler(request_reinforce_handler, ACTION_REQUEST)
        .register_action_handler(reinforce_handler, ACTION_REINFORCE)
        .register_context_fetcher(nearest_enemy_contexts, FETCHER_NEAREST_ENEMY)
        .register_consideration(distance_to_target, CONSIDERATION_DISTANCE)
        .register_consideration(commitment, CONSIDERATION_COMMITMENT)
        .register_consideration(off_axis, CONSIDERATION_OFF_AXIS)
        .register_consideration(covers_teammate, CONSIDERATION_SUPPORT)
        .register_consideration(point_man, CONSIDERATION_POINT_MAN)
        .register_action_handler(advance_handler, ACTION_ADVANCE)
        .register_action_handler(turn_handler, ACTION_TURN)
        // Patrol is contributed by the waypoint entities: this is the demo exercising the
        // SmartObject path, where an object advertises a menu rather than an Action.
        .register_context_fetcher(crate::waypoints::waypoint_context, FETCHER_WAYPOINTS)
        .register_consideration(crate::waypoints::waypoint_dice, CONSIDERATION_WAYPOINT_DICE)
        .register_action_handler(crate::waypoints::patrol_handler, ACTION_PATROL);

    // Cover brings its own fetcher, considerations and handler: movement and combat are the two
    // halves of the same decision, and keeping them in one registration makes the split visible.
    crate::cover::register(app)
}

/// Hands Cranium every enemy this agent can see, one `Context` each.
/// 
/// Visibility is the raycast: a candidate behind cover is not a candidate, which is what makes
/// cover worth walking to. The nearest visible enemy is first, and Cranium scores the rest
/// equally - ordering is a courtesy to whoever debugs this, not a hint to the scorer.
fn nearest_enemy_contexts(
    inputs: ContextFetcherInputs,
    agents: Query<(Entity, &Position, &Team, &Facing), With<Agent>>,
    arena: Res<Arena>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let Ok((_, position, team, facing)) = agents.get(ai) else {
        return Vec::new();
    };

    // Only enemies the cone actually contains. What an agent cannot see it cannot aim at, which
    // is the whole point of giving it a direction to look in.
    let mut visible: Vec<(i32, Entity)> = agents
        .iter()
        .filter(|(_, _, other_team, _)| other_team.0 != team.0)
        .filter(|(_, candidate, _, _)| {
            crate::vision::sees(&arena, position.cell(), facing.0, candidate.cell())
        })
        .map(|(entity, candidate, _, _)| {
            (Arena::distance(position.cell(), candidate.cell()), entity)
        })
        .collect();

    visible.sort_by_key(|(distance, _)| *distance);
    visible.truncate(4);

    visible
        .into_iter()
        .map(|(_, entity)| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), entity);

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// How far the agent would have to travel to reach the context's target, as a score.
/// 
/// Raw distance in cells; the Action's `min`/`max` and the curve do the normalising, which keeps
/// the Consideration honest about what it measures and leaves the tuning in the ActionSet.
fn distance_to_target(
    inputs: ConsiderationInputs,
    agents: Query<&Position, With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let here = agents.get(ai).ok()?.cell();

    // Advance now aims at remembered enemies, so the target may already be dead. The memory still
    // knows where it was, and the place an enemy was is still the place worth walking to.
    let there = match agents.get(target) {
        Ok(position) => position.cell(),
        Err(_) => {
            let memory = memories.get(ai).ok()?;

            crate::hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(entity, _)| *entity == target)?
                .1
                .cell()
        }
    };

    Some(Arena::distance(here, there) as f32)
}

/// How willing this agent is to close the distance, from health and temperament.
///
/// The sibling of `Exposure`, which asks how much the agent wants to hide. Two agents in the same
/// state can pick different Actions because one rolled a high `courage`: that is the whole point
/// of a personality, and the reason this is a Consideration and not a branch in a handler.
fn commitment(
    inputs: ConsiderationInputs,
    agents: Query<(&Health, &crate::agents::Personality), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (health, personality) = agents.get(ai).ok()?;

    let courage = personality.get(crate::agents::COURAGE);

    Some((health.fraction() * courage).clamp(0., 1.))
}

/// How far off the agent's heading a target sits, 0 aligned to 1 directly behind.
///
/// Zero when the cone already contains the target, which is what keeps this from being "stand
/// still and stare": there is no score to win by facing someone you are already facing. The
/// distance gate is hearing, not sight - a threat two rooms away is not worth turning for.
///
/// A target behind a wall is not worth turning for either. A remembered contact and a heard
/// shot both point at cells the agent cannot see into, and turning to face them spends the
/// whole cone on masonry - the one thing this action must never do to an agent that was
/// otherwise watching open ground.
fn off_axis(
    inputs: ConsiderationInputs,
    agents: Query<(&Position, &Facing), With<Agent>>,
    memories: Query<&MemoryComponent>,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (here, facing) = agents.get(ai).ok()?;

    let there = match agents.get(target) {
        Ok((position, _)) => position.cell(),
        Err(_) => {
            let memory = memories.get(ai).ok()?;

            crate::hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(entity, _)| *entity == target)?
                .1
                .cell()
        }
    };

    if Arena::distance(here.cell(), there) > crate::vision::RANGE {
        return Some(0.);
    }

    // No point turning towards something the wall would hide anyway.
    if !arena.has_line_of_sight(here.cell(), there) {
        return Some(0.);
    }

    let wanted = Dir::toward(here.cell(), there);

    Some(match wanted == facing.0 {
        true => 0.,
        // A quarter turn is a nuisance; a half turn is being shot in the back.
        false if wanted.step().0 * facing.0.step().0 + wanted.step().1 * facing.0.step().1 == -1 => 1.,
        false => 0.5,
    })
}

/// How far away a teammate still counts as someone to stand beside.
const SUPPORT_RADIUS: i32 = 4;

/// The lowest score this Consideration will hand out.
///
/// A nudge, never a veto: it can reorder cover candidates, but it can never talk an agent out of
/// taking cover - and it returns the full 1.0 when there is nobody to buddy up with, so a lone
/// survivor is unaffected. Low enough that "blocked lane" (which lands on the floor) is clearly
/// worse than "beside a friend" (which lands well above it).
const SUPPORT_FLOOR: f32 = 0.35;

/// How close a candidate's firing lane has to come to a teammate before it counts as blocked.
///
/// A shot landing within `HIT_RADIUS` (0.45) hits, and the aim deviates as it moves, so the
/// margin is set well clear of that: anything nearer than this, and the follower is shooting
/// over his friend's shoulder at best and through him at worst.
pub(crate) const LANE_MARGIN: f32 = 0.85;

/// Distance from a point to a line segment, all in cell coordinates.
///
/// The same arithmetic `combat` uses to decide whether a shot lands: perpendicular distance to
/// the ray, clamped to its ends so a friend behind the shooter is not counted as in front of it.
pub(crate) fn distance_to_segment(point: (i32, i32), a: (i32, i32), b: (i32, i32)) -> f32 {
    let (px, py) = (point.0 as f32, point.1 as f32);
    let (ax, ay) = (a.0 as f32, a.1 as f32);
    let (bx, by) = (b.0 as f32, b.1 as f32);

    let (dx, dy) = (bx - ax, by - ay);
    let length_squared = dx * dx + dy * dy;

    if length_squared <= f32::EPSILON {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }

    let t = (((px - ax) * dx + (py - ay) * dy) / length_squared).clamp(0., 1.);

    let (cx, cy) = (ax + dx * t, ay + dy * t);

    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// Prefers cover beside a teammate, in sight of them, with both firing lanes open.
///
/// Two survivors sweeping separate corners are a squad on paper only. Of two equally good cells,
/// take the one a teammate is standing near and visible from, so a pair ends up as a pair.
///
/// On a grid, "standing near" is not enough: the two men also have to be able to shoot past each
/// other. A follower directly behind his leader is on the leader's line to the enemy, which means
/// the follower's shot goes through the leader on the way out. The fix is formation, not
/// discipline: an echelon or a right angle - behind and offset, or beside - keeps both lanes
/// open, and the penalty for a blocked lane is steep enough that a blocked cell never wins over a
/// clear one unless everything else about it is much better.
///
/// Squad positions are known without looking: a team shares its own whereabouts, and this reads
/// the world rather than a memory on purpose. It is the enemy's position that has to be earned.
pub(crate) fn support_score(
    arena: &Arena,
    cell: (i32, i32),
    mates: &[(i32, i32)],
    enemy: Option<(i32, i32)>,
) -> f32 {
    let mut best: Option<f32> = None;

    for mate in mates {
        let near = Arena::distance(cell, *mate);

        if near > SUPPORT_RADIUS {
            continue;
        }

        let closeness = 1. - (near as f32 / (SUPPORT_RADIUS as f32 + 1.));
        let in_sight = if arena.has_line_of_sight(cell, *mate) { 1. } else { 0. };

        let mut score = 0.5 * closeness + 0.5 * in_sight;

        if let Some(enemy) = enemy {
            // Both lanes matter: mine to the enemy, and his with me in the way.
            let my_lane = distance_to_segment(*mate, cell, enemy);
            let his_lane = distance_to_segment(cell, *mate, enemy);

            if my_lane <= LANE_MARGIN || his_lane <= LANE_MARGIN {
                score = 0.;
            } else {
                // Behind the front man, not in front of him.
                let behind = Arena::distance(cell, enemy) >= Arena::distance(*mate, enemy);

                score = 0.75 * score + 0.25 * if behind { 1. } else { 0.5 };
            }
        }

        best = Some(best.map_or(score, |so_far: f32| so_far.max(score)));
    }

    match best {
        None => 1.,
        Some(score) => SUPPORT_FLOOR + (1. - SUPPORT_FLOOR) * score,
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::grid::Rng;

    fn arena() -> Arena {
        crate::grid::generate(21, 21, 0, &mut Rng::new(7))
    }

    #[test]
    fn a_lone_survivor_has_no_preference() {
        // Full marks when there is nobody to buddy up with, so cover is never talked out of.
        assert_eq!(support_score(&arena(), (5, 5), &[], Some((15, 5))), 1.);

        // And the same for a teammate too far away to form up with.
        assert_eq!(support_score(&arena(), (5, 5), &[(18, 18)], Some((15, 5))), 1.);
    }

    #[test]
    fn standing_beside_a_teammate_beats_standing_alone_far_off() {
        let arena = arena();

        let beside = support_score(&arena, (5, 5), &[(5, 6)], None);
        let across_the_room = support_score(&arena, (5, 5), &[(5, 9)], None);

        assert!(beside > across_the_room, "{beside} vs {across_the_room}");
        assert!(beside > SUPPORT_FLOOR);
    }

    /// The echelon rule: directly behind the leader is the leader's lane, so it loses.
    #[test]
    fn a_follower_never_stands_in_his_leaders_lane() {
        let arena = arena();

        let leader = (10, 10);
        let enemy = (16, 10);

        // Directly behind the leader, on his line to the enemy.
        let in_the_lane = support_score(&arena, (9, 10), &[leader], Some(enemy));
        // Behind and offset: an echelon.
        let echelon = support_score(&arena, (9, 8), &[leader], Some(enemy));
        // In front of the leader, between him and the enemy.
        let in_front = support_score(&arena, (11, 10), &[leader], Some(enemy));

        assert!(
            echelon > in_the_lane,
            "echelon {echelon} should beat a blocked lane {in_the_lane}"
        );
        assert!(
            echelon > in_front,
            "echelon {echelon} should beat standing in front {in_front}"
        );
    }

    #[test]
    fn support_never_drops_below_the_floor() {
        let arena = arena();

        for mate in [(0, 0), (5, 8), (9, 9), (1, 19)] {
            let score = support_score(&arena, (5, 5), &[mate], Some((15, 5)));

            assert!(
                (SUPPORT_FLOOR..=1.).contains(&score),
                "{mate:?} scored {score}"
            );
        }
    }
}

fn covers_teammate(
    inputs: ConsiderationInputs,
    agents: Query<(Entity, &Position, &Team, &Health), With<Agent>>,
    arena: Res<Arena>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let packed = ctx.map.get::<CellMarker>(COVER_KEY.into())?;

    let cell = crate::cover::unpack(*packed);

    let (_, _, team, _) = agents.get(ai).ok()?;

    let mates: Vec<(i32, i32)> = agents
        .iter()
        .filter(|(entity, _, other_team, health)| {
            *entity != ai && *other_team == team && health.is_alive()
        })
        .map(|(_, position, _, _)| position.cell())
        .collect();

    // The enemy the cell is cover from, if the Context named one that is still standing.
    let enemy = ctx
        .map
        .get::<TargetMarker>(TARGET_KEY.into())
        .and_then(|target| agents.get(*target).ok())
        .map(|(_, position, _, _)| position.cell());

    Some(support_score(&arena, cell, &mates, enemy))
}

/// How far back an agent can sit before it stops wanting to lead.
const LEAD_FALLOFF: f32 = 6.;

/// "Should I be the one pushing?"
///
/// Advances come in pairs: the man nearest the enemy pushes, and the one behind takes the echelon
/// position `CoversTeammate` just chose for him. One number says both - 1.0 when the agent is the
/// nearest of its team to the enemy (or alone), falling off the further behind it is.
///
/// Without this the whole squad advances together, which is how you get three men in one doorway.
fn point_man(
    inputs: ConsiderationInputs,
    agents: Query<(Entity, &Position, &Team, &Health), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (_, here, team, _) = agents.get(ai).ok()?;

    let there = match agents.get(target) {
        Ok((_, position, _, _)) => position.cell(),
        Err(_) => {
            let memory = memories.get(ai).ok()?;

            crate::hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(entity, _)| *entity == target)?
                .1
                .cell()
        }
    };

    let mut nearest = Arena::distance(here.cell(), there);

    for (entity, position, other_team, health) in agents.iter() {
        if entity == ai || *other_team != *team || !health.is_alive() {
            continue;
        }

        nearest = nearest.min(Arena::distance(position.cell(), there));
    }

    let trails = (Arena::distance(here.cell(), there) - nearest) as f32;

    Some((1. - trails / LEAD_FALLOFF).clamp(0., 1.))
}

/// News arrival: something the agent did not know about is now known.
///
/// Consumed by `request_decisions`, which reads it as permission to spend an early decision. It
/// is deliberately not a timer: a reaction should be tied to the event that caused it, and the
/// rate is already bounded by how often knowledge is actually new.
#[derive(Component, Debug)]
pub struct Startled;

/// "Keep the nose pointed at that one."
///
/// An Action handler can only take the decision inputs and `Commands` - the registration expects
/// that signature - so the turn itself cannot happen here. The handler records the intent and
/// `face_targets` applies it, which keeps every facing write in one place.
/// "Keep the nose pointed at that one", and whether that has been done yet.
///
/// The `applied` flag exists so the turn never needs a deferred command: the agent dies, or a
/// round resets and reuses its index, and a queued removal can land on the wrong generation.
/// Mutating through the query has no such window - the query cannot yield an entity that is gone.
///
/// `since` is the tick the turn was last applied. The component is never removed - removing it
/// would need a deferred command, and that is the window where a queued write lands on a
/// respawned entity - so freshness is what retires it: an intent that has not been refreshed for
/// `FACE_HOLD_TICKS` is history, and the open-ground reflex is free to choose a heading again.
#[derive(Component, Debug, Clone, Copy)]
pub struct FaceTarget {
    pub target: Entity,
    pub applied: bool,
    pub since: u64,
}

/// How long a Turn intent keeps the facing to itself after it was last applied, in ticks.
///
/// Eight ticks is an eighth of a second: comfortably longer than the gap between two
/// applications while the Action is current, and short enough that a stale intent does not
/// leave an agent staring at a wall until it dies.
pub(crate) const FACE_HOLD_TICKS: u64 = 8;

fn turn_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(FaceTarget { target: *target, applied: false, since: 0 });
}

/// Applies one turn, then drops the intent.
///
/// One shot per intent on purpose: the handler fires on every fixed step while the Action is
/// current, so the intent is refreshed continuously while the agent is turning, and stops
/// arriving the moment the decision moves on to something else.
pub fn face_targets(
    mut agents: Query<(Entity, &Position, &mut Facing, &mut FaceTarget, &mut crate::agents::Jitter), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) {
    for (entity, here, mut facing, mut intent, mut jitter) in agents.iter_mut() {
        if intent.applied {
            continue;
        }

        intent.applied = true;
        intent.since = clock.tick();

        let target = intent.target;

        // The enemy may be gone; the memory still knows where the shot came from.
        let there = match memories.get(entity) {
            Ok(memory) => crate::hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(enemy, _)| *enemy == target)
                .map(|(_, contact)| contact.cell()),
            Err(_) => None,
        };

        let there = there.unwrap_or(here.cell());

        if there != here.cell() {
            facing.0 = Dir::toward(here.cell(), there);

            // A deliberate turn, as opposed to a step that happens to face somewhere.
            jitter.turned();
        }
    }
}

/// Turns the chosen Context into an intent component on the agent.
fn advance_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        warn!("advance_handler: AI {ai:?} picked Advance with no target in context");
        return;
    };

    debug!("advance_handler: AI {ai:?} advancing on {target:?}");

    // The agent may have died between the decision and the dispatch. The intent is dropped
    // rather than applied to an entity that no longer exists.
    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };
    agent.insert(MoveToward(*target));
}
/// Asks every agent for a decision on a fixed cadence.
/// 
/// Not every frame: a decision costs more than a movement step, and an AI that re-decides sixty
/// times a second looks less deliberate than one that thinks twice a second and commits.
pub fn request_decisions(
    time: Res<Time>,
    mut elapsed: Local<f32>,
    agents: Query<Entity, (With<Agent>, With<AIController>)>,
    startled: Query<Entity, (With<Agent>, With<Startled>)>,
    waypoint_menus: Query<&SmartObjects, With<crate::waypoints::Waypoint>>,
    mut commands: Commands,
) {
    const PERIOD: f32 = 0.5;

    *elapsed += time.delta_secs();

    let due = *elapsed >= PERIOD;

    // Reaction: whoever has news gets to decide now, however long it has been.
    let news: Vec<Entity> = startled.iter().collect();

    if !due && news.is_empty() {
        return;
    }

    if due {
        *elapsed = 0.;
    }

    // The agent's own menu, plus every menu its SmartObjects advertise. The waypoints grant
    // theirs globally - "always true" stands in for the proximity test a real game would do -
    // which is what puts Patrol on the list without the agent owning it.
    let mut menus: Vec<ThreadSafeRef<String>> = vec![ThreadSafeRef::new(ACTIONSET.to_string())];

    for smart in waypoint_menus.iter() {
        for reference in smart.actionset_refs.iter() {
            if !menus.iter().any(|known| **known == **reference) {
                menus.push(reference.clone());
            }
        }
    }

    let smart_objects = SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from(menus)),
    };

    for entity in agents.iter() {
        // Twice a second, or right now because something arrived.
        if !due && !news.contains(&entity) {
            continue;
        }

        if let Some(mut agent) = commands.if_alive(entity) { agent.remove::<Startled>(); }

        commands.trigger(AiDecisionRequested {
            entity,
            request_key: None,
            smart_objects: Some(smart_objects.clone()),
            pawn: None,
        });
    }
}

/// Hands Cranium every enemy this agent knows about, whether it saw it or a teammate did.
///
/// Memory, not the world: an agent acts on the squad reports for the same reason it acts on its
/// own eyes, and neither tells it where an enemy it has never seen is hiding.
fn remembered_enemy_contexts(
    inputs: ContextFetcherInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let Ok(memory) = memories.get(ai) else {
        return Vec::new();
    };

    crate::hive::contacts(&memory.0, &clock)
        .into_iter()
        .map(|(target, _contact)| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), target);

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// How badly the agent wants to go looking, as a score.
///
/// Rises with the age of the report: a contact a second old is worth a glance, one ten seconds
/// old is worth a sweep. Zero for a report made on this very tick.
fn hunting(
    inputs: ConsiderationInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let memory = memories.get(ai).ok()?;

    let contact = crate::hive::contacts(&memory.0, &clock)
        .into_iter()
        .find(|(enemy, _)| enemy == target)?
        .1;

    // Fresh reports are worth more than stale ones: a contact seen now is a target, and one
    // seen ten seconds ago is a guess about where a target used to be.
    Some((1. - contact.age_seconds(&clock) / SEARCH_RAMP_SECONDS).clamp(0., 1.))
}

/// Go and look where the squad last reported that one, around it as the report ages.
///
/// Carries the entity: the remembered place is looked up when the route is planned, so the
/// search footprint is always computed from the freshest report.
#[derive(Component, Debug, Clone, Copy)]
pub struct PatrolTo(pub Entity);

fn search_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(PatrolTo(*target));
}

/// A context that needs no target: the agent itself.
/// 
/// Wander has nothing to aim at - it exists so an agent with no enemy in sight still has
/// something to do, which is the difference between a stalemate and a fight.
fn idle_context(inputs: ContextFetcherInputs) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let mut map = ReflectMap::default();

    map.insert::<TargetMarker>(TARGET_KEY.into(), ai);

    vec![ThreadSafeRef::new(Context { map })]
}

/// Always 1.0.
/// 
/// Wander is not chosen for being desirable; it is chosen because its priority is the lowest
/// in the set, so it only survives when every other Action scored nothing at all.
fn always(_inputs: ConsiderationInputs) -> Option<f32> {
    Some(1.)
}

/// Nothing to do: go somewhere else and look again.
///
/// Carries no destination: where to wander is decided when the route is planned, against the
/// arena as it is at that moment, not as it was when the decision was made.
#[derive(Component, Debug, Clone, Copy)]
pub struct WanderTo;

fn wander_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(WanderTo);
}
/// The dice a searching agent rolls.
/// 
/// One shared xorshift, seeded from the round seed, so a run stays reproducible: an agent that
/// searches by sampling has to sample something, and reproducible beats magical.
#[derive(Resource)]
pub struct SearchChaos {
    state: u64,
}

impl SearchChaos {
    pub fn seeded(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E3779B97F4A7C15,
        }
    }

    /// A number in the range 0..1, from the usual xorshift scramble.
    pub fn unit(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;

        (self.state >> 40) as f32 / (1u32 << 24) as f32
    }

    /// A number in the range -1..1.
    pub fn signed(&mut self) -> f32 {
        self.unit() * 2. - 1.
    }
}

/// How quickly a stale report turns into a wider search, in cells per second.
pub const SEARCH_WIDENING: f32 = 0.6;

/// How long a report has to age before hunting is worth anything.
pub const SEARCH_RAMP_SECONDS: f32 = 1.5;
/// A context for regrouping: the agent itself, since the destination is the squad, not a target.
fn squad_context(inputs: ContextFetcherInputs) -> Vec<ThreadSafeRef<Context>> {
    idle_context(inputs)
}

/// How badly this agent wants to answer a call for help.
///
/// Zero when nobody is asking, and zero for the caller itself. Rises with the freshness of
/// the request: a call made on this tick is worth running for, one nearly expired is not.
fn answer_call(
    inputs: ConsiderationInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let memory = memories.get(ai).ok()?;

    let Some(request) = crate::hive::request_of(&memory.0, &clock) else {
        // Nobody is asking, which is the normal case. Returning `None` here would read as a
        // nonfatal error in the log on every decision of every agent, for a Consideration that
        // simply has nothing to say - so the "no opinion" that is expected is scored zero.
        return Some(0.);
    };

    if request.requester == ai.to_bits() {
        return Some(0.);
    }

    let age = request.age_seconds(&clock);

    Some((1. - age / REQUEST_RAMP_SECONDS).clamp(0., 1.))
}
/// Close up with the squad.
///
/// Carries no destination: the squad moves, so where to regroup is computed when the route is
/// planned, not when the decision was made.
#[derive(Component, Debug, Clone, Copy)]
pub struct Regrouping;

fn reinforce_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(Regrouping);
}
/// How long a call stays worth answering, in seconds, for scoring purposes.
const REQUEST_RAMP_SECONDS: f32 = 6.;

/// How long a team waits before anyone may call again, in seconds.
///
/// Longer than the ramp, so a call has really run out of pull before another can replace it;
/// otherwise two agents take turns restamping the one slot and the squad is pinned for good.
const CALL_WINDOW_SECONDS: f32 = 9.;

/// How badly this agent needs help.
///
/// Freshness times injury: the agent looking at an enemy right now and holding on by a thread
/// is the one that calls. A healthy agent with a stale contact keeps it to itself.
fn call_for_help(
    inputs: ConsiderationInputs,
    memories: Query<&MemoryComponent>,
    agents: Query<&Health, With<Agent>>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let memory = memories.get(ai).ok()?;

    // Checked first, so nothing below runs while the team already has a call on the board.
    // Two separate rules, because both loops were real:
    //
    // - this agent own call is still live, so filing again only restamps it - and an Action
    //   handler that fires every fixed step would restamp it every fixed step;
    // - a squadmate called a moment ago, so the team is already on its way, and a second call
    //   would overwrite the first before anybody could answer it.
    if let Some(outstanding) = crate::hive::request_of(&memory.0, &clock) {
        if outstanding.requester == ai.to_bits() {
            return Some(0.);
        }

        if outstanding.age_seconds(&clock) < CALL_WINDOW_SECONDS {
            return Some(0.);
        }
    }
    let freshest = crate::hive::contacts(&memory.0, &clock)
        .iter()
        .map(|(_, contact)| contact.age_seconds(&clock))
        .fold(f32::MAX, f32::min);

    if !freshest.is_finite() {
        return Some(0.);
    }

    let freshness = (1. - freshest / REQUEST_RAMP_SECONDS).clamp(0., 1.);

    let health = agents.get(ai).ok()?;

    if health.current <= 0 {
        return Some(0.);
    }

    let hurt = (1. - health.current as f32 / health.max as f32).clamp(0., 1.);

    Some((freshness * (0.25 + 0.75 * hurt)).clamp(0., 1.))
}

/// A pending call for help, waiting to be written to the squad memory.
#[derive(Component, Debug, Clone, Copy)]
pub struct CallingForHelp;

fn request_reinforce_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(CallingForHelp);
}

/// Publishes the call: the enemy position into the squad picture, and the request itself.
///
/// This is where the private sighting becomes shared knowledge, and it happens because the agent
/// decided to ask for help - not on a timer.
pub fn request_support(
    mut commands: Commands,
    mut hive: ResMut<crate::hive::TeamHive>,
    memories: Query<&MemoryComponent>,
    agents: Query<(Entity, &CallingForHelp, &Team), With<Agent>>,
    clock: Res<CraniumClock>,
) {
    let tick = clock.tick();

    for (entity, _calling, team) in agents.iter() {
        if let Some(mut target) = commands.if_alive(entity) { target.remove::<CallingForHelp>(); }

        let Ok(memory) = memories.get(entity) else {
            continue;
        };

        // The handler fires on every fixed step the Action is current, not once per decision,
        // so filing has to be idempotent: a call already on the board is not filed twice.
        if let Some(outstanding) = crate::hive::request_of(&memory.0, &clock) {
            if outstanding.age_seconds(&clock) < CALL_WINDOW_SECONDS {
                continue;
            }
        }

        let contacts = crate::hive::contacts(&memory.0, &clock);

        let Some((enemy, contact)) = contacts.iter().max_by_key(|(_, contact)| contact.tick) else {
            continue;
        };

        hive.call_for_help(team.0, entity, *enemy, contact.cell(), tick);

        debug!("call for help: {entity:?} wants {enemy:?} at {:?}", contact.cell());
    }
}
