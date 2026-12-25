/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! What an agent can see: a cone in front of it, cut off by walls.
//!
//! Visibility is answered in three passes, cheapest first, because every agent asks about every
//! enemy it knows of and the answer is mostly "no":
//!
//! 1. super-broad - is the target in the right half plane, and inside the radius? Two dot products.
//! 2. broad - is it inside the cone polygon at all? One point-in-polygon test.
//! 3. narrow - does the line between the two cells arrive unbroken? One DDA, cell by cell.
//!
//! The polygon is the interesting part: the same shape answers the test and is drawn as the shadow
//! in `render`, so what an agent can see and what the player is shown cannot drift apart.

use bevy::prelude::*;

use crate::grid::{Arena, Dir};

/// How far an agent can see, in cells.
///
/// Further than a weapon reaches, on purpose: seeing a target you cannot shoot is what makes
/// advancing worth a decision rather than a reflex.
///
/// Sixteen cells on a fifty-four cell map is about a third of the width - long enough that a squad
/// sees an enemy before the enemy is on top of it, which is the difference between a fight and an
/// ambush. The value is tied to the spawn separation (see `agents::SECTOR_COLUMNS`): opposing
/// squads start two sectors apart, and a cone that reaches across that gap would put them in
/// contact on tick one, which is what the whole spawn layout exists to prevent.
pub const RANGE: i32 = 16;

/// Half the opening of the cone, in radians.
///
/// Forty-five degrees either side is a quarter of the compass: the coarsest cone that still reads
/// as a direction, and the widest one that leaves the sides and the rear genuinely blind.
pub const HALF_ANGLE: f32 = std::f32::consts::FRAC_PI_4;

/// How many straight edges the drawn arc is approximated with.
const ARC_SEGMENTS: usize = 10;

/// Where a direction points, as an angle from the +x axis, in world space.
///
/// World space has `y` up while the grid has `y` down, so North is a positive rotation here even
/// though it is a negative step there.
pub fn angle(facing: Dir) -> f32 {
    match facing {
        Dir::East => 0.,
        Dir::North => std::f32::consts::FRAC_PI_2,
        Dir::West => std::f32::consts::PI,
        Dir::South => -std::f32::consts::FRAC_PI_2,
    }
}

/// The unit vector a direction points in, in world space.
pub fn forward(facing: Dir) -> Vec2 {
    let (sin, cos) = angle(facing).sin_cos();

    Vec2::new(cos, sin)
}

/// How much of the arena a heading actually leaves visible from a cell.
///
/// The mean unobstructed ray length across the cone, as a fraction of `RANGE`: 1.0 is open
/// ground and near 0 is a face pressed against a wall. It exists because "am I looking at a
/// wall" is a question an agent has to be able to answer about its own heading - an agent
/// tucked into cover that faces the wall it is hiding behind has covered the arena in a blind
/// spot of its own making, and a cone that points outward is not the same thing as a cone that
/// can see.
///
/// Deliberately cheap: a handful of rays, marched in half-cell steps. This runs four times per
/// idle agent, not per pixel, and the answer only has to be good enough to rank four headings.
pub fn openness(arena: &Arena, cell: (i32, i32), facing: Dir) -> f32 {
    openness_avoiding(arena, cell, facing, &[])
}

