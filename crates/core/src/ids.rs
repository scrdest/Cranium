/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! Cranium's own identity for an entity.
//!
//! A [`bevy::ecs::entity::Entity`] is a runtime handle: its bits mean nothing after a reload, and
//! using one as a key in anything that outlives the session is a bug that only shows up later. So
//! identity that has to survive a save, or cross the FFI, is a [`CraniumId`] instead.
//!
//! # Why an index and a generation
//!
//! Agents churn. A wave of NPCs spawns, dies and respawns for as long as the game runs, and a
//! strictly increasing counter would run out of ids long before the game runs out of patience.
//!
//! So a [`CraniumId`] is not a number that only goes up: it is an index into an implicit slot table
//! plus the generation of the entity currently occupying that slot, exactly as Bevy's own `Entity`
//! is an `EntityIndex` plus an `EntityGeneration`. Freeing an id puts its index back on the
//! allocator's free list; the next mint of that index bumps its generation, so the id handed out is
//! a different value than the one just freed even though the slot is the same. A reference to the
//! dead entity therefore fails to resolve instead of quietly resolving to its replacement, and the
//! index space is recycled indefinitely.
//!
//! The trade-off is the one Bevy documents for its own generations: a `u32` generation wraps, so
//! reusing a single slot 2^32 times can alias two different entities. That takes billions of
//! spawns of the same slot, and the alternative - panicking when the space is full - is worse.
//!
//! # Three maps, one loop
//!
//! Identity is shared between three bijections:
//!
//! - host id <-> entity, which belongs to the API layer because it is about the host's vocabulary,
//! - [`CraniumId`] <-> entity, [`CraniumEntityMap`],
//! - [`CraniumId`] <-> host id, [`CraniumHostIdMap`].
//!
//! They are separate maps, not one three-way index, but they have to agree: looking up any two of
//! them in sequence must land on the same third value every time. Whatever populates them is
//! responsible for keeping that true.
//!
//! # Only what matters
//!
//! Not every entity in the world is worth an identity: observers, helper entities and other ECS
//! scaffolding are not things a save file or a host needs to name. An entity is identified when
//! Cranium can recognise it by type - it carries [`AIController`] or [`SmartObjects`] - or when it
//! carries [`CraniumTracked`], which is how everything else opts in.

use bevy::platform::collections::HashMap;
use bevy::prelude::*;

use crate::ai::AIController;
use crate::smart_object::SmartObjects;

/// Marks an entity that is part of Cranium's persistent world.
///
/// An entity does not need this to be identified if Cranium already recognises it: anything
/// carrying [`AIController`] or [`SmartObjects`] is identified on its own. The marker is for
/// everything Cranium cannot recognise by type - above all whatever a host spawns through the FFI,
/// and consumer-side agent kinds such as Factions.
///
/// A spawn path or a Pawn-attach API that introduces entities of that sort has to add this marker,
/// or a bundle containing it. Those entities would otherwise go unidentified: no id to persist,
/// no way for a host to address them.
#[derive(Component, Reflect, Debug, Default, Clone, Copy)]
#[reflect(Component)]
pub struct CraniumTracked;

/// The identity Cranium gives an entity.
///
/// Persistable and FFI-safe, unlike the [`Entity`] handle it stands in for. Two ids with the same
/// index but different generations name different entities, so a stale id from a save resolves to
/// nothing rather than to whatever entity later occupied the same slot.
#[derive(Component, Reflect, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct CraniumId(u64);

impl CraniumId {
    /// Index 0 is never handed out, so a zeroed id reads as "no id" instead of as a valid one.
    const INVALID_INDEX: u32 = 0;

    /// Builds an id from the two halves it is packed out of.
    ///
    /// The generation goes in the high bits so that it wraps without disturbing the index.
    pub const fn from_index_and_generation(index: u32, generation: u32) -> Self {
        Self(((generation as u64) << 32) | (index as u64))
    }

    /// The slot this id refers to.
    pub const fn index(self) -> u32 {
        self.0 as u32
    }

    /// Which occupant of that slot this id names.
    pub const fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// The packed value, for persistence.
    pub const fn to_bits(self) -> u64 {
        self.0
    }

    /// Rebuilds an id from [`CraniumId::to_bits`], rejecting a bit pattern that names no slot.
    pub const fn from_bits(bits: u64) -> Option<Self> {
        if (bits as u32) == Self::INVALID_INDEX {
            None
        } else {
            Some(Self(bits))
        }
    }
}

