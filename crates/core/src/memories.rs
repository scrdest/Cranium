/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! Memories: what an AI believes, and how long it keeps believing it.
//!
//! A [`Memory`] is a [`ReflectMap`] plus expiry. Every belief carries a deadline; once the
//! Cranium tick reaches it the belief reads as absent and can be swept away. Writes take a
//! [`MemoryTtl`] because that is the readable unit; what is stored is the absolute deadline, so
//! a saved memory means the same thing after a reload as it did before one.
//!
//! # Beliefs are not facts
//!
//! Nothing here verifies anything. A memory is written by a sensor, an inference or a host, and
//! it may be stale, partial or plainly wrong - a combat AI that stores an *inferred* enemy
//! position has stored a guess, and the guess may be metres from the truth. The machinery that
//! reads memories is expected to have written them from something that looked reasonable at the
//! time; it is not expected to be right.
//!
//! # Why the reads are infected by a clock
//!
//! Expiry is a property of "now", not of the stored value, so every read takes the current
//! [`MemoryTick`] and decides for itself. Reads do not mutate: an expired belief is treated as
//! absent, and staying in the map until something sweeps it is harmless. That keeps reads
//! shared and cheap, which matters because the decision machinery reads far more than it writes.
//!
//! # Hiveminds
//!
//! A memory may hold a *weak* link to another memory it defers to. Reads that miss locally - no
//! slot, or only expired beliefs in it - walk up that chain, so a squad can keep one shared
//! picture that its members inherit while each member keeps its own private beliefs on top.
//! Local reads always win. Writes never leave the memory they were made on: an AI cannot write
//! into its parent.
//!
//! The link is weak on purpose. A member must not keep the squad's memory alive, and a squad
//! must not keep a dead member's memory alive.

use bevy::prelude::*;
use bevy::reflect::Reflect;

use crate::reflectmap::{ReflectMap, ReflectMapTypeMarker};
use crate::thread_safe_wrapper::{ThreadSafeRef, ThreadSafeWeak};
use crate::types::{CraniumKvMap, CraniumList, CraniumRwLock, ReflectMapKey};

use crate::clock::CraniumClock;

#[cfg(feature = "reflectmap_persistence")]
use bevy::reflect::TypeRegistry;
#[cfg(feature = "reflectmap_persistence")]
use crate::reflectmap::persistence::capture::{capture_map, CaptureError};
#[cfg(feature = "reflectmap_persistence")]
use crate::reflectmap::persistence::rehydrate::{rehydrate_map, RehydrateReport};
#[cfg(feature = "reflectmap_persistence")]
use crate::reflectmap::persistence::{ReflectMapSave, ReflectMapStorageValue};
#[cfg(feature = "reflectmap_persistence")]
use crate::reflectmap::registry::ReflectMapMarkerRegistry;

// Swapping this alias for a small-vector or a fixed-capacity array is a one-line change: every
// list in this module goes through it. A slot holds a handful of entries in practice, so the
// alias exists to keep that judgement revisitable without touching the call sites.

/// The backing list for a slot that holds several beliefs.
pub type MemoryList<T> = CraniumList<T>;

/// The current moment, counted in Cranium ticks.
///
/// Deliberately not [`Time`]: a decision has to be reproducible from the same inputs, and a
/// host that pauses or runs at a variable frame rate should not change how long a belief lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Reflect)]
pub struct MemoryTick(pub u64);

impl MemoryTick {
    /// Resolves a duration into the absolute moment it runs out.
    #[inline]
    pub fn deadline_after(self, ttl: MemoryTtl) -> MemoryDeadline {
        MemoryDeadline(self.0.saturating_add(ttl.0))
    }
}

/// How long a belief stays believed, in ticks.
///
/// This is the unit callers pass in; what the data structure keeps is the resulting
/// [`MemoryDeadline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Reflect)]
pub struct MemoryTtl(pub u64);

impl From<u64> for MemoryTtl {
    fn from(ticks: u64) -> Self {
        Self(ticks)
    }
}

/// The moment a belief stops being believed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Reflect)]
pub struct MemoryDeadline(pub u64);

impl MemoryDeadline {
    /// True once `now` has reached the deadline. A belief lives while `now < deadline`, so it is
    /// already gone on the tick it was due to expire on rather than one tick later.
    ///
    /// A deadline written before a clock wrap reads as unexpired again afterwards: see
    /// [`CraniumClock::advance`].
    #[inline]
    pub fn has_passed(self, now: MemoryTick) -> bool {
        now.0 >= self.0
    }
}

/// How much a belief is trusted, on the same `0..=1` scale considerations score on.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Reflect)]
pub struct Credence(pub f32);

impl Credence {
    /// As good as this library gets: the sensor saw it.
    pub const CERTAIN: Credence = Credence(1.0);

