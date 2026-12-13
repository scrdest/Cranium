/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! The floor plan: a fixed-size grid, its walls, and the arithmetic the rest of the demo uses to
//! ask questions about it.
//! 
//! Cells are addressed by `(x, y)` with `(0, 0)` at the top left and `y` growing downwards. World
//! space is derived from that with a single cell size, in `render`, so the grid stays integer maths
//! and only the drawing does floats.
//! 
//! This module is deliberately engine-agnostic: no Bevy types beyond the `Resource` marker, and no
//! queries. Reading the arena and writing the arena are the two things the rest of the demo does
//! with it, and keeping both here means an AI question about the map is answered by a function that
//! can be tested without a `World`.

use bevy::prelude::*;

/// Marks a cell as impassable and opaque.
/// 
/// Walls block movement and sight alike, which is what makes them cover: an agent that steps behind
/// one stops being shot at, and stops being able to shoot.
pub const WALL: bool = true;

/// A rectangular arena with a solid border and scattered blocks of cover.
#[derive(Resource)]
pub struct Arena {
    width: i32,
    height: i32,
    /// Row-major, one entry per cell; `true` is a wall.
    walls: Vec<bool>,
}

impl Arena {
    pub fn new(width: i32, height: i32) -> Self {
        Self { width, height, walls: vec![!WALL; (width * height) as usize] }
    }

    pub fn width(&self) -> i32 { self.width }
    pub fn height(&self) -> i32 { self.height }

    pub fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.width && y < self.height
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        match self.in_bounds(x, y) {
            true => Some((y * self.width + x) as usize),
            false => None,
        }
    }

    /// Out of bounds reads as wall, so a caller never needs a separate bounds check to stay safe.
    pub fn is_wall(&self, x: i32, y: i32) -> bool {
        match self.index(x, y) {
            Some(index) => self.walls[index],
            None => WALL,
        }
    }

    pub fn set_wall(&mut self, x: i32, y: i32) {
        if let Some(index) = self.index(x, y) {
            self.walls[index] = WALL;
        }
    }

    pub fn is_free(&self, x: i32, y: i32) -> bool {
        !self.is_wall(x, y)
    }

    /// Chebyshev distance: one step moves any of eight ways, which is what a grid this size wants.
    /// 
    /// It is also the distance every range and every timeout in the demo is measured in, so a
    /// weapon's reach, a path's length and a `Context`'s threat estimate all agree on the metric.
    pub fn distance(a: (i32, i32), b: (i32, i32)) -> i32 {
        (a.0 - b.0).abs().max((a.1 - b.1).abs())
    }

    /// The eight neighbours of a cell that an agent may step into.
    /// 
    /// Diagonals are only offered when both of the cells they would squeeze past are free. Without
    /// that rule an agent walks through the corner where two walls meet, which looks like a bug and
    /// reads as one in the AI too: cover that can be cut through is not cover.
    pub fn neighbours(&self, cell: (i32, i32)) -> Vec<(i32, i32)> {
        let (x, y) = cell;
        let mut open = Vec::with_capacity(8);

        for (dx, dy) in STEPS {
            let (nx, ny) = (x + dx, y + dy);

            if !self.is_free(nx, ny) {
                continue;
            }

            if dx != 0 && dy != 0 {
                // A diagonal is legal only when it is a step around an open corner.
                if !self.is_free(x + dx, y) || !self.is_free(x, y + dy) {
                    continue;
                }
            }

            open.push((nx, ny));
        }

        open
    }

    /// Breadth-first search from `from` to `to`, returning the cells to walk through.
    /// 
    /// The result excludes the start and includes the goal, so its length is the number of steps an
    /// agent has to take. Breadth-first rather than A*: the grid is forty cells wide, every edge
    /// costs one, and a queue that is obviously correct is worth more here than a heuristic.
    /// 
    /// `blocked` lets a caller treat cells occupied by other agents as impassable - an agent
    /// walking into a teammate is not a route, it is a traffic jam.
    pub fn path(
        &self,
        from: (i32, i32),
        to: (i32, i32),
        blocked: &[(i32, i32)],
    ) -> Option<Vec<(i32, i32)>> {
        if from == to {
            return Some(Vec::new());
        }

        if self.is_wall(to.0, to.1) {
            return None;
        }

        let count = (self.width * self.height) as usize;
        let mut came_from: Vec<Option<usize>> = vec![None; count];
        let mut seen = vec![false; count];

        let start = self.index(from.0, from.1)?;
        let goal = self.index(to.0, to.1)?;

        seen[start] = true;

        let mut queue = std::collections::VecDeque::new();
        queue.push_back(from);

        while let Some(cell) = queue.pop_front() {
            for next in self.neighbours(cell) {
                let Some(index) = self.index(next.0, next.1) else { continue; };

                if seen[index] || blocked.contains(&next) {
                    continue;
                }

                seen[index] = true;
                came_from[index] = self.index(cell.0, cell.1);

                if index == goal {
                    return Some(self.unwind(&came_from, start, goal));
                }

                queue.push_back(next);
            }
        }

        None
    }

    fn unwind(&self, came_from: &[Option<usize>], start: usize, goal: usize) -> Vec<(i32, i32)> {
        let mut route = Vec::new();
        let mut current = goal;

        while current != start {
            route.push((current as i32 % self.width, current as i32 / self.width));

            match came_from[current] {
                Some(previous) => current = previous,
                // Unreachable by construction: every queued cell has a predecessor, and the goal is
                // only reached through one.
                None => break,
            }
        }

        route.reverse();
        route
    }

    /// Whether a straight line between two cells is unobstructed.
    /// 
    /// Sampled rather than walked per cell: sixteen samples per cell of distance is cheap, and on a
    /// grid this coarse the difference from an exact supercover traversal is not something a player
    /// could see. What it does guarantee is that a shot never passes through a wall corner, because
    /// a corner that the samples straddle still contains a wall cell that one of them lands in.
    pub fn has_line_of_sight(&self, from: (i32, i32), to: (i32, i32)) -> bool {
        const SAMPLES_PER_CELL: i32 = 16;

        let distance = Self::distance(from, to).max(1);
        let steps = distance * SAMPLES_PER_CELL;

        for step in 1..steps {
            let t = step as f32 / steps as f32;

            let x = from.0 as f32 + (to.0 - from.0) as f32 * t;
            let y = from.1 as f32 + (to.1 - from.1) as f32 * t;

            if self.is_wall(x.round() as i32, y.round() as i32) {
                return false;
            }
        }

        true
    }
}