/// [`openness`] with cells that stop a view as abruptly as a wall does.
///
/// A squad-mate standing in front of an agent cuts its cone off at his back exactly the way a
/// pillar would, but he is not masonry: the map cannot know about him. The look reflex passes the
/// friendly cells in here, which is what makes a heading whose cone runs into a friend's back
/// score like the narrow view it actually is - and so stops the rear man of a pair from standing
/// at his leader's shoulder aiming squarely between his shoulder blades.
pub fn openness_avoiding(
    arena: &Arena,
    cell: (i32, i32),
    facing: Dir,
    blocked: &[(i32, i32)],
) -> f32 {
    let base = angle(facing);

    let mut total = 0.;
    let mut rays = 0;

    for segment in 0..=ARC_SEGMENTS {
        let opening = -HALF_ANGLE + 2. * HALF_ANGLE * segment as f32 / ARC_SEGMENTS as f32;
        let (sin, cos) = (base + opening).sin_cos();

        let mut distance = 0.;

        while distance < RANGE as f32 {
            let x = cell.0 as f32 + cos * distance;
            // World `y` is up and grid `y` is down, so the ray runs backwards in grid space.
            let y = cell.1 as f32 - sin * distance;

            let at = (x.round() as i32, y.round() as i32);

            if arena.is_wall(at.0, at.1) || blocked.contains(&at) {
                break;
            }

            distance += 0.5;
        }

        total += distance;
        rays += 1;
    }

    total / (rays as f32 * RANGE as f32)
}

/// How much of the ground this heading can see is ground nobody else is looking at.
///
/// [`openness_avoiding`] with one more question asked of every sample point: is a squad-mate's
/// cone already holding it? Two men stacked at the same corner facing the same way are one cone
/// with a blind side - the ground in front of them is covered twice and the flank of the wall is
/// not covered at all. Swapping the tie-break from "how wide a view is this" to "how much of
/// this view is new" is what makes them fan out.
///
/// With no watchers it is exactly [`openness_avoiding`]: same rays, same march, nothing
/// subtracted.
pub fn unwatched_ground(
    arena: &Arena,
    cell: (i32, i32),
    facing: Dir,
    blocked: &[(i32, i32)],
    watchers: &[((i32, i32), Dir)],
) -> f32 {
    let base = angle(facing);

    let mut total = 0.;
    let mut rays = 0;

    for segment in 0..=ARC_SEGMENTS {
        let opening = -HALF_ANGLE + 2. * HALF_ANGLE * segment as f32 / ARC_SEGMENTS as f32;
        let (sin, cos) = (base + opening).sin_cos();

        let mut distance = 0.;

        while distance < RANGE as f32 {
            let x = cell.0 as f32 + cos * distance;
            let y = cell.1 as f32 - sin * distance;

            let at = (x.round() as i32, y.round() as i32);

            if arena.is_wall(at.0, at.1) || blocked.contains(&at) {
                break;
            }

            let watched = watchers
                .iter()
                .any(|(eye, watch)| sees(arena, *eye, *watch, at));

            if !watched {
                total += 0.5;
            }

            distance += 0.5;
        }

        rays += 1;
    }

    total / (rays as f32 * RANGE as f32)
}

/// The view cone as a polygon in cell space, apex at the origin, pointing along +x.
///
/// A fan of edges rather than a triangle: the opening is a parameter, and a wide cone needs a
/// rounder arc to stay a cone instead of becoming a wedge.
pub fn cone_polygon() -> Vec<Vec2> {
    let mut polygon = Vec::with_capacity(ARC_SEGMENTS + 2);

    polygon.push(Vec2::ZERO);

    for segment in 0..=ARC_SEGMENTS {
        let opening = -HALF_ANGLE + 2. * HALF_ANGLE * segment as f32 / ARC_SEGMENTS as f32;

        polygon.push(Vec2::new(opening.cos(), opening.sin()) * RANGE as f32);
    }

    polygon
}