    /// Clamps to the meaningful range, because a confidence of `7.0` is a bug in the writer
    /// rather than a stronger belief.
    pub fn clamped(value: f32) -> Self {
        Self(value.clamp(0.0, 1.0))
    }
}

/// Where a belief came from, when the writer bothered to record it.
///
/// Four coarse kinds rather than an open vocabulary: a memory is read by things that cannot
/// know what a host meant by its own label, so a fixed set keeps the meaning comparable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Reflect)]
pub enum MemorySource {
    /// Perceived: a sensor reported it.
    #[default]
    Sensor,
    /// Reasoned: derived from other beliefs rather than observed directly.
    Inference,
    /// Fabricated: written by a gameplay verb rather than by a sensor or by a third party.
    ///
    /// A slander Action that plants a rumour, or an illusion that shows something that is not
    /// there, produces beliefs like this. They may be false, and may be true only by
    /// coincidence; nothing here checks which. Distinct from [`MemorySource::Host`], which is
    /// a system outside the simulation speaking through the API, rather than gameplay acting
    /// on an agent like any other verb.
    Fabricated,
    /// Supplied: the host wrote it through the API.
    Host,
}

/// A belief and the moment it stops being believed.
#[derive(Debug, Clone, PartialEq, Reflect)]
pub struct Timed<T> {
    pub value: T,
    pub deadline: MemoryDeadline,
}

/// A belief, with or without provenance.
///
/// Most memories are [`Belief::Plain`]: a simple AI has nothing to say about where a belief
/// came from. Involving AIs can record the source and a confidence, which is what lets a
/// consideration discount an inference against a sighting.
#[derive(Debug, Clone, PartialEq, Reflect)]
pub enum Belief<T> {
    /// A belief that carries no provenance.
    Plain(Timed<T>),
    /// A belief that carries provenance.
    Sourced {
        timed: Timed<T>,
        source: MemorySource,
        confidence: Credence,
    },
}

impl<T> Belief<T> {
    /// The belief and its deadline.
    pub fn timed(&self) -> &Timed<T> {
        match self {
            Belief::Plain(timed) => timed,
            Belief::Sourced { timed, .. } => timed,
        }
    }

    /// The believed value.
    pub fn value(&self) -> &T {
        &self.timed().value
    }

    /// When this belief runs out.
    pub fn deadline(&self) -> MemoryDeadline {
        self.timed().deadline
    }

    /// Provenance, when the writer recorded any.
    pub fn attribution(&self) -> Option<(MemorySource, Credence)> {
        match self {
            Belief::Plain(_) => None,
            Belief::Sourced { source, confidence, .. } => Some((*source, *confidence)),
        }
    }

    /// True once the clock has reached the deadline.
    pub fn is_expired(&self, now: MemoryTick) -> bool {
        self.deadline().has_passed(now)
    }
}

/// One slot: a single belief, or several that expire independently.
///
/// The second variant exists because a list of seen enemies is not one belief that is right or
/// wrong - each enemy is believed separately, and each may have been seen at a different moment.
/// Writes replace a slot wholesale: a sensor that has just looked again knows the whole picture,
/// and merging is the caller's business, not the data structure's.
#[derive(Debug, Clone, PartialEq, Reflect)]
pub enum MemorySlot<T> {
    /// Exactly one believed value.
    One(Belief<T>),
    /// Several believed values, each with its own deadline.
    Many(MemoryList<Belief<T>>),
}

impl<T: Clone> MemorySlot<T> {
    /// The beliefs that are still live at `now`.
    pub fn live(&self, now: MemoryTick) -> MemoryList<&Belief<T>> {
        match self {
            MemorySlot::One(belief) => {
                if belief.is_expired(now) {
                    MemoryList::new()
                } else {
                    let mut out = MemoryList::new();
                    out.push(belief);
                    out
                }
            }
            MemorySlot::Many(list) => list.iter().filter(|b| !b.is_expired(now)).collect(),
        }
    }

    /// True if nothing in this slot is still believed.
    pub fn is_empty_at(&self, now: MemoryTick) -> bool {
        match self {
            MemorySlot::One(belief) => belief.is_expired(now),
            MemorySlot::Many(list) => list.iter().all(|b| b.is_expired(now)),
        }
    }
}

// The locks are here because a hivemind means several AIs reach the same beliefs: reads arrive
// through shared references while a sensor is writing, so the map cannot live directly in a
// component that is borrowed mutably.

/// The shared state behind a [`Memory`] handle.
#[derive(Debug, Default)]
pub struct MemoryInner {
    slots: CraniumRwLock<ReflectMap>,
    hive: CraniumRwLock<Option<ThreadSafeWeak<MemoryInner>>>,
}

/// How far up a hivemind chain a read will travel before giving up.
///
/// A weak chain cannot own its nodes, but it can still contain a cycle if a host builds one, so
/// the walk is bounded rather than trusted. Sixteen is far past any sane grouping depth.
pub const MEMORY_HIVE_DEPTH_LIMIT: usize = 16;