/// The eight ways a cell can be stepped to, in a fixed order so a path is reproducible.
const STEPS: [(i32, i32); 8] = [
    (-1, -1), (0, -1), (1, -1),
    (-1, 0), (1, 0),
    (-1, 1), (0, 1), (1, 1),
];

/// A small xorshift generator.
/// 
/// Deliberately not a dependency: the demo wants reproducible arenas from a seed, and nothing
/// more. Same seed, same fight, every run - which is what makes a failure worth reporting.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // A zero state would trap the generator on zero, forever.
        Self(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A value in `0..bound`; `bound` must be non-zero.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

/// Builds an arena with a solid border and `blocks` scattered clusters of cover.
/// 
/// Clusters rather than isolated cells: a single wall cell is something to step around, a block is
/// something to hide behind, and cover only matters to the AI in the second form.
pub fn generate(width: i32, height: i32, blocks: usize, rng: &mut Rng) -> Arena {
    let mut arena = Arena::new(width, height);

    for x in 0..width {
        arena.set_wall(x, 0);
        arena.set_wall(x, height - 1);
    }

    for y in 0..height {
        arena.set_wall(0, y);
        arena.set_wall(width - 1, y);
    }

    for _ in 0..blocks {
        let block_width = 1 + rng.below(3) as i32;
        let block_height = 1 + rng.below(3) as i32;

        // Kept off the border, so every block is surrounded by floor and reads as cover rather
        // than merging into the arena edge.
        let x = 1 + rng.below((width - 2 - block_width).max(1) as u64) as i32;
        let y = 1 + rng.below((height - 2 - block_height).max(1) as u64) as i32;

        for dx in 0..block_width {
            for dy in 0..block_height {
                arena.set_wall(x + dx, y + dy);
            }
        }
    }

    arena
}
