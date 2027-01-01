// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file,
// You can obtain one at https://mozilla.org/MPL/2.0/.
//! One memory per team, so a squad knows what any of its members has seen.
//!
//! The shape is the engine one: each agent keeps a private `Memory` linked to its team
//! memory with `Memory::in_hive_of`. Reads that miss locally walk up to the squad picture,
//! while writes never leave the memory they were made on - so the sensor writes the squad
//! picture directly, and private memory is left for what an agent infers on its own.

use std::borrow::Cow;
use std::collections::HashMap;

use bevy::prelude::*;

use cranium_core::clock::CraniumClock;
use cranium_core::memories::{
    Memory, MemoryComponent, MemorySlot, MemorySlotMarker, MemoryTick, MemoryTtl,
};
use cranium_core::reflectmap::ReflectMapTypeMarker;
use cranium_core::types::ReflectMapKey;

use crate::senses::Sense;

/// How many Cranium ticks the demo puts in a second.
///
/// Cranium runs on the fixed schedule, so a tick is one `FixedUpdate` step, and the arena wants
/// sixty-four of those to a second. `main.rs` tells the clock the same number: the two have to
/// agree, or every TTL below means something other than what it says.
pub const TICKS_PER_SECOND: u64 = 64;

/// How long a reported enemy stays worth chasing, in Cranium ticks.
const CONTACT_TTL: u64 = 15 * TICKS_PER_SECOND;

/// What a squad remembers about one enemy: where it was reported, when, and how.
///
/// The tick is part of the belief, not metadata: a search widens with the age of the report, so
/// "when" is as much of the contact as "where". The sense is the other half of that: a contact
/// filed by touch and one filed by sight describe the same enemy at very different confidence.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct Contact {
    pub x: i32,
    pub y: i32,
    pub tick: u64,
    pub sense: Sense,
}

impl Contact {
    pub fn cell(&self) -> (i32, i32) {
        (self.x, self.y)
    }

    /// How many seconds have passed since this contact was reported.
    pub fn age_seconds(&self, clock: &CraniumClock) -> f32 {
        let now = clock.tick();

        if now <= self.tick {
            return 0.;
        }

        ((now - self.tick) as f64 * clock.seconds_per_tick()) as f32
    }
}

/// The slot a reported enemy lives in.
#[derive(TypePath)]
pub struct ContactSlot;

impl ReflectMapTypeMarker for ContactSlot {
    type Value = MemorySlot<Contact>;
    const NAME: &'static str = "arena::ContactSlot";
}

impl MemorySlotMarker for ContactSlot {
    type Base = Contact;
}

/// The squad picture, one memory per team.
#[derive(Resource, Default)]
pub struct TeamHive {
    teams: HashMap<u8, Memory>,
}

impl TeamHive {
    fn squad(&mut self, team: u8) -> Memory {
        self.teams.entry(team).or_insert_with(Memory::new).clone()
    }

    /// Throws the squad picture away.
    ///
    /// A round end has to start from nothing, or the next round begins with knowledge it cannot
    /// have: contacts carry a two-minute TTL measured in Cranium ticks, so a report filed late in
    /// the last round is still live in the next one, pointing at an enemy that no longer exists on
    /// a map nobody has seen yet. That is a leak between rounds, and because it depends on how
    /// long the previous round happened to last, it is a leak that *varies* - which is what stops
    /// a round being a function of its seed.
    ///
    /// The agents are respawned and re-link to whatever memory this returns, so replacing the
    /// memories here is enough; nothing has to be cleared in place.
    pub fn reset(&mut self) {
        self.teams.clear();
    }
}

/// Encodes an enemy as a memory key.
///
/// Memory keys are strings, so an entity has to be written down as one. This is the demo end of
/// the same gap that `Context` has: the engine addresses beliefs by key, and which enemy a key
/// means is a host convention.
pub fn contact_key(enemy: Entity) -> ReflectMapKey {
    Cow::Owned(format!("enemy:{}", enemy.to_bits()))
}

