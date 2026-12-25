//! Round telemetry: the numbers that say whether the tactics are tactics.
//!
//! The demo can be watched, but not measured by eye. "The AI feels smarter" is not a result, and
//! a single glance cannot tell a flank from a coin toss. So a round keeps a small tally of what
//! tactics are supposed to change and prints it once at the end of the round:
//!
//! - **shots at the back**: shots taken at an enemy whose view cone did not contain the shooter,
//!   and how many of those came from directly behind. Cheap honest proxy for "is an ambush
//!   emerging, or is everyone just looking the wrong way" - two very different bugs that read
//!   identically on screen, which is why they are counted apart.
//! - **kills by arc**: `rear` (an ambush working) versus `unseen` (a target that could not see its
//!   killer from a legitimate angle - a Look problem, not a flank).
//! - **mates in the cone**: the fraction of squad-mate pairs where one is inside the other's cone.
//!   Covers each other's blind sides, or walks in a clump all facing the same wall.
//! - **cover**: the fraction of agent-ticks with at least one wall at the agent's side.
//! - **range**, **accuracy**, and the **pick mix** - a squad that always picks TakeCover is not
//!   fighting either.
//! - **contact and latency**: the tick an enemy first came into somebody's cone, the tick of the
//!   first shot, and how long on average an agent watched an enemy before firing at it. That last
//!   one separates a decision cadence that is too slow from tactics that are wrong: an agent that
//!   sees a target and fires twelve ticks later is not thinking, it is waiting its turn.
//!
//!   Contact is measured by vision, not by the sense stream. Reading `Perceived` was the obvious
//!   approach and it was wrong: messages written at the end of one round are still buffered when
//!   the next round's readers catch up, so every round after the first reported contact on tick
//!   one. Vision has no buffer to go stale.
//! - **sweep**: how many times a standing agent changes facing per hundred ticks. The direct
//!   measure of the wall-staring bug, and of whether a stationary agent is watching its sector or
//!   frozen at it.
//! - **kill arc histogram**: kills bucketed by where the shooter stood (front, side, rear) and
//!   whether the victim could see it. Six buckets, because the pattern matters: a fight that is
//!   all front-and-seen is a brawl, one that is all rear is ambush, and one that is side-and-unseen
//!   is an agent not watching its flanks.
//! - **look faults**: of the blind kills, how many were blind from a heading the victim could
//!   have been facing. A blind kill where *no* heading would have seen the shooter is a wall;
//!   one where some heading would is the agent looking the wrong way.
//!
//! # The sole-survivor problem
//!
//! Most rounds here end in a long 1v1 - two survivors on opposite sides of the map, neither
//! willing to cross open ground. Those ticks have no squad to measure, and left in a round average
//! they would quietly drown the tactical numbers in exactly the stretch where no tactics exist.
//! So squad metrics are counted only when a squad is present, and the line reports how much of the
//! round had none: `solo` is the share of agent-ticks with no living team-mate, and `cover` is
//! reported both overall and over partnered ticks only.
//!
//! # The flag
//!
//! Everything is behind the `telemetry` feature (on by default). The flag swaps the implementation
//! in [`on`] for the no-op one in [`off`] rather than being sprinkled through the call sites, so
//! turning it off costs nothing and changes no other file.

/// Which arc of a victim an attacker is standing in, as the victim would describe it.
///
/// The cone is wider than "in front", so this is not the same question as visibility: the side
/// arcs are inside the cone at close range and outside it further off. Counting them apart is what
/// lets a log say whether an agent was ambushed from behind or merely strafed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arc {
    #[default]
    Front,
    Side,
    Rear,
}

impl Arc {
    /// Index for the six-bucket kill histogram: arc first, then seen or unseen.
    #[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
    pub(crate) fn index(self) -> usize {
        match self {
            Arc::Front => 0,
            Arc::Side => 1,
            Arc::Rear => 2,
        }
    }
}

