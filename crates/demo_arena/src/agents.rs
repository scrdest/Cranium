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

/// An agent's identity for the length of a round, minted from the roster.
///
/// `Entity` is not an identity the rules may read. Its index comes off a free list, so the same
/// agent in the same round can be `Entity(463)` in one run and `Entity(462)` in the next - the
/// numbering depends on how many entities the *previous* rounds churned through. Anything that
/// breaks a tie or fixes an order by entity index therefore orders the two runs differently, and
/// the simulation drifts for reasons that have nothing to do with the game.
///
/// A `Slot` is minted from the roster instead: same seed, same roster, same slots, in every run.
/// It is the third identity in the stack, next to the host's and Cranium's, and it is the only one
/// the demo's rules are allowed to sort by.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Reflect)]
pub struct Slot(pub u8);

/// The roster a run starts from: which team, and how many agents it gets.
pub struct TeamSetup {
    pub team: u8,
    pub agents: usize,
}

/// Spawns the roster and returns the cells it used.
/// 
/// Placement is by sector, not by rejection sampling across the whole arena: each team gets a home
/// sector, its members spawn in it or next to it, and the two homes are kept at least two sectors
/// apart so the squads start out of sight of each other. Spawning everyone anywhere - which is what
/// this used to do - put the two teams in contact on tick one often enough that "time to first
/// contact" was a constant and the rounds opened with a shot at t2.
pub fn spawn_teams(
    commands: &mut Commands,
    setup: &[TeamSetup],
    arena: &Arena,
    rng: &mut Rng,
    menus: &crate::brain::TeamActions,
) -> Vec<(i32, i32)> {
    let mut taken: Vec<(i32, i32)> = Vec::new();

    // Slots are handed out in roster order and never reused within a round: agent 0 is the first
    // name on the first team, in every run of that seed.
    let mut next_slot: u8 = 0;

    // Home sectors, drawn once for the whole roster: a team's agents all place against the same
    // sector, which is what makes them start as a squad rather than as six samples of the map.
    let homes = choose_homes(rng, setup.len());

    // One agent per team starts on point, named before the round begins rather than elected on the
    // first tick. Left unelected, all six agents pick ClaimPoint on the same decision and five of
    // them spend a pick learning they lost the race - a visible stutter at the start of every round.
    // The Action still exists for what happens next: when this one dies, somebody has to take over.
    let mut point_man_placed: Vec<u8> = Vec::new();

    for (index, entry) in setup.iter().enumerate() {
        let home = homes[index];

        for _ in 0..entry.agents {
            let cell = match place_agent(arena, rng, &taken, home) {
                Some(cell) => cell,
                // A crowded corner is not an error worth failing on: stop adding agents.
                None => return taken,
            };

            taken.push(cell);

            // Spawned looking at the middle of the arena: whichever way two teams start, they
            // start looking at each other rather than at the back wall.
            let facing = Facing(Dir::toward(cell, (arena.width() / 2, arena.height() / 2)));

            let slot = Slot(next_slot);

            next_slot += 1;

            let mut spawned = commands.spawn((
                Agent,
                slot,
                // Expired from the start: an agent with nothing to watch turns with its step,
                // which is the ordinary rule. Attaching the component up front rather than
                // inserting it when an Action asks avoids both a deferred command and the
                // archetype churn of adding and removing it all round.
                crate::brain::LookAt { cell: (0, 0), until: 0 },
                // Zeroed at spawn rather than inserted on first sighting: the count is what makes
                // "this agent just learned something" visible as a change, and an agent that
                // starts without the component would report a change on its first tick.
                crate::brain::KnownEnemies(0),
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
                // The pawn's own menu. The intrinsic Actions come from here - from the thing
                // that is doing the fighting - and the world's SmartObjects add to it. Which
                // key a team gets is a resource, so reds and blues can be run on different
                // menus in the same round.
                crate::brain::pawn_menu(&menus.teams[entry.team as usize % 2]),
                // Hysteresis lives in core, but the buffer is the host's to write: core never
                // touches it, so an AI with no host wiring simply has no hysteresis.
                cranium_core::hysteresis::ActionHistory::new(),
            ));

            if !point_man_placed.contains(&entry.team) {
                point_man_placed.push(entry.team);
                spawned.insert(crate::brain::PointMan);
            }

        }
    }

    taken
}

