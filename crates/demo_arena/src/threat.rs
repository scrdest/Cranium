/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! What a cell is worth to walk through, given where the shooting is.
//!
//! Routing used to treat every cell as equal, which is why a squad would walk the shortest line
//! into an open lane and die on it. A step is not worth the same everywhere: a cell an enemy has a
//! clear line to is worth several steps around, and a cell behind masonry is worth about what it
//! always was.
//!
//! The field is built per team, from what that team *knows* - remembered contacts, not omniscience.
//! An agent charging a position it has never seen pays nothing extra for the crossing, which is
//! exactly the mistake a real squad makes. What this fixes is the much more common case: the enemy
//! is in plain view, everyone knows where he is, and the shortest route runs down his sights.
//!
//! Rebuilt every few ticks rather than per route: it is 1404 line-of-sight tests per enemy, which is
//! far too much to pay for every decision, and far too little to matter at a cadence.

use bevy::prelude::*;

use crate::agents::{Agent, Health, Position, Team};
use crate::grid::Arena;
use crate::hive::contacts;

/// How often the field is rebuilt, in ticks.
///
/// Eight is an eighth of a second: fast enough that a squad turning a corner gets the new picture
/// before it has walked far, slow enough that the line-of-sight sweeps stay a rounding error.
pub(crate) const REBUILD_TICKS: u64 = 8;

/// The most any one cell can add to the price of stepping into it.
///
/// Six, and it is the whole tuning knob of this module. A cell priced at `1 + 6` is worth six steps
/// around: enough that a route will hug cover rather than cross a lane, not so much that the only
/// remaining routes are absurd detours.
///
/// Do not read the round length as a verdict. A squad that stops blundering into fire also stops
/// dying, and a fight nobody loses early runs longer - length is what caution looks like from here,
/// not what stalling looks like. `brawl` in the telemetry is the number to watch instead: deaths at
/// knife range, which is where a charge that arrived ends.
pub(crate) const MAX_PENALTY: u32 = 6;

/// What one believed enemy in a sector is worth to walk into.
pub(crate) const BUCKET_STEP: u32 = 4;

/// The most a sector can be worth, however many enemies are believed to be in it.
///
/// A ceiling rather than a slope, because the ratio stops meaning anything at the top: going 1v4 is
/// not much better than 1v5, and a squad that refuses to enter a sector until it outnumbers the
/// believed enemy count never fights at all.
pub(crate) const BUCKET_CAP: u32 = 12;

/// The price field for both teams.
///
/// Indexed like the arena, one entry per cell, zero for "no worse than walking on bare floor".
#[derive(Resource, Debug, Default)]
pub struct Threat {
    fields: [Vec<u32>; 2],
    width: i32,
    height: i32,
    /// The sector term, per team, indexed `row * SECTOR_COLUMNS + column`.
    ///
    /// Separate from the per-cell field because it answers a different question. The cell field says
    /// "this square is in somebody's sights"; the bucket term says "this third of the map is where
    /// the enemy is", and it is flat across the sector rather than falling off with distance. An
    /// empty corner of an enemy-held bucket is still a corner of an enemy-held bucket.
    buckets: [Vec<u32>; 2],
    /// What each team believes about how many enemies are in each sector, and how many of its
    /// own are. Kept beside the priced field because the fields are a cost and these are the
    /// counts the odds consideration wants: the same information, before it was turned into a
    /// number.
    believed: [Vec<u32>; 2],
    friends: [Vec<u32>; 2],
}

impl Threat {
    /// The prices a team pays for walking. Empty until a field has been built for this arena.
    pub fn for_team(&self, team: u8) -> &[u32] {
        &self.fields[team as usize % 2]
    }

    /// The price of one cell, for callers and tests that do not want the whole slice.
    ///
    /// Only the tests ask for a single cell at the moment - the routers take the whole slice - so
    /// the allowance is for the build where nothing exercises it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn penalty(&self, team: u8, cell: (i32, i32)) -> u32 {
        if self.width <= 0 || cell.0 < 0 || cell.1 < 0 || cell.0 >= self.width || cell.1 >= self.height {
            return 0;
        }

        let index = (cell.1 * self.width + cell.0) as usize;

