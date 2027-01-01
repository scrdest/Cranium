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
use cranium_core::memories::{
    MemoryComponent, MemorySlot, MemorySlotMarker, RegisterMemorySlot,
};
use crate::agents::Health;
use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs};
use cranium_core::ai::AIController;
use cranium_core::considerations::ConsiderationInputs;
use cranium_core::context_fetchers::ContextFetcherInputs;
use cranium_core::considerations::AcceptsConsiderationRegistrations;
use cranium_core::context::Context;
use cranium_core::context_fetchers::AcceptsContextFetcherRegistrations;
use cranium_core::events::{AiActionPickedMessage, AiDecisionRequested};
use cranium_core::hysteresis::{ActionHistory, HistoryEntry, Outcome};
use cranium_core::reflectmap::{ReflectMap, ReflectMapTypeMarker, RegisterReflectMapMarker};
use cranium_core::smart_object::SmartObjects;
use cranium_core::types::{CraniumList, ThreadSafeRef};

use crate::agents::{Agent, Facing, Position, Slot, Team};
use crate::cover::{CellMarker, COVER_KEY};
use crate::grid::{Arena, Dir};
use crate::IfAlive;

/// Names are namespaced the way a library would: two plugins can both call a Consideration
/// "Distance" without one quietly replacing the other.
pub const ACTIONSET: &str = "arena::ArenaActions";

/// The ActionSet key each team's pawns advertise.
///
/// The intrinsic menu belongs to the pawn - the agent's own entity - rather than being handed to
/// every decision by the host: that is what a SmartObject is, the thing the AI is looking
/// through. And because the pawn owns it, the two teams can be given different ones: put two
/// keys here, load both sets, and read the round winners. Adversarial, so not a clean
/// experiment - the teams are fighting each other, and the map is fair only on average - but if
/// one menu wins most of the rounds it is doing something.
#[derive(Resource, Debug, Clone)]
pub struct TeamActions {
    pub teams: [String; 2],
}

impl Default for TeamActions {
    fn default() -> Self {
        Self { teams: [ACTIONSET.to_string(), ACTIONSET.to_string()] }
    }
}

/// The menu a pawn carries: one ActionSet, by key.
pub fn pawn_menu(actionset: &str) -> SmartObjects {
    SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from([ThreadSafeRef::new(
            actionset.to_string(),
        )])),
    }
}
pub(crate) const FETCHER_NEAREST_ENEMY: &str = "arena::NearestEnemy";
pub(crate) const CONSIDERATION_COMMITMENT: &str = "arena::Commitment";
pub(crate) const CONSIDERATION_OFF_AXIS: &str = "arena::OffAxis";
pub(crate) const CONSIDERATION_IN_SIGHT: &str = "arena::NotInSight";
pub(crate) const CONSIDERATION_REVEAL: &str = "arena::Reveal";
pub(crate) const ACTION_TURN: &str = "arena::Turn";
pub(crate) const ACTION_IDLE: &str = "arena::Idle";
pub(crate) const ACTION_PATROL: &str = "arena::Patrol";
pub(crate) const FETCHER_WAYPOINTS: &str = "arena::Waypoints";
pub(crate) const CONSIDERATION_WAYPOINT_DICE: &str = "arena::WaypointDice";
pub(crate) const CONSIDERATION_SUPPORT: &str = "arena::CoversTeammate";
pub(crate) const CONSIDERATION_POINT_MAN: &str = "arena::PointMan";

/// "Which of these cells lies towards my squad?", the consideration a movement Action wires in.
pub(crate) const CONSIDERATION_COHESION: &str = "arena::Cohesion";

/// "Is this cell inside the ground my squad is allowed to hold?"
///
/// Cohesion pulls an agent towards its mates by distance. This is the blunter, spatial version: a
/// bucket that holds a squad-mate is friendly ground, one next to it is the point man's business,
/// and anything further out is somebody else's map.
pub(crate) const CONSIDERATION_LEASH: &str = "arena::SquadLeash";

/// "Has anybody taken the point yet?" One for unclaimed, zero for taken by a living claimant.
pub(crate) const CONSIDERATION_UNCLAIMED: &str = "arena::Unclaimed";

/// How much fight is left in this agent, as a fraction of full health.
pub(crate) const CONSIDERATION_VITALITY: &str = "arena::Vitality";

/// The Action of taking the point for your squad.
pub(crate) const ACTION_CLAIM_POINT: &str = "arena::ClaimPoint";

/// The Action of walking to a flanking position a squad-mate called out.
pub(crate) const ACTION_FLANK: &str = "arena::Flank";

/// "Is this cell one of the positions my squad has called out?"
pub(crate) const CONSIDERATION_FLANK: &str = "arena::FlankPosition";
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
pub(crate) const ACTION_OVERWATCH: &str = "arena::Overwatch";
pub(crate) const CONSIDERATION_WARD: &str = "arena::Ward";
pub(crate) const CONSIDERATION_BACKED: &str = "arena::Backed";
pub(crate) const ACTION_SLICE: &str = "arena::Slice";
pub(crate) const CONSIDERATION_SLICING: &str = "arena::Slicing";
pub(crate) const FETCHER_CORNERS: &str = "arena::Corners";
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
    app.register_memory_slot::<ClearedCornerSlot>();
    app.register_map_marker::<TargetMarker>()
        .register_context_fetcher(remembered_enemy_contexts, FETCHER_REMEMBERED)
        .register_consideration(hunting, CONSIDERATION_HUNTING)
        // Search walks to cover the same way Advance does - the handler only needs a cell to
        // walk to, and Search's Context offers one from the same candidate set.
        .register_action_handler(advance_handler, ACTION_SEARCH)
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
        .register_consideration(in_sight, CONSIDERATION_IN_SIGHT)
        .register_consideration(off_axis, CONSIDERATION_OFF_AXIS)
        .register_consideration(reveal, CONSIDERATION_REVEAL)
        .register_consideration(covers_teammate, CONSIDERATION_SUPPORT)
        .register_consideration(point_man, CONSIDERATION_POINT_MAN)
        .register_consideration(cohesion, CONSIDERATION_COHESION)
        .register_consideration(squad_leash, CONSIDERATION_LEASH)
        .register_consideration(unclaimed, CONSIDERATION_UNCLAIMED)
        .register_consideration(vitality, CONSIDERATION_VITALITY)
        .register_action_handler(claim_point_handler, ACTION_CLAIM_POINT)
        .register_consideration(flank_position, CONSIDERATION_FLANK)
        // Both flavours of the odds consideration are registered; the actionset picks which one to
        // use per Action, so swapping spatial for visual is a data change and not a code one.
        .register_consideration(odds, CONSIDERATION_ODDS)
        .register_consideration(visual_odds, CONSIDERATION_VISUAL_ODDS)
        .register_consideration(under_fire, CONSIDERATION_UNDER_FIRE)
        .register_consideration(sit_tight, CONSIDERATION_SIT_TIGHT)
        .register_consideration(in_contact, CONSIDERATION_IN_CONTACT)
        .register_action_handler(flank_handler, ACTION_FLANK)
        .register_action_handler(advance_handler, ACTION_ADVANCE)
        .register_action_handler(turn_handler, ACTION_TURN)
        .register_consideration(ward, CONSIDERATION_WARD)
        .register_consideration(backed, CONSIDERATION_BACKED)
        .register_action_handler(overwatch_handler, ACTION_OVERWATCH)
        .register_context_fetcher(corner_contexts, FETCHER_CORNERS)
        .register_consideration(slicing, CONSIDERATION_SLICING)
        .register_action_handler(slice_handler, ACTION_SLICE)
        // Patrol is contributed by the waypoint entities: this is the demo exercising the
        // SmartObject path, where an object advertises a menu rather than an Action.
        .register_context_fetcher(crate::waypoints::waypoint_context, FETCHER_WAYPOINTS)
        .register_consideration(crate::waypoints::waypoint_dice, CONSIDERATION_WAYPOINT_DICE)
        .register_action_handler(idle_handler, ACTION_IDLE)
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
/// The sibling of `Vitality`, which the actionset curves into "how much this one wants to hide".
/// Two agents in the same state can pick different Actions because one rolled a high `courage`:
/// that is the whole point of a personality, and the reason this is a Consideration and not a
/// branch in a handler.
fn commitment(
    inputs: ConsiderationInputs,
    agents: Query<(&Health, &crate::agents::Personality), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (health, personality) = agents.get(ai).ok()?;

    let courage = personality.get(crate::agents::COURAGE);

    Some((health.fraction() * courage).clamp(0., 1.))
}

/// Where the target of this Context is: its cell if it is still alive, else where memory last
/// put it. `None` when the target is neither alive nor remembered.
fn target_cell(
    ai: Entity,
    target: Entity,
    live: Option<(i32, i32)>,
    memories: &Query<&MemoryComponent>,
    clock: &CraniumClock,
) -> Option<(i32, i32)> {
    // Believed position first: where the agent last *saw* this one, not where it is now. The
    // live cell is a fallback for a target the agent has no memory record of at all (handed to
    // the Context directly rather than through a sighting) - reading it when a memory exists
    // would be clairvoyance, and Turn would be turning to face an enemy it has not seen.
    if let Ok(memory) = memories.get(ai) {
        if let Some((_, contact)) = crate::hive::contacts(&memory.0, clock)
            .into_iter()
            .find(|(entity, _)| *entity == target)
        {
            return Some(contact.cell());
        }
    }

    live
}

/// "Can I see this one already?" One when the target is in the view cone, zero when it is not.
///
/// The gate of the Turn decision, and the first thing it has to ask: there is no point turning
/// to face somebody who is already in the cone. Binary because whether the target is in the
/// cone is a fact, and the actionset decides what a fact is worth - mapped through AntiLinear
/// it vetoes the Action outright, with a min below zero it is a mere preference.
fn in_sight(
    inputs: ConsiderationInputs,
    agents: Query<(&Position, &Facing), With<Agent>>,
    memories: Query<&MemoryComponent>,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (here, facing) = agents.get(ai).ok()?;

    let live = agents.get(target).ok().map(|(position, _)| position.cell());
    let there = target_cell(ai, target, live, &memories, &clock)?;

    // One when the target is *not* in the cone - the turn is allowed - and zero when the agent is
    // already looking at it, which vetoes the Action. Zero is a veto in this engine, so the
    // "in sight" side of the question is the zero side.
    Some(match crate::vision::sees(&arena, here.cell(), facing.0, there) {
        true => 0.,
        false => 1.,
    })
}