/// A handle to one AI's beliefs.
///
/// Cloning is cheap and shares the beliefs: every clone reads and writes the same memory. This
/// is what makes a hivemind possible at all.
#[derive(Debug, Clone)]
pub struct Memory {
    inner: ThreadSafeRef<MemoryInner>,
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

/// What an AI owns.
///
/// The split from [`Memory`] is deliberate. The component is the ECS-facing identity of an
/// agent's beliefs, while the handle is what gets cloned, stored and passed around; a hive
/// member hands out the handle without handing out the component.
#[derive(Component, Debug, Clone)]
pub struct MemoryComponent(pub Memory);

/// What this AI believes under `key`, or `None` if it does not know.
///
/// Three absences arrive here and leave as the same `None`: the entity has no memory at all, it
/// holds no belief under the key, or the belief it holds has expired. A caller can act on none of
/// them differently, and collapsing them is what lets a component be created on the first write
/// rather than on every spawn.
///
/// This does not consult credence or provenance - a stale-but-live belief reads the same as a fresh
/// one. The name leaves room for a credence-aware read to take that distinction over later.
pub fn get_memory<M: MemorySlotMarker>(
    memory: Option<&MemoryComponent>,
    key: impl Into<ReflectMapKey>,
    now: MemoryTick,
) -> Option<M::Base> {
    memory.and_then(|component| component.0.read::<M>(key.into(), now))
}

impl Memory {
    /// A memory with nothing in it.
    pub fn new() -> Self {
        Self {
            inner: ThreadSafeRef::new(MemoryInner::default()),
        }
    }

    /// A memory that defers to `parent` on any belief it does not hold itself.
    pub fn in_hive_of(parent: &Memory) -> Self {
        let memory = Self::new();
        memory.join_hive(parent);
        memory
    }

    /// Starts deferring to `parent`. Local beliefs still win; the link is only consulted on a
    /// miss (nothing stored, or nothing live).
    pub fn join_hive(&self, parent: &Memory) {
        if let Ok(mut link) = self.inner.hive.write() {
            *link = Some(parent.inner.downgrade());
        }
    }

    /// Stops deferring to a parent. Local beliefs are untouched.
    pub fn leave_hive(&self) {
        if let Ok(mut link) = self.inner.hive.write() {
            *link = None;
        }
    }

    /// The memory this one defers to, if it is still alive.
    ///
    /// Returns `None` when the link was never set, or when the owner has been despawned - the
    /// weak link is exactly what stops a dead squad from keeping its members' reads alive.
    pub fn hive(&self) -> Option<Memory> {
        let link = self.inner.hive.read().ok()?;
        let weak = link.as_ref()?;
        weak.upgrade().map(|inner| Memory { inner })
    }

    /// How many slots this memory holds, expired or not.
    pub fn len(&self) -> usize {
        self.inner.slots.read().map(|map| map.len()).unwrap_or(0)
    }

    /// True when this memory holds no slots at all. A hivemind member with an empty memory is
    /// not empty as a *reader*: it still inherits whatever its parent believes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every key stored under this slot type, expired entries included.
    ///
    /// A sweep has to enumerate the slots before deciding about them one at a time.
    pub fn keys<M: MemorySlotMarker>(&self) -> MemoryList<ReflectMapKey> {
        match self.inner.slots.read() {
            Ok(map) => map.keys::<M>(),
            Err(_) => MemoryList::new(),
        }
    }

    // ------------------------------------------------------------------ writes

    /// Writes a whole slot, replacing whatever was there, and returns the old contents.
    ///
    /// This is the escape hatch for the two things the friendly writers cannot express: beliefs
    /// with provenance, and lists whose entries are believed for different lengths of time.
    pub fn write_slot<M: MemorySlotMarker>(&self, key: ReflectMapKey, slot: M::Value) -> Option<M::Value> {
        let guard = self.inner.slots.write();
        match guard {
            Ok(mut map) => map.insert::<M>(key, slot).cloned(),
            Err(_) => None,
        }
    }

    /// Writes one belief, replacing whatever the slot held.
    pub fn write<M: MemorySlotMarker>(&self, key: ReflectMapKey, value: M::Base, ttl: MemoryTtl, now: MemoryTick) {
        let belief = Belief::Plain(Timed {
            value,
            deadline: now.deadline_after(ttl),
        });
        self.write_slot::<M>(key, MemorySlot::One(belief));
    }

    /// Writes one belief that records where it came from.
    pub fn write_sourced<M: MemorySlotMarker>(
        &self,
        key: ReflectMapKey,
        value: M::Base,
        source: MemorySource,
        confidence: Credence,
        ttl: MemoryTtl,
        now: MemoryTick,
    ) {
        let belief = Belief::Sourced {
            timed: Timed {
                value,
                deadline: now.deadline_after(ttl),
            },
            source,
            confidence,
        };
        self.write_slot::<M>(key, MemorySlot::One(belief));
    }