/// How long a remembered squad-mate stays worth counting, in Cranium ticks.
///
/// Shorter than an enemy contact because the two answer different questions. "There was an
/// enemy here" ages slowly - the enemy is still somewhere. "My mate was here" ages fast: the
/// mate is walking too, and a friend counted from where it stood ten seconds ago is a friend in
/// the wrong fight.
const FRIEND_TTL: u64 = 4 * TICKS_PER_SECOND;

/// Encodes a squad-mate as a memory key.
///
/// The same slot as an enemy contact, under a different prefix: one memory holds both, and the
/// prefix is what tells `contacts` and `friendlies` apart when they walk it.
pub fn friendly_key(friend: Entity) -> ReflectMapKey {
    Cow::Owned(format!("friendly:{}", friend.to_bits()))
}

fn key_entity(key: &str) -> Option<Entity> {
    key.strip_prefix("enemy:")
        .and_then(|bits| bits.parse::<u64>().ok())
        .map(Entity::from_bits)
}

fn key_friend_entity(key: &str) -> Option<Entity> {
    key.strip_prefix("friendly:")
        .and_then(|bits| bits.parse::<u64>().ok())
        .map(Entity::from_bits)
}

/// Every enemy this memory knows about, its own reports and the squad reports alike.
///
/// Local beliefs win over the squad ones: an agent that saw the enemy itself reads its own
/// sighting, and only falls through to the hive for enemies it has never laid eyes on.
pub fn contacts(memory: &Memory, clock: &CraniumClock) -> Vec<(Entity, Contact)> {
    remembered(memory, clock, key_entity)
}

/// Every squad-mate this agent has laid eyes on lately.
///
/// The same walk as `contacts`, over the same slot, told apart only by the key prefix: the
/// friendlies are the agent's own sightings and are never shared with the hive, because a squad
/// knowing where its own members are is not the interesting half - what a *designer* wants for
/// an odds estimate is what this agent has actually looked at, so an agent that has not looked
/// around counts itself alone.
pub fn friendlies(memory: &Memory, clock: &CraniumClock) -> Vec<(Entity, Contact)> {
    remembered(memory, clock, key_friend_entity)
}

/// The shared body of `contacts` and `friendlies`: walk the hive chain, read every key the
/// prefix recognises, nearest memory wins, canonical order out.
fn remembered(
    memory: &Memory,
    clock: &CraniumClock,
    parse: fn(&str) -> Option<Entity>,
) -> Vec<(Entity, Contact)> {
    let now = MemoryTick(clock.tick());

    // Both halves, because `keys` enumerates one memory and the hive is a *read-through*
    // parent: a belief stored only in the squad has no key in the agent's own map, so walking
    // local keys alone never finds it. The doc comment above was describing behaviour this
    // function did not have.
    let mut chain: Vec<Memory> = Vec::new();
    let mut current = Some(memory.clone());

    while let Some(memory) = current {
        if chain.len() >= HIVE_WALK_LIMIT {
            break;
        }

        current = memory.hive();
        chain.push(memory);
    }

    let mut found: Vec<(Entity, Contact)> = Vec::new();

    for memory in chain {
        // Sorted, so the answer does not depend on the order keys happened to be inserted in -
        // the same reason the pick stream is sorted before it is recorded.
        let mut keys: Vec<ReflectMapKey> = memory.keys::<ContactSlot>().into_iter().collect();

        keys.sort();

        for key in keys {
            let Some(enemy) = parse(key.as_ref()) else {
                continue;
            };

            // Own sighting wins: the squad's copy is consulted only for enemies this agent has
            // never seen itself.
            if found.iter().any(|(known, _)| *known == enemy) {
                continue;
            }

            if let Some(contact) = memory.read::<ContactSlot>(key, now) {
                found.push((enemy, contact));
            }
        }
    }

    // Canonical order, so two runs that know the same things iterate them the same way. Sorted by
    // what the contact *says* rather than by which entity it points at: entity indices are
    // recycled between rounds, so sorting by them is exactly the leak this is here to avoid.
    found.sort_by_key(|(_, contact)| (contact.tick, contact.x, contact.y, contact.sense as u8));

    found
}