/// Mints and recycles [`CraniumId`]s.
///
/// Freed indices return here and are handed out again with a later generation. The state to persist
/// is [`CraniumIdAllocator::next_index`] plus [`CraniumIdAllocator::free_list`]: resume without the
/// free list and those indices are simply never reused, which wastes slots but cannot collide.
#[derive(Resource, Debug)]
pub struct CraniumIdAllocator {
    /// The next never-used index.
    next_index: u32,

    /// Indices handed back by [`CraniumIdAllocator::free`], each with the generation it was freed at.
    free: Vec<(u32, u32)>,
}

impl Default for CraniumIdAllocator {
    fn default() -> Self {
        Self {
            next_index: 1,
            free: Vec::new(),
        }
    }
}

impl CraniumIdAllocator {
    /// Hands out an id, reusing a freed index when one is available.
    ///
    /// A reused index always comes back with a later generation, which is what keeps the previous
    /// holder's id from resolving to the new one.
    ///
    /// # Panics
    ///
    /// When every index has been minted and none has been freed. That takes four billion live ids,
    /// so it is a real exhaustion rather than a design limit - unlike the counter this replaced,
    /// churn alone will never get here.
    pub fn mint(&mut self) -> CraniumId {
        match self.free.pop() {
            Some((index, generation)) => {
                CraniumId::from_index_and_generation(index, generation.wrapping_add(1))
            }
            None => {
                let index = self.next_index;

                self.next_index = self
                    .next_index
                    .checked_add(1)
                    .expect("every CraniumId index is in use; nothing has been freed");

                CraniumId::from_index_and_generation(index, 0)
            }
        }
    }

    /// Takes an id out of circulation and makes its index available again.
    ///
    /// Called when the entity that held it goes away. Freeing the same id twice would put one index
    /// on the list twice, and the second allocation of it would collide with the first.
    pub fn free(&mut self, id: CraniumId) {
        self.free.push((id.index(), id.generation()));
    }

    /// The next never-used index.
    ///
    /// Persist this: it is what stops a reloaded session from minting a slot that is already live.
    pub fn next_index(&self) -> u32 {
        self.next_index
    }

    /// The recycled indices, as `(index, generation)` pairs.
    ///
    /// Persist this next to [`CraniumIdAllocator::next_index`] to keep recycling across a reload;
    /// resuming without it only wastes slots.
    pub fn free_list(&self) -> &[(u32, u32)] {
        &self.free
    }

    /// Continues minting from saved state.
    ///
    /// Indices below 1 are not a meaningful place to resume from, so the requested value is raised
    /// to the first valid index.
    pub fn resume_from(&mut self, next_index: u32, free_list: Vec<(u32, u32)>) {
        self.next_index = next_index.max(1);
        self.free = free_list;
    }
}

/// The bijection between [`CraniumId`]s and the entities that hold them.
///
/// Both half-edges are stored here, and every mutation goes through the pair-level primitives: a
/// half-edge left pointing at something that no longer points back is the state where one identity
/// quietly becomes two.
#[derive(Resource, Default, Debug)]
pub struct CraniumEntityMap {
    /// One half-edge: id -> entity.
    id_to_entity: HashMap<CraniumId, Entity>,

    /// The other half-edge: entity -> id.
    entity_to_id: HashMap<Entity, CraniumId>,
}

impl CraniumEntityMap {
    /// The entity currently carrying `id`.
    pub fn entity_of(&self, id: CraniumId) -> Option<Entity> {
        self.id_to_entity.get(&id).copied()
    }

    /// The id currently carried by `entity`.
    pub fn id_of(&self, entity: Entity) -> Option<CraniumId> {
        self.entity_to_id.get(&entity).copied()
    }