    /// Writes a whole list of beliefs that share one deadline.
    ///
    /// This is the shape a sighting sensor wants: it has just looked, so its list is the current
    /// picture rather than an edit of the previous one. Each entry still carries a deadline of its
    /// own, which is what lets `write_slot` express a list whose entries age differently.
    pub fn write_all<M: MemorySlotMarker>(
        &self,
        key: ReflectMapKey,
        values: impl IntoIterator<Item = M::Base>,
        ttl: MemoryTtl,
        now: MemoryTick,
    ) {
        let deadline = now.deadline_after(ttl);
        let list: MemoryList<Belief<M::Base>> = values
            .into_iter()
            .map(|value| Belief::Plain(Timed { value, deadline }))
            .collect();
        self.write_slot::<M>(key, MemorySlot::Many(list));
    }

    /// Drops a slot entirely, whether or not anything in it had expired.
    /// 
    /// Returns true if something was there.
    pub fn forget<M: MemorySlotMarker>(&self, key: ReflectMapKey) -> bool {
        match self.inner.slots.write() {
            Ok(mut map) => map.remove::<M>(key),
            Err(_) => false,
        }
    }

    // ------------------------------------------------------------------- reads

    /// A copy of the slot exactly as it is stored, expired beliefs included.
    ///
    /// Useful for saving, for debugging, and for a sweeper that has to look at what it is about
    /// to drop. Ordinary readers want one of the `read_*` methods below, which apply the clock.
    pub fn slot<M: MemorySlotMarker>(&self, key: ReflectMapKey) -> Option<M::Value> {
        self.slot_local::<M>(&key)
    }

    fn slot_local<M: MemorySlotMarker>(&self, key: &ReflectMapKey) -> Option<M::Value> {
        let guard = self.inner.slots.read().ok()?;
        guard.get::<M>(key.clone()).cloned()
    }

    /// The single live belief stored for this slot, or inherited from the hive.
    pub fn read<M: MemorySlotMarker>(&self, key: ReflectMapKey, now: MemoryTick) -> Option<M::Base> {
        self.read_belief::<M>(key, now).map(|belief| belief.value().clone())
    }

    /// The single live belief with its provenance, or inherited from the hive.
    pub fn read_belief<M: MemorySlotMarker>(&self, key: ReflectMapKey, now: MemoryTick) -> Option<Belief<M::Base>> {
        let mut current = Some(self.clone());
        let mut walked = 0usize;

        while let Some(memory) = current {
            if walked >= MEMORY_HIVE_DEPTH_LIMIT {
                break;
            }
            walked += 1;

            if let Some(slot) = memory.slot_local::<M>(&key) {
                if let Some(belief) = slot.live(now).into_iter().next() {
                    return Some(belief.clone());
                }
            }

            current = memory.hive();
        }

        None
    }

    /// Every live belief stored for this slot, or inherited from the hive.
    ///
    /// The first memory in the chain holding anything live answers on its own: a parent's list
    /// is not merged with a child's, because a child that has looked has a complete picture and
    /// a union of the two would believe in things neither of them saw.
    pub fn read_all<M: MemorySlotMarker>(&self, key: ReflectMapKey, now: MemoryTick) -> MemoryList<Belief<M::Base>> {
        let mut current = Some(self.clone());
        let mut walked = 0usize;

        while let Some(memory) = current {
            if walked >= MEMORY_HIVE_DEPTH_LIMIT {
                break;
            }
            walked += 1;

            if let Some(slot) = memory.slot_local::<M>(&key) {
                let live: MemoryList<Belief<M::Base>> =
                    slot.live(now).into_iter().cloned().collect();
                if !live.is_empty() {
                    return live;
                }
            }

            current = memory.hive();
        }

        MemoryList::new()
    }

    /// The values from [`Memory::read_all`], without their deadlines.
    pub fn read_all_values<M: MemorySlotMarker>(&self, key: ReflectMapKey, now: MemoryTick) -> MemoryList<M::Base> {
        self.read_all::<M>(key, now)
            .into_iter()
            .map(|belief| belief.value().clone())
            .collect()
    }

    // -------------------------------------------------------------- housekeeping