/// How far round the turn is: half a turn's worth for a quarter turn, all of it for a half turn.
///
/// Zero when there is nothing to turn for - out of range, or already facing the way. Not when a
/// wall is in the way: the Turn is aimed at a *remembered* enemy, and a remembered enemy is one
/// that is usually out of sight - behind the corner it walked round. Vetoing on the line of sight
/// made the Action impossible in exactly the case it exists for, and left a knife fight around a
/// corner with neither side ever turning towards the other. The angle is a *cost*, not the
/// reason to turn: a quarter turn that puts a close enemy back in the cone still beats not
/// turning at all, so the actionset runs this Linear and lets the gate above do the deciding.
fn off_axis(
    inputs: ConsiderationInputs,
    agents: Query<(&Position, &Facing), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (here, facing) = agents.get(ai).ok()?;

    let live = agents.get(target).ok().map(|(position, _)| position.cell());
    let there = target_cell(ai, target, live, &memories, &clock)?;

    if Arena::distance(here.cell(), there) > crate::vision::RANGE {
        return Some(0.);
    }

    let wanted = Dir::toward(here.cell(), there);

    Some(match wanted == facing.0 {
        // Already facing it: nothing to do, so nothing to score.
        true => 0.,
        // A quarter turn is the cheap one - a glance. A half turn turns your back on whatever
        // you were watching, which is the expensive one.
        false if wanted.step().0 * facing.0.step().0 + wanted.step().1 * facing.0.step().1 == -1 => 1.,
        false => 0.5,
    })
}

