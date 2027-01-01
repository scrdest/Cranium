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
/// This is the running-and-gunning penalty, and it is the answer to the charge. The brawl
/// telemetry says two thirds of knife-range deaths are the *killer's* approach - the side that
/// runs in wins the close fight - so the cost of running in has to fall on the runner's aim.
///
/// 0.05 * (1 + 5) = 0.30 rad: at ten cells a running shot passes three cells off centre, against
/// a hit radius of 0.45, so it lands about one time in six. Stopping for the quarter of a second
/// the jitter takes to fade hands the shot back. Tuned apart from the turn term so one can be
/// changed without the other.
pub(crate) const SPREAD_PER_MOVE: f32 = 5.0;

/// And at full turn jitter. Cheaper than walking: an agent that pivots to face a target is
/// settling, not dashing past it - but a shot taken mid-pivot is still a worse shot than a
/// settled one.
pub(crate) const SPREAD_PER_TURN: f32 = 3.0;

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

/// Stops to shoot.
///
/// `Shoot` is an in-place Action: picking it does not cancel the walk the agent was on, which is
/// right in itself - a man should be able to fire on his way somewhere. What it must not mean is
/// firing *while walking* at an enemy he can already see from where he stands. A moving
/// shooter's spread is six times the standing one (`SPREAD_PER_MOVE`), so a walk that was
/// planned before the contact, or planned to close on it, gets the agent there having landed
/// about one shot in six and having spent the whole time in the open. Standing still is the
/// better trade on both counts: the aim settles, and nothing about the ground he is on gets
/// worse for not walking across it.
///
/// So an agent whose current pick is `Shoot`, and whose target is alive, in weapon range and in
/// its view cone from where it stands, drops the walk - the route and the movement intent that
/// would have it replanned on the next tick. It picks its move again at the next decision if
/// the fight is over by then; the intent is not cancelled for good, it is simply not what the
/// agent is doing right now.
///
/// A target out of range or out of sight does not stop the walk: closing the distance is
/// exactly what the walk is for.
pub fn stop_to_shoot(
    mut commands: Commands,
    arena: Res<Arena>,
    last: Res<crate::brain::LastPicks>,
    shooters: Query<(Entity, &Position, &Facing, &Weapon, &ShootAt, &crate::agents::Slot), (With<Agent>, With<crate::movement::Route>)>,
    targets: Query<(&Position, &Health), With<Agent>>,
) {
    for (entity, position, facing, weapon, intent, slot) in shooters.iter() {
        // The pick, not the component: `ShootAt` is left behind when Shoot is no longer the
        // Action being run (nothing clears it), so it says what the agent last aimed at, not
        // what it is doing now.
        if last.0.get(&slot.0).map(|name| name.as_str()) != Some("Shoot") {
            continue;
        }

        let Ok((target, health)) = targets.get(intent.0) else {
            continue;
        };

        if !health.is_alive() {
            continue;
        }

        let here = position.cell();
        let there = target.cell();

        if Arena::distance(here, there) > weapon.range {
            continue;
        }

        if !crate::vision::sees(&arena, here, facing.0, there) {
            continue;
        }

        debug!("stop-to-shoot: {entity:?} at {here:?} stands to fire at {there:?}");

        if let Ok(mut agent) = commands.get_entity(entity) {
            agent.remove::<crate::movement::Route>();
            agent.remove::<crate::brain::AdvanceTo>();
            agent.remove::<crate::brain::MoveToward>();
            agent.remove::<crate::brain::PatrolTo>();
            agent.remove::<crate::cover::SeekCover>();
            agent.remove::<crate::waypoints::CruiseTo>();
            agent.remove::<crate::brain::WanderTo>();
            agent.remove::<crate::brain::Regrouping>();
        }
    }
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
    mut shooters: Query<(Entity, &Position, &Team, &Facing, &Jitter, &mut Weapon, &ShootAt, &crate::agents::Slot), With<Agent>>,
    mut targets: Query<(Entity, &Position, &mut Health, &Team, &Facing, &crate::agents::Slot), With<Agent>>,
    mut metrics: ResMut<crate::metrics::RoundMetrics>,
    mut perceived: MessageWriter<crate::senses::Perceived>,
    clock: Res<cranium_core::clock::CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
) {
    // Ticks since the round began, not since the application began: the first round waits for
    // its ActionSet to load, which lands on whichever tick the frame loop reached. The offset
    // would otherwise make two identical runs look different in the log.
    let tick = clock.tick().saturating_sub(epoch.0);
    // Who is standing where, for friendly-fire checks. Snapshot first: the loop below borrows
    // `targets` mutably and cannot be asked for a second opinion mid-shot.
    let standing: Vec<(Entity, (i32, i32), u8, i32)> = targets
        .iter_mut()
        .map(|(entity, position, health, team, _, _)| (entity, position.cell(), team.0, health.current))
        .collect();

    // Shots are resolved in entity order, not in query order. Query iteration follows archetype
    // order, which is an implementation detail of how entities were allocated - and a shot that
    // kills its target before that target gets to fire makes the outcome depend on who was asked
    // first. Sorting by entity index makes it a property of the round instead.
    let mut order: Vec<(u8, Entity)> = shooters
        .iter()
        .map(|(shooter, _, _, _, _, _, _, slot)| (slot.0, shooter))
        .collect();

    // By slot, never by entity index: the index is recycled from round to round, so it is not an
    // identity, and a rule that orders by it produces a different fight each time.
    order.sort();

    for (_, shooter) in order {
        let Ok((shooter, here, team, facing, jitter, mut weapon, intent, slot)) =
            shooters.get_mut(shooter)
        else {
            continue;
        };

        if let Some(mut target) = commands.if_alive(shooter) { target.remove::<ShootAt>(); }

        if !weapon.is_ready() {
            continue;
        }

        let Ok((victim, there, mut health, victim_team, victim_facing, victim_slot)) =
            targets.get_mut(intent.0)
        else {
            continue;
        };

        let range = Arena::distance(here.cell(), there.cell());

        if range > weapon.range || !crate::vision::sees(&arena, here.cell(), facing.0, there.cell()) {
            continue;
        }

        weapon.fire();

        // Telemetry, taken before the shot is resolved: whether the victim could see this coming
        // is a property of where everyone stood, not of whether the round landed. "Blind" is the
        // cone question and "rear" is the arc question - an agent strafed from the side is
        // ambushed neither way, and counting them apart is what keeps the two bugs separate.
        let to_shooter = crate::grid::Dir::toward(there.cell(), here.cell());
        let blind = !crate::vision::sees(&arena, there.cell(), victim_facing.0, here.cell());

        // A look fault is only asked about at a kill, because it costs four raycasts: could the
        // victim have seen the shooter from *any* heading? If yes, the blind shot was the victim
        // facing the wrong way rather than the shooter being impossibly placed.
        let look_fault = blind
            && crate::grid::Dir::ALL
                .iter()
                .any(|other| crate::vision::sees(&arena, there.cell(), *other, here.cell()));

        // How close the fight is: the nearest enemy to the victim, by Manhattan tiles. Read from a
        // snapshot of who is standing where, which is already in hand for the friendly-fire test.
        // The killer is in here like any other enemy, so a point-blank shot counts as point-blank.
        let victim_cell = there.cell();

        let nearest_enemy = standing
            .iter()
            .filter(|(other, _, other_team, hp)| *other != victim && *hp > 0 && *other_team != victim_team.0)
            .map(|(_, cell, _, _)| (cell.0 - victim_cell.0).abs() + (cell.1 - victim_cell.1).abs())
            .min()
            .unwrap_or(i32::MAX);

        // Who walked onto whom: over the last second, did the victim close on the killer more
        // than the killer closed on the victim? Without this the brawl count cannot tell a charge
        // from an ambush, and the two call for opposite fixes.
        let closed_by_victim =
            metrics.approach(victim_slot.0, slot.0, victim_cell, here.cell(), tick) > 0;

        let shot_aim = crate::metrics::Aim {
            arc: crate::metrics::arc_of(victim_facing.0, to_shooter),
            blind,
            look_fault,
            nearest_enemy,
            closed_by_victim,
        };

        metrics.shot(tick, slot.0, range, &shot_aim);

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
                    friendly: false,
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
            if let Ok((_, friend_position, mut friend_health, _, _, _)) = targets.get_mut(friend) {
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
                    friendly: false,
                });
            }

            let overshoot = (origin.0 as f32 + dir_x * distance).round() as i32;
            let overshoot_y = (origin.1 as f32 + dir_y * distance).round() as i32;

            tracers.shots.push((origin, (overshoot, overshoot_y), TRACER_SECONDS));

            info!(
                "shot: team {} {:?} -> {:?} missed by {:.2} cells ({} cells, {}) t{}",
                team.0, origin, aim, miss, range, posture(jitter), tick
            );
            continue;
        }

        health.current -= weapon.damage;

        // Counted here rather than in `remove_dead`: the last shooter to touch a target is the one
        // that ended it, and how that shot was taken is known only at this moment.
        metrics.hit(weapon.damage as f32, !health.is_alive(), &shot_aim);

        // Pain is a sense, and it is the only one that points backwards: an agent shot in the back
        // learns where the shot came from through this message, not through its eyes.
        perceived.write(crate::senses::Perceived {
            observer: victim,
            target: shooter,
            cell: here.cell(),
            sense: crate::senses::Sense::Pain,
            friendly: false,
        });

        tracers.shots.push((origin, landed, TRACER_SECONDS));

        info!(
            "shot: team {} {:?} -> {:?} ({} hp left, {} cells, {}) t{}",
            team.0,
            here.cell(),
            there.cell(),
            health.current.max(0),
            range,
            posture(jitter),
            tick
        );
    }
}

