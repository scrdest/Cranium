/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! The fight: what an Action *does* once it has been picked.
//! 
//! This module contributes two Actions to the same ActionSet - shooting and taking cover - along
//! with the Considerations that give them a score, the handlers that turn a context into an
//! intent, and the systems that resolve those intents into damage, death and the end of a round.
//! 
//! None of it decides anything. Deciding is Cranium's; here we only implement the verbs.

use bevy::prelude::*;
use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs};
use cranium_core::considerations::{AcceptsConsiderationRegistrations, ConsiderationInputs};

use crate::agents::{Agent, Facing, Health, Jitter, Position, Team, Weapon};
use crate::brain::{TARGET_KEY, TargetMarker};
use crate::grid::Arena;
use crate::IfAlive;
use crate::RoundReset;

pub(crate) const CONSIDERATION_CAN_SHOOT: &str = "arena::CanShoot";
pub(crate) const CONSIDERATION_EXPOSURE: &str = "arena::Exposure";
pub(crate) const ACTION_SHOOT: &str = "arena::Shoot";
pub(crate) const ACTION_COVER: &str = "arena::TakeCover";

/// "Fire at the target in this Context."
#[derive(Component, Debug, Clone, Copy)]
pub struct ShootAt(pub Entity);

/// Registers the combat half of the ActionSet's support code.
///
/// `TakeCover` is not here: the Action that hides is scored on cover cells and handled by
/// `cover`, so its handler lives with the rest of the cover machinery. This module owns the
/// things that hurt.
pub fn register(app: &mut App) -> &mut App {
    app.register_consideration(can_shoot, CONSIDERATION_CAN_SHOOT)
        .register_consideration(exposure, CONSIDERATION_EXPOSURE)
        .register_action_handler(shoot_handler, ACTION_SHOOT)
}
/// How far a shot may deviate from the intended line, in radians, for an agent that has stood
/// perfectly still.
///
/// Small on purpose: a sentry that has waited for its target should hit. Every miss above this
/// floor is earned by moving, turning, or both.
const SPREAD_RADIANS: f32 = 0.05;

/// How much wider the spread is at full move jitter, times the base above.
///
/// 0.05 * (1 + 2.4) = 0.17 rad, which at ten cells is a miss by roughly a cell and a half: a
/// moving agent hits sometimes, at close range, and an agent that moves and turns mostly does
/// not. Tuned apart so one can be changed without the other.
pub(crate) const SPREAD_PER_MOVE: f32 = 2.4;

/// And at full turn jitter. Turning is cheaper than walking: an agent that pivots to face a
/// target is settling, not dashing past it.
pub(crate) const SPREAD_PER_TURN: f32 = 1.6;

/// How close the deviated line has to pass to the target centre to count as a hit, in cells.
const HIT_RADIUS: f32 = 0.45;
/// Shots still visible, as (from cell, to cell, seconds remaining).
/// 
/// A shot resolves instantly, so there is nothing to draw unless the demo remembers it for a few
/// frames. Presentation only: the damage is applied before a tracer exists.
#[derive(Resource, Default)]
pub struct Tracers {
    shots: Vec<((i32, i32), (i32, i32), f32)>,
}

/// How long a tracer stays on screen.
const TRACER_SECONDS: f32 = 0.18;
/// 1.0 when a shot would land right now, 0.0 otherwise.
/// 
/// Deliberately binary: "nearly in range" is not a shot, and a Consideration that reports a
/// fraction would make the Shoot Action compete on margins it cannot honour.
fn can_shoot(
    inputs: ConsiderationInputs,
    agents: Query<(Entity, &Position, &Weapon, &Team, &Facing, &Health), With<Agent>>,
    arena: Res<Arena>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (_, here, weapon, team, facing, _) = agents.get(ai).ok()?;
    let (_, there, _target_weapon, target_team, _target_facing, _) = agents.get(*target).ok()?;

    if target_team.0 == team.0 {
        return Some(0.);
    }

    if !weapon.is_ready() {
        return Some(0.);
    }

    let range = Arena::distance(here.cell(), there.cell());

    if range > weapon.range {
        return Some(0.);
    }

    // Shooting follows seeing: a target outside the view cone is not in the fight, however close
    // it is. That is what makes a flank cost something on both sides.
    if !crate::vision::sees(&arena, here.cell(), facing.0, there.cell()) {
        return Some(0.);
    }

    // Not through a friend: a teammate in the lane is in the line of fire, and the spread only
    // gets wider the more the shooter is moving. Same margin the formation rule uses, so the two
    // agree on what a clear lane is - a follower in echelon can shoot, one behind his leader
    // cannot.
    let mates: Vec<(i32, i32)> = agents
        .iter()
        .filter(|(entity, _, _, other_team, _, health)| {
            *entity != ai && other_team.0 == team.0 && health.is_alive()
        })
        .map(|(_, position, _, _, _, _)| position.cell())
        .collect();

    if lane_blocked(here.cell(), there.cell(), &mates) {
        return Some(0.);
    }

    Some(1.)
}