/// The part of the cone that is actually visible, as a fan in cell space, already turned to face
/// the way the agent is looking (so it can be drawn without rotating anything).
///
/// The same opening as `cone_polygon`, but each edge stops at the first wall it meets. This is
/// the drawn shape, not the tested one: the test is three passes over the nominal cone, and the
/// drawing only has to show the result. Marching a fine step is fine here precisely because
/// nothing depends on it - the answer the AI acts on comes from the exact traversal in `Arena`.
pub fn visible_polygon(arena: &Arena, eye: (i32, i32), facing: Dir) -> Vec<Vec2> {
    /// Cell step of the march. Fine enough that a cut edge looks like an edge, not a staircase.
    const MARCH: f32 = 0.06;

    let (spin_sin, spin_cos) = angle(facing).sin_cos();
    let mut polygon = Vec::with_capacity(ARC_SEGMENTS + 2);

    polygon.push(Vec2::ZERO);

    for segment in 0..=ARC_SEGMENTS {
        let opening = -HALF_ANGLE + 2. * HALF_ANGLE * segment as f32 / ARC_SEGMENTS as f32;
        let (sin, cos) = opening.sin_cos();

        // The edge direction, turned into world space once - the radius that comes back has to be
        // placed along the same direction it was measured along, which is the mistake that turns
        // a clipped cone into a wedge pointing the wrong way.
        let (direction_x, direction_y) =
            (cos * spin_cos - sin * spin_sin, cos * spin_sin + sin * spin_cos);

        let mut clear = MARCH;
        let mut travelled = MARCH;

        while travelled <= RANGE as f32 {
            // World space is `y` up, the grid is `y` down, hence the subtraction.
            let cell_x = (eye.0 as f32 + direction_x * travelled).round() as i32;
            let cell_y = (eye.1 as f32 - direction_y * travelled).round() as i32;

            if arena.is_wall(cell_x, cell_y) {
                break;
            }

            clear = travelled;
            travelled += MARCH;
        }

        polygon.push(Vec2::new(direction_x, direction_y) * clear);
    }

    polygon
}

/// Whether `eye`, looking `facing`, can see `target`.
pub fn sees(arena: &Arena, eye: (i32, i32), facing: Dir, target: (i32, i32)) -> bool {
    sees_avoiding(arena, eye, facing, target, &[])
}

/// [`sees`] with cells that end the line of sight the way walls do.
///
/// Wired to the look reflex rather than to the senses: what an agent's eyes report is a fact
/// about the map, but what it is *worth aiming at* has to account for the squad-mate standing in
/// the way - a heading whose cone holds an enemy only through a friend's back is not a heading
/// that can shoot him.
pub fn sees_avoiding(
    arena: &Arena,
    eye: (i32, i32),
    facing: Dir,
    target: (i32, i32),
    blocked: &[(i32, i32)],
) -> bool {
    if eye == target {
        return true;
    }

    // World-space offset to the target, so all of the geometry below uses one convention.
    let offset = Vec2::new((target.0 - eye.0) as f32, (eye.1 - target.1) as f32);

    // Super-broad: behind the agent is not a cheaper kind of visible, it is invisible.
    if offset.dot(forward(facing)) <= 0. {
        return false;
    }

    if offset.length_squared() > (RANGE * RANGE) as f32 {
        return false;
    }

    // Broad: rotate the target into the cone frame rather than rotating the polygon eleven times.
    let (sin, cos) = (-angle(facing)).sin_cos();
    let local = Vec2::new(offset.x * cos - offset.y * sin, offset.x * sin + offset.y * cos);

    // A hair inside the polygon: the arc is a chord approximation, and a target exactly at the
    // rim straight ahead is in range rather than a coin flip on which side of a chord it fell.
    if !point_in_polygon(&cone_polygon(), local * 0.999) {
        return false;
    }

    // Narrow: something solid between the two cells ends it, whatever the angle said.
    arena.line_of_sight(eye, target, blocked)
}

/// The standing point-in-polygon test: count the edges a ray rightwards from `point` crosses.
fn point_in_polygon(polygon: &[Vec2], point: Vec2) -> bool {
    let mut inside = false;
    let mut previous = polygon.len() - 1;

    for current in 0..polygon.len() {
        let (a, b) = (polygon[current], polygon[previous]);

        if (a.y > point.y) != (b.y > point.y) {
            let t = (point.y - a.y) / (b.y - a.y);

            if point.x < a.x + t * (b.x - a.x) {
                inside = !inside;
            }
        }

        previous = current;
    }

    inside
}

#[cfg(test)]
mod test {
    use super::*;

    fn open_arena() -> Arena {
        Arena::new(21, 21)
    }