/// "How much of what I know about would this heading point at?"
///
/// A share, not a count: 1.0 when turning towards this target puts every contact the agent
/// knows about into the cone, 0.5 when it shows half of them. That is what makes turning for
/// two enemies beat turning for one - and staying a share rather than a raw count keeps the
/// score from drifting with how many enemies happen to be left alive.
///
/// In the cone, not in sight: a contact is a *remembered* place, and a remembered place is
/// very often behind a wall - the corner the enemy walked round. Counting only what the wall
/// lets through made this a veto in exactly the case Turn exists for: a knife fight around a
/// corner, neither side ever turning towards the other because neither could see him.
fn reveal(
    inputs: ConsiderationInputs,
    agents: Query<&Position, With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let here = agents.get(ai).ok()?.cell();

    let memory = memories.get(ai).ok()?;

    let live = agents.get(target).ok().map(|position| position.cell());
    let there = target_cell(ai, target, live, &memories, &clock)?;

    let known: Vec<(i32, i32)> = crate::hive::contacts(&memory.0, &clock)
        .into_iter()
        .map(|(_, contact)| contact.cell())
        .filter(|cell| Arena::distance(here, *cell) <= crate::vision::RANGE)
        .collect();

    if known.is_empty() {
        return None;
    }

    let heading = Dir::toward(here, there);

    let shown = known
        .iter()
        .filter(|cell| crate::vision::in_cone(here, heading, **cell))
        .count();

    Some(shown as f32 / known.len() as f32)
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
    fn a_squad_of_one_has_nothing_to_keep_up_with() {
        // Neutral, not zero: the last man standing still has to be allowed to walk somewhere.
        assert_eq!(cohesion_score((5, 5), (9, 9), &[], false), 1.);
    }

    #[test]
    fn heading_towards_the_squad_scores_above_neutral() {
        let mates = [(10, 5)];

        let towards = cohesion_score((5, 5), (8, 5), &mates, false);
        let sideways = cohesion_score((5, 5), (5, 8), &mates, false);
        let away = cohesion_score((5, 5), (1, 5), &mates, false);

        // Neutral sits above the midpoint by half the floor, not at it: the floor lifts the bottom
        // of the range without moving the top.
        let neutral = COHESION_FLOOR + (1. - COHESION_FLOOR) / 2.;

        assert!(towards > neutral, "towards scored {towards}");
        assert_eq!(sideways, neutral);
        assert!(away < neutral, "away scored {away}");
    }

    #[test]
    fn walking_away_from_the_squad_is_expensive_but_never_forbidden() {
        // A floor rather than a zero: zero would disqualify the candidate outright, and a squad
        // member may still have to break formation to take a shot.
        let away = cohesion_score((5, 5), (5, 40), &[(5, 6)], false);

        assert!(away >= COHESION_FLOOR, "away scored {away}");
        assert!(away < 0.2, "away scored {away}");
    }

    #[test]
    fn a_flank_is_behind_and_beside_the_enemy_not_in_front_of_it() {
        // The whole value of the call is that the position is on the enemy's blind side. If the
        // geometry ever puts it in front, a squad-mate walks into the enemy's cone and the flank
        // becomes a worse advance.
        let arena = Arena::new(31, 31);

        let enemy = (15, 15);
        let facing = Dir::North;

        let spots = flank_cells(&arena, enemy, facing);

        assert_eq!(spots.len(), 3);

        for spot in spots.iter() {
            assert_ne!(*spot, enemy);

            // In the enemy's frame, none of them is in front, and all of them can be shot from.
            assert!(!crate::vision::sees(&arena, enemy, facing, *spot), "{spot:?} is in front");
            assert!(arena.has_line_of_sight(*spot, enemy));
        }

        // Directly behind is always offered when it is free ground.
        assert!(spots.contains(&(15, 17)));
    }

    #[test]
    fn a_flank_nobody_can_shoot_from_is_not_offered() {
        let mut arena = Arena::new(31, 31);

        // Wall off the cell directly behind the enemy.
        arena.set_wall(15, 17);

        let spots = flank_cells(&arena, (15, 15), Dir::North);

        assert!(!spots.contains(&(15, 17)));
        assert_eq!(spots.len(), 2);
    }

    #[test]
    fn worse_odds_score_lower_but_never_zero() {
        // Uncontested ground is full marks.
        assert_eq!(odds_score(0, 0), 1.);
        assert_eq!(odds_score(0, 3), 1.);

        // One enemy and nobody beside you is an even fight; a second makes it a bad one.
        assert!(odds_score(1, 0) > odds_score(2, 0));
        assert!(odds_score(2, 0) > odds_score(3, 0));

        // But it never becomes a veto: the worst odds still score above zero.
        assert!(odds_score(9, 0) > 0.);

        // Friends in the sector improve the odds.
        assert!(odds_score(2, 1) > odds_score(2, 0));
        assert!(odds_score(2, 3) > odds_score(2, 1));

        // And the top of the scale really does flatten: 1v4 is barely worse than 1v5.
        assert!(odds_score(4, 0) - odds_score(5, 0) < odds_score(1, 0) - odds_score(2, 0));
    }

    #[test]
    fn losing_the_last_enemy_is_not_news() {
        // The one asymmetry in the change rule: gaining a contact is a reason to stop and look,
        // losing the last one is a reason to keep walking. "Nobody is out there" must not spend a
        // decision, or a squad re-plans every time a contact ages out of memory.
        assert!(is_news(1));
        assert!(is_news(3));
        assert!(!is_news(0));
    }

    #[test]
    fn a_lone_agent_is_not_leashed() {
        // With no squad-mate alive, "stay in our ground" is not restraint, it is a slower way to
        // lose. The score has to be neutral, or a last survivor would refuse to walk anywhere.
        assert_eq!(leash_score((39, 29), &[], false, 40, 30), 1.);
    }

    #[test]
    fn a_cell_in_the_squads_bucket_is_full_marks() {
        // Sector 0 is columns 0..13, rows 0..15 on a 40x30 map.
        let mates = [(3, 4)];

        assert_eq!(leash_score((5, 6), &mates, false, 40, 30), 1.);
    }

    #[test]
    fn only_the_point_man_may_push_a_bucket_ahead() {
        // The mate is in sector (0,0); the candidate is in the neighbouring sector (1,0).
        let mates = [(3, 4)];
        let candidate = (20, 6);

        let point = leash_score(candidate, &mates, true, 40, 30);
        let core = leash_score(candidate, &mates, false, 40, 30);

        assert!(point > 0.5, "point man scored {point}");
        assert!(core < 0.25, "core scored {core}");
        assert!(point > core);
    }

    #[test]
    fn the_point_man_may_cross_the_gap_between_the_squads() {
        // Squads spawn two sectors apart, so a point man limited to one sector ahead can never
        // reach the other team - and the round becomes both squads standing still. He needs the
        // second sector, and it has to be worth more than "anywhere else" to be worth walking to.
        let mates = [(3, 4)];
        let across = (35, 7);

        let point = leash_score(across, &mates, true, 40, 30);
        let core = leash_score(across, &mates, false, 40, 30);

        assert!(point > 0.3, "point man scored {point} two sectors out");
        assert!(core <= 0.02, "core scored {core} two sectors out");
    }

    #[test]
    fn the_core_never_crosses_two_buckets() {
        // The leash that stops the charges: whatever the point man is allowed, a core agent is not
        // allowed to leave the squad's ground by more than the one adjacent sector it may drift
        // into. Two sectors out has to read as "not this way" rather than "not at all", because
        // a zero would disqualify the candidate and leave the last survivor unable to walk.
        let mates = [(3, 4)];
        let candidate = (35, 25);

        let score = leash_score(candidate, &mates, false, 40, 30);

        assert!(score < 0.1, "core scored {score}");
        assert!(score > 0., "a zero would disqualify the candidate outright");
    }

    #[test]
    fn a_point_man_ignores_the_squad() {
        // Same cell, same mates, one marker: the Point Man goes where the job takes it.
        let mates = [(5, 6)];

        assert_eq!(cohesion_score((5, 5), (5, 40), &mates, true), 1.);
        assert!(cohesion_score((5, 5), (5, 40), &mates, false) < 0.2);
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

/// What the squad looks like right now, as far as "who covers whom" is concerned.
///
/// A snapshot of the world and nothing more: who can see the contact from where they stand, and
/// who is on the move. There is no turn order, no role and no counter here - the bounding rhythm
/// is what two Actions score off this same picture, `arena::Ward` for the hold and
/// `arena::Backed` for the walk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SquadWatch {
    /// There is a squad-mate alive and about.
    pub squad: bool,
    /// The nearest known contact is in this agent's own cone from where it stands.
    pub own: bool,
    /// A squad-mate has that contact in its cone and is standing still.
    pub covered: bool,
    /// A squad-mate is walking a route right now.
    pub bounding: bool,
}

/// "Am I the one who should be standing still and watching?"
///
/// One when this agent has the contact in its own cone and a squad-mate is on the move - somebody
/// has to cover the bound. Zero otherwise, and the zero is the point: the hold is a *reaction* to
/// somebody bounding, not a resting state. A hold that is worth something when nobody is walking
/// is a hold two men will both pick, and a pair standing in cover waiting for the other one to
/// move first is a stalemate with extra steps - the round simply stops. Zero also covers "there
/// is nothing to watch" and "there is nobody to bound with": a lone survivor does not need an
/// overwatch.
pub(crate) fn ward_score(watch: &SquadWatch) -> f32 {
    match watch.own && watch.squad && watch.bounding {
        true => 1.,
        false => 0.,
    }
}

/// "Can I move - is somebody covering me?"
///
/// Full marks when a stationary squad-mate has the contact in its cone, half without. A bias and
/// not a gate: a squad that has nobody to cover it still advances, just not as cheerfully.
pub(crate) fn backed_score(watch: &SquadWatch) -> f32 {
    match watch.covered {
        true => 1.,
        false => 0.5,
    }
}

/// Reads a [`SquadWatch`] off the world for one agent.
///
/// The contact is the nearest one the agent knows of - the same one the squad is fighting - and
/// "covering" means having it in your cone from where you stand with your feet still. One tick
/// of looking is enough: this is what the agent can see right now, which is exactly what the
/// decision it informs is about.
fn read_watch(
    ai: Entity,
    agents: &Query<
        (Entity, &Position, &Facing, &Team, &Health, Option<&crate::movement::Route>),
        With<Agent>,
    >,
    arena: &Arena,
    memories: &Query<&MemoryComponent>,
    clock: &CraniumClock,
) -> Option<SquadWatch> {
    let (_, here, facing, team, _, _) = agents.get(ai).ok()?;

    let memory = memories.get(ai).ok()?;

    let there = crate::hive::contacts(&memory.0, clock)
        .into_iter()
        .map(|(_, contact)| contact.cell())
        .min_by_key(|cell| Arena::distance(here.cell(), *cell));

    let mut watch = SquadWatch {
        own: there.is_some_and(|cell| crate::vision::sees(arena, here.cell(), facing.0, cell)),
        ..Default::default()
    };

    for (entity, position, other_facing, other_team, health, route) in agents.iter() {
        if entity == ai || *other_team != *team || !health.is_alive() {
            continue;
        }

        watch.squad = true;

        if let Some(cell) = there {
            // Walking is only "bounding" when it is walking *towards* the fight: a mate
            // patrolling across the map is not something to lay down cover for, and a watcher
            // who waits for any walk at all to finish waits forever.
            watch.bounding |= route.is_some_and(|route| {
                route.next_step().is_some_and(|step| {
                    Arena::distance(step, cell) < Arena::distance(position.cell(), cell)
                })
            });

            if route.is_none()
                && crate::vision::sees(arena, position.cell(), other_facing.0, cell)
            {
                watch.covered = true;
            }
        }
    }

    Some(watch)
}

/// How far away a corner still counts as the next thing on the way.
///
/// Eight cells is about a third of the map's width - far enough that the corner is worth walking
/// to before it drops out of the candidate set, near enough that the set stays a shortlist.
const CORNER_REACH: i32 = 8;

/// How many corner candidates one decision scores, nearest first.
const CORNER_CAP: usize = 12;

/// "Where could I stand and see something I cannot see from here?"
///
/// One `Context` per corner within reach, in the same shape the cover fetcher uses - a cell to
/// stand on and the enemy it would be about - so the considerations that already price a position
/// (`Approach`, `SquadLeash`, `StaleCover`, `Odds`) price a corner without knowing it is one.
///
/// A corner is a free cell with masonry on some sides and open ground on others. That is all the
/// geometry says; whether there is anything blind about it is the consideration's question, not
/// the fetcher's - the fetcher offers, it does not judge.
fn corner_contexts(
    inputs: ContextFetcherInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
    agents: Query<&Position, With<Agent>>,
    arena: Res<Arena>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let Ok(memory) = memories.get(ai) else {
        return Vec::new();
    };

    let Ok(position) = agents.get(ai) else {
        return Vec::new();
    };

    // Same enemy the cover candidates are priced against: the newest report this agent has. With
    // no report at all the corners are still offered - clearing a corner is how the report gets
    // made - and the agent is its own reference in the target slot, which reads as "the nearest
    // one to me" in the considerations that price the walk.
    let enemy = crate::hive::contacts(&memory.0, &clock)
        .into_iter()
        .max_by_key(|(_, contact)| contact.tick)
        .map(|(entity, _contact)| entity)
        .unwrap_or(ai);

    let here = position.cell();
    let mut corners: Vec<(i32, i32)> = Vec::new();

    for dy in -CORNER_REACH..=CORNER_REACH {
        for dx in -CORNER_REACH..=CORNER_REACH {
            let cell = (here.0 + dx, here.1 + dy);

            if cell == here || !arena.is_free(cell.0, cell.1) {
                continue;
            }

            let walls = Dir::ALL
                .iter()
                .filter(|dir| {
                    let (sx, sy) = dir.step();

                    arena.is_wall(cell.0 + sx, cell.1 + sy)
                })
                .count();

            // Masonry on some sides, open ground on others: an edge is not a corner, and a
            // cubby with walls all round is not a place to look out from.
            if walls == 0 || walls >= 4 {
                continue;
            }

            corners.push(cell);
        }
    }

    corners.sort_by_key(|cell| Arena::distance(here, *cell));
    corners.truncate(CORNER_CAP);

    corners
        .into_iter()
        .map(|cell| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), enemy);
            map.insert::<CellMarker>(COVER_KEY.into(), crate::cover::pack(cell));

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// "Is there anything round that corner that I cannot see from here?"
///
/// Counts the open sides of the candidate cell that are outside this agent's cone *right now*.
/// One blind side is worth half, two is a full score; a corner with every side already in view is
/// vetoed - there is nothing to slice, and walking there would just be walking.
///
/// Note what this does not say: nothing here knows about corners, or about how far round the
/// agent has already looked. It is the same question as "can I see that cell", asked of the
/// neighbours of a place the agent is not standing on.
pub(crate) fn slicing_score(
    arena: &Arena,
    here: (i32, i32),
    facing: Dir,
    cell: (i32, i32),
) -> f32 {
    if cell == here {
        return 0.;
    }

    let blind = Dir::ALL
        .iter()
        .filter(|dir| {
            let (sx, sy) = dir.step();
            let next = (cell.0 + sx, cell.1 + sy);

            arena.is_free(next.0, next.1) && !crate::vision::sees(arena, here, facing, next)
        })
        .count();

    (blind as f32 / 2.).min(1.)
}

fn slicing(
    inputs: ConsiderationInputs,
    agents: Query<(&Position, &Facing), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
    arena: Res<Arena>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let cell = crate::cover::unpack(*ctx.map.get::<CellMarker>(COVER_KEY.into())?);

    let (here, facing) = agents.get(ai).ok()?;

    let score = slicing_score(&arena, here.cell(), facing.0, cell);

    if score <= 0. {
        return Some(0.);
    }

    let now = clock.tick();

    // Hysteresis, and the geometric score cannot do it on its own: "this corner has a side I
    // cannot see" is true of almost every corner within reach whichever way the agent turns, so
    // without a memory of what has been looked at the Action is a treadmill - clear one corner,
    // turn, and the next corner is blind again forever.
    //
    // The fast half is the ActionSet's: `cranium:cooldown` zeroes the whole Action for a window
    // after any pick of it, whatever corner for. That is the half that matters for a walk - an
    // agent re-deciding on the way to a corner it has not reached yet is choosing the next corner
    // every half second, and that is how a slice becomes a way of life.
    //
    // The slow half, here: a corner already looked round stays cleared for a while, remembered when
    // the walk there ends (`movement::slice_the_pie`).
    if let Ok(memory) = memories.get(ai) {
        if corner_cleared(&memory.0, now, cell) {
            return Some(0.);
        }
    }

    Some(score)
}

/// A corner this agent has already looked round.
#[derive(Debug, Clone, Copy, Reflect)]
pub struct ClearedCorner {
    pub x: i32,
    pub y: i32,
    pub seen: u64,
}

/// The slot a cleared corner lives in: one entry per corner, plus the last one for the cooldown.
#[derive(TypePath)]
pub struct ClearedCornerSlot;

impl ReflectMapTypeMarker for ClearedCornerSlot {
    type Value = MemorySlot<ClearedCorner>;
    const NAME: &'static str = "arena::ClearedCornerSlot";
}

impl MemorySlotMarker for ClearedCornerSlot {
    type Base = ClearedCorner;
}

/// How long a corner the agent has looked round stays cleared.
///
/// Long enough for the agent to have walked somewhere else: a corner is cleared from the moment
/// the walk there ends, and re-checking the same one a few seconds later is pacing, not search.
pub(crate) const CORNER_CLEARED_TTL_TICKS: u64 = 6 * crate::hive::TICKS_PER_SECOND;

fn cleared_key(cell: (i32, i32)) -> cranium_core::types::ReflectMapKey {
    std::borrow::Cow::Owned(format!("sliced:{},{}", cell.0, cell.1))
}

/// Files a corner as looked round.
pub fn remember_cleared(memory: &cranium_core::memories::Memory, cell: (i32, i32), tick: u64) {
    let corner = ClearedCorner { x: cell.0, y: cell.1, seen: tick };
    let now = cranium_core::memories::MemoryTick(tick);

    memory.write::<ClearedCornerSlot>(
        cleared_key(cell),
        corner,
        cranium_core::memories::MemoryTtl(CORNER_CLEARED_TTL_TICKS),
        now,
    );
}

/// Whether this corner has been looked round recently.
fn corner_cleared(memory: &cranium_core::memories::Memory, tick: u64, cell: (i32, i32)) -> bool {
    memory
        .read::<ClearedCornerSlot>(cleared_key(cell), cranium_core::memories::MemoryTick(tick))
        .is_some()
}


/// The corner this agent is walking to, for the pie turn to find again once it arrives.
///
/// The walk itself is an `AdvanceTo` - it is a place to walk to and the router already knows how
/// to price a route to one. This marker is the half of the pick that survives arrival: when the
/// route ends the agent is standing at the corner, and `movement::slice_the_pie` turns it to look
/// down the side it cannot see.
#[derive(Component, Debug, Clone, Copy)]
pub struct SliceTo {
    pub cell: (i32, i32),
}

fn slice_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    let cell = crate::cover::unpack(*packed);

    agent.insert(AdvanceTo { cell });
    agent.insert(SliceTo { cell });
}