    /// Every pairing, in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = (CraniumId, Entity)> + '_ {
        self.id_to_entity.iter().map(|(id, entity)| (*id, *entity))
    }

    /// How many pairings the map holds.
    pub fn len(&self) -> usize {
        self.id_to_entity.len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.id_to_entity.is_empty()
    }

    /// Writes both half-edges of one pairing, without looking for pairings it displaces.
    ///
    /// The only place either map is written. The caller must have established that neither half is
    /// currently paired with anything else - [`CraniumEntityMap::insert`] does that.
    fn insert_pair_unchecked(&mut self, id: CraniumId, entity: Entity) {
        debug_assert!(
            self.id_to_entity
                .get(&id)
                .map(|paired| *paired == entity)
                .unwrap_or(true),
            "insert_pair_unchecked: the id was still paired with a different entity"
        );

        debug_assert!(
            self.entity_to_id
                .get(&entity)
                .map(|paired| *paired == id)
                .unwrap_or(true),
            "insert_pair_unchecked: the entity was still paired with a different id"
        );

        self.id_to_entity.insert(id, entity);
        self.entity_to_id.insert(entity, id);
    }

    /// Drops both half-edges of one pairing, without checking that the map holds it.
    fn remove_pair_unchecked(&mut self, id: CraniumId, entity: Entity) {
        debug_assert_eq!(
            self.id_to_entity.contains_key(&id),
            self.entity_to_id.contains_key(&entity),
            "remove_pair_unchecked: exactly one half of the pairing was present"
        );

        self.id_to_entity.remove(&id);
        self.entity_to_id.remove(&entity);
    }

    /// Pairs `id` with `entity`, dropping whatever either half was paired with before.
    ///
    /// Both displacements are dropped as whole pairings, never as a single half-edge.
    pub fn insert(&mut self, id: CraniumId, entity: Entity) {
        if let Some(previous) = self.id_to_entity.get(&id).copied() {
            if previous != entity {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "CraniumEntityMap: id {:?} moved from entity {:?} to {:?}; the old pairing is dropped.",
                    id,
                    previous,
                    entity
                );

                self.remove_pair_unchecked(id, previous);
            }
        }

        if let Some(previous) = self.entity_to_id.get(&entity).copied() {
            if previous != id {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "CraniumEntityMap: entity {:?} moved from id {:?} to {:?}; the old pairing is dropped.",
                    entity,
                    previous,
                    id
                );

                self.remove_pair_unchecked(previous, entity);
            }
        }

        self.insert_pair_unchecked(id, entity);
    }

    /// Forgets `id` and the entity it was paired with.
    ///
    /// Returns whether the id was paired at all.
    pub fn remove(&mut self, id: CraniumId) -> bool {
        match self.id_to_entity.get(&id).copied() {
            Some(entity) => {
                self.remove_pair_unchecked(id, entity);
                true
            }
            None => false,
        }
    }

    /// Forgets `entity` and the id it carried, returning that id.
    ///
    /// This is what a despawn path wants: the handle is about to be recycled, and a pairing that
    /// outlived it would hand the id to whatever entity takes the handle next.
    pub fn remove_entity(&mut self, entity: Entity) -> Option<CraniumId> {
        match self.entity_to_id.get(&entity).copied() {
            Some(id) => {
                self.remove_pair_unchecked(id, entity);
                Some(id)
            }
            None => None,
        }
    }
}

/// The bijection between [`CraniumId`]s and the host's own identifiers.
///
/// Generic over the host id type rather than fixed to one, because which type the host speaks is a
/// build decision: the relation is the same whoever is on the other end of it.
#[derive(Resource, Debug)]
pub struct CraniumHostIdMap<I: Clone + Eq + core::hash::Hash + core::fmt::Debug + Send + Sync + 'static> {
    /// One half-edge: id -> host id.
    id_to_host: HashMap<CraniumId, I>,

    /// The other half-edge: host id -> id.
    host_to_id: HashMap<I, CraniumId>,
}

impl<I: Clone + Eq + core::hash::Hash + core::fmt::Debug + Send + Sync + 'static> Default
    for CraniumHostIdMap<I>
{
    /// Written by hand rather than derived: deriving would demand `I: Default`, and there is no
    /// sensible empty host id.
    fn default() -> Self {
        Self {
            id_to_host: HashMap::default(),
            host_to_id: HashMap::default(),
        }
    }
}

