/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Cover: what a cell is worth as a place to stand, and how an agent learns about it.
//!
//! The shape of this module is the point of the demo's movement AI:
//!
//! 1. A scan looks at the cells this agent can see and remembers the ones with a sheltering
//!    side. They go into the agent's own `Memory`, not a global list - an agent that has not
//!    looked does not know, the same rule as enemies.
//! 2. A `ContextFetcher` turns every remembered candidate into one `Context`. A candidate is not
//!    "the thing to walk to" in some special sense; it is one more thing the loop may pick.
//! 3. `Consideration`s score each candidate: how far it is, how close it leaves the agent to the
//!    enemy it is worried about, and whether that enemy could see it.
//! 4. The winner reaches the router as a cell to walk towards.
//!
//! That is why combat movement here is not a pathfinder that picks a goal and commits. The agent
//! picks a defensible place near where it wants to be, walks towards it, and the next decision -
//! half a second later - picks again from what it can see by then.

use bevy::prelude::*;

use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs};
use cranium_core::clock::CraniumClock;
use cranium_core::considerations::{AcceptsConsiderationRegistrations, ConsiderationInputs};
use cranium_core::context::Context;
use cranium_core::context_fetchers::{AcceptsContextFetcherRegistrations, ContextFetcherInputs};
use cranium_core::memories::{
    Memory, MemoryComponent, MemorySlot, MemorySlotMarker, MemoryTick, MemoryTtl, RegisterMemorySlot,
};
use std::borrow::Cow;
use cranium_core::reflectmap::{ReflectMap, ReflectMapTypeMarker, RegisterReflectMapMarker};
use cranium_core::types::{ReflectMapKey, ThreadSafeRef};

use crate::agents::{Agent, Facing, Position, Weapon};
use crate::brain::{TargetMarker, TARGET_KEY};
use crate::grid::Arena;
use crate::hive::{self, TeamHive};
use crate::vision;

pub(crate) const CONSIDERATION_COVER_DISTANCE: &str = "arena::CoverDistance";
pub(crate) const CONSIDERATION_APPROACH: &str = "arena::Approach";
pub(crate) const CONSIDERATION_COVER_EXPOSURE: &str = "arena::CoverExposure";
pub(crate) const CONSIDERATION_STALE_COVER: &str = "arena::StaleCover";
pub(crate) const CONSIDERATION_FAR_ENOUGH: &str = "arena::FarEnough";
pub(crate) const FETCHER_COVER: &str = "arena::CoverCandidates";

/// How long a remembered cover cell stays worth walking to.
///
/// Long, because walls do not move: a cell stays good cover until the arena does, and the arena
/// only changes between rounds. What expires is the pairing with an enemy, and that is rescored
/// on every decision anyway.
pub(crate) const COVER_TTL: u64 = 30 * crate::hive::TICKS_PER_SECOND;

/// How often the scan runs, in seconds.
///
/// Not every frame: cover does not move, and the scan costs a line-of-sight test per visible
/// cover cell per agent. Four times a second is faster than anyone can walk out of a room.
///
/// How many ticks between cover scans. A quarter second at 64 ticks to the second.
///
/// Ticks rather than seconds: a wall-clock scan rate makes what an agent knows a property of the
/// frame rate, and a seed that does not pin what an agent knows does not pin the round.
const SCAN_PERIOD_TICKS: u64 = 16;

/// How many candidates the fetcher offers the decision loop.
///
/// Every remembered candidate would be a `Context` each, and each `Context` a row of
/// considerations. Sixteen rather than six: the nearest cells are the ones the agent is
/// standing among, and a search that may not look at anything within four cells needs the ones
/// beyond them to still be in the list.
const CONTEXT_CAP: usize = 16;

/// How many remembered enemies the exposure test looks at.
///
/// A raycast per enemy per candidate is the one place this design could get expensive, and the
/// nearest few are the ones that can actually shoot.
const EXPOSURE_ENEMIES: usize = 3;

/// The key a candidate's cell is carried under, beside the target.
pub(crate) const COVER_KEY: &str = "cover";