/// Bounding overwatch's first half: hold where you are while a mate moves.
fn ward(
    inputs: ConsiderationInputs,
    agents: Query<
        (Entity, &Position, &Facing, &Team, &Health, Option<&crate::movement::Route>),
        With<Agent>,
    >,
    memories: Query<&MemoryComponent>,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let watch = read_watch(ai, &agents, &arena, &memories, &clock)?;

    Some(ward_score(&watch))
}

/// Bounding overwatch's other half: a walk is worth more when somebody is watching your back.
fn backed(
    inputs: ConsiderationInputs,
    agents: Query<
        (Entity, &Position, &Facing, &Team, &Health, Option<&crate::movement::Route>),
        With<Agent>,
    >,
    memories: Query<&MemoryComponent>,
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let watch = read_watch(ai, &agents, &arena, &memories, &clock)?;

    Some(backed_score(&watch))
}

/// Marked as the one who goes first.
///
/// A Point Man is the agent whose job is to make contact so the rest of the squad has something
/// to close in on. That makes "stay near your friends" the wrong instinct for exactly one agent
/// per team, so [`cohesion`] reads this marker and stands aside for it. A marker rather than a
/// role computed from distance: being out in front is the job, not a consequence of where you
/// happen to be standing.
#[derive(Component, Debug)]
pub struct PointMan;

/// How many cells of movement one point of cohesion is worth.
///
/// Four cells from neutral to either end: inside a squad's usual spread, so the consideration is
/// arguing about positions rather than overriding the fight.
pub(crate) const COHESION_REACH: f32 = 4.;

/// "Which of these ways lies towards my friends?"
///
/// Scored on the candidate cell, not on the agent: `1.0` for a cell that closes the gap to the
/// nearest living teammate, falling to `COHESION_FLOOR` for one that walks away from them. It is
/// deliberately a *bias* and not a veto - a squad-mate's position is worth arguing about, not a
/// reason to refuse to fight.
///
/// Neutral at `1.0` when there is nobody to keep up with, and for a `PointMan`, who is out in
/// front on purpose and should not be dragged back by this.
pub(crate) fn cohesion_score(
    here: (i32, i32),
    cell: (i32, i32),
    mates: &[(i32, i32)],
    point_man: bool,
) -> f32 {
    if point_man || mates.is_empty() {
        return 1.;
    }

    let nearest = |from: (i32, i32)| {
        mates
            .iter()
            .map(|mate| Arena::distance(from, *mate) as f32)
            .fold(f32::INFINITY, f32::min)
    };

    let gain = nearest(here) - nearest(cell);

    (COHESION_FLOOR + (1. - COHESION_FLOOR) * (0.5 + 0.5 * (gain / COHESION_REACH).clamp(-1., 1.)))
        .clamp(COHESION_FLOOR, 1.)
}

/// The least a cell can score for walking away from the squad.
///
/// Not zero: in Cranium a zero consideration zeroes the whole candidate, and "away from my friends"
/// is a preference, not a prohibition - the last man standing still has to be allowed to fight.
pub(crate) const COHESION_FLOOR: f32 = 0.1;

/// What a cell scores for staying inside the squad's ground.
///
/// Three tiers, because "where may I go" is a coarser question than "how far from my friends am":
///
/// - **same bucket as a squad-mate**: the squad's ground. Full marks, for anyone.
/// - **a neighbouring bucket**: the point man's business, and nobody else's. This is the leash: it
///   is what stops a core squad member from wandering off, while still letting one agent lean
///   forward to make contact.
/// - **anything further**: off the map as far as this squad is concerned. Not zero, because a
///   zero would disqualify the candidate outright and a lone survivor still has to be able to
///   walk, but low enough to lose to almost anything else.
///
/// `1.0` when the agent has no living squad-mate: with nobody to be leashed to, restraint is not a
/// virtue, it is just a slower way to lose.
pub(crate) fn leash_score(
    cell: (i32, i32),
    mates: &[(i32, i32)],
    point_man: bool,
    width: i32,
    height: i32,
) -> f32 {
    if mates.is_empty() {
        return 1.;
    }

    let here = crate::agents::sector_of(cell, width, height);

    let mut nearest = i32::MAX;

    for mate in mates.iter() {
        let sector = crate::agents::sector_of(*mate, width, height);

        if sector == here {
            return LEASH_SQUAD_GROUND;
        }

        nearest = nearest.min(sector.distance(here));
    }

    match nearest {
        1 if point_man => LEASH_POINT_ADVANCE,
        1 => LEASH_CORE_DRIFT,
        // The point man's leash is one sector longer than everybody else's, and that extra
        // sector is load-bearing: the squads spawn two sectors apart, so a man who can only ever
        // be one ahead can never reach the other side, and a squad whose core will not follow him
        // into the next sector has nowhere to go at all. Two rounds of both teams standing in
        // their corners is what that costs.
        2 if point_man => LEASH_POINT_SCOUT,
        _ => LEASH_OFF_LEASH,
    }
}

/// A cell in a bucket that already holds a squad-mate.
const LEASH_SQUAD_GROUND: f32 = 1.;

/// A cell one bucket ahead, taken by the agent whose job is to be one bucket ahead.
const LEASH_POINT_ADVANCE: f32 = 0.85;

/// A cell one bucket ahead, taken by somebody who should be holding the line.
const LEASH_CORE_DRIFT: f32 = 0.15;

/// A cell two buckets ahead, taken by the agent whose job is to find the enemy.
///
/// Below the adjacent tier and above the floor: far enough forward to cross the gap between the
/// spawn sectors, not so cheap that he wanders off the map.
const LEASH_POINT_SCOUT: f32 = 0.45;

/// A cell two or more buckets from every squad-mate.
const LEASH_OFF_LEASH: f32 = 0.02;

/// The Consideration wrapper for the leash.
fn squad_leash(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    agents: Query<(Entity, &Position, &Team, &Health, Option<&PointMan>), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (_here, cell, mates, point_man) = squad_view(inputs, &agents, &memories, &clock)?;

    Some(leash_score(cell, &mates, point_man, arena.width(), arena.height()))
}

/// Resolves the things every squad-shape consideration needs: the cell being considered,
/// where this agent is standing, its living squad-mates, and whether it is on point.
///
/// The cell comes from whichever of the two the candidate names: a cover slot or a waypoint
/// carries one outright, while an Advance names an enemy and means the place that enemy is
/// standing - or was last seen. Returning `None` here would *disqualify* the candidate rather than
/// score it badly, so this resolves an enemy target instead of giving up on it.
///
/// Shared by `cohesion` and `squad_leash` so the two cannot disagree about what the squad is - the
/// cell resolution in particular has a trap in it (a candidate may name an enemy rather than a
/// place), and one copy of that trap is enough.
fn squad_view(
    inputs: ConsiderationInputs,
    agents: &Query<(Entity, &Position, &Team, &Health, Option<&PointMan>), With<Agent>>,
    memories: &Query<&MemoryComponent>,
    clock: &CraniumClock,
) -> Option<((i32, i32), (i32, i32), Vec<(i32, i32)>, bool)> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let (_, here, team, _, point_man) = agents.get(ai).ok()?;

    let cell = match ctx.map.get::<CellMarker>(COVER_KEY.into()) {
        Some(packed) => crate::cover::unpack(*packed),
        None => {
            let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

            match agents.get(target) {
                Ok((_, position, _, _, _)) => position.cell(),
                Err(_) => {
                    let memory = memories.get(ai).ok()?;

                    crate::hive::contacts(&memory.0, clock)
                        .into_iter()
                        .find(|(entity, _)| *entity == target)?
                        .1
                        .cell()
                }
            }
        }
    };

    let mates: Vec<(i32, i32)> = agents
        .iter()
        .filter(|(entity, _, other_team, health, _)| {
            *entity != ai && other_team.0 == team.0 && health.is_alive()
        })
        .map(|(_, position, _, _, _)| position.cell())
        .collect();

    Some((here.cell(), cell, mates, point_man.is_some()))
}

fn cohesion(
    inputs: ConsiderationInputs,
    agents: Query<(Entity, &Position, &Team, &Health, Option<&PointMan>), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (here, cell, mates, point_man) = squad_view(inputs, &agents, &memories, &clock)?;

    Some(cohesion_score(here, cell, &mates, point_man))
}

/// One position a squad-mate has called out as worth flanking from.
#[derive(Debug, Clone, Copy)]
pub struct FlankSpot {
    pub cell: (i32, i32),
    /// Tick this suggestion stops being worth walking to.
    pub until: u64,
}

/// How long a called-out flank stays worth walking to, in ticks.
///
/// Two seconds: long enough for a squad-mate to cross a sector to reach it, short enough that a
/// position called on an enemy who then moved is not pursued into an empty corner.
const FLANK_TTL_TICKS: u64 = 128;

/// What the squad has called out, per team.
///
/// Shared rather than owned by the spotter, because the whole point is that a position one agent
/// can see becomes available to the agents that cannot see it. That is what makes a flank a squad
/// manoeuvre instead of three men independently noticing the same piece of cover.
#[derive(Resource, Debug, Default)]
pub struct FlankIntel {
    spots: [Vec<FlankSpot>; 2],
}

impl FlankIntel {
    /// The live suggestions for a team.
    pub fn spots(&self, team: u8) -> &[FlankSpot] {
        &self.spots[team as usize % 2]
    }

    /// Adds a suggestion, replacing any older one on the same cell.
    pub fn note(&mut self, team: u8, spot: FlankSpot) {
        let spots = &mut self.spots[team as usize % 2];

        match spots.iter_mut().find(|known| known.cell == spot.cell) {
            Some(known) => *known = spot,
            None => spots.push(spot),
        }
    }

    /// Drops expired suggestions.
    pub fn prune(&mut self, now: u64) {
        for team in self.spots.iter_mut() {
            team.retain(|spot| spot.until > now);
        }
    }

    /// Forgets everything. Called on round reset: a position called out in the last fight is not
    /// intel about this one.
    pub fn reset(&mut self) {
        self.spots = [Vec::new(), Vec::new()];
    }
}