/// Is a teammate standing in the lane between this agent and its target?
fn lane_blocked(here: (i32, i32), there: (i32, i32), mates: &[(i32, i32)]) -> bool {
    mates.iter().any(|mate| {
        crate::brain::distance_to_segment(*mate, here, there) <= crate::brain::LANE_MARGIN
    })
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_teammate_in_the_lane_blocks_the_shot() {
        let here = (5, 5);
        let there = (15, 5);

        // Squarely between the shooter and the target.
        assert!(lane_blocked(here, there, &[(9, 5)]));

        // One cell off the line: clear enough.
        assert!(!lane_blocked(here, there, &[(9, 7)]));

        // Behind the shooter, and beyond the target: neither is in the shot.
        assert!(!lane_blocked(here, there, &[(3, 5)]));
        assert!(!lane_blocked(here, there, &[(17, 5)]));

        // Nobody about.
        assert!(!lane_blocked(here, there, &[]));
    }
}

/// How badly this agent wants cover: a quarter at full health, one at death's door.
///
/// The floor is load-bearing. Considerations multiply, so an agent at full health scoring zero
/// here would never take cover *at all* - and "walk to a defensible spot" is not a retreat, it is
/// how a healthy agent should cross a room under fire. The health term decides how much cover
/// matters, not whether it exists.
fn exposure(inputs: ConsiderationInputs, agents: Query<&Health, With<Agent>>) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let health = agents.get(ai).ok()?;

    Some(0.25 + 0.75 * (1. - health.fraction()))
}

/// Turns "shoot that one" into an intent the game will resolve.
fn shoot_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        return;
    };

    // The agent may have died between the decision and the dispatch. The intent is dropped
    // rather than applied to an entity that no longer exists.
    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };
    agent.insert(ShootAt(*target));
}

/// Counts weapons down, once per frame, for every agent.
pub fn tick_weapons(mut agents: Query<&mut Weapon, With<Agent>>) {
    for mut weapon in agents.iter_mut() {
        weapon.tick();
    }
}

/// The shooter's posture, for the log: an agent standing still should outshoot one in motion,
/// and a line of shot records is how that gets tuned rather than asserted.
fn posture(jitter: &Jitter) -> &'static str {
    match (jitter.moving > 0.5, jitter.turning > 0.5) {
        (true, true) => "moving+turn",
        (true, false) => "moving",
        (false, true) => "turning",
        (false, false) => "still",
    }
}