/// One cell this agent has noticed, and the sides of it that are backed by a wall.
#[derive(Debug, Clone, Copy, Reflect)]
pub struct CoverCandidate {
    pub x: i32,
    pub y: i32,
    /// One bit per `Dir` that has a wall on it: what this cell covers from.
    pub mask: u8,
    pub seen: u64,
}

impl CoverCandidate {
    pub fn cell(&self) -> (i32, i32) {
        (self.x, self.y)
    }
}

/// The slot a remembered cover cell lives in: one slot per cell.
#[derive(TypePath)]
pub struct CoverSlot;

impl ReflectMapTypeMarker for CoverSlot {
    type Value = MemorySlot<CoverCandidate>;
    const NAME: &'static str = "arena::CoverSlot";
}

impl MemorySlotMarker for CoverSlot {
    type Base = CoverCandidate;
}

/// A cover cell this agent has actually stood on.
///
/// A second slot rather than a longer TTL on the first: the scan refreshes what it can see with
/// the short TTL, so a visited cell would drop back to "seen a moment ago" the next time the
/// agent looked at it. Splitting the slots keeps the two facts separate - "I can see it" and "I
/// have stood there" - which is also why the recall survives walking away from the wall.
#[derive(TypePath)]
pub struct RecentCoverSlot;

impl ReflectMapTypeMarker for RecentCoverSlot {
    type Value = MemorySlot<CoverCandidate>;
    const NAME: &'static str = "arena::RecentCoverSlot";
}

impl MemorySlotMarker for RecentCoverSlot {
    type Base = CoverCandidate;
}

/// How long a cover cell the agent has occupied stays recalled.
const RECENT_COVER_TTL: u64 = 120 * crate::hive::TICKS_PER_SECOND;

/// The ring slots the occupied cells live in: `[0]` is the newest.
///
/// Four, not two. A ring of two only remembers the last two places, and a round trip usually
/// passes through at least one more cover target on the way back - so by the time the agent
/// returns to A, A has fallen out of memory and nothing can notice the loop. Four covers a bounce
/// with a stop in between, and is still cheap enough to be a memory rather than a map.
const RECENT_KEYS: [&str; 4] = ["recent:0", "recent:1", "recent:2", "recent:3"];

/// The memory key for a cell.
pub(crate) fn cover_key(cell: (i32, i32)) -> ReflectMapKey {
    std::borrow::Cow::Owned(format!("cover:{},{}", cell.0, cell.1))
}

/// Files the cell an agent has just occupied, keeping the newest two.
///
/// A ring of two slots rather than a growing list: an agent needs the last defensible place it
/// stood and maybe the one before it, and a longer history would just be a worse map.
pub fn remember_visited(memory: &Memory, cell: (i32, i32), mask: u8, tick: u64) {
    let now = MemoryTick(tick);

    // Shift first, so the newest observation is always in `[0]` and the third one falls off.
    for slot in (1..RECENT_KEYS.len()).rev() {
        let Some(previous) =
            memory.read::<RecentCoverSlot>(Cow::Borrowed(RECENT_KEYS[slot - 1]), now)
        else {
            continue;
        };

        memory.write::<RecentCoverSlot>(
            Cow::Borrowed(RECENT_KEYS[slot]),
            previous,
            MemoryTtl(RECENT_COVER_TTL),
            now,
        );
    }

    memory.write::<RecentCoverSlot>(
        Cow::Borrowed(RECENT_KEYS[0]),
        CoverCandidate { x: cell.0, y: cell.1, mask, seen: tick },
        MemoryTtl(RECENT_COVER_TTL),
        now,
    );
}

/// Every cover cell this agent remembers, whether it saw it or stood on it.
pub fn candidates(memory: &Memory, clock: &CraniumClock) -> Vec<CoverCandidate> {
    let now = MemoryTick(clock.tick());

    let seen = memory
        .keys::<CoverSlot>()
        .into_iter()
        .filter_map(|key| memory.read::<CoverSlot>(key, now));

    let visited = memory
        .keys::<RecentCoverSlot>()
        .into_iter()
        .filter_map(|key| memory.read::<RecentCoverSlot>(key, now));

    let mut all: Vec<CoverCandidate> = seen.chain(visited).collect();

    // One entry per cell: the fresher of the two observations wins.
    all.sort_by_key(|candidate| (candidate.cell(), std::cmp::Reverse(candidate.seen)));
    all.dedup_by_key(|candidate| candidate.cell());

    all
}