/// How many memories up the hive chain [`contacts`] will walk.
///
/// A cap rather than trust: the chain is a linked list of weak references that a host can join
/// in any shape, including a cycle.
const HIVE_WALK_LIMIT: usize = 8;

/// Gives every agent a private memory that defers to its team.
pub fn attach_squad_memories(
    mut commands: Commands,
    mut hive: ResMut<TeamHive>,
    agents: Query<(Entity, &crate::agents::Team), Without<MemoryComponent>>,
) {
    for (entity, team) in agents.iter() {
        let squad = hive.squad(team.0);

        commands
            .entity(entity)
            .insert(MemoryComponent(Memory::in_hive_of(&squad)));
    }
}
/// The most recent call for help on a team.
///
/// Short lived on purpose: a squad answers a call that is still relevant, not one from half a
/// minute ago. The next call overwrites this one, so only the latest request is ever answered.
#[derive(Debug, Clone, Copy, Reflect)]
pub struct Request {
    pub x: i32,
    pub y: i32,
    pub tick: u64,
    pub requester: u64,
}

impl Request {
    pub fn cell(&self) -> (i32, i32) {
        (self.x, self.y)
    }

    /// How many seconds have passed since the call went out.
    pub fn age_seconds(&self, clock: &CraniumClock) -> f32 {
        let now = clock.tick();

        if now <= self.tick {
            return 0.;
        }

        ((now - self.tick) as f64 * clock.seconds_per_tick()) as f32
    }
}

/// The slot a call for help lives in.
#[derive(TypePath)]
pub struct RequestSlot;

impl ReflectMapTypeMarker for RequestSlot {
    type Value = MemorySlot<Request>;
    const NAME: &'static str = "arena::RequestSlot";
}

impl MemorySlotMarker for RequestSlot {
    type Base = Request;
}

/// The key the single outstanding request is filed under.
const REQUEST_KEY: &'static str = "request";

impl TeamHive {
    /// Records a sighting in the agent own memory, which is where an agent reasons about what
    /// it has seen. Sharing it with the squad is a decision, not a reflex.
    pub fn remember_sighting(
        &self,
        memory: &Memory,
        enemy: Entity,
        cell: (i32, i32),
        tick: u64,
        sense: Sense,
    ) {
        memory.write::<ContactSlot>(
            contact_key(enemy),
            Contact {
                x: cell.0,
                y: cell.1,
                tick,
                sense,
            },
            MemoryTtl(CONTACT_TTL),
            MemoryTick(tick),
        );
    }

    /// Files a squad-mate where this agent saw it. Private, like a sighting: nothing here tells
    /// the squad about it, and it expires sooner than an enemy contact does.
    pub fn remember_friend(
        &self,
        memory: &Memory,
        friend: Entity,
        cell: (i32, i32),
        tick: u64,
        sense: Sense,
    ) {
        memory.write::<ContactSlot>(
            friendly_key(friend),
            Contact {
                x: cell.0,
                y: cell.1,
                tick,
                sense,
            },
            MemoryTtl(FRIEND_TTL),
            MemoryTick(tick),
        );
    }

    /// Files a cover cell in the agent own memory.
    ///
    /// Private knowledge, like a sighting: an agent that has looked at a wall remembers it, and
    /// nothing in this function tells the squad about it.
    pub fn remember_cover(&self, memory: &Memory, candidate: crate::cover::CoverCandidate, tick: u64) {
        memory.write::<crate::cover::CoverSlot>(
            crate::cover::cover_key(candidate.cell()),
            candidate,
            MemoryTtl(crate::cover::COVER_TTL),
            MemoryTick(tick),
        );
    }

