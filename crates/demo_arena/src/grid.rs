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

    /// Which sides of a cell are backed by a wall, as one bit per `Dir`.
    /// 
    /// A bit per side rather than a single boolean, because walls are edges in practice: a cell
    /// against a north wall is sheltered from the north and open to the south, and "is this a
    /// cover cell" answers the wrong question for an agent deciding where to stand.
    /// 
    /// The demo has no free-standing objects to hang this off, so the mask is derived from the
    /// walls around the cell. A game with crates and barricades would read the same shape from a
    /// marker component on those entities instead; nothing downstream of this function knows
    /// which of the two it is looking at.
    pub fn cover_mask(&self, cell: (i32, i32)) -> u8 {
        let mut mask = 0;

        for dir in Dir::ALL {
            let (dx, dy) = dir.step();

            if self.is_wall(cell.0 + dx, cell.1 + dy) {
                mask |= dir.bit();
            }
        }

        mask
    }

    /// Every free cell that has at least one sheltered side.
    /// 
    /// Computed rather than stored: the arena is built once per round and this is asked a few
    /// times a second, so caching it would buy microseconds and cost a field that can go stale.
    pub fn cover_cells(&self) -> Vec<((i32, i32), u8)> {
        let mut cells = Vec::new();

        for y in 0..self.height {
            for x in 0..self.width {
                if !self.is_free(x, y) {
                    continue;
                }

                let mask = self.cover_mask((x, y));

                if mask != 0 {
                    cells.push(((x, y), mask));
                }
            }
        }

        cells
    }

    /// Chebyshev distance: one step moves any of eight ways, which is what a grid this size wants.
    /// 
    /// It is also the distance every range and every timeout in the demo is measured in, so a
    /// weapon's reach, a path's length and a `Context`'s threat estimate all agree on the metric.
    pub fn distance(a: (i32, i32), b: (i32, i32)) -> i32 {
        (a.0 - b.0).abs().max((a.1 - b.1).abs())
    }

    /// The four neighbours of a cell that an agent may step into.
    /// 
    /// Cardinals only. An agent that can face four ways has to walk four ways: a diagonal step is
    /// a step in no direction at all, and the facing it would leave behind is a guess. Crossing a
    /// room costs a little more than it used to; every step now has exactly one meaning, which is
    /// what lets a step turn the agent - and the view cone with it.
    pub fn neighbours(&self, cell: (i32, i32)) -> Vec<(i32, i32)> {
        let (x, y) = cell;
        let mut open = Vec::with_capacity(4);

        for (dx, dy) in STEPS {
            let next = (x + dx, y + dy);

            if self.is_free(next.0, next.1) {
                open.push(next);
            }
        }

        open
    }

    /// Cheapest-first search from `from` to `to`, returning the cells to walk through.
    ///
    /// The result excludes the start and includes the goal, so its length is the number of steps an
    /// agent has to take.
    ///
    /// This used to be breadth-first on the grounds that every edge costs one and the map is small.
    /// Neither holds any more: the map grew, and a step through the middle of a firefight is not
    /// worth the same as a step behind a wall. `extra` is what a caller thinks each cell is worth on
    /// top of the step itself - one entry per cell, indexed like the arena, empty for uniform cost.
    ///
    /// Dijkstra rather than A*: admissible heuristics are easy to get subtly wrong on a grid with
    /// arbitrary edge weights, and a wrong one does not fail loudly, it just returns routes that are
    /// occasionally bad. At these sizes the queue is not the expensive part - the threat field is
    /// built once and read 1404 times.
    ///
    /// `blocked` lets a caller treat cells occupied by other agents as impassable - an agent
    /// walking into a teammate is not a route, it is a traffic jam.
    pub fn path(
        &self,
        from: (i32, i32),
        to: (i32, i32),
        blocked: &[(i32, i32)],
    ) -> Option<Vec<(i32, i32)>> {
        self.route(from, to, blocked, &[])
    }

    /// [`Arena::path`] with a price per cell.
    ///
    /// `extra` is either empty (every cell costs the same) or one entry per cell of the arena. The
    /// cost of stepping into a cell is `1 + extra[cell]`, so a detour is worth taking exactly when it
    /// is shorter than the price of walking through.
    pub fn route(
        &self,
        from: (i32, i32),
        to: (i32, i32),
        blocked: &[(i32, i32)],
        extra: &[u32],
    ) -> Option<Vec<(i32, i32)>> {
        if from == to {
            return Some(Vec::new());
        }

        if self.is_wall(to.0, to.1) {
            return None;
        }

        let count = (self.width * self.height) as usize;

        debug_assert!(extra.is_empty() || extra.len() == count, "one price per cell");

        let start = self.index(from.0, from.1)?;
        let goal = self.index(to.0, to.1)?;

        let mut came_from: Vec<Option<usize>> = vec![None; count];
        let mut cheapest: Vec<u32> = vec![u32::MAX; count];

        cheapest[start] = 0;

        // Ties are broken by cell index, so the same map and the same prices always give the same
        // route - which is what makes a bad route a thing that can be reproduced from a seed.
        let mut queue = std::collections::BinaryHeap::new();
        queue.push(std::cmp::Reverse((0u32, start)));

        while let Some(std::cmp::Reverse((cost, current))) = queue.pop() {
            if current == goal {
                return Some(self.unwind(&came_from, start, goal));
            }

            // A stale entry: a cheaper way to this cell was found after this one was queued.
            if cost > cheapest[current] {
                continue;
            }

            let cell = (current as i32 % self.width, current as i32 / self.width);

            for next in self.neighbours(cell) {
                let Some(index) = self.index(next.0, next.1) else { continue; };

                if blocked.contains(&next) {
                    continue;
                }

                let price = match extra.is_empty() {
                    true => 1,
                    false => 1 + extra[index],
                };

                let step = cost.saturating_add(price);

                if step >= cheapest[index] {
                    continue;
                }

                cheapest[index] = step;
                came_from[index] = Some(current);

                queue.push(std::cmp::Reverse((step, index)));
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

    /// Whether the straight line between two cells crosses no wall.
    /// 
    /// This is the narrow phase of every visibility question in the demo, so it is a real spatial
    /// traversal rather than a sampling of the segment: Amanatides and Woo, one grid line at a
    /// time, stopping at the first solid cell. Sampling looks adequate until the samples straddle
    /// a one-cell wall, and then a shot goes through cover - which is exactly the thing cover
    /// exists to prevent.
    /// 
    /// A line that passes exactly through a grid corner tests the two cells either side of it as
    /// well as the one beyond, so a corner between two walls is solid rather than a pinhole.
    pub fn has_line_of_sight(&self, from: (i32, i32), to: (i32, i32)) -> bool {
        self.line_of_sight(from, to, &[])
    }

    /// [`Arena::has_line_of_sight`] with extra cells that end a line as surely as walls do.
    ///
    /// Used for "is a squad-mate standing in the way": someone's back is an obstruction for the
    /// same reason a pillar is - nothing an agent wants to look at or shoot is visible through it -
    /// but it is not part of the map, so it cannot be a wall. Same traversal, one more kind of
    /// solid cell.
    pub fn line_of_sight(&self, from: (i32, i32), to: (i32, i32), blocked: &[(i32, i32)]) -> bool {
        let solid = |cell: (i32, i32)| self.is_wall(cell.0, cell.1) || blocked.contains(&cell);

        let (dx, dy) = (to.0 - from.0, to.1 - from.1);

        if dx == 0 && dy == 0 {
            return true;
        }

        let step_x = dx.signum();
        let step_y = dy.signum();

        let span_x = dx.abs() as f32;
        let span_y = dy.abs() as f32;

        // `t` runs from 0 at `from` to 1 at `to`. The eye stands in the middle of its cell, so the
        // first grid line is half a cell away; after that a line comes every `1 / span` of `t`.
        let mut next_x = match span_x > 0. { true => 0.5 / span_x, false => f32::INFINITY };
        let mut next_y = match span_y > 0. { true => 0.5 / span_y, false => f32::INFINITY };

        let delta_x = match span_x > 0. { true => 1. / span_x, false => f32::INFINITY };
        let delta_y = match span_y > 0. { true => 1. / span_y, false => f32::INFINITY };

        let (mut x, mut y) = from;

        loop {
            let crossing = next_x.min(next_y);

            if crossing >= 1. {
                // The segment ends inside `to`, and nothing before that was solid.
                return true;
            }

            if (next_x - next_y).abs() < 1e-6 {
                // Exactly through a corner: the cells either side are grazed as well as the one
                // beyond, so any of the three being solid breaks the line.
                if solid((x + step_x, y)) || solid((x, y + step_y)) {
                    return false;
                }

                x += step_x;
                y += step_y;
                next_x += delta_x;
                next_y += delta_y;
            } else if next_x < next_y {
                x += step_x;
                next_x += delta_x;
            } else {
                y += step_y;
                next_y += delta_y;
            }

            if solid((x, y)) {
                return false;
            }
        }
    }
}

/// The four ways an agent can face, and the four ways it can step.
/// 
/// Kept in the grid rather than the agent because it is a property of the map: a facing is a grid
/// vector, and everything that asks "what is in front of this cell" is geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Dir {
    North = 0,
    East = 1,
    South = 2,
    West = 3,
}

impl Dir {
    /// All four directions, in a fixed order.
    pub const ALL: [Dir; 4] = [Dir::North, Dir::East, Dir::South, Dir::West];

    /// This direction as a bit, for packing a set of sides into a byte.
    pub const fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// The direction behind this one.
    ///
    /// Used by the round telemetry to say whether a shot came from an agent's back, which is a
    /// different question from whether it was inside the cone - the cone is wider than "in front".
    pub const fn opposite(self) -> Self {
        match self {
            Dir::North => Dir::South,
            Dir::East => Dir::West,
            Dir::South => Dir::North,
            Dir::West => Dir::East,
        }
    }

    /// The cell offset of one step in this direction.
    pub fn step(self) -> (i32, i32) {
        match self {
            Dir::North => (0, -1),
            Dir::East => (1, 0),
            Dir::South => (0, 1),
            Dir::West => (-1, 0),
        }
    }

    /// The direction a step went in, or `None` when the step is not a cardinal one.
    pub fn from_step(step: (i32, i32)) -> Option<Self> {
        match step {
            (0, -1) => Some(Dir::North),
            (1, 0) => Some(Dir::East),
            (0, 1) => Some(Dir::South),
            (-1, 0) => Some(Dir::West),
            _ => None,
        }
    }

    /// The cardinal direction that best points from `from` towards `to`.
    /// 
    /// Snapped to the longer axis, with ties going to the vertical - which only matters when an
    /// agent is spawned diagonally away from what it is looking at, and any answer is a fair one.
    pub fn toward(from: (i32, i32), to: (i32, i32)) -> Self {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);

        match dx.abs() > dy.abs() {
            true => match dx > 0 { true => Dir::East, false => Dir::West },
            false => match dy > 0 { true => Dir::South, false => Dir::North },
        }
    }
}