impl<I: Clone + Eq + core::hash::Hash + core::fmt::Debug + Send + Sync + 'static> CraniumHostIdMap<I> {
    /// The host's identifier for `id`.
    pub fn host_id_of(&self, id: CraniumId) -> Option<&I> {
        self.id_to_host.get(&id)
    }

    /// The Cranium identity of `host_id`.
    pub fn cranium_id_of(&self, host_id: &I) -> Option<CraniumId> {
        self.host_to_id.get(host_id).copied()
    }

    /// Every pairing, in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = (CraniumId, &I)> + '_ {
        self.id_to_host.iter().map(|(id, host_id)| (*id, host_id))
    }

    /// How many pairings the map holds.
    pub fn len(&self) -> usize {
        self.id_to_host.len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.id_to_host.is_empty()
    }

    fn insert_pair_unchecked(&mut self, id: CraniumId, host_id: I) {
        debug_assert!(
            self.id_to_host
                .get(&id)
                .map(|paired| *paired == host_id)
                .unwrap_or(true),
            "insert_pair_unchecked: the id was still paired with a different host id"
        );

        debug_assert!(
            self.host_to_id
                .get(&host_id)
                .map(|paired| *paired == id)
                .unwrap_or(true),
            "insert_pair_unchecked: the host id was still paired with a different Cranium id"
        );

        self.id_to_host.insert(id, host_id.clone());
        self.host_to_id.insert(host_id, id);
    }

    fn remove_pair_unchecked(&mut self, id: CraniumId, host_id: &I) {
        debug_assert_eq!(
            self.id_to_host.contains_key(&id),
            self.host_to_id.contains_key(host_id),
            "remove_pair_unchecked: exactly one half of the pairing was present"
        );

        self.id_to_host.remove(&id);
        self.host_to_id.remove(host_id);
    }

    /// Pairs `id` with `host_id`, dropping whatever either half was paired with before.
    pub fn insert(&mut self, id: CraniumId, host_id: I) {
        if let Some(previous) = self.id_to_host.get(&id).cloned() {
            if previous != host_id {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "CraniumHostIdMap: id {:?} moved from host id {:?} to {:?}; the old pairing is dropped.",
                    id,
                    previous,
                    host_id
                );

                self.remove_pair_unchecked(id, &previous);
            }
        }

        if let Some(previous) = self.host_to_id.get(&host_id).copied() {
            if previous != id {
                #[cfg(feature = "logging")]
                bevy::log::warn!(
                    "CraniumHostIdMap: host id {:?} moved from id {:?} to {:?}; the old pairing is dropped.",
                    host_id,
                    previous,
                    id
                );

                self.remove_pair_unchecked(previous, &host_id);
            }
        }

        self.insert_pair_unchecked(id, host_id);
    }

    /// Forgets `id` and the host id it was paired with, returning that host id.
    pub fn remove(&mut self, id: CraniumId) -> Option<I> {
        let host_id = self.id_to_host.remove(&id);

        if let Some(host_id) = &host_id {
            self.host_to_id.remove(host_id);
        }

        host_id
    }
}

/// Keeps every tracked entity carrying a [`CraniumId`], and every id paired with its entity.
///
/// Installed once by `CraniumPlugin`, like the clock: subsystems read the resources and never
/// install this themselves.
pub struct CraniumIdPlugin;

impl Plugin for CraniumIdPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CraniumEntityMap>()
            .init_resource::<CraniumIdAllocator>()
            .register_type::<CraniumId>()
            .register_type::<CraniumTracked>()
            .add_systems(PostUpdate, maintain_cranium_ids)
            .add_systems(PostUpdate, forget_despawned_ids);
    }
}

/// Gives an identity to tracked entities that have none, and pairs anything that has one.
///
/// An entity is minted for if it is an AI, a SmartObject, or carries [`CraniumTracked`]. Everything
/// else - observers, helper entities, ECS scaffolding - is left alone, because none of it is
/// something a save file or a host ever needs to name. Keying on the AI and SmartObject components
/// rather than on the marker is deliberate: identity then cannot be missed by a spawn path that
/// nobody remembered to update.
///
/// The two halves are deliberately in this order. Minting first means a freshly spawned agent is
/// complete in one pass rather than waiting a frame to be adopted; adopting second covers entities
/// that arrived carrying an id already - a loaded save, or a host that supplied one - which is the
/// case that has to reproduce the id the previous session used.
pub fn maintain_cranium_ids(
    mut commands: Commands,
    mut allocator: ResMut<CraniumIdAllocator>,
    mut map: ResMut<CraniumEntityMap>,
    unidentified: Query<
        Entity,
        (
            Or<(With<AIController>, With<SmartObjects>, With<CraniumTracked>)>,
            Without<CraniumId>,
        ),
    >,
    identified: Query<(Entity, &CraniumId)>,
) {
    for entity in &unidentified {
        let id = allocator.mint();

        commands.entity(entity).insert(id);
        map.insert(id, entity);
    }

    for (entity, id) in &identified {
        if map.id_of(entity) != Some(*id) {
            map.insert(*id, entity);
        }
    }
}