/// How the arena is sliced for spawn placement: three columns, two rows.
///
/// Six sectors for six agents, which is the point: a sector is big enough to hold a squad and far
/// enough from its neighbour that two teams in non-adjacent sectors cannot see each other on tick
/// zero. The map is ~40x30, so a sector is ~13x15 cells against a 12-cell view cone - at that size
/// a sector is not a spawn hint, it is real separation.
pub const SECTOR_COLUMNS: i32 = 3;
pub const SECTOR_ROWS: i32 = 2;

/// One block of the spawn grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sector {
    pub column: i32,
    pub row: i32,
}

impl Sector {
    /// Chebyshev distance to another sector, in sector units.
    pub fn distance(self, other: Sector) -> i32 {
        (self.column - other.column).abs().max((self.row - other.row).abs())
    }
}

/// Which sector a cell belongs to.
///
/// Pure and dimension-taking rather than `&Arena`, so the mapping can be tested at the edges of a
/// map that is not on screen: an off-by-one here puts half a squad in the wrong bucket.
pub(crate) fn sector_of(cell: (i32, i32), width: i32, height: i32) -> Sector {
    let column = (cell.0.max(0) * SECTOR_COLUMNS / width.max(1)).min(SECTOR_COLUMNS - 1);
    let row = (cell.1.max(0) * SECTOR_ROWS / height.max(1)).min(SECTOR_ROWS - 1);

    Sector { column, row }
}

/// Every sector of the grid.
pub(crate) fn sectors() -> Vec<Sector> {
    let mut all = Vec::new();

    for row in 0..SECTOR_ROWS {
        for column in 0..SECTOR_COLUMNS {
            all.push(Sector { column, row });
        }
    }

    all
}

/// Picks a home sector per team, as far apart as the grid allows.
///
/// Two teams want a sector distance of at least two: adjacent sectors share an edge or a corner,
/// and a squad spawned across a corner is in contact before the first decision is made.
///
/// Enumerated rather than drawn team by team. The first version picked a sector for team 0 and
/// then searched for a second far enough away - which fails whenever team 0 draws the middle
/// column, because on a 3x2 grid *no* sector is two away from column 1. It then fell back to
/// "merely distinct", so a quarter of rounds started with the squads side by side. Choosing from
/// whole sets that already satisfy the constraint removes that failure mode entirely.
pub fn choose_homes(rng: &mut Rng, teams: usize) -> Vec<Sector> {
    let all = sectors();

    let mut sets: Vec<Vec<Sector>> = Vec::new();
    collect_sets(&all, teams, 0, &mut Vec::new(), &mut sets, 2);

    // A grid too small for the strict rule gets distinct sectors: worse, but a spawn point that
    // exists beats a squad that does not.
    if sets.is_empty() {
        collect_sets(&all, teams, 0, &mut Vec::new(), &mut sets, 1);
    }

    if sets.is_empty() {
        // More teams than sectors: they double up rather than going unspawned.
        return (0..teams).map(|team| all[team % all.len()]).collect();
    }

    let mut homes = sets[rng.below(sets.len() as u64) as usize].clone();

    // Shuffle, so the corner that is "team 0's" is not always the same corner.
    for index in (1..homes.len()).rev() {
        let other = rng.below(index as u64 + 1) as usize;

        homes.swap(index, other);
    }

    homes
}

