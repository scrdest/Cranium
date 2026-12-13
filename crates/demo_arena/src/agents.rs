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

use crate::grid::{Arena, Rng};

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
        Self { range: 5, damage: 20, cooldown: 8, ready_in: 0 }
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

            commands.spawn((
                Agent,
                Team(entry.team),
                Position::at(cell),
                Health::new(100),
                Weapon::default(),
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