/// Drops pairings whose entity has gone, and puts their indices back into circulation.
///
/// Entity handles are recycled, so a pairing that outlives its entity does not merely leak: it
/// hands the id to whatever entity takes that handle next, and every memory keyed by the id then
/// belongs to a stranger. The index goes back to the allocator in the same pass, because that is
/// what keeps a churning population from exhausting the id space.
pub fn forget_despawned_ids(
    mut map: ResMut<CraniumEntityMap>,
    mut allocator: ResMut<CraniumIdAllocator>,
    mut removed: RemovedComponents<CraniumId>,
) {
    for entity in removed.read() {
        if let Some(id) = map.remove_entity(entity) {
            allocator.free(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(index: u32) -> CraniumId {
        CraniumId::from_index_and_generation(index, 0)
    }

    #[test]
    fn a_pair_is_visible_from_both_directions() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let value = id(1);

        let mut map = CraniumEntityMap::default();
        map.insert(value, entity);

        assert_eq!(map.entity_of(value), Some(entity));
        assert_eq!(map.id_of(entity), Some(value));
        assert_eq!(map.len(), 1);
    }

    /// The bijection is the point: an id cannot quietly be carried by two entities.
    #[test]
    fn moving_an_id_to_another_entity_drops_the_old_pairing() {
        let mut world = World::new();
        let first = world.spawn_empty().id();
        let second = world.spawn_empty().id();
        let value = id(1);

        let mut map = CraniumEntityMap::default();
        map.insert(value, first);
        map.insert(value, second);

        assert_eq!(map.entity_of(value), Some(second));
        assert_eq!(map.id_of(first), None, "the displaced entity kept no half-edge");
        assert_eq!(map.len(), 1);
    }

    /// And the same the other way: an entity cannot quietly carry two ids.
    #[test]
    fn moving_an_entity_to_another_id_drops_the_old_pairing() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();

        let mut map = CraniumEntityMap::default();
        map.insert(id(1), entity);
        map.insert(id(2), entity);

        assert_eq!(map.id_of(entity), Some(id(2)));
        assert_eq!(map.entity_of(id(1)), None, "the displaced id kept no half-edge");
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn removing_a_pair_clears_both_halves() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();

        let mut map = CraniumEntityMap::default();
        map.insert(id(1), entity);

        assert!(map.remove(id(1)));
        assert_eq!(map.entity_of(id(1)), None);
        assert_eq!(map.id_of(entity), None);
        assert!(map.is_empty());
        assert!(!map.remove(id(1)), "removing a pairing twice reports the second as absent");
    }

    #[test]
    fn removing_an_entity_reports_the_id_it_carried() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();

        let mut map = CraniumEntityMap::default();
        map.insert(id(1), entity);

        assert_eq!(map.remove_entity(entity), Some(id(1)));
        assert_eq!(map.entity_of(id(1)), None);
        assert!(map.is_empty());
    }

    #[test]
    fn minted_ids_are_distinct() {
        let mut allocator = CraniumIdAllocator::default();

        let first = allocator.mint();
        let second = allocator.mint();

        assert_ne!(first, second);
        assert_eq!(first.index(), 1);
        assert_eq!(second.index(), 2);
        assert_eq!(first.generation(), 0);
    }

    /// The whole point of recycling: churn must not walk the index space forward forever.
    #[test]
    fn a_freed_index_comes_back_with_a_later_generation() {
        let mut allocator = CraniumIdAllocator::default();

        let first = allocator.mint();
        allocator.free(first);
        let reused = allocator.mint();

        assert_eq!(reused.index(), first.index(), "the slot is recycled");
        assert_eq!(reused.generation(), first.generation() + 1);
        assert_ne!(reused, first, "the stale id does not name the new holder");
        assert_eq!(allocator.next_index(), 2, "no new index was needed");
    }

    #[test]
    fn churn_does_not_grow_the_index_space() {
        let mut allocator = CraniumIdAllocator::default();

        for _ in 0..10_000 {
            let value = allocator.mint();
            allocator.free(value);
        }

        assert_eq!(allocator.next_index(), 2, "one slot, reused ten thousand times");
    }

    /// A reloaded session must not mint a slot that is already live.
    #[test]
    fn resuming_continues_past_every_index_ever_minted() {
        let mut allocator = CraniumIdAllocator::default();
        allocator.mint();
        allocator.mint();

        let resume_index = allocator.next_index();
        let resume_free = allocator.free_list().to_vec();

        let mut restored = CraniumIdAllocator::default();
        restored.resume_from(resume_index, resume_free);

        assert_eq!(restored.mint().index(), resume_index);
    }

    #[test]
    fn a_zeroed_id_names_nothing() {
        assert_eq!(CraniumId::from_bits(0), None);
        assert!(CraniumId::from_bits(1).is_some());
    }

    #[test]
    fn a_host_pairing_is_visible_from_both_directions() {
        let mut map = CraniumHostIdMap::<u64>::default();
        map.insert(id(1), 77u64);

        assert_eq!(map.host_id_of(id(1)), Some(&77u64));
        assert_eq!(map.cranium_id_of(&77u64), Some(id(1)));
    }

    #[test]
    fn moving_a_host_id_to_another_cranium_id_drops_the_old_pairing() {
        let mut map = CraniumHostIdMap::<u64>::default();
        map.insert(id(1), 77u64);
        map.insert(id(2), 77u64);

        assert_eq!(map.cranium_id_of(&77u64), Some(id(2)));
        assert_eq!(map.host_id_of(id(1)), None, "the displaced id kept no half-edge");
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn a_host_pairing_removes_from_both_directions() {
        let mut map = CraniumHostIdMap::<u64>::default();
        map.insert(id(1), 77u64);

        assert_eq!(map.remove(id(1)), Some(77u64));
        assert_eq!(map.cranium_id_of(&77u64), None);
        assert!(map.is_empty());
    }
}

#[cfg(test)]
mod plugin_tests {
    use super::*;

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(CraniumIdPlugin);

        app
    }

    #[test]
    fn a_tracked_entity_is_given_an_id_and_paired() {
        let mut app = test_app();
        let entity = app.world_mut().spawn(CraniumTracked).id();

        app.update();

        let value = *app
            .world()
            .get::<CraniumId>(entity)
            .expect("a tracked entity is given an identity");

        let map = app.world().resource::<CraniumEntityMap>();
        assert_eq!(map.entity_of(value), Some(entity));
        assert_eq!(map.id_of(entity), Some(value));
    }

    /// AIs are identified by what they are, not by being marked.
    #[test]
    fn an_ai_is_identified_without_a_marker() {
        let mut app = test_app();
        let entity = app.world_mut().spawn(AIController {}).id();

        app.update();

        assert!(app.world().get::<CraniumId>(entity).is_some());
    }

    /// Nothing else in the world is worth naming - no id, no map entry, no churn.
    #[test]
    fn an_untracked_entity_is_left_alone() {
        let mut app = test_app();
        let entity = app.world_mut().spawn_empty().id();

        app.update();

        assert_eq!(app.world().get::<CraniumId>(entity), None);
        assert!(app.world().resource::<CraniumEntityMap>().is_empty());
    }

    /// A loaded save brings its own ids, and those are exactly the ones that have to be reused: a
    /// fresh id here would orphan every memory the save wrote against the old one.
    #[test]
    fn an_entity_that_arrives_with_an_id_keeps_it() {
        let mut app = test_app();
        let saved = CraniumId::from_index_and_generation(4242, 7);
        let entity = app.world_mut().spawn((CraniumTracked, saved)).id();

        app.update();

        assert_eq!(app.world().get::<CraniumId>(entity), Some(&saved));
        assert_eq!(
            app.world().resource::<CraniumEntityMap>().entity_of(saved),
            Some(entity)
        );
    }

    /// The despawn pass has to hand the slot back, or a churning population exhausts the space.
    #[test]
    fn a_despawned_entity_takes_its_pairing_with_it_and_frees_its_slot() {
        let mut app = test_app();
        let entity = app.world_mut().spawn(CraniumTracked).id();

        app.update();
        let value = app.world().resource::<CraniumEntityMap>().id_of(entity).unwrap();

        app.world_mut().despawn(entity);
        app.update();

        assert_eq!(app.world().resource::<CraniumEntityMap>().entity_of(value), None);

        let next = app.world_mut().resource_mut::<CraniumIdAllocator>().mint();
        assert_eq!(next.index(), value.index(), "the slot came back");
        assert!(next.generation() > value.generation(), "as a later generation");
    }

    #[test]
    fn every_minted_id_is_its_own() {
        let mut app = test_app();

        let first = app.world_mut().spawn(CraniumTracked).id();
        let second = app.world_mut().spawn(CraniumTracked).id();

        app.update();

        let map = app.world().resource::<CraniumEntityMap>();

        assert_ne!(map.id_of(first), map.id_of(second));
        assert!(map.id_of(first).is_some());
        assert!(map.id_of(second).is_some());
    }
}