    /// Drops what has expired from one slot.
    ///
    /// Returns true if the slot as a whole is gone afterwards. Sweeping is per marker type
    /// because the map stores type-erased values: something has to name `M` to read a deadline
    /// out of it.
    // A pass that walks every slot type belongs with the plugin that registers them.
    pub fn sweep_slot<M: MemorySlotMarker>(&self, key: ReflectMapKey, now: MemoryTick) -> bool {
        let Some(slot) = self.slot_local::<M>(&key) else {
            return false;
        };

        match slot {
            MemorySlot::One(belief) => {
                if belief.is_expired(now) {
                    self.forget::<M>(key)
                } else {
                    false
                }
            }
            MemorySlot::Many(mut list) => {
                list.retain(|belief| !belief.is_expired(now));
                if list.is_empty() {
                    self.forget::<M>(key)
                } else {
                    self.write_slot::<M>(key, MemorySlot::Many(list));
                    false
                }
            }
        }
    }
}

use bevy::reflect::{FromReflect, GetTypeRegistration, TypePath, Typed};

/// A marker whose slot holds [`MemorySlot<M::Base>`].
///
/// This is [`ReflectMapTypeMarker`] with the slot shape pinned down, which is what lets a
/// caller write a bare value (`write`) without building a [`MemorySlot`] by hand.
///
/// ```ignore
/// #[derive(TypePath)]
/// struct EnemySightingsSlot;
///
/// impl ReflectMapTypeMarker for EnemySightingsSlot {
///     type Value = MemorySlot<EnemySighting>;
///     const NAME: &'static str = "EnemySightingsSlot";
/// }
///
/// impl MemorySlotMarker for EnemySightingsSlot {
///     type Base = EnemySighting;
/// }
/// ```
pub trait MemorySlotMarker: ReflectMapTypeMarker<Value = MemorySlot<Self::Base>> {
    /// What one entry of this slot believes.
    type Base: Reflect
        + FromReflect
        + Clone
        + Send
        + Sync
        + GetTypeRegistration
        + TypePath
        + Typed
        + 'static;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CraniumCow;

    #[derive(Debug, Clone, PartialEq, Reflect)]
    struct Sighting {
        x: i32,
    }

    #[derive(TypePath)]
    struct EnemiesSlot;

    impl ReflectMapTypeMarker for EnemiesSlot {
        type Value = MemorySlot<Sighting>;
        const NAME: &'static str = "EnemiesSlot";
    }

    impl MemorySlotMarker for EnemiesSlot {
        type Base = Sighting;
    }

    #[derive(TypePath)]
    struct PositionSlot;

    impl ReflectMapTypeMarker for PositionSlot {
        type Value = MemorySlot<Sighting>;
        const NAME: &'static str = "PositionSlot";
    }

    impl MemorySlotMarker for PositionSlot {
        type Base = Sighting;
    }

    fn key(s: &'static str) -> ReflectMapKey {
        CraniumCow::Borrowed(s)
    }

    fn sighting(x: i32) -> Sighting {
        Sighting { x }
    }

    #[test]
    fn a_written_belief_reads_back_until_its_deadline() {
        let memory = Memory::new();
        memory.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(10), MemoryTick(0));

        assert_eq!(memory.read::<EnemiesSlot>(key("enemies"), MemoryTick(9)), Some(sighting(1)));
        assert_eq!(
            memory.read::<EnemiesSlot>(key("enemies"), MemoryTick(10)),
            None,
            "the belief is gone on the tick it was due to expire on, not one tick later"
        );
    }

    #[test]
    fn an_expired_belief_is_still_stored_until_something_sweeps_it() {
        let memory = Memory::new();
        memory.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(10), MemoryTick(0));