/// Collects every set of `teams` distinct sectors at least `minimum` apart, pairwise.
fn collect_sets(
    all: &[Sector],
    teams: usize,
    from: usize,
    current: &mut Vec<Sector>,
    sets: &mut Vec<Vec<Sector>>,
    minimum: i32,
) {
    if current.len() == teams {
        sets.push(current.clone());

        return;
    }

    // Not enough sectors left to finish the set.
    if all.len() - from < teams - current.len() {
        return;
    }

    for index in from..all.len() {
        let candidate = all[index];

        if current.iter().any(|home| home.distance(candidate) < minimum) {
            continue;
        }

        current.push(candidate);
        collect_sets(all, teams, index + 1, current, sets, minimum);
        current.pop();
    }
}

/// The sectors a team may spawn in, best first: its own, then the neighbours.
///
/// "Same or adjacent" is the requirement - a squad is a squad because its members start near each
/// other - and the order is what makes it a preference rather than a rule, so one crowded sector
/// cannot strand an agent on its own.
pub fn spawn_sectors(home: Sector) -> Vec<Sector> {
    let mut ordered = vec![home];

    for row in (home.row - 1)..=(home.row + 1) {
        for column in (home.column - 1)..=(home.column + 1) {
            if !(0..SECTOR_ROWS).contains(&row) || !(0..SECTOR_COLUMNS).contains(&column) {
                continue;
            }

            let sector = Sector { column, row };

            if sector != home && sector.distance(home) <= 1 {
                ordered.push(sector);
            }
        }
    }

    ordered
}

/// The free interior cells of one sector.
pub(crate) fn sector_cells(arena: &Arena, sector: Sector) -> Vec<(i32, i32)> {
    let mut cells = Vec::new();

    for y in 1..(arena.height() - 1) {
        for x in 1..(arena.width() - 1) {
            if !arena.is_free(x, y) {
                continue;
            }

            if sector_of((x, y), arena.width(), arena.height()) == sector {
                cells.push((x, y));
            }
        }
    }

    cells
}

/// Picks a free cell from `cells` at least `separation` from every taken cell.
///
/// Strict: a crowded candidate is not returned, so the caller decides whether to relax the
/// separation, look in another sector, or give up. The earlier version returned a crowded fallback
/// from inside the loop, which quietly turned "spawn them apart" into "spawn them anywhere" the
/// moment a sector filled up.
fn find_free_cell(
    rng: &mut Rng,
    taken: &[(i32, i32)],
    cells: &[(i32, i32)],
    separation: i32,
) -> Option<(i32, i32)> {
    const ATTEMPTS: usize = 256;

    if cells.is_empty() {
        return None;
    }

    for _ in 0..ATTEMPTS {
        let cell = cells[rng.below(cells.len() as u64) as usize];

        if taken.iter().all(|other| Arena::distance(*other, cell) >= separation) {
            return Some(cell);
        }
    }

    None
}