/// The cells from which an enemy can be shot from behind or from the side.
///
/// Two cells out, because one is inside the enemy's own cone arc and two is where a flank
/// actually starts. Relative to the enemy's heading, not the spotter's: the value of an enemy's
/// blind side is a fact about the enemy, which is why a spotter who can see the target's face is
/// worth listening to.
///
/// Only cells that are free and that have a line to the enemy are offered: a flank nobody can
/// shoot from is a walk, not a threat.
pub(crate) fn flank_cells(arena: &Arena, enemy: (i32, i32), facing: Dir) -> Vec<(i32, i32)> {
    let (dx, dy) = facing.step();

    // Behind, and the two shoulders of it. The shoulders are what a squad-mate takes to shoot
    // across the enemy's front - the rear cell is the one that wins the fight before it starts.
    let candidates = [
        (enemy.0 - dx * 2, enemy.1 - dy * 2),
        (enemy.0 - dy * 2, enemy.1 + dx * 2),
        (enemy.0 + dy * 2, enemy.1 - dx * 2),
    ];

    candidates
        .into_iter()
        .filter(|cell| {
            *cell != enemy
                && arena.is_free(cell.0, cell.1)
                && arena.has_line_of_sight(*cell, enemy)
        })
        .collect()
}

/// Publishes the blind sides of every enemy a squad-mate can actually see.
///
/// Cheap and unconditional: six agents, and only the ones with an enemy inside the cone do any
/// work. It has to happen on the spotting tick rather than on a decision, because the whole point
/// is to tell an agent something it cannot see for itself - and it cannot act on a suggestion that
/// arrives after it has already chosen.
///
/// A spot that another enemy is looking at is not called out at all: the blind side of one enemy
/// is often the front of his mate, and a flank nobody can walk to unshot is a killzone with a
/// suggestion attached.
pub fn nominate_flanks(
    clock: Res<CraniumClock>,
    arena: Res<Arena>,
    mut intel: ResMut<FlankIntel>,
    agents: Query<(Entity, &Position, &Facing, &Team, &Health), With<Agent>>,
) {
    let now = clock.tick();

    intel.prune(now);

    // Snapshot first: the spotting loop needs to look at agents other than the one it is on.
    let living: Vec<(Entity, (i32, i32), Dir, u8)> = agents
        .iter()
        .filter(|(_, _, _, _, health)| health.is_alive())
        .map(|(entity, position, facing, team, _)| (entity, position.cell(), facing.0, team.0))
        .collect();

    let mut suggested: Vec<(u8, FlankSpot)> = Vec::new();

    for (_, here, facing, team, health) in agents.iter() {
        if !health.is_alive() {
            continue;
        }

        for (flanked, cell, other_facing, other_team) in living.iter() {
            if *other_team == team.0 {
                continue;
            }

            // Only what the spotter can genuinely see: a position based on a contact the agent is
            // merely remembering would be guesswork wearing an intel badge.
            if !crate::vision::sees(&arena, here.cell(), facing.0, *cell) {
                continue;
            }

            for spot in flank_cells(&arena, *cell, *other_facing) {
                // A flank is only a flank while nobody else is watching it. The rear of one
                // enemy is very often the front of his mate, and a cell inside another enemy's
                // cone is not a blind side - it is a killzone. Calling those out is how a point
                // man gets sent into the middle of the enemy's ground on the strength of one
                // glimpsed back. Judged from where the other enemies stand and look right now,
                // which is all the view the squad has.
                let watched =
                    living.iter().any(|(watcher, watcher_cell, watcher_facing, watcher_team)| {
                        watcher != flanked
                            && *watcher_team != team.0
                            && crate::vision::sees(&arena, *watcher_cell, *watcher_facing, spot)
                    });

                if watched {
                    continue;
                }

                suggested.push((team.0, FlankSpot { cell: spot, until: now + FLANK_TTL_TICKS }));
            }
        }
    }

    for (team, spot) in suggested {
        intel.note(team, spot);
    }
}

/// "Has my squad called out this cell as somewhere worth being?"
///
/// Zero for every cell nobody called out, which is deliberate: Flank is not a movement Action that
/// sometimes has a destination, it is the destination. With no intel the Action cannot score and
/// simply does not fire, and every agent goes back to the cover it can see for itself.
fn flank_position(
    inputs: ConsiderationInputs,
    intel: Res<FlankIntel>,
    agents: Query<(Entity, &Team, &Position), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let (_, team, here) = agents.get(ai).ok()?;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return Some(0.);
    };

    let cell = crate::cover::unpack(*packed);

    // Never walk backwards to reach a flank: a position behind the agent is one it already gave up
    // on, and turning away from a fight to walk around it is how a flank becomes a retreat.
    if Arena::distance(here.cell(), cell) < 2 {
        return Some(0.);
    }

    let spots = intel.spots(team.0);

    if spots.is_empty() {
        return Some(0.);
    }

    let nearest = spots
        .iter()
        .map(|spot| Arena::distance(cell, spot.cell))
        .min()
        .unwrap_or(i32::MAX);

    Some(match nearest {
        0 => 1.,
        1..=2 => 0.7,
        3..=4 => 0.35,
        _ => 0.,
    })
}

/// "Would this be a good fight to be in?" - the odds, read from the sector picture.
///
/// The spatial flavour: what the team believes about the sector the candidate cell sits in, from
/// the same counts the routing prices use. Cheap (two lookups a candidate) and it knows about
/// enemies nobody has eyes on, because a belief is a belief whether it came from sight or from a
/// squad-mate's call.
pub(crate) const CONSIDERATION_ODDS: &str = "arena::Odds";

/// The same question answered from what this agent has actually looked at.
///
/// The visual flavour: count the enemies and the squad-mates this agent has in memory that would
/// be in view from the candidate cell. More expensive (a line-of-sight check per contact per
/// candidate) and blinder than the sector picture - an agent that has not looked around counts
/// itself alone - but it is what the agent has *seen*, close and current, rather than what the
/// hive has been told. Exported so a designer can swap it into the actionset in place of
/// `arena::Odds` and compare.
pub(crate) const CONSIDERATION_VISUAL_ODDS: &str = "arena::VisualOdds";

/// Scores a fight by its odds: 1.0 when nobody is believed to be there, falling as the enemy
/// count rises against our own.
///
/// Never zero: a bad fight is less attractive, not forbidden. The +1 is this agent, arriving.
/// The curve is what makes 1v4 barely worse than 1v5 - 0.20 against 0.17 - because at that point
/// the ratio has stopped saying anything a soldier would act on.
pub(crate) fn odds_score(enemies: u32, mates: u32) -> f32 {
    let ours = mates as f32 + 1.0;

    1.0 / (1.0 + enemies as f32 / ours)
}

/// The spatial odds: enemies believed and friends standing in the candidate cell's sector.
fn odds(
    inputs: ConsiderationInputs,
    threat: Res<crate::threat::Threat>,
    agents: Query<(Entity, &Team, &Position), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return Some(1.);
    };

    let cell = crate::cover::unpack(*packed);

    let (_, team, here) = agents.get(ai).ok()?;

    let (enemies, friends) = threat.counts(team.0, cell);

    // The squad is counted where it stands. This agent is one of those heads only if it is
    // already in the sector it is considering - if it is walking there, it is the +1 in the
    // score instead, and counting it twice would talk it into a fight it is alone in.
    let already_there = threat.same_sector(here.cell(), cell);

    let mates = friends.saturating_sub(already_there as u32);

    Some(odds_score(enemies, mates))
}

/// The visual odds: enemies and squad-mates this agent has in memory that would be in view from
/// the candidate cell.
///
/// "In view" is direction-free on purpose: the agent does not know which way it will be facing
/// when it gets there, so the estimate is what it could see from there at all - in range and with
/// a clear line.
fn visual_odds(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return Some(1.);
    };

    let cell = crate::cover::unpack(*packed);

    let memory = memories.get(ai).ok()?;

    let seen_from = |(_, contact): &(Entity, crate::hive::Contact)| {
        Arena::distance(cell, contact.cell()) <= crate::vision::RANGE
            && arena.has_line_of_sight(cell, contact.cell())
    };

    let enemies = crate::hive::contacts(&memory.0, &clock)
        .iter()
        .filter(|contact| seen_from(contact))
        .count() as u32;

    let friends = crate::hive::friendlies(&memory.0, &clock)
        .iter()
        .filter(|contact| seen_from(contact))
        .count() as u32;

    // No -1 for the agent itself here: it is not among its own sightings, so `friends` is mates
    // only and `odds_score`'s own +1 is this agent.
    Some(odds_score(enemies, friends))
}

/// How many more guns are on this spot than friends are standing with it.
///
/// A count, not a verdict, because the verdict belongs in the actionset. An enemy with a clear
/// line to the cell the agent stands on is a gun on that cell; a squad-mate beside it is what
/// makes moving under that line a covered move rather than a charge. The difference is the raw
/// value - negative when the squad is the stronger side locally - and the actionset decides
/// what it costs: with a min of zero and an anti curve, one uncovered gun halves a move and
/// two veto it; a leaky curve leaves a floor instead.
///
/// Beliefs, not truth: a gun on this cell is an enemy this agent knows about, in range, with a
/// clear line to the cell.
pub(crate) const CONSIDERATION_UNDER_FIRE: &str = "arena::UnderFire";

fn under_fire(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    agents: Query<(Entity, &Position, &Team, &Health), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (_, position, team, _) = agents.get(ai).ok()?;

    let here = position.cell();

    let memory = memories.get(ai).ok()?;
    let known = crate::hive::contacts(&memory.0, &clock);

    let watching = known
        .iter()
        .filter(|(_, contact)| {
            let there = contact.cell();

            Arena::distance(here, there) <= crate::vision::RANGE
                && arena.has_line_of_sight(here, there)
        })
        .count() as i32;

    let beside = agents
        .iter()
        .filter(|(other, other_position, other_team, health)| {
            *other != ai
                && other_team.0 == team.0
                && health.is_alive()
                && Arena::distance(here, other_position.cell()) <= SUPPORT_RADIUS
        })
        .count() as i32;

    // Continuous on purpose: a raw zero would be a veto, and "not under fire" is the opposite
    // of one. One over one-plus-guns left uncovered: 1.0 for a clear cell, a half for one gun
    // on it, a third for two, and a squad-mate alongside counts the gun back off.
    let uncovered = (watching - beside).max(0);

    Some(1. / (1. + uncovered as f32))
}

/// "Am I standing in cover that nothing known can see into?" One when I am, zero when not.
///
/// Binary, because it is a fact about the cell: it has a sheltered side, and no enemy the
/// agent knows about has a line to it. What that fact is worth is the actionset's business -
/// an anti curve makes good cover a reason to stop cover-hopping, a min below zero makes it a
/// nudge.
///
/// Both halves are needed. Being unobserved is not being in cover: an agent standing in the
/// open that nobody has looked at yet is not tucked in, it is lucky, and it is exactly the one
/// that should still be walking to a wall.
pub(crate) const CONSIDERATION_SIT_TIGHT: &str = "arena::Unsettled";