/// Looks over what this agent can see and files the cover cells in its own memory.
///
/// Gated on vision for the same reason the enemy scan is: a wall around a corner is not a place
/// the agent knows it can stand, and an agent that walks to cover it has never seen is cheating.
pub fn scan_cover(
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    hive: Res<TeamHive>,
    epoch: Res<crate::RoundEpoch>,
    agents: Query<(&Position, &Facing, &MemoryComponent), With<Agent>>,
    mut last: Local<u64>,
) {
    let now = crate::round_ticks(clock.tick(), epoch.0, &mut last);

    if now.saturating_sub(*last) < SCAN_PERIOD_TICKS {
        return;
    }

    *last = now;

    let tick = clock.tick();
    let cells = arena.cover_cells();

    for (position, facing, memory) in agents.iter() {
        let eye = position.cell();

        for (cell, mask) in cells.iter() {
            if Arena::distance(eye, *cell) > vision::RANGE {
                continue;
            }

            if !vision::sees(&arena, eye, facing.0, *cell) {
                continue;
            }

            hive.remember_cover(&memory.0, CoverCandidate { x: cell.0, y: cell.1, mask: *mask, seen: tick }, tick);
        }
    }
}

/// One `Context` per remembered candidate, paired with the enemy it would shelter from.
///
/// The pairing is the newest enemy this agent knows about: cover is only meaningful against a
/// threat, and scoring a cell against a stale report is scoring it against a rumour.
fn cover_contexts(
    inputs: ContextFetcherInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
    agents: Query<&Position, With<Agent>>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let Ok(memory) = memories.get(ai) else {
        return Vec::new();
    };

    let Ok(position) = agents.get(ai) else {
        return Vec::new();
    };

    let Some((enemy, _contact)) = hive::contacts(&memory.0, &clock)
        .into_iter()
        .max_by_key(|(_, contact)| contact.tick)
    else {
        return Vec::new();
    };

    let mut remembered = candidates(&memory.0, &clock);

    // A cell the agent is already on, or a step from, is not somewhere to walk to. Arrival is
    // `distance <= 1` everywhere in the router, so offering one is offering a walk that ends
    // before it starts - and the remembered cells include the one the agent is standing on, so
    // Search kept answering "go there" about its own feet: the pick landed, the walk was over
    // the moment it was planned, and the agent stood still until it decided the same thing again.
    let here = position.cell();
    remembered.retain(|candidate| Arena::distance(here, candidate.cell()) > 1);

    // Nearest first, so the cap keeps the options that are actually reachable.
    remembered.sort_by_key(|candidate| Arena::distance(position.cell(), candidate.cell()));
    remembered.truncate(CONTEXT_CAP);

    remembered
        .into_iter()
        .map(|candidate| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), enemy);
            map.insert::<CellMarker>(COVER_KEY.into(), pack(candidate.cell()));

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// Marks a `Context` entry holding a packed cell.
///
/// A second marker beside `TargetMarker` is the argument for a heterogeneous context map: the
/// same `Context` carries both a thing to hide from and a place to hide at, and neither needed a
/// new `Context` type to exist.
#[derive(TypePath)]
pub struct CellMarker;

impl ReflectMapTypeMarker for CellMarker {
    type Value = u32;
    const NAME: &'static str = "ArenaCell";
}

/// Packs a cell into one number, for the slot above.
///
/// Shared with `waypoints`, which needs the same trick for the same reason: a Context slot has to
/// hold a place, and there is no `(i32, i32)` marker.
pub(crate) fn pack(cell: (i32, i32)) -> u32 {
    ((cell.0 as u32 & 0xFFFF) << 16) | (cell.1 as u32 & 0xFFFF)
}

pub(crate) fn unpack(packed: u32) -> (i32, i32) {
    (((packed >> 16) & 0xFFFF) as i32, (packed & 0xFFFF) as i32)
}

/// How far the agent has to walk to stand on this candidate.
fn cover_distance(inputs: ConsiderationInputs, agents: Query<&Position, With<Agent>>) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let here = agents.get(ai).ok()?.cell();
    let there = unpack(*ctx.map.get::<CellMarker>(COVER_KEY.into())?);

    Some(Arena::distance(here, there) as f32)
}