        assert_eq!(memory.read::<EnemiesSlot>(key("enemies"), MemoryTick(50)), None);
        assert_eq!(memory.len(), 1, "reading does not mutate, so the slot is still there");
    }

    #[test]
    fn a_list_keeps_a_separate_deadline_per_entry() {
        let memory = Memory::new();
        memory.write_slot::<EnemiesSlot>(
            key("enemies"),
            MemorySlot::Many(vec![
                Belief::Plain(Timed { value: sighting(1), deadline: MemoryDeadline(10) }),
                Belief::Plain(Timed { value: sighting(2), deadline: MemoryDeadline(20) }),
            ]),
        );

        assert_eq!(
            memory.read_all_values::<EnemiesSlot>(key("enemies"), MemoryTick(15)),
            vec![sighting(2)],
            "the entry with the later deadline is the one still believed"
        );
        assert!(memory
            .read_all_values::<EnemiesSlot>(key("enemies"), MemoryTick(20))
            .is_empty());
    }

    #[test]
    fn writing_a_list_replaces_it_rather_than_merging() {
        let memory = Memory::new();
        memory.write_all::<EnemiesSlot>(
            key("enemies"),
            vec![sighting(1), sighting(2)],
            MemoryTtl(50),
            MemoryTick(0),
        );
        memory.write_all::<EnemiesSlot>(key("enemies"), vec![sighting(3)], MemoryTtl(50), MemoryTick(1));

        assert_eq!(
            memory.read_all_values::<EnemiesSlot>(key("enemies"), MemoryTick(2)),
            vec![sighting(3)],
            "the sensor has just looked, so its list is the whole picture"
        );
    }

    #[test]
    fn a_sourced_belief_reports_its_provenance() {
        let memory = Memory::new();
        memory.write_sourced::<PositionSlot>(
            key("self"),
            sighting(4),
            MemorySource::Inference,
            Credence::clamped(0.25),
            MemoryTtl(10),
            MemoryTick(0),
        );

        let belief = memory
            .read_belief::<PositionSlot>(key("self"), MemoryTick(1))
            .expect("a belief");

        assert_eq!(belief.value(), &sighting(4));
        assert_eq!(belief.attribution(), Some((MemorySource::Inference, Credence(0.25))));
    }

    #[test]
    fn a_plain_belief_reports_no_provenance() {
        let memory = Memory::new();
        memory.write::<PositionSlot>(key("self"), sighting(4), MemoryTtl(10), MemoryTick(0));

        let belief = memory
            .read_belief::<PositionSlot>(key("self"), MemoryTick(1))
            .expect("a belief");

        assert_eq!(belief.attribution(), None);
    }

    #[test]
    fn cloning_a_memory_shares_the_beliefs() {
        let memory = Memory::new();
        let handle = memory.clone();

        handle.write::<PositionSlot>(key("self"), sighting(7), MemoryTtl(10), MemoryTick(0));

        assert_eq!(memory.read::<PositionSlot>(key("self"), MemoryTick(1)), Some(sighting(7)));
    }

    #[test]
    fn a_local_belief_shadows_the_hives() {
        let squad = Memory::new();
        squad.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));

        let scout = Memory::in_hive_of(&squad);
        scout.write::<EnemiesSlot>(key("enemies"), sighting(2), MemoryTtl(100), MemoryTick(0));

        assert_eq!(scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), Some(sighting(2)));
        assert_eq!(
            squad.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)),
            Some(sighting(1)),
            "a member's write lands on the member, never on the parent"
        );
    }

    #[test]
    fn a_member_with_no_local_belief_inherits_the_hives() {
        let squad = Memory::new();
        squad.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));
        let scout = Memory::in_hive_of(&squad);

        assert_eq!(scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), Some(sighting(1)));
    }

    #[test]
    fn an_expired_local_belief_falls_through_to_the_hive() {
        let squad = Memory::new();
        squad.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));

        let scout = Memory::in_hive_of(&squad);
        scout.write::<EnemiesSlot>(key("enemies"), sighting(2), MemoryTtl(5), MemoryTick(0));

        assert_eq!(
            scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(6)),
            Some(sighting(1)),
            "a stale private belief gives way to the group's, rather than blocking it"
        );
    }

    #[test]
    fn inheriting_a_belief_does_not_store_one() {
        let squad = Memory::new();
        squad.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));
        let scout = Memory::in_hive_of(&squad);

        assert_eq!(scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), Some(sighting(1)));
        assert!(scout.is_empty(), "reading through a hive is not a write");
    }

    #[test]
    fn a_dead_hive_owner_leaves_the_member_readable() {
        let scout = {
            let squad = Memory::new();
            squad.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));
            Memory::in_hive_of(&squad)
        };

        assert!(scout.hive().is_none(), "the weak link does not keep the squad alive");
        assert_eq!(scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), None);

        scout.write::<EnemiesSlot>(key("enemies"), sighting(9), MemoryTtl(100), MemoryTick(1));
        assert_eq!(scout.read::<EnemiesSlot>(key("enemies"), MemoryTick(2)), Some(sighting(9)));
    }

    #[test]
    fn a_cycle_ends_rather_than_spinning() {
        let a = Memory::new();
        let b = Memory::in_hive_of(&a);
        a.join_hive(&b);

        assert_eq!(
            b.read::<EnemiesSlot>(key("enemies"), MemoryTick(0)),
            None,
            "the walk is bounded, so a host-built cycle cannot hang a decision"
        );
    }

    #[test]
    fn a_chain_deeper_than_the_limit_is_not_reached() {
        let mut memories = vec![Memory::new()];
        for _ in 0..(MEMORY_HIVE_DEPTH_LIMIT + 4) {
            let next = Memory::in_hive_of(memories.last().expect("a parent"));
            memories.push(next);
        }

        memories[0].write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(1000), MemoryTick(0));

        let deepest = memories.last().expect("a memory");
        assert_eq!(
            deepest.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)),
            None,
            "beyond the limit the walk gives up rather than travelling the whole chain"
        );
    }

    #[test]
    fn sweeping_drops_an_expired_single() {
        let memory = Memory::new();
        memory.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(10), MemoryTick(0));

        assert!(!memory.sweep_slot::<EnemiesSlot>(key("enemies"), MemoryTick(9)), "still live");
        assert_eq!(memory.len(), 1);

        assert!(
            memory.sweep_slot::<EnemiesSlot>(key("enemies"), MemoryTick(10)),
            "expired, so the slot goes"
        );
        assert_eq!(memory.len(), 0);
    }

    #[test]
    fn sweeping_a_list_keeps_the_live_entries() {
        let memory = Memory::new();
        memory.write_slot::<EnemiesSlot>(
            key("enemies"),
            MemorySlot::Many(vec![
                Belief::Plain(Timed { value: sighting(1), deadline: MemoryDeadline(10) }),
                Belief::Plain(Timed { value: sighting(2), deadline: MemoryDeadline(30) }),
            ]),
        );

        assert!(!memory.sweep_slot::<EnemiesSlot>(key("enemies"), MemoryTick(20)));
        assert_eq!(
            memory.read_all_values::<EnemiesSlot>(key("enemies"), MemoryTick(20)),
            vec![sighting(2)]
        );
        assert_eq!(memory.len(), 1, "the slot survives while one entry is still believed");

        assert!(memory.sweep_slot::<EnemiesSlot>(key("enemies"), MemoryTick(30)));
        assert_eq!(memory.len(), 0);
    }

    #[test]
    fn sweeping_a_slot_that_was_never_there_is_harmless() {
        let memory = Memory::new();

        assert!(!memory.sweep_slot::<EnemiesSlot>(key("enemies"), MemoryTick(10)));
    }

    #[test]
    fn forgetting_drops_a_live_slot_too() {
        let memory = Memory::new();
        memory.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));

        assert!(memory.forget::<EnemiesSlot>(key("enemies")));
        assert!(!memory.forget::<EnemiesSlot>(key("enemies")), "a second forget finds nothing");
        assert_eq!(memory.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), None);
    }

    #[test]
    fn slots_of_different_kinds_do_not_collide() {
        let memory = Memory::new();
        memory.write::<EnemiesSlot>(key("enemies"), sighting(1), MemoryTtl(100), MemoryTick(0));
        memory.write::<PositionSlot>(key("enemies"), sighting(2), MemoryTtl(100), MemoryTick(0));

        assert_eq!(memory.read::<EnemiesSlot>(key("enemies"), MemoryTick(1)), Some(sighting(1)));
        assert_eq!(memory.read::<PositionSlot>(key("enemies"), MemoryTick(1)), Some(sighting(2)));
    }

    #[test]
    fn a_fabricated_belief_is_an_ordinary_belief() {
        let memory = Memory::new();
        memory.write_sourced::<PositionSlot>(
            key("self"),
            sighting(4),
            MemorySource::Fabricated,
            Credence::clamped(0.9),
            MemoryTtl(10),
            MemoryTick(0),
        );

        assert_eq!(
            memory
                .read_belief::<PositionSlot>(key("self"), MemoryTick(9))
                .and_then(|belief| belief.attribution()),
            Some((MemorySource::Fabricated, Credence(0.9))),
            "a planted belief records where it came from like any other"
        );
        assert_eq!(
            memory.read::<PositionSlot>(key("self"), MemoryTick(10)),
            None,
            "and the clock runs on it like any other"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The ECS side: a clock, a sweep pass, and the registry of what the pass knows how to sweep.
// ---------------------------------------------------------------------------------------------

/// How often the sweep pass runs, in Cranium ticks.
///
/// Reads already treat an expired belief as absent, so sweeping is housekeeping rather than
/// correctness: it reclaims what nobody is going to read again. Zero disables the pass, for a
/// host that would rather sweep on its own schedule.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySweepInterval(pub u64);

impl Default for MemorySweepInterval {
    fn default() -> Self {
        Self(30)
    }
}

/// What one registered sweep does to one memory: drops expired slots, reports how many went.
type SlotSweeper = Box<dyn Fn(&Memory, MemoryTick) -> usize + Send + Sync>;

/// The slot types this app knows how to sweep.
///
/// Sweeping is per marker type because the map stores type-erased values - something has to name
/// `M` to read a deadline out of it. This resource is that something: one closure per registered
/// slot type, and the sweep pass runs them all over every memory.
#[derive(Resource, Default)]
pub struct MemorySlotRegistry {
    sweepers: CraniumKvMap<&'static str, SlotSweeper>,
}

impl MemorySlotRegistry {
    /// Teaches the sweep pass about one slot type.
    pub fn register<M: MemorySlotMarker>(&mut self) {
        self.sweepers.insert(M::NAME, Box::new(sweep_one_marker::<M>));
    }

    /// How many slot types are registered.
    pub fn len(&self) -> usize {
        self.sweepers.len()
    }

    /// True when nothing is registered, so the sweep pass has nothing to do.
    pub fn is_empty(&self) -> bool {
        self.sweepers.is_empty()
    }

    /// Sweeps one memory with every registered slot type, returning how many slots went.
    ///
    /// Public so a host can sweep on its own schedule without going through the pass.
    pub fn sweep(&self, memory: &Memory, now: MemoryTick) -> usize {
        self.sweepers
            .values()
            .map(|sweeper| sweeper(memory, now))
            .sum()
    }
}

fn sweep_one_marker<M: MemorySlotMarker>(memory: &Memory, now: MemoryTick) -> usize {
    let mut dropped = 0;

    for key in memory.keys::<M>() {
        if memory.sweep_slot::<M>(key, now) {
            dropped += 1;
        }
    }

    dropped
}

/// Drops expired slots from every [`MemoryComponent`], on the interval.
fn sweep_memories(
    clock: Res<CraniumClock>,
    interval: Res<MemorySweepInterval>,
    registry: Res<MemorySlotRegistry>,
    memories: Query<&MemoryComponent>,
) {
    if interval.0 == 0 || registry.is_empty() {
        return;
    }

    let now = MemoryTick(clock.tick());
    if now.0 % interval.0 != 0 {
        return;
    }

    for component in memories.iter() {
        registry.sweep(&component.0, now);
    }
}

/// Gives the app a sweep interval and a sweep pass.
///
/// The clock is [`CraniumClock`], installed and advanced by
/// [`crate::clock::CraniumClockPlugin`]; this plugin only makes sure the resource exists, so a
/// host that drives Cranium time itself is not fought by a second advance system. The sweep
/// pass is order-insensitive for the same reason: a read already treats an expired belief as
/// absent, so sweeping one tick earlier or later changes nothing.
///
/// The plugin does not put a [`MemoryComponent`] on anything: which entities have memories is
/// the host business. It also does not register any slot types - that is
/// [`RegisterMemorySlot::register_memory_slot`] - so an app with no registrations sweeps
/// nothing and costs nothing.
pub struct MemoryPlugin;

impl Plugin for MemoryPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CraniumClock>()
            .init_resource::<MemorySweepInterval>()
            .init_resource::<MemorySlotRegistry>()
            .add_systems(
                FixedUpdate,
                sweep_memories.in_set(crate::schedule::CraniumSet::Preflights),
            );
    }
}