/// "Is anybody shooting at where I am standing?" One when nothing known has a line to the
/// agent's cell - the way is clear - and zero when something does.
///
/// A gate in this engine's sense: the decision loop vetoes a Context the moment a raw score is
/// zero, *before* min/max and the curve see it, so a binary Consideration has to say "allowed"
/// with one and "vetoed" with zero. Returning "in contact" the other way round is not a
/// zero - it is a veto of every Action it is attached to, which is how an entire map came up
/// Idle in the first version of this.
pub(crate) const CONSIDERATION_IN_CONTACT: &str = "arena::FreeToWalk";

fn in_contact(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    agents: Query<(Entity, &Position), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (_, position) = agents.get(ai).ok()?;

    let memory = memories.get(ai).ok()?;
    let known = crate::hive::contacts(&memory.0, &clock);

    Some(match watched(&arena, &known, position.cell(), clock.tick()) {
        true => 0.,
        false => 1.,
    })
}

fn sit_tight(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    agents: Query<(Entity, &Position), With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (_, position) = agents.get(ai).ok()?;

    let here = position.cell();

    let memory = memories.get(ai).ok()?;
    let known = crate::hive::contacts(&memory.0, &clock);

    // Nothing *fresh* known means nothing to be tucked in from: "unseen" is only a fact worth
    // acting on when there is somebody to be unseen by, and a memory is not somebody. A contact
    // lives fifteen seconds in memory, so gating on "known is not empty" kept an agent frozen
    // behind its wall for the whole of that time with nothing near it - which is the stalemate
    // where the last two agents each sat in cover on opposite sides of the map. After
    // `CONTACT_FRESH_TICKS` the sighting is history and the walk is allowed again.
    let now = clock.tick();

    if !known
        .iter()
        .any(|(_, contact)| now.saturating_sub(contact.tick) <= CONTACT_FRESH_TICKS)
    {
        return Some(1.);
    }

    let sheltered = arena.cover_mask(here) != 0;

    // Zero is a veto, so this says "may I still move?": tucked in and unseen is the one state
    // where the answer is no.
    Some(match sheltered && !watched(&arena, &known, here, clock.tick()) {
        true => 0.,
        false => 1.,
    })
}

/// Whether any contact has a clear line to a cell: "somebody can see me here".
fn watched(arena: &Arena, contacts: &[(Entity, crate::hive::Contact)], cell: (i32, i32), now: u64) -> bool {
    contacts.iter().any(|(_, contact)| {
        // Only a fresh sighting counts. A memory of an enemy that has not been seen for longer
        // than this is a place it *was*: gating movement on it froze agents that were not in
        // contact at all, staring at a corner the enemy had long left.
        if now.saturating_sub(contact.tick) > CONTACT_FRESH_TICKS {
            return false;
        }

        let there = contact.cell();

        Arena::distance(cell, there) <= crate::vision::RANGE && arena.has_line_of_sight(cell, there)
    })
}

/// How old a sighting can be and still count as somebody watching the agent's cell, in ticks.
///
/// A second and a half at sixty-four ticks to the second: long enough to cover the gap between
/// glances, short enough that an enemy who has walked away stops vetoing the walk.
pub(crate) const CONTACT_FRESH_TICKS: u64 = 96;

/// Turns a called-out flank into a walk to that cell.
///
/// The same intent Advance uses, on purpose: a flank is a walk to a place, and every system that
/// knows how to execute `AdvanceTo` already knows how to execute this. The difference between the
/// two Actions is *where the position came from* - local cover versus a squad-mate's call - which is
/// exactly the separation this Action exists to make.
fn flank_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return;
    };

    let cell = crate::cover::unpack(*packed);

    if let Some(mut agent) = commands.if_alive(ai) {
        agent.insert(AdvanceTo { cell });
    }
}

/// "I am taking the point." Dropped again as soon as the claim is resolved.
///
/// An intent component rather than a direct write, because an Action handler only gets the
/// decision inputs and `Commands` - it cannot read the entity's team to know whose claim to set.
#[derive(Component, Debug)]
pub struct ClaimPoint;

/// "Has somebody already taken the point, and is that somebody still alive?"
///
/// One for "go ahead", zero for "taken". This is the gate that makes claiming a decision the
/// squad makes once rather than a race every agent enters on every decision.
///
/// Read from the marker, not from a table of claims: `PointMan` is what the leash and the cohesion
/// consideration act on, so it is the only honest answer to "is the point taken". One source of
/// truth also means no stale entries to clean up when an agent dies or a round ends.
fn unclaimed(
    inputs: ConsiderationInputs,
    agents: Query<(Entity, &Team, &Health, Option<&PointMan>), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let (_, team, _, _) = agents.get(ai).ok()?;

    let taken = agents.iter().any(|(_, other_team, health, point_man)| {
        other_team.0 == team.0 && point_man.is_some() && health.is_alive()
    });

    Some(if taken { 0. } else { 1. })
}

/// The agent's remaining health as a fraction of full: one healthy, zero dead.
///
/// The plain reading of the health bar, and the only health Consideration there is - the shape of
/// what it means is the ActionSet's business, as it should be. On `ClaimPoint` a wounded agent
/// scores low and a healthy squad-mate outscores it (but with nobody else left it still claims).
/// On `Advance` a plain `Linear` curve makes the wound a penalty on closing. On `TakeCover` the
/// reducing `AntiLinear25%SoftLeak` curve turns the same number into a boost with a floor - a
/// quarter at full health, one at death's door - so a healthy agent can still take cover and a
/// wounded one wants to. Tuning any of that is an asset edit, not a recompile.
fn vitality(inputs: ConsiderationInputs, agents: Query<&Health, With<Agent>>) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    Some(agents.get(ai).ok()?.fraction())
}

/// Records the intent; the claim itself is applied by `resolve_point_claims`.
fn claim_point_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    if let Some(mut target) = commands.if_alive(ai) {
        target.insert(ClaimPoint);
    }
}

/// Turns pending claims into an actual point man, one per team.
///
/// Resolved in slot order and only for a team that has nobody on point, so two agents that pick
/// the same Action on the same tick cannot both end up wearing the marker: the lower slot wins, the
/// other has its intent dropped and will re-decide next tick. Without the ordering this was a
/// genuinely non-deterministic race - the pick batch comes back from a thread pool in completion
/// order.
///
/// The teams already settled this tick are tracked locally because adding the marker is a deferred
/// command: two claimants in one batch would both look at the world and both see no wearer.
pub fn resolve_point_claims(
    mut commands: Commands,
    claimants: Query<(Entity, &Team, &Slot), With<ClaimPoint>>,
    wearers: Query<(Entity, &Team), With<PointMan>>,
) {
    let mut ordered: Vec<(u8, Entity, u8)> = claimants
        .iter()
        .map(|(entity, team, slot)| (slot.0, entity, team.0))
        .collect();

    ordered.sort();

    let mut settled: Vec<u8> = wearers.iter().map(|(_, team)| team.0).collect();

    for (_, entity, team) in ordered {
        if settled.contains(&team) {
            if let Some(mut target) = commands.if_alive(entity) {
                target.remove::<ClaimPoint>();
            }

            continue;
        }

        for (other, other_team) in wearers.iter() {
            if other != entity && other_team.0 == team {
                if let Some(mut target) = commands.if_alive(other) {
                    target.remove::<PointMan>();
                }
            }
        }

        if let Some(mut target) = commands.if_alive(entity) {
            target.insert(PointMan);
            target.remove::<ClaimPoint>();
        }

        settled.push(team);
    }
}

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

/// A map point an agent has chosen to keep in front of it, until the clock says otherwise.
///
/// This is a *tracking* intent rather than a one-off turn: while it holds, the agent faces the
/// point on every tick, so walking a square around it turns the agent at each vertex and keeps the
/// point in the cone the whole way - which is what strafing is, and what an ambush needs. If no
/// intent holds, facing falls back to the ordinary rule: turn with the step.
///
/// It expires rather than running forever, because holding a heading is a decision and decisions
/// get revisited. `LOOK_AT_TTL_TICKS` is how long one decision is allowed to hold; picking Turn
/// again simply refreshes it, so a tracked enemy stays tracked and a stale one drops out.
///
/// Keyed by cell, not by entity: a contact is a memory of a place, the enemy itself may be gone,
/// and a cell is what an ambush was going to ask for anyway. Any Action may set one.
#[derive(Component, Debug, Clone, Copy)]
pub struct LookAt {
    pub cell: (i32, i32),
    /// Tick this intent stops holding, absolute. Only ever compared as an age, never as a date.
    pub until: u64,
}

/// How long one LookAt decision keeps the agent's heading, in ticks.
///
/// Two seconds at sixty-four ticks to the second: long enough that a tracked enemy stays in the
/// cone while the agent walks a corner, short enough that the agent re-decides - and notices the
/// enemy has gone - a couple of times in a fight.
pub(crate) const LOOK_AT_TTL_TICKS: u64 = 128;