/// How close the candidate leaves the agent to the enemy it is worried about.
///
/// Raw cells again; the curve lives in the ActionSet. This is the "move towards the goal, not to
/// it" half of the idea: a cover cell twenty cells from the fight scores worse than one four
/// cells away with a wall on the enemy's side.
fn approach(
    inputs: ConsiderationInputs,
    agents: Query<&Position, With<Agent>>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let candidate = unpack(*ctx.map.get::<CellMarker>(COVER_KEY.into())?);
    let target = *ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    // The enemy may be dead by now, which makes the handle useless but the memory still knows
    // where it was last seen - and a dead enemy's last position is still where the fight was.
    let enemy_cell = match agents.get(target) {
        Ok(position) => position.cell(),
        Err(_) => {
            let memory = memories.get(ai).ok()?;

            hive::contacts(&memory.0, &clock)
                .into_iter()
                .find(|(entity, _)| *entity == target)?
                .1
                .cell()
        }
    };

    Some(Arena::distance(candidate, enemy_cell) as f32)
}

/// How close a candidate may be before walking to it is not a search.
///
/// Four cells: a step or two and a turn. A "search" that ends four cells from where it started
/// has not looked anywhere. A candidate inside this radius is not a place to go, whatever else
/// is good about it.
const FAR_ENOUGH_MIN: f32 = 4.;

/// How many more cells it takes to reach a full score.
///
/// The gate is the point of the consideration; the ramp above it is only so the Action prefers
/// the far end of what it is offered over the near edge of it, instead of all legal candidates
/// scoring the same.
const FAR_ENOUGH_RAMP: f32 = 2.;

/// Scores a candidate on being somewhere else.
///
/// Zero inside `FAR_ENOUGH_MIN` cells of where the agent stands, one from
/// `FAR_ENOUGH_MIN + FAR_ENOUGH_RAMP` (six) out. Without it a search is a walk between whichever two
/// remembered cells score best - A, then B three cells away, then A again - because each is the
/// best cover near the contact and nothing says a search has to go anywhere. Shuffling between
/// two points is not looking for anything, and that is the behaviour this is here to forbid.
fn far_enough(
    inputs: ConsiderationInputs,
    agents: Query<&Position, With<Agent>>,
    histories: Query<&cranium_core::hysteresis::ActionHistory>,
) -> Option<f32> {
    let (ai, _pawn, context, action, _params) = inputs.0;

    let candidate = unpack(*context.map.get::<CellMarker>(COVER_KEY.into())?);
    let here = agents.get(ai).ok()?.cell();

    // The cell already being walked to is exempt: it was legal when it was chosen, and closing
    // to within four cells of it is the walk succeeding, not the walk becoming pointless.
    if let Ok(history) = histories.get(ai) {
        if history.incumbent().is_some_and(|incumbent| {
            incumbent.action == action.id
                && cranium_core::hysteresis::same_context(&incumbent.context, &context)
        }) {
            return Some(1.);
        }
    }

    let distance = Arena::distance(here, candidate) as f32;

    Some(((distance - FAR_ENOUGH_MIN) / FAR_ENOUGH_RAMP).clamp(0., 1.))
}

/// How close a candidate has to be to a cell the agent has recently occupied to count as going
/// back.
///
/// One cell, because the ring already holds the exact cells stood on: a neighbour is a different
/// position taken up, not a retreat to the same one.
const STALE_COVER_RADIUS: i32 = 1;

/// The multiplier a just-vacated cell is scored with.
///
/// Not zero: hugging the wall you came from is sometimes the right answer - it is cover, and it is
/// known - so this only has to be low enough that anything comparable wins.
const STALE_COVER_PENALTY: f32 = 0.25;