        self.fields[team as usize % 2].get(index).copied().unwrap_or(0)
    }

    /// Whether the stored field matches an arena, which is what a new round changes.
    fn fits(&self, arena: &Arena) -> bool {
        self.width == arena.width() && self.height == arena.height() && !self.fields[0].is_empty()
    }

    /// The sector term for the cell a team would have to walk into. Only the tests read one
    /// sector at a time - the router takes the whole field - so this carries the allowance.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn bucket(&self, team: u8, cell: (i32, i32)) -> u32 {
        if self.width <= 0 {
            return 0;
        }

        let sector = crate::agents::sector_of(cell, self.width, self.height);
        let index = sector.row * crate::agents::SECTOR_COLUMNS + sector.column;

        self.buckets[team as usize % 2].get(index as usize).copied().unwrap_or(0)
    }

    /// What a team believes about a sector: enemies believed there, and its own people in it.
    ///
    /// Called by the odds consideration, one candidate cell at a time: 6 candidates per action,
    /// two actions, so this is a handful of lookups per decision rather than a sweep.
    pub fn counts(&self, team: u8, cell: (i32, i32)) -> (u32, u32) {
        if self.width <= 0 {
            return (0, 0);
        }

        let sector = crate::agents::sector_of(cell, self.width, self.height);
        let index = (sector.row * crate::agents::SECTOR_COLUMNS + sector.column) as usize;

        let believed = self.believed[team as usize % 2].get(index).copied().unwrap_or(0);
        let friends = self.friends[team as usize % 2].get(index).copied().unwrap_or(0);

        (believed, friends)
    }

    /// Whether two cells sit in the same sector of the current field.
    ///
    /// False before the first rebuild: with no arena there are no sectors to be in the same one
    /// of, and the odds consideration wants "different" rather than a panic.
    pub fn same_sector(&self, a: (i32, i32), b: (i32, i32)) -> bool {
        self.width > 0
            && crate::agents::sector_of(a, self.width, self.height)
                == crate::agents::sector_of(b, self.width, self.height)
    }

    /// Forgets everything. A round's fighting does not price the next round's ground.
    pub fn reset(&mut self) {
        self.fields = [Vec::new(), Vec::new()];
        self.buckets = [Vec::new(), Vec::new()];
        self.believed = [Vec::new(), Vec::new()];
        self.friends = [Vec::new(), Vec::new()];
        self.width = 0;
        self.height = 0;
    }

    /// Rebuilds both teams' fields from what each team believes and where each team stands.
    ///
    /// Beliefs, not truth: a contact is where an enemy was last seen or heard, and a squad that is
    /// wrong about that walks into the wrong sector. That is the point - an AI that reads the
    /// world's positions directly is not playing the same game as one that has to remember.
    ///
    /// `friends` is how many living squad-mates stand in each sector. It tempers the sector term
    /// rather than cancelling it: two friends in a hot sector make it cheaper to enter, not free.
    fn rebuild(&mut self, arena: &Arena, known: [Vec<(i32, i32)>; 2], friends: [Vec<u32>; 2]) {
        let count = (arena.width() * arena.height()) as usize;
        let sectors = (crate::agents::SECTOR_COLUMNS * crate::agents::SECTOR_ROWS) as usize;

        self.width = arena.width();
        self.height = arena.height();
        self.fields = [vec![0; count], vec![0; count]];
        self.buckets = [vec![0; sectors], vec![0; sectors]];
        self.believed = [vec![0; sectors], vec![0; sectors]];
        self.friends = friends.clone();

        for (team, enemies) in known.iter().enumerate() {
            let mut believed = vec![0u32; sectors];

            for enemy in enemies.iter() {
                price_around(arena, &mut self.fields[team], *enemy);

                let sector = crate::agents::sector_of(*enemy, arena.width(), arena.height());
                believed[(sector.row * crate::agents::SECTOR_COLUMNS + sector.column) as usize] += 1;
            }

            self.believed[team] = believed.clone();

            for (index, believed) in believed.iter().enumerate() {
                let held = friends[team].get(index).copied().unwrap_or(0);
                let heat = bucket_heat(*believed, held);

                self.buckets[team][index] = heat;

                if heat > 0 {
                    price_bucket(arena, &mut self.fields[team], index, heat);
                }
            }
        }
    }
}

/// What a sector full of believed enemies is worth to walk into, tempered by friends in it.
///
/// Saturating in the enemy count, because the odds stop being interesting: 1v3 is bad and 1v4 is
/// barely worse, so the price should flatten rather than keep climbing. Divided by friends for the
/// same reason in reverse - two squad-mates in a hot sector make it worth entering, and they do not
/// have to outnumber anybody for that to be true.
pub(crate) fn bucket_heat(believed: u32, friends: u32) -> u32 {
    if believed == 0 {
        return 0;
    }

    let raw = (BUCKET_STEP * believed).min(BUCKET_CAP);

    // Integer arithmetic on purpose: this feeds an integer cost, and a float here would make the
    // router's ties depend on rounding rules rather than on the map.
    raw * 2 / (2 + friends)
}