/// How long a Turn intent keeps the facing to itself after it was last applied, in ticks.
///
/// Longer than one step: a step takes ten ticks, and the whole point of the hold is that a step
/// does not turn the body out from under a Turn that was just picked (`advance_routes` asks this
/// question on every step). At eight the hold expired before the next step, so a turn made on
/// the move was undone by the very step it was made in - which is what a joust is: two agents
/// passing each other, each losing the other the moment they moved, the fight decided by who
/// next stood still long enough to look.
///
/// Twenty-four ticks is a little over two steps: long enough for an agent to walk a corner with
/// its eyes on what it turned for, short enough that a stale intent does not leave it staring
/// at a wall until it dies.
pub(crate) const FACE_HOLD_TICKS: u64 = 24;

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
    mut agents: Query<(Entity, &Position, &mut LookAt, &mut FaceTarget, &Slot), With<Agent>>,
    mut histories: Query<&mut ActionHistory>,
    turn_id: Res<TurnIdentity>,
    memories: Query<&MemoryComponent>,
    last: Res<LastPicks>,
    clock: Res<CraniumClock>,
) {
    for (entity, here, mut look, mut intent, slot) in agents.iter_mut() {
        if intent.applied {
            continue;
        }

        // The tracker dispatch backend calls this handler on every fixed step for as long as an
        // Action is being tracked, not once per pick - so `turn_handler` re-inserts the intent
        // every tick, and without this gate an agent that picked Turn once would re-apply the same
        // heading forever. That is what pinned agents nose-first into masonry: the intent never
        // stopped being "fresh", so the open-ground reflex never got a turn. A heading is only
        // worth holding while Turn is still the thing this agent is doing.
        if last.0.get(&slot.0).map(String::as_str) != Some("Turn") {
            continue;
        }

        intent.applied = true;

        let target = intent.target;

        // The enemy may be gone; the memory still knows where the shot came from.
        let there = match memories.get(entity) {
            Ok(memory) => crate::hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(enemy, _)| *enemy == target)
                .map(|(_, contact)| contact.cell()),
            Err(_) => None,
        };

        // Nothing remembered, or standing on the spot it remembers: there is no point to track.
        let Some(cell) = there.filter(|cell| *cell != here.cell()) else {
            continue;
        };

        // The decision becomes a *point to keep in front of this agent* for the next couple of
        // seconds. Resolution only; the turning itself is `movement::face_look_at`, so every
        // facing write in the demo still lives in one module, and the aim cost is charged to the
        // tick a heading actually changes rather than to every tick a tracker keeps running.
        look.cell = cell;
        look.until = clock.tick() + LOOK_AT_TTL_TICKS;
        intent.since = clock.tick();

        // The heading has been applied, so the Turn is done - and saying so *now*, in the tick
        // the turn happens, is what makes `cranium:recency_penalty` bite. Reporting it at the
        // next pick instead would be too late: the next decision is scored before that pick
        // exists, and a still-`Running` entry is never penalised.
        if let (Some(turn), Ok(mut history)) = (turn_id.0.as_ref(), histories.get_mut(entity)) {
            history.conclude_action(turn, Outcome::Succeeded);
        }
    }
}

/// Walks to a place rather than at a thing.
///
/// `MoveToward` names an entity, and the cell an entity stands on is the one cell the agent may
/// not enter - so advancing at an enemy is a walk that can never arrive, down the shortest line,
/// with nothing that prefers cover or a flank on the way. This names the cell instead: the
/// assault position. Arriving drops the intent and the agent re-decides from there.
#[derive(Component, Debug, Clone, Copy)]
pub struct AdvanceTo {
    pub cell: (i32, i32),
}

/// Bounding overwatch has no intent of its own, and that is the point: holding is what is left
/// when nothing is asserted. The walk was cleared when the pick changed, and
/// `movement::face_open_ground` keeps the cone on the nearest contact from there. The handler
/// exists because a pick has to resolve to *something* to be tracked - a pick with no handler
/// is a dispatch error in core.
fn overwatch_handler(_inputs: ActionHandlerInputs, _commands: Commands) {}

/// Turns the chosen Context into an intent component on the agent.
///
/// Advance is scored on cover cells near a known enemy, so its Context carries the assault
/// position; the enemy handle is kept for the considerations that want to know who the cover is
/// from. The `MoveToward` fallback is for a Context that names only an enemy: an ActionSet that
/// did not ask for a position still gets an agent that walks somewhere sensible.
fn advance_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into()).copied();
    let cell = ctx
        .map
        .get::<CellMarker>(COVER_KEY.into())
        .map(|packed| crate::cover::unpack(*packed));

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    match (target, cell) {
        (Some(target), Some(cell)) => {
            debug!("advance_handler: AI {ai:?} advancing on {target:?} via {cell:?}");

            agent.insert(AdvanceTo { cell });
        }
        (Some(target), None) => {
            debug!("advance_handler: AI {ai:?} advancing on {target:?}, no position offered");

            agent.insert(MoveToward(target));
        }
        _ => warn!("advance_handler: AI {ai:?} picked Advance with no target in context"),
    }
}
/// The id Cranium handed out for the Turn Action, learned from the first pick.
///
/// An Action's id is authored with the ActionSet, but the demo has no reason to know it until a
/// decision names it - so it is remembered here rather than guessed at or hard-coded.
#[derive(Resource, Default)]
pub struct TurnIdentity(pub Option<cranium_core::identifiers::ActionId>);

/// The id Cranium handed out for the Slice Action, learned from the first pick.
///
/// Same reason as [`TurnIdentity`]: "the pie is cut" is a completion only the game can
/// recognise, and closing the Action out by id is what lets `cranium:recency_penalty` keep an
/// agent from slicing the corner it has just cleared all over again.
#[derive(Resource, Default)]
pub struct SliceIdentity(pub Option<cranium_core::identifiers::ActionId>);

/// The id of Search, learned from the first pick.
///
/// Search and Advance share a handler (both are "walk to this cell"), so the walk's completion
/// has to name which of the two Actions it belongs to: arriving at a cell is the end of the
/// Search that asked for it and of nothing else. Concluding by id rather than by "whatever is
/// running" matters because an in-place pick - a Turn or a Shoot taken on the way - is the
/// incumbent by then, and closing *that* as succeeded is how an agent gets told it has just
/// finished turning and should not turn again for a second.
#[derive(Resource, Default)]
pub struct SearchIdentity(pub Option<cranium_core::identifiers::ActionId>);

/// The id of Advance, for the same reason as [`SearchIdentity`].
#[derive(Resource, Default)]
pub struct AdvanceIdentity(pub Option<cranium_core::identifiers::ActionId>);

/// The last action each slot picked, by name.
///
/// The pick stream says *what* an agent decided; this keeps it addressable after the fact, so a
/// failure can say which decision put an agent where it should not be. Diagnostic only: nothing in
/// the rules reads it.
#[derive(Resource, Default)]
pub struct LastPicks(pub std::collections::HashMap<u8, String>);

/// Records what Cranium picked, so the stock hysteresis considerations have something to read.
///
/// Core deliberately owns neither the component nor the writer: an AI with no host wiring has no
/// hysteresis, and one host can flush the buffer on a tier change while another never does. This
/// host is the single writer - a new pick supersedes whatever was running, and `face_targets`
/// closes out the one Action whose completion the game itself can recognise.
pub fn record_decisions(
    mut picks: MessageReader<AiActionPickedMessage>,
    mut agents: Query<&mut ActionHistory, With<Agent>>,
    slots: Query<&Slot>,
    mut turn: ResMut<TurnIdentity>,
    mut slice: ResMut<SliceIdentity>,
    mut search: ResMut<SearchIdentity>,
    mut advance: ResMut<AdvanceIdentity>,
    mut last: ResMut<LastPicks>,
    mut metrics: ResMut<crate::metrics::RoundMetrics>,
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    mut sequence: Local<u64>,
    mut commands: Commands,
    trackers: Query<&cranium_core::action_runtime::AiActionTrackers>,
    tracker_actions: Query<&cranium_core::action_runtime::ActionTracker>,
    mut current: Local<std::collections::HashMap<Entity, Entity>>,
) {
    // Cranium scores a tick's batch on the thread pool (`par_splat_map`), so the picks that
    // arrive in a given tick come back in whatever order the chunks of the batch finished in -
    // the same picks, shuffled. Anything the host derives from the *order* of picks is therefore
    // nondeterministic unless it sorts first. This is the one place that matters here, so the
    // buffer is normalised before a single entry is recorded.
    let mut batch: Vec<&AiActionPickedMessage> = picks.read().collect();

    // By the message order key alone: the tick the batch was scored plus the request's own index
    // in that batch, so it is unique per pick and ordered the way the decisions were *asked for*
    // - whichever worker answered first. That is the canonical order, and it is the one the log
    // lines are read in.
    //
    // Slot is the tie-break for the keys that are not from the loop: a hand-built message carries
    // `(u64::MAX, 0)`, and several of those would otherwise sort on arrival order. Slot rather
    // than entity index, because the index is recycled between rounds and sorting by it would
    // order the two runs differently even when the picks agree.
    batch.sort_by_key(|pick| {
        (
            pick.message_order_key,
            slots.get(pick.entity).map(|slot| slot.0).unwrap_or(u8::MAX),
        )
    });

    for pick in batch {
        // Diagnostic: the pick stream, now in a stable order.
        *sequence += 1;

        // What this slot was doing before this pick - read *before* the new pick is recorded, or
        // the "did the decision change?" test at the bottom always compares the pick with
        // itself and the supersede never fires.
        let previous_pick = slots
            .get(pick.entity)
            .ok()
            .and_then(|slot| last.0.get(&slot.0).cloned());

        if let Ok(slot) = slots.get(pick.entity) {
            last.0.insert(slot.0, pick.payload.action_name.to_string());
        }

        // The pick mix, per round. A squad that only ever picks TakeCover is not fighting, and a
        // squad that only ever picks Advance is not thinking - both look busy on screen.
        metrics.pick(&pick.payload.action_name);

        info!(
            "pick #{} t{} slot {} action {}",
            *sequence,
            clock.tick().saturating_sub(epoch.0),
            slots.get(pick.entity).map(|slot| slot.0).unwrap_or(u8::MAX),
            pick.payload.action_name
        );

        // Supersede: a pick is a decision, and a decision replaces whatever the AI was
        // running.
        //
        // Every Action an AI picks gets its own ActionTracker, and a ticker dispatches
        // the tracker's handler *every tick* for as long as the tracker is alive - that
        // is how an Action keeps asserting its intent between decisions (the Patrol
        // handler re-inserts its waypoint, the TakeCover handler its cover cell). Nothing
        // here ever concluded a tracker, so they accumulated: by the late game an AI with
        // a Patrol pick, an Advance pick and one Idle pick to its name had three handlers
        // firing every tick, the Idle one deleting the Route the Patrol one had just
        // planned. The agent picked Patrol forever and stood still.
        //
        // So: drop every tracker this AI owns except the one this pick spawned. The
        // newest tracker for the picked key is the one that is not the one we were
        // following before; the list is append-ordered, so the last match is the fallback
        // for the case where the spawn has not been applied yet.
        let key = pick.payload.action_key.clone();
        let owned: Vec<Entity> = trackers
            .get(pick.entity)
            .map(|owned| owned.iter().collect())
            .unwrap_or_default();
        let previous = current.get(&pick.entity).copied();

        let mut keep: Option<Entity> = None;

        for &tracker_entity in &owned {
            let Ok(tracker) = tracker_actions.get(tracker_entity) else { continue };

            if tracker.0.action.action_key != key {
                continue;
            }

            if Some(tracker_entity) != previous {
                keep = Some(tracker_entity);
            }
        }

        if keep.is_none() {
            keep = owned
                .iter()
                .rev()
                .copied()
                .find(|&tracker_entity| {
                    tracker_actions
                        .get(tracker_entity)
                        .map(|tracker| tracker.0.action.action_key == key)
                        .unwrap_or(false)
                });
        }

        for &tracker_entity in &owned {
            if Some(tracker_entity) != keep {
                commands.entity(tracker_entity).despawn();
            }
        }

        if let Some(tracker_entity) = keep {
            current.insert(pick.entity, tracker_entity);
        }

        // And the walk is superseded with it. The handlers re-assert their own intent
        // every tick, so the stale ones - the waypoint of a Patrol that is no longer
        // being picked, the cover cell of a TakeCover that was abandoned - are cleared
        // here and only the new Action's intent survives. "In place" Actions (Shoot,
        // Turn) leave the walk alone: an agent does not stop on its way somewhere
        // because it took a shot on the way.
        let in_place = pick.payload.action_name == "Shoot" || pick.payload.action_name == "Turn";

        if previous_pick.as_deref() != Some(pick.payload.action_name.as_str()) && !in_place {
            if let Some(mut agent) = commands.if_alive(pick.entity) {
                agent.remove::<crate::movement::Route>();
                agent.remove::<AdvanceTo>();
                agent.remove::<MoveToward>();
                agent.remove::<PatrolTo>();
                agent.remove::<crate::cover::SeekCover>();
                agent.remove::<crate::waypoints::CruiseTo>();
                agent.remove::<WanderTo>();
                agent.remove::<Regrouping>();
                agent.remove::<SliceTo>();
            }
        }

        let Ok(mut history) = agents.get_mut(pick.entity) else {
            continue;
        };

        // Remember which Action"Turn" actually is. `face_targets` has to name it when it reports
        // the turn as finished, and an id is only ever handed out by the pick itself.
        if pick.payload.action_name == "Turn" {
            turn.0 = Some(pick.payload.action_id.clone());
        }

        // And the same for Slice: `slice_the_pie` reports the pie as cut.
        if pick.payload.action_name == "Slice" {
            slice.0 = Some(pick.payload.action_id.clone());
        }

        // The two walk Actions, whose completion is the walk ending.
        if pick.payload.action_name == "Search" {
            search.0 = Some(pick.payload.action_id.clone());
        }

        if pick.payload.action_name == "Advance" {
            advance.0 = Some(pick.payload.action_id.clone());
        }

        // Whatever was running has been superseded. Not a failure: it simply stopped.
        history.conclude(Outcome::Cancelled);

        history.record(HistoryEntry {
            action: pick.payload.action_id.clone(),
            context: pick.payload.action_context.clone(),
            tick: clock.tick(),
            outcome: Outcome::Running,
        });
    }
}

