/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Senses: the ways an agent can find out about the world, and the one place that records it.
//!
//! A sense is a system that writes [`Perceived`] messages and does nothing else. No sense touches
//! memory, because with more than one of them there is no single sense that could: the recorder
//! reads the messages and folds them together. Adding a sense therefore costs a system and a line
//! in the schedule, and changes nothing about how beliefs are stored.
//!
//! The alternative - each sense writing memory itself - works right up until two senses disagree
//! about the same enemy on the same tick, at which point the last writer wins by accident.

use bevy::prelude::*;

use cranium_core::clock::CraniumClock;
use cranium_core::memories::MemoryComponent;

use crate::agents::{Agent, Facing, Position, Team};
use crate::grid::{Arena, Dir};
use crate::hive::TeamHive;
use crate::vision;

/// Which sense reported a perception.
///
/// Carried through to the memory so a belief can say how it was formed: a contact filed by sight
/// and a contact filed by touch are the same enemy, but not the same quality of information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Reflect)]
pub enum Sense {
    /// Seen it: inside the view cone, in range, with a clear line.
    Sight,
    /// Felt it: something standing on a neighbouring cell.
    Proprioception,
    /// Got hit: a shot came from over there.
    ///
    /// The only sense that works through a wall and from behind, and the reason an agent that has
    /// been shot in the back does not stand there wondering.
    Pain,
    /// Shot at and missed: the round went close enough to feel.
    ///
    /// A miss is not silence. Without this an agent being shot at from outside its view cone is
    /// oblivious right up until the one that lands - which is exactly the one it cannot react to
    /// any more.
    NearMiss,
    /// Heard gunfire close enough to place it.
    ///
    /// Enemy fire only: the squad has comms, so it already knows a teammate is shooting. This is
    /// about a stranger in the next room, and it works through walls like sound does.
    Hearing,
}

/// How close a missed shot has to pass for the target to notice it, in cells.
///
/// A hit lands within `combat::HIT_RADIUS` (0.45), so this is the next ring out: the round went
/// past close enough to be alarming without being a wound.
pub const NEAR_MISS_RADIUS: f32 = 1.0;

/// How far gunfire carries, in cells.
///
/// Equal to the view range on purpose: what can be heard can be turned towards, and anything
/// further is someone else's fight.
pub const HEARING_RANGE: i32 = crate::vision::RANGE;

/// One thing an agent perceived this frame, from whichever sense perceived it.
///
/// `friendly` says which memory the recorder should file it in: an enemy is shared knowledge
/// filed under `enemy:`, a squad-mate is a private sighting filed under `friendly:`.
#[derive(Message, Debug, Clone, Copy)]
pub struct Perceived {
    pub observer: Entity,
    pub target: Entity,
    pub cell: (i32, i32),
    pub sense: Sense,
    pub friendly: bool,
}

/// How far proprioception reaches, in cells. One: the ring around the body.
pub const PROPRIOCEPTION_RADIUS: i32 = 1;

/// Vision: every enemy and every squad-mate the view cone contains.
///
/// Friendlies are reported too, flagged rather than dropped: an agent that has actually looked
/// at its squad has a view of where its squad is, and an agent that has not has not. That is
/// what makes the visual odds estimate a belief rather than a read-out.
pub fn vision_sense(
    arena: Res<Arena>,
    agents: Query<(Entity, &Position, &Team, &Facing), With<Agent>>,
    mut perceived: MessageWriter<Perceived>,
) {
    for (observer, here, team, facing) in agents.iter() {
        for (target, there, target_team, _) in agents.iter() {
            if target == observer {
                continue;
            }

            if !vision::sees(&arena, here.cell(), facing.0, there.cell()) {
                continue;
            }

            perceived.write(Perceived {
                observer,
                target,
                cell: there.cell(),
                sense: Sense::Sight,
                friendly: team.0 == target_team.0,
            });
        }
    }
}

/// Proprioception: every enemy standing next to the agent, with a blind spot directly behind.
///
/// The blind spot is not a detail. A body that feels the square behind it can never be flanked,
/// so two agents back to back, each unaware of the other, has to stay a reachable state - it is
/// precisely the situation that makes a direction worth having.
///
/// No line-of-sight check: two adjacent agents are both standing on free cells, so there is no
/// wall between them to see through in the first place.
pub fn proprioception_sense(
    agents: Query<(Entity, &Position, &Team, &Facing), With<Agent>>,
    mut perceived: MessageWriter<Perceived>,
) {
    for (observer, here, team, facing) in agents.iter() {
        let blind = behind(here.cell(), facing.0);

        for (target, there, target_team, _) in agents.iter() {
            if team.0 == target_team.0 {
                continue;
            }

            if Arena::distance(here.cell(), there.cell()) > PROPRIOCEPTION_RADIUS {
                continue;
            }

            if there.cell() == blind {
                continue;
            }

            perceived.write(Perceived {
                observer,
                target,
                cell: there.cell(),
                sense: Sense::Proprioception,
                friendly: false,
            });
        }
    }
}

/// Folds every perception of this frame into the perceiver's own memory.
///
/// Nothing is shared here. Telling the squad is an Action, because a report costs a decision and
/// should not happen as a reflex.
pub fn remember_perceptions(
    mut perceived: MessageReader<Perceived>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
    hive: Res<TeamHive>,
) {
    let tick = clock.tick();

    for perception in perceived.read() {
        let Ok(memory) = memories.get(perception.observer) else {
            continue;
        };

        match perception.friendly {
            true => hive.remember_friend(
                &memory.0,
                perception.target,
                perception.cell,
                tick,
                perception.sense,
            ),
            false => hive.remember_sighting(
                &memory.0,
                perception.target,
                perception.cell,
                tick,
                perception.sense,
            ),
        }

        // Nothing is flagged here any more. Finding an enemy used to insert a `Startled` marker;
        // the reaction is now derived from this same Memory by `brain::track_known_enemies`, and
        // `brain::request_decisions` reacts to the count changing. One mechanism instead of two,
        // and it also covers a contact a squad-mate reported rather than one seen first-hand.
    }
}

/// The one cell this agent cannot feel: directly behind it.
fn behind(cell: (i32, i32), facing: Dir) -> (i32, i32) {
    let (dx, dy) = facing.step();

    (cell.0 - dx, cell.1 - dy)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn the_blind_spot_is_the_cell_behind() {
        assert_eq!(behind((5, 5), Dir::East), (4, 5));
        assert_eq!(behind((5, 5), Dir::North), (5, 6));
        assert_eq!(behind((5, 5), Dir::South), (5, 4));
        assert_eq!(behind((5, 5), Dir::West), (6, 5));
    }
}
