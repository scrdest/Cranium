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
use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs, ActionTemplate};
use cranium_core::considerations::{AcceptsConsiderationRegistrations, ConsiderationData, ConsiderationInputs};
use cranium_core::types::CraniumList;

use crate::agents::{Agent, Health, Position, Team, Weapon};
use crate::brain::{FETCHER_NEAREST_ENEMY, TARGET_KEY, TargetMarker};
use crate::grid::Arena;
use crate::RoundReset;

pub(crate) const CONSIDERATION_CAN_SHOOT: &str = "arena::CanShoot";
pub(crate) const CONSIDERATION_EXPOSURE: &str = "arena::Exposure";
pub(crate) const ACTION_SHOOT: &str = "arena::Shoot";
pub(crate) const ACTION_COVER: &str = "arena::TakeCover";

/// "Fire at the target in this Context."
#[derive(Component, Debug, Clone, Copy)]
pub struct ShootAt(pub Entity);

/// "Get behind something that the target cannot see through."
#[derive(Component, Debug, Clone, Copy)]
pub struct SeekCover(pub Entity);

/// Registers the combat half of the ActionSet's support code.
pub fn register(app: &mut App) -> &mut App {
    app.register_consideration(can_shoot, CONSIDERATION_CAN_SHOOT)
        .register_consideration(exposure, CONSIDERATION_EXPOSURE)
        .register_action_handler(shoot_handler, ACTION_SHOOT)
        .register_action_handler(cover_handler, ACTION_COVER)
}
/// How far a shot may deviate from the intended line, in radians.
const SPREAD_RADIANS: f32 = 0.14;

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
    agents: Query<(&Position, &Weapon, &Team), With<Agent>>,
    arena: Res<Arena>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let (here, weapon, team) = agents.get(ai).ok()?;
    let (there, _target_weapon, target_team) = agents.get(*target).ok()?;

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

    if !arena.has_line_of_sight(here.cell(), there.cell()) {
        return Some(0.);
    }

    Some(1.)
}

/// How badly this agent wants cover: zero at full health, one at death's door.
fn exposure(inputs: ConsiderationInputs, agents: Query<&Health, With<Agent>>) -> Option<f32> {
    let (ai, _pawn, _ctx, _action, _params) = inputs.0;

    let health = agents.get(ai).ok()?;

    Some(1. - health.fraction())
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

/// Turns "hide from that one" into an intent the router understands.
fn cover_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        return;
    };

    // The agent may have died between the decision and the dispatch. The intent is dropped
    // rather than applied to an entity that no longer exists.
    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };
    agent.insert(SeekCover(*target));
}

/// Counts weapons down, once per frame, for every agent.
pub fn tick_weapons(mut agents: Query<&mut Weapon, With<Agent>>) {
    for mut weapon in agents.iter_mut() {
        weapon.tick();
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
    mut shooters: Query<(Entity, &Position, &Team, &mut Weapon, &ShootAt), With<Agent>>,
    mut targets: Query<(&Position, &mut Health), With<Agent>>,
) {
    for (shooter, here, team, mut weapon, intent) in shooters.iter_mut() {
        commands.entity(shooter).remove::<ShootAt>();

        if !weapon.is_ready() {
            continue;
        }

        let Ok((there, mut health)) = targets.get_mut(intent.0) else {
            continue;
        };

        let range = Arena::distance(here.cell(), there.cell());

        if range > weapon.range || !arena.has_line_of_sight(here.cell(), there.cell()) {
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

        let deviation = chaos.signed() * SPREAD_RADIANS;
        let (sin, cos) = deviation.sin_cos();

        let dir_x = (to_target_x * cos - to_target_y * sin) / distance;
        let dir_y = (to_target_x * sin + to_target_y * cos) / distance;

        // How far the deviated ray passes from the target centre, in cells.
        let miss = (to_target_x * dir_y - to_target_y * dir_x).abs();

        let landed = aim;

        if miss > HIT_RADIUS {
            let overshoot = (origin.0 as f32 + dir_x * distance).round() as i32;
            let overshoot_y = (origin.1 as f32 + dir_y * distance).round() as i32;

            tracers.shots.push((origin, (overshoot, overshoot_y), TRACER_SECONDS));

            info!(
                "shot: team {} {:?} -> {:?} missed by {:.2} cells ({} cells)",
                team.0, origin, aim, miss, range
            );
            continue;
        }

        health.current -= weapon.damage;

        tracers.shots.push((origin, landed, TRACER_SECONDS));

        info!(
            "shot: team {} {:?} -> {:?} ({} hp left, {} cells)",
            team.0,
            here.cell(),
            there.cell(),
            health.current.max(0),
            range
        );
    }
}

/// Removes the fallen and says who died.
pub fn remove_dead(mut commands: Commands, fallen: Query<(Entity, &Health, &Team, &Position), With<Agent>>) {
    for (entity, health, team, position) in fallen.iter() {
        if health.is_alive() {
            continue;
        }

        info!("down: team {} at {:?}", team.0, position.cell());
        commands.entity(entity).despawn();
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