/// Penalises falling back to the cover cell this agent just left.
///
/// Two defensible cells and no reason to prefer either is how an agent ends up walking A to B and
/// B to A until one of them wins the fight by accident. The ring in `RecentCoverSlot` already
/// remembers where the agent has stood, so this reads it rather than growing a second memory, and
/// returns the penalty only for cells the agent has actually occupied - a cell merely *seen* is
/// still fair game, which keeps the scan's output useful.
fn stale_cover(
    inputs: ConsiderationInputs,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let candidate = unpack(*ctx.map.get::<CellMarker>(COVER_KEY.into())?);

    let memory = memories.get(ai).ok()?;
    let now = MemoryTick(clock.tick());

    for key in RECENT_KEYS {
        let Some(visited) = memory.0.read::<RecentCoverSlot>(Cow::Borrowed(key), now) else {
            continue;
        };

        if Arena::distance(candidate, visited.cell()) <= STALE_COVER_RADIUS {
            return Some(STALE_COVER_PENALTY);
        }
    }

    Some(1.)
}

/// How hidden a candidate is from the enemies this agent knows about.
///
/// One is fully covered, zero is standing in the open in front of all of them. A candidate counts
/// as exposed when an enemy has a clear line to it *and* is within that enemy's weapon range -
/// the same two tests the shooting code uses, so "this cell is safe" and "that shot would have
/// hit me" cannot disagree. An enemy who cannot shoot that far is not a reason to call a cell
/// exposed: in a duel at sixteen cells every cell behind the agent is out of range of the
/// shooter, and that is cover, not exposure.
fn cover_exposure(
    inputs: ConsiderationInputs,
    arena: Res<Arena>,
    memories: Query<&MemoryComponent>,
    clock: Res<CraniumClock>,
    agents: Query<(&Position, &Weapon), With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let candidate = unpack(*ctx.map.get::<CellMarker>(COVER_KEY.into())?);

    let memory = memories.get(ai).ok()?;

    let mut threats: Vec<(i32, (i32, i32))> = hive::contacts(&memory.0, &clock)
        .into_iter()
        .filter_map(|(entity, contact)| {
            let (cell, reach) = match agents.get(entity) {
                Ok((position, weapon)) => (position.cell(), weapon.range),
                Err(_) => (contact.cell(), crate::vision::RANGE),
            };

            let distance = Arena::distance(candidate, cell);

            // Out of his reach is out of his sights: a cell he cannot shoot at is not exposed to
            // him, whatever the line of sight says. Without the range the same wall that hides a
            // cell from an enemy ten cells away also hides it from one left behind at twenty, and
            // every candidate in a long-range duel scores as exposed - which leaves the ranking to
            // `Approach`, and `Approach` walks the agent towards the shooter.
            (distance <= reach).then_some((distance, cell))
        })
        .collect();

    if threats.is_empty() {
        // Nobody in reach to hide from: every candidate is equally fine, and scoring as though it
        // were dangerous would leave an agent with no contact sitting still.
        return Some(1.);
    }

    threats.sort_by_key(|(distance, _)| *distance);
    threats.truncate(EXPOSURE_ENEMIES);

    let exposed = threats
        .iter()
        .filter(|(_, cell)| arena.has_line_of_sight(candidate, *cell))
        .count();

    Some(1. - exposed as f32 / threats.len() as f32)
}

/// Turns "that cell" into a walk towards it, not a destination the agent is welded to.
#[derive(Component, Debug, Clone, Copy)]
pub struct SeekCover {
    pub cell: (i32, i32),
}

fn take_cover_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(packed) = ctx.map.get::<CellMarker>(COVER_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(SeekCover { cell: unpack(*packed) });
}

/// Registers the cover half of the demo's AI.
pub fn register(app: &mut App) -> &mut App {
    app.register_memory_slot::<CoverSlot>()
        .register_memory_slot::<RecentCoverSlot>()
        .register_map_marker::<CellMarker>()
        .register_context_fetcher(cover_contexts, FETCHER_COVER)
        .register_consideration(cover_distance, CONSIDERATION_COVER_DISTANCE)
        .register_consideration(approach, CONSIDERATION_APPROACH)
        .register_consideration(cover_exposure, CONSIDERATION_COVER_EXPOSURE)
        .register_consideration(stale_cover, CONSIDERATION_STALE_COVER)
        .register_consideration(far_enough, CONSIDERATION_FAR_ENOUGH)
        .register_action_handler(take_cover_handler, crate::combat::ACTION_COVER)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn packing_a_cell_round_trips() {
        for cell in [(0, 0), (1, 39), (39, 1), (17, 3)] {
            assert_eq!(unpack(pack(cell)), cell);
        }
    }
}