/// Resolves every pending shot: range, line of sight and cooldown decide whether it lands.
/// 
/// The intent is consumed whether or not it lands, so a failed shot costs the agent its decision
/// rather than silently queuing up a second attempt in the same frame.
pub fn resolve_shots(
    mut commands: Commands,
    arena: Res<Arena>,
    mut tracers: ResMut<Tracers>,
    mut chaos: ResMut<crate::brain::SearchChaos>,
    mut shooters: Query<(Entity, &Position, &Team, &Facing, &Jitter, &mut Weapon, &ShootAt), With<Agent>>,
    mut targets: Query<(Entity, &Position, &mut Health, &Team), With<Agent>>,
    mut perceived: MessageWriter<crate::senses::Perceived>,
) {
    // Who is standing where, for friendly-fire checks. Snapshot first: the loop below borrows
    // `targets` mutably and cannot be asked for a second opinion mid-shot.
    let standing: Vec<(Entity, (i32, i32), u8, i32)> = targets
        .iter_mut()
        .map(|(entity, position, health, team)| (entity, position.cell(), team.0, health.current))
        .collect();

    for (shooter, here, team, facing, jitter, mut weapon, intent) in shooters.iter_mut() {
        if let Some(mut target) = commands.if_alive(shooter) { target.remove::<ShootAt>(); }

        if !weapon.is_ready() {
            continue;
        }

        let Ok((victim, there, mut health, _)) = targets.get_mut(intent.0) else {
            continue;
        };

        let range = Arena::distance(here.cell(), there.cell());

        if range > weapon.range || !crate::vision::sees(&arena, here.cell(), facing.0, there.cell()) {
            continue;
        }

        weapon.fire();

        // A shot is a direction, not a certainty: the aim deviates by up to SPREAD_RADIANS, so
        // a distant target is harder to hit than a close one exactly as it is in life.
        let origin = here.cell();
        let aim = there.cell();

        let to_target_x = (aim.0 - origin.0) as f32;
        let to_target_y = (aim.1 - origin.1) as f32;
        let distance = (to_target_x * to_target_x + to_target_y * to_target_y).sqrt().max(f32::EPSILON);

        // Still, moving, turning, or all three at once: the jitter blends earn the miss.
        let spread = SPREAD_RADIANS * jitter.spread();

        let deviation = chaos.signed() * spread;
        let (sin, cos) = deviation.sin_cos();

        let dir_x = (to_target_x * cos - to_target_y * sin) / distance;
        let dir_y = (to_target_x * sin + to_target_y * cos) / distance;

        // How far the deviated ray passes from the target centre, in cells.
        let miss = (to_target_x * dir_y - to_target_y * dir_x).abs();

        // Gunfire is loud. Every living enemy within earshot learns where the shot came from,
        // hit or miss - the shooter's own squad needs no telling, because comms already know a
        // teammate is firing. Sound goes through walls; that is the point of having it at all.
        for (listener, cell, listener_team, hp) in standing.iter() {
            if *hp <= 0 || *listener_team == team.0 {
                continue;
            }

            if Arena::distance(origin, *cell) <= crate::senses::HEARING_RANGE {
                perceived.write(crate::senses::Perceived {
                    observer: *listener,
                    target: shooter,
                    cell: origin,
                    sense: crate::senses::Sense::Hearing,
                });
            }
        }

        // Friendly fire: a deviated shot that crosses a teammate hits the teammate. This is what
        // makes the formation rule (`arena::CoversTeammate`) matter: a follower on his leader's
        // lane is not just ugly, it is a shot through his own side.
        let mut friend_in_the_way: Option<Entity> = None;
        let mut nearest_along = distance;

        for (other, cell, other_team, hp) in standing.iter() {
            if *other == shooter || *other_team != team.0 || *hp <= 0 {
                continue;
            }

            let ox = (cell.0 - origin.0) as f32;
            let oy = (cell.1 - origin.1) as f32;

            // Along the ray, in front of the muzzle, and short of the intended target.
            let along = ox * dir_x + oy * dir_y;

            if along <= 0. || along >= nearest_along {
                continue;
            }

            if (ox * dir_y - oy * dir_x).abs() <= HIT_RADIUS {
                friend_in_the_way = Some(*other);
                nearest_along = along;
            }
        }

        if let Some(friend) = friend_in_the_way {
            if let Ok((_, friend_position, mut friend_health, _)) = targets.get_mut(friend) {
                friend_health.current -= weapon.damage;

                tracers.shots.push((origin, friend_position.cell(), TRACER_SECONDS));

                info!(
                    "shot: team {} {:?} -> {:?} hit a teammate ({} hp left, {} cells, {})",
                    team.0,
                    origin,
                    friend_position.cell(),
                    friend_health.current.max(0),
                    range,
                    posture(jitter)
                );
            }

            continue;
        }

        let landed = aim;

        if miss > HIT_RADIUS {
            // A round that goes past close enough is felt even though it missed.
            if miss <= crate::senses::NEAR_MISS_RADIUS {
                perceived.write(crate::senses::Perceived {
                    observer: victim,
                    target: shooter,
                    cell: origin,
                    sense: crate::senses::Sense::NearMiss,
                });
            }

            let overshoot = (origin.0 as f32 + dir_x * distance).round() as i32;
            let overshoot_y = (origin.1 as f32 + dir_y * distance).round() as i32;

            tracers.shots.push((origin, (overshoot, overshoot_y), TRACER_SECONDS));

            info!(
                "shot: team {} {:?} -> {:?} missed by {:.2} cells ({} cells, {})",
                team.0, origin, aim, miss, range, posture(jitter)
            );
            continue;
        }

        health.current -= weapon.damage;

        // Pain is a sense, and it is the only one that points backwards: an agent shot in the back
        // learns where the shot came from through this message, not through its eyes.
        perceived.write(crate::senses::Perceived {
            observer: victim,
            target: shooter,
            cell: here.cell(),
            sense: crate::senses::Sense::Pain,
        });

        tracers.shots.push((origin, landed, TRACER_SECONDS));

        info!(
            "shot: team {} {:?} -> {:?} ({} hp left, {} cells, {})",
            team.0,
            here.cell(),
            there.cell(),
            health.current.max(0),
            range,
            posture(jitter)
        );
    }
}