/// Picks a cell for one agent: its team's sector first, then the neighbours, then nothing.
///
/// The three passes are the preference order written as code - spaced out in the home sector,
/// then spaced out in a neighbouring sector, then merely not on top of someone. Returning `None`
/// means the squad is short a man rather than the arena being short of a spawn.
pub fn place_agent(arena: &Arena, rng: &mut Rng, taken: &[(i32, i32)], home: Sector) -> Option<(i32, i32)> {
    const SEPARATION: i32 = 4;

    let groups: Vec<Vec<(i32, i32)>> = spawn_sectors(home)
        .into_iter()
        .map(|sector| sector_cells(arena, sector))
        .collect();

    for separation in [SEPARATION, 1] {
        for group in groups.iter() {
            if let Some(cell) = find_free_cell(rng, taken, group, separation) {
                return Some(cell);
            }
        }
    }

    None
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn corners_of_the_map_land_in_the_corner_sectors() {
        // A 40x30 map: columns are 0..13, 13..26, 26..40 and rows are 0..15, 15..30.
        assert_eq!(sector_of((0, 0), 40, 30), Sector { column: 0, row: 0 });
        assert_eq!(sector_of((39, 29), 40, 30), Sector { column: 2, row: 1 });
        assert_eq!(sector_of((12, 14), 40, 30), Sector { column: 0, row: 0 });
        // 40/3 is not a whole number, so column 1 starts at x=14 rather than x=13.
        assert_eq!(sector_of((13, 14), 40, 30), Sector { column: 0, row: 0 });
        assert_eq!(sector_of((14, 15), 40, 30), Sector { column: 1, row: 1 });
    }

    #[test]
    fn every_cell_of_the_map_lands_in_some_sector() {
        // The mapping has to partition the map: a cell that maps outside the grid would be a
        // spawn point nobody can place against.
        for y in 0..30 {
            for x in 0..40 {
                let sector = sector_of((x, y), 40, 30);

                assert!((0..SECTOR_COLUMNS).contains(&sector.column));
                assert!((0..SECTOR_ROWS).contains(&sector.row));
            }
        }
    }

    #[test]
    fn the_squads_start_out_of_sight_of_each_other() {
        // The spawn layout and the view cone are one decision, split across two files: homes are at
        // least two sectors apart, and that has to mean *further than the cone reaches* or the
        // squads open every round in contact with each other. Widening the cone without widening
        // the map is exactly how that guarantee gets broken silently.
        let width = crate::ARENA_WIDTH;
        let column = width / SECTOR_COLUMNS;

        let nearest = (2 * column) - (column - 1);

        assert!(
            nearest > crate::vision::RANGE,
            "sectors are {column} cells wide, so opposing homes are {nearest} cells apart - inside a {}-cell cone",
            crate::vision::RANGE
        );
    }

    #[test]
    fn the_two_teams_never_get_adjacent_sectors() {
        // Adjacent sectors share an edge or a corner, which is how two squads end up in contact
        // on tick one. Every seed has to keep them apart, not just the lucky ones.
        for seed in 0..256 {
            let mut rng = Rng::new(seed + 1);
            let homes = choose_homes(&mut rng, 2);

            assert_eq!(homes.len(), 2);
            assert!(homes[0].distance(homes[1]) >= 2, "seed {seed} put homes at {:?}", homes);
        }
    }

    #[test]
    fn a_team_may_spawn_beside_its_home_and_nowhere_else() {
        let home = Sector { column: 1, row: 0 };
        let sectors = spawn_sectors(home);

        assert_eq!(sectors[0], home);

        for sector in sectors.iter() {
            assert!(sector.distance(home) <= 1);
        }

        // Its own sector plus all four neighbours that exist on a 3x2 grid - five neighbours
        // would mean it had wandered out of the "same or adjacent" rule.
        assert_eq!(sectors.len(), 6);

        let mut unique = sectors.clone();
        unique.sort_by_key(|sector| (sector.column, sector.row));
        unique.dedup();

        assert_eq!(unique.len(), sectors.len());
    }

    #[test]
    fn a_squad_lands_in_its_own_sector_when_there_is_room() {
        // The happy path: a mostly clear arena, three agents, all of them in the home sector -
        // not merely somewhere legal.
        let mut rng = Rng::new(7);
        let arena = crate::grid::generate(40, 30, 6, &mut Rng::new(11));
        let home = Sector { column: 0, row: 0 };

        let mut taken = Vec::new();

        for _ in 0..3 {
            let cell = place_agent(&arena, &mut rng, &taken, home).expect("room to spawn");

            assert_eq!(sector_of(cell, 40, 30), home);

            taken.push(cell);
        }
    }

    #[test]
    fn teammates_are_spawned_apart_from_each_other() {
        let mut rng = Rng::new(3);
        let arena = crate::grid::generate(40, 30, 6, &mut Rng::new(5));
        let home = Sector { column: 2, row: 1 };

        let mut taken = Vec::new();

        for _ in 0..3 {
            let cell = place_agent(&arena, &mut rng, &taken, home).expect("room to spawn");

            assert!(taken.iter().all(|other| Arena::distance(*other, cell) >= 4));

            taken.push(cell);
        }
    }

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