    #[test]
    fn sees_straight_ahead_but_not_behind() {
        let arena = open_arena();

        assert!(sees(&arena, (10, 10), Dir::East, (14, 10)));
        assert!(!sees(&arena, (10, 10), Dir::East, (6, 10)));
        assert!(!sees(&arena, (10, 10), Dir::East, (10, 14)));
    }

    #[test]
    fn sees_inside_the_opening_and_not_outside_it() {
        let arena = open_arena();

        // Forty-five degrees either side, so the diagonal edge is the boundary.
        assert!(sees(&arena, (10, 10), Dir::East, (14, 12)));
        assert!(!sees(&arena, (10, 10), Dir::East, (12, 14)));
    }

    #[test]
    fn a_wall_in_the_way_ends_it() {
        let mut arena = open_arena();
        arena.set_wall(12, 10);

        assert!(!sees(&arena, (10, 10), Dir::East, (14, 10)));
    }

    #[test]
    fn a_drawn_cone_stops_short_of_walls() {
        let mut rng = crate::grid::Rng::new(0x5eed);
        let arena = crate::grid::generate(40, 20, 22, &mut rng);

        for y in 1..arena.height() - 1 {
            for x in 1..arena.width() - 1 {
                if !arena.is_free(x, y) {
                    continue;
                }

                for facing in [Dir::North, Dir::East, Dir::South, Dir::West] {
                    let polygon = visible_polygon(&arena, (x, y), facing);

                    assert_eq!(polygon[0], Vec2::ZERO);

                    for point in polygon.iter().skip(1) {
                        // Never drawn further than its range.
                        assert!(point.length() <= RANGE as f32 + 1e-3);

                        // And never on a wall: a vertex is the last clear sample of its ray.
                        let cell = (
                            (x as f32 + point.x).round() as i32,
                            (y as f32 - point.y).round() as i32,
                        );

                        assert!(
                            arena.is_free(cell.0, cell.1),
                            "vertex {:?} of {:?} facing {:?} landed on a wall at {:?}",
                            point,
                            (x, y),
                            facing,
                            cell
                        );
                    }
                }
            }
        }
    }

    /// Facing the wall an agent is hiding behind is the cheapest way to blind yourself.
    ///
    /// One adjacent wall cell is enough, and that is the important part: it does not have to be
    /// a wall face to cost half the cone. Measured, not assumed - an earlier version of this test
    /// asserted the opposite because a stray sign error had it measuring the view behind.
    #[test]
    fn one_adjacent_wall_cell_more_than_halves_the_cone() {
        let mut arena = open_arena();

        arena.set_wall(10, 9);

        let into_the_wall = openness(&arena, (10, 10), Dir::North);
        let at_the_room = openness(&arena, (10, 10), Dir::South);

        assert!(
            into_the_wall < 0.5,
            "a cone pressed against a single wall cell should lose most of its reach, got {into_the_wall}"
        );

        assert!(
            at_the_room > into_the_wall * 2.,
            "looking away from the wall must be worth turning for: {into_the_wall} vs {at_the_room}"
        );
    }

    /// And a wall face, which is what the border and the room dividers look like.
    #[test]
    fn facing_into_a_wall_face_sees_almost_nothing() {
        let mut arena = open_arena();

        for x in 0..arena.width() {
            arena.set_wall(x, 9);
        }

        assert!(
            openness(&arena, (10, 10), Dir::North) < 0.1,
            "one cell of visible wall, no more"
        );
    }

    #[test]
    fn open_ground_scores_the_same_whichever_way_you_face() {
        let arena = open_arena();

        let east = openness(&arena, (10, 10), Dir::East);
        let west = openness(&arena, (10, 10), Dir::West);

        assert!((east - west).abs() < 1e-3, "{east} vs {west}");
    }

    #[test]
    fn range_is_measured_in_cells() {
        let arena = open_arena();

        assert!(sees(&arena, (2, 10), Dir::East, (2 + RANGE, 10)));
        assert!(!sees(&arena, (2, 10), Dir::East, (3 + RANGE, 10)));
    }
}