    /// Calls for help: publishes the enemy position to the squad and files the request.
    pub fn call_for_help(&mut self, team: u8, requester: Entity, enemy: Entity, cell: (i32, i32), tick: u64) {
        let squad = self.squad(team);

        // Diagnostic: every write that lands on *shared* memory. `RequestSlot` is a single key,
        // so two callers in one tick means last-writer-wins - and which writer is last depends on
        // the order the callers were visited in.
        info!(
            "hive t{} request <- agent {} enemy {} at {:?} team {}",
            tick,
            requester.index(),
            enemy.index(),
            cell,
            team
        );

        let now = MemoryTick(tick);

        squad.write::<ContactSlot>(
            contact_key(enemy),
            Contact {
                x: cell.0,
                y: cell.1,
                tick,
                // A call for help is a sighting: somebody in the squad can see the enemy.
                sense: Sense::Sight,
            },
            MemoryTtl(CONTACT_TTL),
            now,
        );

        squad.write::<RequestSlot>(
            Cow::Borrowed(REQUEST_KEY),
            Request {
                x: cell.0,
                y: cell.1,
                tick,
                requester: requester.to_bits(),
            },
            MemoryTtl(REQUEST_TTL),
            now,
        );
    }
}

/// How long a call for help stays answerable, in Cranium ticks.
const REQUEST_TTL: u64 = 12 * TICKS_PER_SECOND;

/// Forget what is dead.
///
/// A contact is keyed by entity and kept for `CONTACT_TTL` - fifteen seconds - which is right
/// for a report that could be wrong: an enemy seen a while ago has moved on. It is wrong for a
/// report that cannot be wrong any more. `combat::remove_dead` despawns a dead agent, but its
/// key stays in every memory that heard about it until the TTL runs out, and everything that
/// reads `contacts` goes on treating a corpse as a live enemy: the context fetcher hands it out
/// as a target, the cover and advance Considerations score cells against it, the threat field
/// prices routes around where it fell. In the round-1 log of run 12648430 the red pointman is
/// killed at t1082 and the blue pointman is still walking
/// `advance_handler: ... advancing on <him>` at t1580 - half a minute of a squad shuffling from
/// cell to cell around the place a dead man fell while the enemy that is actually coming walks
/// in on them from the other side.
///
/// So a key that names an entity the world no longer has is struck out on the tick it goes:
/// from the squad memories (which the squad reads through) and from the private ones (a private
/// sighting wins over the squad's copy in `remembered`, so forgetting only the squad's would not
/// be enough). Friendlies are swept the same way - a dead mate is not a mate to form a pair with
/// or to count in the odds. The sweep is single digits of keys per memory at the size of a demo
/// squad, so it runs every tick and carries no timer.
pub fn forget_the_dead(
    mut hive: ResMut<TeamHive>,
    memories: Query<&MemoryComponent>,
    agents: Query<(), With<crate::agents::Agent>>,
) {
    for memory in memories.iter() {
        sweep_the_dead(&memory.0, &agents);
    }

    for squad in hive.teams.values() {
        sweep_the_dead(squad, &agents);
    }
}