/// Adds a sector's heat to every free cell in it.
///
/// Flat, not a gradient: the point of the term is that *the whole third of the map* is where the
/// enemy is, so that a route which merely passes through it pays the same as one that ends there.
/// Adds rather than replaces, so the two terms stay separable: a cell in a hot sector that is also
/// in somebody's sights is dear for both reasons.
fn price_bucket(arena: &Arena, field: &mut [u32], index: usize, heat: u32) {
    let column = index as i32 % crate::agents::SECTOR_COLUMNS;
    let row = index as i32 / crate::agents::SECTOR_COLUMNS;

    let left = column * arena.width() / crate::agents::SECTOR_COLUMNS;
    let right = (column + 1) * arena.width() / crate::agents::SECTOR_COLUMNS;
    let top = row * arena.height() / crate::agents::SECTOR_ROWS;
    let bottom = (row + 1) * arena.height() / crate::agents::SECTOR_ROWS;

    for y in top.max(0)..bottom.min(arena.height()) {
        for x in left.max(0)..right.min(arena.width()) {
            if arena.is_wall(x, y) {
                continue;
            }

            if let Some(slot) = field.get_mut((y * arena.width() + x) as usize) {
                *slot = slot.saturating_add(heat);
            }
        }
    }
}

/// Marks every cell an enemy could shoot, priced by how close and how exposed it is.
///
/// Two cells of the same distance from the same enemy are not equally dangerous: the one with no
/// wall between them is a lane, the one behind a corner is a place to stand. That difference is the
/// entire reason this is a line-of-sight test and not a distance falloff.
fn price_around(arena: &Arena, field: &mut [u32], enemy: (i32, i32)) {
    let reach = crate::vision::RANGE;

    for y in (enemy.1 - reach).max(0)..=(enemy.1 + reach).min(arena.height() - 1) {
        for x in (enemy.0 - reach).max(0)..=(enemy.0 + reach).min(arena.width() - 1) {
            let cell = (x, y);
            let distance = Arena::distance(cell, enemy);

            if distance == 0 || distance > reach || !arena.is_free(x, y) {
                continue;
            }

            let price = match arena.has_line_of_sight(cell, enemy) {
                // In the open: close is worse than far, and both are worse than a wall.
                true => 2 + (reach - distance).max(0) as u32 / 3,
                // Cover is not immunity - the enemy may advance - but it is a step, not a walk.
                false => 1,
            };

            let index = (y * arena.width() + x) as usize;

            if let Some(slot) = field.get_mut(index) {
                *slot = (*slot + price).min(MAX_PENALTY);
            }
        }
    }
}

/// Rebuilds the price fields, if they are stale.
///
/// Runs on its own cadence rather than per decision: the field is a property of where the enemies
/// are, not of which agent is asking.
pub fn price_the_ground(
    arena: Res<Arena>,
    clock: Res<crate::CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    mut threat: ResMut<Threat>,
    agents: Query<(&Team, &Health, &Position, &cranium_core::memories::MemoryComponent), With<Agent>>,
    mut last: Local<u64>,
) {
    let now = crate::round_ticks(clock.tick(), epoch.0, &mut last);

    if threat.fits(&arena) && now.saturating_sub(*last) < REBUILD_TICKS {
        return;
    }

    *last = now;

    let sectors = (crate::agents::SECTOR_COLUMNS * crate::agents::SECTOR_ROWS) as usize;

    let mut known: [Vec<(i32, i32)>; 2] = [Vec::new(), Vec::new()];
    let mut friends: [Vec<u32>; 2] = [vec![0; sectors], vec![0; sectors]];

    for (team, health, position, memory) in agents.iter() {
        if !health.is_alive() {
            continue;
        }

        // Where our own people stand is not a belief: a squad knows its own dispositions.
        let sector = crate::agents::sector_of(position.cell(), arena.width(), arena.height());
        friends[team.0 as usize % 2][(sector.row * crate::agents::SECTOR_COLUMNS + sector.column) as usize] += 1;

        for (_, contact) in contacts(&memory.0, &clock) {
            let cell = contact.cell();
            let slot = &mut known[team.0 as usize % 2];

            if !slot.contains(&cell) {
                slot.push(cell);
            }
        }
    }

    threat.rebuild(&arena, known, friends);
}