/// Lets everyone's aim settle while they stand still.
///
/// One tick's worth of recovery, taken from the tick rate rather than from the frame delta. The
/// system now runs inside the fixed timestep, so a frame delta would be the frame's - and a long
/// frame would quietly settle four ticks' worth of aim in one go, which is neither what the frame
/// rate should decide nor reproducible.
pub fn settle_jitter(mut agents: Query<&mut Jitter, With<Agent>>) {
    let per_tick = 1. / crate::hive::TICKS_PER_SECOND as f32;

    for mut jitter in agents.iter_mut() {
        jitter.settle(per_tick);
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
    mut metrics: ResMut<crate::metrics::RoundMetrics>,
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

    info!("round over: winner {winner:?}; restarting with the next seed in the chain");

    // One line per round, everything the round is measured on. Printed before the reset so the
    // numbers still belong to the round that produced them. With telemetry compiled out this is
    // an empty string, which is why the emptiness is what is tested rather than the feature.
    let line = crate::metrics::report_round(&metrics, &format!("{winner:?}"));

    if !line.is_empty() {
        info!("{line}");
    }

    let next_round = metrics.round_number() + 1;

    metrics.start(next_round);

    reset.write(RoundReset {
        winner,
        seed: crate::next_round_seed(seed.0),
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
