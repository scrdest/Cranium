/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! What an agent is: where it stands, whose side it is on, how alive it is, and what it shoots
//! with.
//! 
//! The components here are the *body* of an agent. The AI lives next to them as Cranium's own
//! components on the same entity, so an agent is one entity with a position and a controller rather
//! than a brain puppeting a separate pawn. Cranium supports a split, and a game with many agent
//! types would want it; here it would only add a lookup.

use bevy::prelude::*;
use cranium_core::ai::AIController;

use crate::grid::{Arena, Dir, Rng};

/// A cell in the arena. Agents never share one.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

impl Position {
    pub fn cell(&self) -> (i32, i32) {
        (self.x, self.y)
    }

    pub fn at(cell: (i32, i32)) -> Self {
        Self { x: cell.0, y: cell.1 }
    }
}

/// Which side an agent fights for. Last team standing wins.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Team(pub u8);

/// Which way an agent is looking.
///
/// Four directions, and the body turns only when a step turns it. An agent that could face any
/// way at all could see any way at all, and the view cone would stop meaning anything - so the
/// facing is a grid direction, and every step is what makes an agent look somewhere new.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facing(pub Dir);

/// How much fight is left in an agent.
#[derive(Component, Debug, Clone, Copy)]
pub struct Health {
    pub current: i32,
    pub max: i32,
}

impl Health {
    pub fn new(max: i32) -> Self {
        Self { current: max, max }
    }

    pub fn is_alive(&self) -> bool {
        self.current > 0
    }

    /// Health as a fraction of maximum, which is the shape a Consideration wants.
    pub fn fraction(&self) -> f32 {
        match self.max > 0 {
            true => (self.current as f32 / self.max as f32).clamp(0., 1.),
            false => 0.,
        }
    }
}

/// A ranged weapon.
/// 
/// Range is in cells and measured as Chebyshev distance, matching movement: an agent can shoot
/// anything it could reach in the same number of steps.
#[derive(Component, Debug, Clone, Copy)]
pub struct Weapon {
    pub range: i32,
    pub damage: i32,
    /// Ticks between shots, so a fight has a rhythm rather than resolving in one frame.
    pub cooldown: u32,
    pub ready_in: u32,
}

impl Default for Weapon {
    fn default() -> Self {
        // Range is the view cone, not a smaller number: an agent that can see someone can shoot
        // at them. Whether the shot lands is the jitter model's problem, which is a better place
        // to be inaccurate than a shorter weapon - the alternative teaches agents to stop
        // shooting at targets they can plainly see.
        Self {
            range: crate::vision::RANGE,
            damage: 20,
            cooldown: 8,
            ready_in: 0,
        }
    }
}

/// How much this agent's aim is spoiled by having just moved or just turned.
///
/// Two numbers rather than one so the two mistakes can be tuned apart: an agent that steps into
/// a firing position is punished for the step, an agent that swivels is punished for the turn,
/// and one that does both carries both. A sentry that has stood still since it arrived carries
/// neither, which is exactly the asymmetry that punishes rushing.
///
/// Each is set to 1.0 by the act that causes it and decays while the agent does not repeat it.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct Jitter {
    pub moving: f32,
    pub turning: f32,
}

/// How fast a jitter wears off, per second.
///
/// At four, a step is forgiven in a quarter of a second - long enough to matter, because a step
/// takes most of a quarter of a second anyway, and short enough that stopping to aim is a real
/// tactic rather than a full commitment.
pub const JITTER_RECOVERY: f32 = 4.0;

impl Jitter {
    /// A step was taken.
    pub fn moved(&mut self) {
        self.moving = 1.;
    }

    /// The body was turned without travelling.
    pub fn turned(&mut self) {
        self.turning = 1.;
    }

    /// How much wider than its resting spread this agent's shot is.
    pub fn spread(&self) -> f32 {
        1. + crate::combat::SPREAD_PER_MOVE * self.moving + crate::combat::SPREAD_PER_TURN * self.turning
    }

    /// Lets the jitters fade.
    pub fn settle(&mut self, delta_seconds: f32) {
        let fade = delta_seconds * JITTER_RECOVERY;

        self.moving = (self.moving - fade).max(0.);
        self.turning = (self.turning - fade).max(0.);
    }
}

impl Weapon {
    pub fn is_ready(&self) -> bool {
        self.ready_in == 0
    }

    pub fn tick(&mut self) {
        self.ready_in = self.ready_in.saturating_sub(1);
    }

    pub fn fire(&mut self) {
        self.ready_in = self.cooldown;
    }
}

/// Marks an entity as a combatant, so queries can say so without caring about the rest.
#[derive(Component, Debug, Clone, Copy)]
pub struct Agent;

/// The trait an agent's temperament is read from.
pub const COURAGE: &str = "courage";