/// How one shot was aimed, as three facts the tactical numbers are built from.
///
/// Bundled rather than passed as three arguments: `shot` and `hit` both need all of them, and a
/// call site reading `aim.blind` says what it means in a way that `true` never does.
///
/// Compiled but unread when telemetry is off: `combat` fills it in, and only the reporting module
/// ever asks what it says.
#[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
pub struct Aim {
    /// Which arc of the victim the shooter stood in.
    pub arc: Arc,
    /// Whether the victim's view cone contained the shooter.
    pub blind: bool,
    /// Whether the victim could have seen the shooter from *some* other heading. Only meaningful
    /// for a kill, and only computed there: it costs four raycasts.
    pub look_fault: bool,
    /// Manhattan distance from the victim to the nearest living enemy at the moment of the shot.
    ///
    /// This is the charge metric. A death at knife range is a death where somebody closed - either
    /// the victim charged in, or the enemy walked onto him - and a squad that stops blundering into
    /// fire shows it here as the count falling. Everything else in the line measures how a death
    /// *looked* (arc, blind, range); this measures how close it was, which is the only one that
    /// separates "lost a firefight it chose" from "arrived at the muzzle".
    pub nearest_enemy: i32,
    /// Whether the victim was the one who closed the gap, rather than the killer.
    ///
    /// The brawl count cannot say who walked into whom, and that ambiguity is the whole question:
    /// if the dead agent was shot at knife range because *we* marched it there, the routing is at
    /// fault; if it was shot at knife range because the enemy walked onto it, nothing the routing
    /// does could have prevented it. Measured as movement over the last second: whichever side
    /// crossed more ground towards the other is the one that closed.
    pub closed_by_victim: bool,
}

/// How far back the approach comparison looks, in ticks.
///
/// One second, about six cells of walking: long enough to catch a charge across a room, short
/// enough that it is the fight that just happened rather than the march that led to it.
#[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
pub const APPROACH_TICKS: usize = 64;

/// How close a death has to be to count as a brawl, in Manhattan tiles.
///
/// Two, because that is knife range on this grid: a weapon reaches 16 and squads engage around 8,
/// so anything inside 2 is somebody who crossed the arena to be there.
#[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
pub const BRAWL_TILES: i32 = 2;

/// How many slots the per-agent scratch state covers. The demo spawns six agents; anything
/// larger simply goes unmeasured rather than panicking.
/// Compiled but unused when telemetry is off: the only reader is the reporting module.
#[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
pub(crate) const SLOTS: usize = 8;

/// Which arc `attacker` sits in from `victim_facing`, one cell at a time.
pub(crate) fn arc_of(victim_facing: crate::grid::Dir, to_attacker: crate::grid::Dir) -> Arc {
    if to_attacker == victim_facing {
        Arc::Front
    } else if to_attacker == victim_facing.opposite() {
        Arc::Rear
    } else {
        Arc::Side
    }
}

/// Whether a round has stopped being a squad fight.
///
/// True once no team has more than one agent left: the 1v1 tail, where cover and mutual support
/// have nothing to measure. Pure so it can be tested without an arena or an app.
#[cfg_attr(not(feature = "telemetry"), allow(dead_code))]
pub fn last_stand(alive_per_team: &[usize]) -> bool {
    alive_per_team.iter().all(|alive| *alive <= 1)
}

#[cfg(feature = "telemetry")]
mod on;

#[cfg(feature = "telemetry")]
pub use on::*;

#[cfg(not(feature = "telemetry"))]
mod off;

#[cfg(not(feature = "telemetry"))]
pub use off::*;

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn an_attacker_in_front_is_in_the_front_arc() {
        assert_eq!(arc_of(crate::grid::Dir::North, crate::grid::Dir::North), Arc::Front);
    }

    #[test]
    fn an_attacker_behind_is_in_the_rear_arc() {
        use crate::grid::Dir;

        assert_eq!(arc_of(Dir::North, Dir::South), Arc::Rear);
        assert_eq!(arc_of(Dir::East, Dir::West), Arc::Rear);
    }

    #[test]
    fn an_attacker_to_the_side_is_in_neither() {
        use crate::grid::Dir;

        assert_eq!(arc_of(Dir::North, Dir::East), Arc::Side);
        assert_eq!(arc_of(Dir::North, Dir::West), Arc::Side);
    }

    #[test]
    fn every_arc_has_its_own_histogram_row() {
        // A collision here would silently merge two buckets of the kill histogram, and the merged
        // bucket would still add up to the right total - the kind of bug that looks like data.
        use crate::grid::Dir;

        assert_eq!(Arc::Front.index(), 0);
        assert_eq!(Arc::Side.index(), 1);
        assert_eq!(Arc::Rear.index(), 2);

        // And the arcs the histogram rows stand for really are the ones `arc_of` returns.
        assert_eq!(arc_of(Dir::North, Dir::North).index(), 0);
        assert_eq!(arc_of(Dir::North, Dir::East).index(), 1);
        assert_eq!(arc_of(Dir::North, Dir::South).index(), 2);
    }

    #[test]
    fn a_squad_fight_is_not_a_last_stand() {
        assert!(!last_stand(&[3, 2]));
        assert!(!last_stand(&[1, 2]));
    }

    #[test]
    fn one_each_left_is_a_last_stand() {
        assert!(last_stand(&[1, 1]));
        assert!(last_stand(&[1, 0]));
        assert!(last_stand(&[0, 0]));
    }
}