/// App extension for the slot types an app uses.
pub trait RegisterMemorySlot {
    /// Registers a slot type for sweeping, persistence and reflection.
    ///
    /// One call makes a [`MemorySlot`] type work end to end: it registers the marker, so capture
    /// and rehydration recognise it; the concrete slot type, so rehydration can rebuild it; and
    /// the sweeper, so expired entries are eventually reclaimed.
    fn register_memory_slot<M: MemorySlotMarker>(&mut self) -> &mut Self;
}

impl RegisterMemorySlot for App {
    fn register_memory_slot<M: MemorySlotMarker>(&mut self) -> &mut Self {
        use crate::reflectmap::registry::RegisterReflectMapMarker;

        self.register_type::<M::Value>();
        self.register_map_marker::<M>();
        self.world_mut()
            .get_resource_or_init::<MemorySlotRegistry>()
            .register::<M>();
        self
    }
}

// ---------------------------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------------------------

#[cfg(feature = "reflectmap_persistence")]
impl Memory {
    /// A copy of the slots exactly as stored, expired beliefs included.
    pub fn snapshot(&self) -> ReflectMap {
        match self.inner.slots.read() {
            Ok(map) => map.clone(),
            Err(_) => ReflectMap::default(),
        }
    }

    /// Replaces every slot with the provided contents.
    ///
    /// The hive link survives: restoring one agent's beliefs should not silently detach it from
    /// its squad.
    pub fn restore(&self, slots: ReflectMap) {
        if let Ok(mut map) = self.inner.slots.write() {
            *map = slots;
        }
    }