/// How many ticks between rounds of decisions. Half a second at 64 ticks to the second.
///
/// Ticks, not seconds. A wall-clock cadence makes the AI's thinking rate a property of the frame
/// rate, so the same seed on a slower machine takes a different number of decisions per round and
/// diverges - reproducible in principle, unreproducible in practice.
const DECISION_PERIOD_TICKS: u64 = 32;

/// How many enemies this agent currently knows about, as the Memory sees it.
///
/// Deliberately auxiliary and non-authoritative: nothing decides *from* this number, and nothing
/// but `track_known_enemies` may write it. Its only job is to be a cheap change token for "my
/// picture of the fight just moved", because a Memory is a hash map and change detection on one
/// is not a thing Bevy can do for us.
///
/// A count rather than a flag so it does not have to be cleared: it is rewritten from the Memory
/// every tick that produces a different number, and `Changed` then means exactly "the set of
/// enemies this agent knows about is different from last tick".
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KnownEnemies(pub u32);

/// Keeps [`KnownEnemies`] in step with the Memory.
///
/// Writes only when the number actually differs, because inserting the component every tick would
/// make `Changed` true every tick and turn every agent into a permanent startle.
pub fn track_known_enemies(
    clock: Res<CraniumClock>,
    mut agents: Query<(&mut KnownEnemies, &MemoryComponent), With<Agent>>,
) {
    for (mut known, memory) in agents.iter_mut() {
        let count = crate::hive::contacts(&memory.0, &clock).len() as u32;

        if known.0 != count {
            known.0 = count;
        }
    }
}

/// Whether a change in the count of known enemies is worth a decision.
///
/// Zero is the rule that matters: an agent that has just forgotten the last enemy has nothing to
/// react to, and re-deciding on the absence of a decision is how a squad ends up re-planning into
/// an empty map every time a contact times out.
fn is_news(known: u32) -> bool {
    known > 0
}

/// Asks every agent for a decision on a fixed cadence.
/// 
/// Not every frame: a decision costs more than a movement step, and an AI that re-decides sixty
/// times a second looks less deliberate than one that thinks twice a second and commits.
pub fn request_decisions(
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    mut last: Local<u64>,
    agents: Query<Entity, (With<Agent>, With<AIController>)>,
    intel: Query<(Entity, &KnownEnemies), Changed<KnownEnemies>>,
    // The pawn's own menu, and the menus the world's SmartObjects advertise.
    pawn_menus: Query<&SmartObjects, (With<Agent>, With<AIController>)>,
    waypoint_menus: Query<&SmartObjects, With<crate::waypoints::Waypoint>>,
    mut metrics: ResMut<crate::metrics::RoundMetrics>,
    mut commands: Commands,
) {
    let now = crate::round_ticks(clock.tick(), epoch.0, &mut last);

    let due = now.saturating_sub(*last) >= DECISION_PERIOD_TICKS;

    // Reaction: whoever has news gets to decide now, however long it has been.
    //
    // "News" is a change in the number of enemies this agent knows about, and a drop to zero is
    // not news: forgetting the last enemy means there is nothing to react *to*, and re-deciding on
    // silence would spend a decision on the absence of one. The count having gone up or down by
    // anything else does count - a squad-mate reporting a second enemy is as much a reason to stop
    // and look as seeing the first one was.
    let news: Vec<Entity> = intel
        .iter()
        .filter(|(_, known)| is_news(known.0))
        .map(|(entity, _)| entity)
        .collect();

    if !due && news.is_empty() {
        return;
    }

    if due {
        *last = now;
    }

    let batch: Vec<Entity> = agents
        .iter()
        .filter(|entity| due || news.contains(entity))
        .collect();

    for entity in batch {
        // Twice a second, or right now because something arrived.
        if !due && !news.contains(&entity) {
            continue;
        }

        if news.contains(&entity) {
            // Halt before re-deciding. A route in flight *is* the old plan, and every planner in
            // the demo skips agents that already have one: without this the agent picks a new
            // Action, the pick is recorded, and it keeps walking to the cell it chose before it
            // knew any better. Removing the intents along with the route matters for the same
            // reason - a surviving `AdvanceTo` replans to the same cell on the next tick.
            metrics.early_decision();

            debug!("news-halt: {entity:?} drops its walk");

            if let Some(mut agent) = commands.if_alive(entity) {
                agent.remove::<crate::movement::Route>();
                agent.remove::<AdvanceTo>();
                agent.remove::<MoveToward>();
                agent.remove::<PatrolTo>();
                agent.remove::<crate::cover::SeekCover>();
                agent.remove::<crate::waypoints::CruiseTo>();
            }
        }

        // The pawn's own menu, plus every menu the world advertises. The waypoints grant theirs
        // globally - "always true" stands in for the proximity test a real game would do -
        // which is what puts Patrol on the list without the agent owning it.
        let mut menus: Vec<ThreadSafeRef<String>> = Vec::new();

        let own = pawn_menus.get(entity).into_iter();
        let world = waypoint_menus.iter();

        for smart in own.chain(world) {
            for reference in smart.actionset_refs.iter() {
                if !menus.iter().any(|known| **known == **reference) {
                    menus.push(reference.clone());
                }
            }
        }

        commands.trigger(AiDecisionRequested {
            entity,
            request_key: None,
            smart_objects: Some(SmartObjects {
                actionset_refs: ThreadSafeRef::new(CraniumList::from(menus)),
            }),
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

    // The trail as a trail: a contact seen *now* is not something to go and look for - it is
    // something to shoot at, take cover from, or advance on, and Search is vetoed outright while
    // the sighting is fresh (zero is a veto in this engine). What Search is for is a contact that
    // has gone cold: the older the report, the more the place it names is worth walking to.
    Some((contact.age_seconds(&clock) / SEARCH_RAMP_SECONDS).clamp(0., 1.))
}

/// Go and look where the squad last reported that one, around it as the report ages.
///
/// Carries the entity: the remembered place is looked up when the route is planned, so the
/// search footprint is always computed from the freshest report.
#[derive(Component, Debug, Clone, Copy)]
pub struct PatrolTo(pub Entity);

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

/// Do nothing at all.
///
/// The bottom rung of the ladder, at a priority low enough that anything else wins: an Action
/// that stops the walk the agent is on and clears every movement intent behind it, so that
/// "stay here and watch" is something the engine can *choose* rather than what happens when no
/// Action scores. An agent idling in good cover is the overwatch there is no Action for.
fn idle_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    debug!("idle-handler: {ai:?} stops the walk");

    agent.remove::<crate::movement::Route>();
    agent.remove::<MoveToward>();
    agent.remove::<crate::cover::SeekCover>();
    agent.remove::<AdvanceTo>();
    agent.remove::<WanderTo>();
    agent.remove::<PatrolTo>();
    agent.remove::<crate::waypoints::CruiseTo>();
    agent.remove::<Regrouping>();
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

/// How hurt an agent has to be before calling for help is an emergency.
///
/// The gauntlet rule: `RequestReinforce` sits at the top of the priority ladder, and a high bias
/// with an easy gate is a score that gets picked all the time. The old curve scored a healthy
/// agent with a fresh contact at 0.25 out of 1, which at the top of the ladder is worth more
/// than a mediocre shot. So the gate is injury: below this fraction of full health nobody
/// screams, whatever they can see.
const CALL_HURT_FLOOR: f32 = 0.5;

/// How badly this agent needs help.
///
/// Freshness times injury, but both have to be real: the contact is fresh (the emergency is
/// happening now) and the agent is past the floor (it is this agent that is in trouble). A
/// healthy agent in contact keeps its sighting and shoots; a hurt agent out of contact has
/// nothing to point the squad at.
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

    if hurt < CALL_HURT_FLOOR {
        return Some(0.);
    }

    // Zero at the floor, one at death: the score is how far into trouble this agent is, not
    // just whether it is in the fight.
    let danger = (hurt - CALL_HURT_FLOOR) / (1. - CALL_HURT_FLOOR);

    Some((freshness * danger).clamp(0., 1.))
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