/// Forgets every contact key in one memory that names an entity the world no longer has.
fn sweep_the_dead(memory: &Memory, agents: &Query<(), With<crate::agents::Agent>>) {
    let gone: Vec<ReflectMapKey> = memory
        .keys::<ContactSlot>()
        .into_iter()
        .filter(|key| {
            let enemy = key_entity(key.as_ref()).or_else(|| key_friend_entity(key.as_ref()));

            match enemy {
                Some(entity) => agents.get(entity).is_err(),
                // Not a contact key at all: `ContactSlot` is a slot, not a family, and anything
                // else filed under it is none of this sweep's business.
                None => false,
            }
        })
        .collect();

    for key in gone {
        debug!("forget: {} is dead", key);

        memory.forget::<ContactSlot>(key);
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn a_contact(x: i32, y: i32, tick: u64) -> Contact {
        Contact { x, y, tick, sense: Sense::Sight }
    }

    /// A report the squad filed is knowledge the agent has, even with nothing of its own.
    ///
    /// The hive is read-through: the belief lives in the team's memory and the agent's own map
    /// holds no key for it, so enumerating local keys alone finds nothing. That was the bug.
    #[test]
    fn a_squad_report_is_knowledge_the_agent_has() {
        let clock = CraniumClock::default();
        let squad = Memory::new();
        let mine = Memory::in_hive_of(&squad);

        let enemy = Entity::from_bits(0x1234);
        let tick = clock.tick();

        squad.write::<ContactSlot>(contact_key(enemy), a_contact(3, 4, tick), MemoryTtl(CONTACT_TTL), MemoryTick(tick));

        assert_eq!(contacts(&mine, &clock), vec![(enemy, a_contact(3, 4, tick))]);
    }

    /// A round end has to leave the squads with nothing, or the next round starts informed.
    #[test]
    fn reset_empties_the_squad_picture() {
        let clock = CraniumClock::default();
        let mut hive = TeamHive::default();

        let enemy = Entity::from_bits(0x1234);
        let tick = clock.tick();

        // Two agents joined squad 0 and one of them reported an enemy.
        let first = Memory::in_hive_of(&hive.squad(0));
        let _second = Memory::in_hive_of(&hive.squad(0));

        hive.call_for_help(0, Entity::from_bits(0x99), enemy, (5, 6), tick);

        assert!(!contacts(&first, &clock).is_empty());

        hive.reset();

        // The old agent still holds its link, but the squad it defers to is a new, empty memory -
        // and the agents of the next round link to that one.
        assert!(hive.squad(0).is_empty());
        assert!(request_of(&Memory::in_hive_of(&hive.squad(0)), &clock).is_none());
    }

    /// An agent that has seen the enemy itself prefers its own report to the squad's.
    #[test]
    fn own_sighting_wins_over_the_squad_report() {
        let clock = CraniumClock::default();
        let squad = Memory::new();
        let mine = Memory::in_hive_of(&squad);

        let enemy = Entity::from_bits(0x1234);
        let tick = clock.tick();

        squad.write::<ContactSlot>(contact_key(enemy), a_contact(3, 4, tick), MemoryTtl(CONTACT_TTL), MemoryTick(tick));
        mine.write::<ContactSlot>(contact_key(enemy), a_contact(9, 9, tick), MemoryTtl(CONTACT_TTL), MemoryTick(tick));

        assert_eq!(contacts(&mine, &clock), vec![(enemy, a_contact(9, 9, tick))]);
    }

    /// Enemies and squad-mates share the slot and must not share an answer: the key prefix is
    /// the only thing telling them apart, and a friendly filed as an enemy would make the odds
    /// count its own side as hostiles.
    #[test]
    fn a_friendly_sighting_is_not_an_enemy_contact() {
        let clock = CraniumClock::default();
        let memory = Memory::new();

        let enemy = Entity::from_bits(0x1234);
        let friend = Entity::from_bits(0x5678);
        let tick = clock.tick();

        memory.write::<ContactSlot>(contact_key(enemy), a_contact(3, 4, tick), MemoryTtl(CONTACT_TTL), MemoryTick(tick));
        memory.write::<ContactSlot>(friendly_key(friend), a_contact(7, 8, tick), MemoryTtl(FRIEND_TTL), MemoryTick(tick));

        assert_eq!(contacts(&memory, &clock), vec![(enemy, a_contact(3, 4, tick))]);
        assert_eq!(friendlies(&memory, &clock), vec![(friend, a_contact(7, 8, tick))]);
    }
}

/// The outstanding request this memory can see, its own team reports included.
pub fn request_of(memory: &Memory, clock: &CraniumClock) -> Option<Request> {
    memory.read::<RequestSlot>(Cow::Borrowed(REQUEST_KEY), MemoryTick(clock.tick()))
}