#[cfg(test)]
mod test {
    use super::*;

    fn field(arena: &Arena, team: u8, enemy: (i32, i32)) -> Threat {
        let mut threat = Threat::default();
        let mut known: [Vec<(i32, i32)>; 2] = [Vec::new(), Vec::new()];
        known[team as usize] = vec![enemy];

        let empty = (crate::agents::SECTOR_COLUMNS * crate::agents::SECTOR_ROWS) as usize;

        threat.rebuild(arena, known, [vec![0; empty], vec![0; empty]]);
        threat
    }

    #[test]
    fn a_believed_enemy_prices_the_whole_sector_and_not_just_his_corner() {
        // The sector term is flat: a cell in the far corner of an enemy-held bucket is dearer than
        // the matching cell in a quiet bucket, even though nobody there can see it.
        let arena = Arena::new(54, 26);
        let threat = field(&arena, 0, (10, 5));

        let hot = threat.penalty(0, (16, 11));
        let cold = threat.penalty(0, (40, 11));

        assert!(threat.bucket(0, (16, 11)) > 0, "the corner is in the hot bucket");
        assert_eq!(threat.bucket(0, (40, 11)), 0, "the far side is not");
        assert!(hot > cold, "{hot} in the hot bucket, {cold} in the quiet one");
    }

    #[test]
    fn more_believed_enemies_make_a_sector_dearer_up_to_a_ceiling() {
        let arena = Arena::new(54, 26);

        let prices: Vec<u32> = (1..=5)
            .map(|count| {
                let mut threat = Threat::default();
                let mut known: [Vec<(i32, i32)>; 2] = [Vec::new(), Vec::new()];
                known[0] = vec![(10, 5); count as usize];

                let sectors = (crate::agents::SECTOR_COLUMNS * crate::agents::SECTOR_ROWS) as usize;

                threat.rebuild(&arena, known, [vec![0; sectors], vec![0; sectors]]);

                threat.bucket(0, (10, 5))
            })
            .collect();

        assert!(prices[0] < prices[1], "two enemies are worse than one");
        assert_eq!(prices[2], prices[3], "three and four are the same fight");
        assert_eq!(prices[3], prices[4], "and so are four and five");
        assert_eq!(prices[4], crate::threat::BUCKET_CAP);
    }

    #[test]
    fn friends_in_a_hot_sector_make_it_cheaper_but_not_free() {
        assert!(bucket_heat(3, 0) > bucket_heat(3, 1), "one friend helps");
        assert!(bucket_heat(3, 1) > bucket_heat(3, 2), "two help more");
        assert!(bucket_heat(3, 2) > 0, "and it is never free");
        assert_eq!(bucket_heat(0, 5), 0, "an empty sector is not a threat");
    }

    #[test]
    fn open_ground_near_an_enemy_is_the_dearer_part_of_the_field() {
        let arena = Arena::new(41, 41);
        let threat = field(&arena, 0, (20, 20));

        let close = threat.penalty(0, (21, 20));
        let far = threat.penalty(0, (20, 34));

        assert!(close > far, "{close} near, {far} far");
        assert!(far > 0, "even the far edge of his range is worse than nowhere");
    }

    #[test]
    fn a_cell_behind_a_wall_is_cheaper_than_the_same_cell_in_the_open() {
        let open = Arena::new(41, 41);

        let mut walled = Arena::new(41, 41);

        // A wall with no gap in it, between the enemy and the cell under test.
        for y in 0..41 {
            walled.set_wall(24, y);
        }

        let exposed = field(&open, 0, (20, 20)).penalty(0, (28, 20));
        let covered = field(&walled, 0, (20, 20)).penalty(0, (28, 20));

        assert!(covered < exposed, "{covered} behind the screen, {exposed} in the open");
    }

    #[test]
    fn a_team_pays_nothing_for_ground_nobody_has_looked_at() {
        let arena = Arena::new(41, 41);
        let mut threat = Threat::default();

        threat.rebuild(&arena, [Vec::new(), Vec::new()], [Vec::new(), Vec::new()]);

        assert_eq!(threat.penalty(0, (20, 20)), 0);
        assert_eq!(threat.penalty(1, (20, 20)), 0);
    }

    #[test]
    fn the_two_teams_get_their_own_prices() {
        let arena = Arena::new(41, 41);
        let threat = field(&arena, 0, (20, 20));

        assert!(threat.penalty(0, (22, 20)) > 0);
        assert_eq!(threat.penalty(1, (22, 20)), 0);
    }
}