/// A bag of named numbers that make one agent behave differently from another.
///
/// The old DM version of this library had `Personality` in core and the demo leaned on it: a
/// template rolled per agent, read by Considerations so that "how much do I want cover" could
/// answer differently for the same situation. Cranium does not ship one, and it is about forty
/// lines to write downstream, so the demo writes it - a Consideration just queries for it.
///
/// Keys are `&'static str` because a personality is a fixed vocabulary, not user data.
#[derive(Component, Debug, Clone)]
pub struct Personality {
    traits: std::collections::HashMap<&'static str, f32>,
}

impl Personality {
    /// Rolls a temperament from the same generator that places the agents.
    ///
    /// Every agent gets a courage between 0.3 and 1.0, which is enough spread for a squad to
    /// split into a bold one that walks at the enemy and a cautious one that hugs the walls.
    pub fn roll(rng: &mut Rng) -> Self {
        let courage = 0.3 + 0.7 * (rng.below(1000) as f32 / 1000.);

        let mut traits = std::collections::HashMap::new();
        traits.insert(COURAGE, courage);

        Self { traits }
    }

    /// A trait by name, 1.0 for a trait the agent does not have.
    ///
    /// Defaulting to 1.0 rather than 0.0 keeps a missing trait neutral: a Consideration that
    /// multiplies by personality should not zero every agent that predates the trait.
    pub fn get(&self, name: &'static str) -> f32 {
        *self.traits.get(name).unwrap_or(&1.)
    }
}

/// The roster a run starts from: which team, and how many agents it gets.
pub struct TeamSetup {
    pub team: u8,
    pub agents: usize,
}

/// Spawns the roster and returns the cells it used.
/// 
/// Placement is rejection sampling with a separation rule: two agents on neighbouring cells would
/// be in contact before the first decision is even made, which makes for a dull demo.
pub fn spawn_teams(
    commands: &mut Commands,
    setup: &[TeamSetup],
    arena: &Arena,
    rng: &mut Rng,
) -> Vec<(i32, i32)> {
    let mut taken: Vec<(i32, i32)> = Vec::new();

    for entry in setup {
        for _ in 0..entry.agents {
            let cell = match find_free_cell(arena, rng, &taken) {
                Some(cell) => cell,
                // A full arena is not an error worth failing on: stop adding agents.
                None => return taken,
            };

            taken.push(cell);

            // Spawned looking at the middle of the arena: whichever way two teams start, they
            // start looking at each other rather than at the back wall.
            let facing = Facing(Dir::toward(cell, (arena.width() / 2, arena.height() / 2)));

            commands.spawn((
                Agent,
                Team(entry.team),
                Position::at(cell),
                facing,
                Health::new(100),
                Weapon::default(),
                Jitter::default(),
                Personality::roll(rng),
                Name::new(format!("Team {} agent", entry.team)),
                // The controller is what makes this an AI: Cranium looks for it when a decision
                // is requested, and everything else on the entity is the body it acts through.
                AIController::default(),
            ));
        }
    }

    taken
}

/// Looks for a free cell that is not already occupied and not adjacent to an occupied one.
/// 
/// Gives up after a bounded number of tries rather than looping forever on a crowded arena; the
/// caller treats that as "the roster is as done as it is going to get".
fn find_free_cell(arena: &Arena, rng: &mut Rng, taken: &[(i32, i32)]) -> Option<(i32, i32)> {
    const ATTEMPTS: usize = 256;
    const SEPARATION: i32 = 4;

    let mut fallback = None;

    for _ in 0..ATTEMPTS {
        let x = 1 + rng.below((arena.width() - 2).max(1) as u64) as i32;
        let y = 1 + rng.below((arena.height() - 2).max(1) as u64) as i32;

        if !arena.is_free(x, y) {
            continue;
        }

        let crowded = taken.iter().any(|cell| Arena::distance(*cell, (x, y)) < SEPARATION);

        if !crowded {
            return Some((x, y));
        }

        if fallback.is_none() {
            fallback = Some((x, y));
        }
    }

    fallback
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_shot_from_a_walker_is_wider_than_from_a_sentry() {
        let sentry = Jitter::default();

        let mut walker = Jitter::default();
        walker.moved();

        let mut wheel = Jitter::default();
        wheel.moved();
        wheel.turned();

        assert_eq!(sentry.spread(), 1.);
        assert!(walker.spread() > sentry.spread());
        assert!(wheel.spread() > walker.spread());
    }

    #[test]
    fn jitter_wears_off_and_stays_at_zero() {
        let mut jitter = Jitter {
            moving: 1.,
            turning: 1.,
        };

        jitter.settle(0.1);

        assert!(jitter.moving > 0. && jitter.moving < 1.);
        assert!(jitter.turning > 0. && jitter.turning < 1.);

        jitter.settle(1.);

        assert_eq!((jitter.moving, jitter.turning), (0., 0.));

        // And it does not go negative when nothing happens for a while.
        jitter.settle(1.);

        assert_eq!((jitter.moving, jitter.turning), (0., 0.));
    }
}
