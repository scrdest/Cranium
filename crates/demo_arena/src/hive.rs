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
#[derive(Debug, Clone, Copy, Reflect)]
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

}

/// Encodes an enemy as a memory key.
///
/// Memory keys are strings, so an entity has to be written down as one. This is the demo end of
/// the same gap that `Context` has: the engine addresses beliefs by key, and which enemy a key
/// means is a host convention.
pub fn contact_key(enemy: Entity) -> ReflectMapKey {
    Cow::Owned(format!("enemy:{}", enemy.to_bits()))
}

fn key_entity(key: &str) -> Option<Entity> {
    key.strip_prefix("enemy:")
        .and_then(|bits| bits.parse::<u64>().ok())
        .map(Entity::from_bits)
}

/// Every enemy this memory knows about, its own reports and the squad reports alike.
///
/// Local beliefs win over the squad ones: an agent that saw the enemy itself reads its own
/// sighting, and only falls through to the hive for enemies it has never laid eyes on.
pub fn contacts(memory: &Memory, clock: &CraniumClock) -> Vec<(Entity, Contact)> {
    let now = MemoryTick(clock.tick());

    memory
        .keys::<ContactSlot>()
        .into_iter()
        .filter_map(|key| {
            let enemy = key_entity(key.as_ref())?;
            let contact = memory.read::<ContactSlot>(key, now)?;

            Some((enemy, contact))
        })
        .collect()
}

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

/// The outstanding request this memory can see, its own team reports included.
pub fn request_of(memory: &Memory, clock: &CraniumClock) -> Option<Request> {
    memory.read::<RequestSlot>(Cow::Borrowed(REQUEST_KEY), MemoryTick(clock.tick()))
}