/// Lets everyone's aim settle while they stand still.
///
/// Time-based rather than tick-based so the recovery rate does not change with the frame rate -
/// a demo tuned at 60 Hz should not become a different demo at 30.
pub fn settle_jitter(time: Res<Time>, mut agents: Query<&mut Jitter, With<Agent>>) {
    let delta = time.delta_secs();

    for mut jitter in agents.iter_mut() {
        jitter.settle(delta);
    }
}

/// Removes the fallen and says who died.
pub fn remove_dead(mut commands: Commands, fallen: Query<(Entity, &Health, &Team, &Position), With<Agent>>) {
    for (entity, health, team, position) in fallen.iter() {
        if health.is_alive() {
            continue;
        }

        info!("down: team {} at {:?}", team.0, position.cell());
        if let Some(mut target) = commands.if_alive(entity) { target.despawn(); }
    }
}

/// Ends the round when only one team is left standing.
/// 
/// The round does not stop the application: it asks for a reset, so the demo keeps running and the
/// next arena is generated from a fresh seed.
pub fn check_round_end(
    mut reset: MessageWriter<RoundReset>,
    mut guard: ResMut<crate::RoundGuard>,
    agents: Query<(&Team, &Health), With<Agent>>,
    seed: Res<crate::Seed>,
) {
    if guard.ended {
        return;
    }

    let mut alive = [0usize; 2];

    for (team, health) in agents.iter() {
        if health.is_alive() {
            alive[team.0 as usize % 2] += 1;
        }
    }

    if alive[0] > 0 && alive[1] > 0 {
        return;
    }

    let winner = if alive[0] > 0 {
        Some(0)
    } else if alive[1] > 0 {
        Some(1)
    } else {
        None
    };

    guard.ended = true;

    info!("round over: winner {winner:?}; restarting with a new seed");

    reset.write(RoundReset {
        winner,
        seed: seed.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407),
    });
}

/// Draws the shots that landed in the last few frames.
///
/// Gizmos are the cheap path: a line per tracer, no assets and no sprite pipeline, gone on its
/// own. Drawn cell to cell, so a shot through a doorway reads as one.
pub fn draw_tracers(
    mut tracers: ResMut<Tracers>,
    mut gizmos: Gizmos,
    arena: Res<Arena>,
    clock: Res<Time>,
) {
    let delta = clock.delta_secs();

    for (from, to, remaining) in tracers.shots.iter_mut() {
        let fade = (*remaining / TRACER_SECONDS).clamp(0., 1.);

        let start = crate::render::cell_to_world(&arena, *from).truncate();
        let end = crate::render::cell_to_world(&arena, *to).truncate();

        gizmos.line_2d(start, end, Color::srgb(1.0, 0.85 * fade, 0.3 * fade));

        *remaining -= delta;
    }

    tracers.shots.retain(|(_, _, remaining)| *remaining > 0.);
}