    /// Captures the slots into a serialisable snapshot.
    ///
    /// Deadlines travel inside the values, so a restored memory is believed for the same length
    /// of time - measured in Cranium ticks, not in wall clock. A belief that outlived its ticks
    /// while the game was off comes back expired, which is the honest answer rather than a
    /// quietly refreshed lie.
    ///
    /// The hivemind link is deliberately not saved. It is a relationship between agents alive at
    /// the same moment, and the host re-establishes it when it restores the group.
    pub fn save<SV: ReflectMapStorageValue>(
        &self,
        markers: &ReflectMapMarkerRegistry,
        registry: &TypeRegistry,
    ) -> Result<ReflectMapSave<SV>, CaptureError> {
        capture_map(&self.snapshot(), markers, registry)
    }

    /// Rehydrates a snapshot into this memory, replacing whatever it held.
    ///
    /// Entries the app cannot resolve are skipped and reported rather than fatal, so an old save
    /// with a slot type this build no longer knows still loads the rest.
    pub fn load<SV>(
        &self,
        save: &ReflectMapSave<SV>,
        markers: &ReflectMapMarkerRegistry,
        registry: &TypeRegistry,
        report: Option<&mut RehydrateReport>,
    ) where
        SV: ReflectMapStorageValue + for<'a> serde::Deserializer<'a>,
    {
        let slots = rehydrate_map::<SV>(save, markers, registry, report);
        self.restore(slots);
    }
}