/// The four ways a cell can be stepped to, in a fixed order so a path is reproducible.
const STEPS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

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

/// Seals any pocket of floor the rest of the arena cannot reach.
///
/// Scattered blocks can wall a region off completely, and an agent inside one is not just stuck: it
/// is *unreachable*, so neither side can win and the round never ends. A hang, not a stalemate: the
/// simulation is fine, the win condition is unsatisfiable. Turning the pocket into solid rock is
/// the honest fix - a pocket is not floor the fight can use, so it should not be floor.
///
/// Flood-fill from the first free cell, one pass, in the arena's fixed neighbour order, so a seed
/// still means exactly one arena.
fn seal_pockets(arena: &mut Arena) {
    let count = (arena.width() * arena.height()) as usize;

    let Some(start) = (0..count).find(|index| {
        let cell = (*index as i32 % arena.width(), *index as i32 / arena.width());
        arena.is_free(cell.0, cell.1)
    }) else {
        return;
    };

    let mut reached = vec![false; count];
    let mut queue = std::collections::VecDeque::new();

    reached[start] = true;
    queue.push_back((start as i32 % arena.width(), start as i32 / arena.width()));

    while let Some(cell) = queue.pop_front() {
        for next in arena.neighbours(cell) {
            let Some(index) = arena.index(next.0, next.1) else { continue; };

            if reached[index] {
                continue;
            }

            reached[index] = true;
            queue.push_back(next);
        }
    }

    for index in 0..count {
        if reached[index] {
            continue;
        }

        let cell = (index as i32 % arena.width(), index as i32 / arena.width());

        if arena.is_free(cell.0, cell.1) {
            arena.set_wall(cell.0, cell.1);
        }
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

    // One free region, or the round has no win condition it can reach.
    seal_pockets(&mut arena);

    arena
}

#[cfg(test)]
mod test {
    use super::*;
    /// The free cells that cannot be walked to from the first free cell.
    fn unreachable(arena: &Arena) -> Vec<(i32, i32)> {
        let count = (arena.width() * arena.height()) as usize;

        let Some(start) = (0..count).find(|index| {
            let cell = (*index as i32 % arena.width(), *index as i32 / arena.width());
            arena.is_free(cell.0, cell.1)
        }) else {
            return Vec::new();
        };

        let mut reached = vec![false; count];
        let mut queue = vec![(start as i32 % arena.width(), start as i32 / arena.width())];

        reached[start] = true;

        while let Some(cell) = queue.pop() {
            for next in arena.neighbours(cell) {
                let Some(index) = arena.index(next.0, next.1) else { continue; };

                if reached[index] {
                    continue;
                }

                reached[index] = true;
                queue.push(next);
            }
        }

        (0..count)
            .filter(|index| {
                let cell = (*index as i32 % arena.width(), *index as i32 / arena.width());
                !reached[*index] && arena.is_free(cell.0, cell.1)
            })
            .map(|index| (index as i32 % arena.width(), index as i32 / arena.width()))
            .collect()
    }

    #[test]
    fn a_sealed_room_is_walled_off_rather_than_left_reachable() {
        // An agent inside a pocket nobody can enter makes the round unwinnable, and an unwinnable
        // round is an endless one. The fix is to stop arenas from having pockets.
        let mut arena = Arena::new(9, 9);

        for x in 2..=6 {
            arena.set_wall(x, 2);
            arena.set_wall(x, 6);
        }

        for y in 2..=6 {
            arena.set_wall(2, y);
            arena.set_wall(6, y);
        }

        assert_eq!(unreachable(&arena).len(), 9, "nine cells of room and no door");

        seal_pockets(&mut arena);

        assert!(unreachable(&arena).is_empty(), "the room should be rock now");
    }

    #[test]
    fn no_generated_arena_has_a_sealed_room() {
        for seed in 0..64u64 {
            let mut rng = Rng::new(seed);
            let arena = generate(54, 26, 38, &mut rng);

            assert!(unreachable(&arena).is_empty(), "seed {seed} left a pocket");
        }
    }


    /// A cell reports one bit per walled side, not a single "is cover" boolean.
    #[test]
    fn the_cover_mask_is_per_side() {
        let mut arena = Arena::new(9, 9);

        // A lone block to the north-east of (4, 4).
        arena.set_wall(5, 4);
        arena.set_wall(4, 3);

        let mask = arena.cover_mask((4, 4));

        assert_eq!(mask & Dir::East.bit(), Dir::East.bit(), "wall to the east");
        assert_eq!(mask & Dir::North.bit(), Dir::North.bit(), "wall to the north");
        assert_eq!(mask & Dir::South.bit(), 0, "open to the south");
        assert_eq!(mask & Dir::West.bit(), 0, "open to the west");
    }

    #[test]
    fn the_border_counts_as_cover() {
        let arena = Arena::new(9, 9);

        let mask = arena.cover_mask((0, 0));

        assert_eq!(mask & Dir::North.bit(), Dir::North.bit());
        assert_eq!(mask & Dir::West.bit(), Dir::West.bit());
    }

    #[test]
    fn one_wall_cell_stops_a_long_line() {
        let mut arena = Arena::new(21, 21);
        arena.set_wall(10, 10);

        assert!(!arena.has_line_of_sight((2, 10), (18, 10)));
        assert!(arena.has_line_of_sight((2, 11), (18, 11)));
    }

    #[test]
    fn a_line_that_misses_one_cell_gets_through() {
        let mut arena = Arena::new(21, 21);
        arena.set_wall(10, 10);

        assert!(arena.has_line_of_sight((2, 2), (18, 9)));
    }

    #[test]
    fn a_diagonal_through_the_corner_between_two_walls_is_blocked() {
        let mut arena = Arena::new(21, 21);

        // Two walls touching only at a corner: the seam between them is not a hole.
        arena.set_wall(10, 9);
        arena.set_wall(9, 10);

        assert!(!arena.has_line_of_sight((8, 8), (11, 11)));
    }

    #[test]
    fn neighbours_are_the_four_cardinals() {
        let arena = Arena::new(5, 5);

        let mut open = arena.neighbours((2, 2));
        open.sort();

        assert_eq!(open, vec![(1, 2), (2, 1), (2, 3), (3, 2)]);
    }

    #[test]
    fn a_priced_cell_is_walked_around() {
        // The whole point of weighting the search: the shortest route and the cheapest route are no
        // longer the same route, and the agent takes the cheap one.
        let arena = Arena::new(21, 21);

        let mut prices = vec![0u32; (arena.width() * arena.height()) as usize];

        // A curtain of expensive ground across the direct line, with the ends left cheap.
        for y in 4..=16 {
            prices[(y * arena.width() + 10) as usize] = 20;
        }

        let straight = arena.path((2, 10), (18, 10), &[]).unwrap();
        let avoiding = arena.route((2, 10), (18, 10), &[], &prices).unwrap();

        assert_eq!(straight.len(), 16, "the unweighted route is a straight line");
        assert!(straight.contains(&(10, 10)), "and it crosses the curtain");

        assert!(
            !avoiding.iter().any(|cell| prices[(cell.1 * arena.width() + cell.0) as usize] > 0),
            "the priced route still crossed the curtain: {avoiding:?}"
        );

        assert!(avoiding.len() > straight.len(), "a detour has to be longer in steps");
    }

    #[test]
    fn a_cheap_detour_is_not_worth_taking() {
        // Prices must not turn every route into a scenic tour: with the curtain this cheap, walking
        // through it beats walking around it and the straight line has to win.
        let arena = Arena::new(21, 21);

        let mut prices = vec![0u32; (arena.width() * arena.height()) as usize];

        for y in 4..=16 {
            prices[(y * arena.width() + 10) as usize] = 1;
        }

        let route = arena.route((2, 10), (18, 10), &[], &prices).unwrap();

        assert_eq!(route.len(), 16);
        assert!(route.contains(&(10, 10)));
    }

    #[test]
    fn a_path_never_steps_diagonally() {
        let arena = Arena::new(9, 9);

        let path = arena.path((1, 1), (7, 6), &[]).unwrap_or_default();
        let mut previous = (1, 1);

        for step in path {
            let delta = (step.0 - previous.0, step.1 - previous.1);

            assert!(Dir::from_step(delta).is_some(), "diagonal step {previous:?} to {step:?}");

            previous = step;
        }

        assert_eq!(previous, (7, 6));
    }
}
