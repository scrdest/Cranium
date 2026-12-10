/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Content identity for saves.
//! 
//! A save that cites content needs to know, later, exactly which content it was made against.
//! "`ruin:burn_mill` existed" is not enough: the same id can be retuned between sessions, and a
//! save that pins only ids would silently accept a definition that no longer behaves the same way.
//! 
//! So an ActionSet is fingerprinted by its *content*, not its name, and the manifest records what
//! the running app actually committed. The hash is hand-rolled rather than borrowed from a hasher
//! in `std`: it has to mean the same thing on every machine, in every build that ships, and across
//! Rust releases - which is exactly what `DefaultHasher` refuses to promise.
//! 
//! Which leaves the canonical form. Two rules do most of the work:
//! 
//! **Action order is preserved**, because it decides ties: the decision loop keeps the first
//! candidate that beats the running best, so reordering a set is an authoring change with an
//! observable effect. Hashing it away would let a save accept content that behaves differently.
//! 
//! **Parameter order is sorted**, because a hash map's iteration order is not specified - hashing
//! it verbatim would fingerprint identical content differently between two runs of the same build,
//! which is worse than useless for a save pin.

use alloc::string::String;
use alloc::vec::Vec;

use bevy::prelude::*;

use crate::actionset::ActionSet;
use crate::considerations::{ConsiderationData, ParamValue};
use crate::types::CraniumList;

/// A stable fingerprint of some content.
/// 
/// 64 bits of FNV-1a. Not cryptographic, and not meant to resist a deliberate collision - it
/// answers "is this the content the save was made against?", not "is this content trustworthy?".
pub type ContentHash = u64;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Everything is hashed through here, so the canonical form lives in one place instead of being
/// re-derived wherever a hash happens to be wanted.
#[derive(Debug, Clone, Copy)]
struct CanonicalHasher {
    state: u64,
}

impl CanonicalHasher {
    fn new() -> Self {
        Self {
            state: FNV_OFFSET_BASIS,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.state ^= *byte as u64;
            self.state = self.state.wrapping_mul(FNV_PRIME);
        }
    }

    /// Length-prefixed, so that `("ab", "c")` and `("a", "bc")` cannot hash alike.
    fn push_str(&mut self, value: &str) {
        self.push_u64(value.len() as u64);
        self.push_bytes(value.as_bytes());
    }

    fn push_u64(&mut self, value: u64) {
        self.push_bytes(&value.to_le_bytes());
    }

    /// Floats are hashed from normalised bits.
    /// 
    /// `-0.0` and `0.0` behave identically and every NaN compares unequal to itself, so hashing raw
    /// bits would make two values no Consideration can tell apart fingerprint differently.
    fn push_f32(&mut self, value: f32) {
        let normalised = match (value == 0.0, value.is_nan()) {
            (true, _) => 0.0f32,
            (_, true) => f32::NAN,
            _ => value,
        };

        self.push_u64(normalised.to_bits() as u64);
    }

    fn finish(&self) -> ContentHash {
        self.state
    }
}

/// One committed ActionSet, pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSetManifestEntry {
    /// The ActionSet name, which is also the key it is committed under.
    pub action_set: String,

    /// The pack its Action ids declare, when they agree on one.
    pub pack: Option<String>,

    /// The version the content declares about itself.
    pub version: u32,

    /// Fingerprint of the content, per [`content_hash`].
    pub content_hash: ContentHash,

    /// How many Actions the set contributes.
    pub action_count: u32,
}

/// Every committed ActionSet, pinned and kept sorted by name.
/// 
/// One entry per ActionSet rather than per pack: the ActionSet is the unit that is loaded,
/// validated and committed, so it is the only unit whose presence can be stated truthfully. A pack
/// spanning several sets appears as several entries - [`ActionSetManifest::pack_hash`] folds them
/// back together for a save that pins packs.
#[derive(Resource, Debug, Clone, Default)]
pub struct ActionSetManifest {
    entries: CraniumList<ActionSetManifestEntry>,
}

impl ActionSetManifest {
    /// Every pinned ActionSet, sorted by name.
    pub fn entries(&self) -> &[ActionSetManifestEntry] {
        self.entries.as_slice()
    }

    /// The entry for one ActionSet, if it is committed.
    pub fn get(&self, action_set: &str) -> Option<&ActionSetManifestEntry> {
        self.entries
            .iter()
            .find(|entry| entry.action_set == action_set)
    }

    /// How many ActionSets are pinned.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is committed.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Pins an ActionSet, replacing any earlier entry for the same name.
    pub fn set(&mut self, entry: ActionSetManifestEntry) {
        let existing = self
            .entries
            .iter()
            .position(|current| current.action_set == entry.action_set)
        ;

        if let Some(index) = existing {
            self.entries[index] = entry;
            return;
        }

        let insertion = self
            .entries
            .iter()
            .position(|current| current.action_set.as_str() > entry.action_set.as_str())
            .unwrap_or(self.entries.len())
        ;

        self.entries.insert(insertion, entry);
    }

    /// Forgets an ActionSet, reporting whether it was pinned.
    pub fn remove(&mut self, action_set: &str) -> bool {
        match self
            .entries
            .iter()
            .position(|entry| entry.action_set == action_set)
        {
            Some(index) => {
                self.entries.remove(index);
                true
            }
            None => false,
        }
    }

    /// One hash covering every ActionSet a pack contributed.
    /// 
    /// `None` when no committed content claims that pack. Entries fold in name order, which the
    /// manifest maintains, so the result never depends on load order.
    pub fn pack_hash(&self, pack: &str) -> Option<ContentHash> {
        let mut hasher = CanonicalHasher::new();
        hasher.push_str("cranium.pack.v1");
        hasher.push_str(pack);

        let mut matched = 0u64;

        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.pack.as_deref() == Some(pack))
        {
            hasher.push_str(entry.action_set.as_str());
            hasher.push_u64(entry.content_hash);
            matched += 1;
        }

        match matched {
            0 => None,
            _ => Some(hasher.finish()),
        }
    }

    /// One hash covering every committed ActionSet.
    /// 
    /// What a save stores to say "this is the content set"; finer pins use
    /// [`ActionSetManifest::get`] or [`ActionSetManifest::pack_hash`].
    pub fn fingerprint(&self) -> ContentHash {
        let mut hasher = CanonicalHasher::new();
        hasher.push_str("cranium.manifest.v1");
        hasher.push_u64(self.entries.len() as u64);

        for entry in self.entries.iter() {
            hasher.push_str(entry.action_set.as_str());
            hasher.push_u64(entry.version as u64);
            hasher.push_u64(entry.content_hash);
        }

        hasher.finish()
    }
}

/// The pack an ActionSet's ids declare, if they all declare the same one.
/// 
/// A set whose Actions disagree is an authoring mistake; reporting `None` is more honest than
/// picking one of them, and each Action id still carries the truth for itself.
pub fn pack_of(set: &ActionSet) -> Option<String> {
    let mut found: Option<&str> = None;

    // Read from the ids, not from the ActionSetOrigin: the origin is derived once per set from
    // the first scoped id, so it is uniform by construction and cannot show a set disagreeing
    // with itself.
    for action in set.actions.iter() {
        let Some((pack, _)) = action.id.as_str().split_once(':') else {
            continue;
        };

        match found {
            None => found = Some(pack),
            Some(existing) if existing != pack => return None,
            _ => {}
        }
    }

    found.map(String::from)
}

/// The canonical fingerprint of one ActionSet's content.
/// 
/// Covers everything that changes what the engine does with it: identity, scoring inputs, LOD
/// bounds, the handler and context fetcher it names, and the parameters it passes. Deliberately
/// does not cover [`ActionSetOrigin`](crate::actions::ActionSetOrigin), which is derived from ids
/// this already hashes.
pub fn content_hash(set: &ActionSet) -> ContentHash {
    let mut hasher = CanonicalHasher::new();

    hasher.push_str("cranium.actionset.v1");
    hasher.push_str(set.name.as_str());
    hasher.push_u64(set.version as u64);
    hasher.push_u64(set.actions.len() as u64);

    for action in set.actions.iter() {
        hasher.push_str(action.id.as_str());
        hasher.push_str(action.name.as_str());
        hasher.push_str(action.action_key.as_str());
        hasher.push_str(action.context_fetcher_name.as_str());
        hasher.push_f32(action.priority);
        hasher.push_u64(action.lod_min.map(|lod| lod as u64 + 1).unwrap_or(0));
        hasher.push_u64(action.lod_max.map(|lod| lod as u64 + 1).unwrap_or(0));
        hasher.push_u64(action.single_valued_context as u64);

        // Consideration order is the gauntlet order, so it decides both cost and which refusal a
        // candidate reports. It is content, not layout.
        hasher.push_u64(action.considerations.len() as u64);

        for consideration in action.considerations.iter() {
            hash_consideration(&mut hasher, consideration);
        }
    }

    hasher.finish()
}

/// The manifest entry a committed ActionSet should be pinned as.
pub fn manifest_entry_for(set: &ActionSet) -> ActionSetManifestEntry {
    ActionSetManifestEntry {
        action_set: set.name.clone(),
        pack: pack_of(set),
        version: set.version,
        content_hash: content_hash(set),
        action_count: set.actions.len() as u32,
    }
}

fn hash_consideration(hasher: &mut CanonicalHasher, consideration: &ConsiderationData) {
    hasher.push_str(consideration.consideration_name.as_str());
    hasher.push_str(consideration.curve_name.as_str());
    hasher.push_f32(consideration.min);
    hasher.push_f32(consideration.max);

    let mut params: Vec<(&str, &ParamValue)> = consideration
        .params
        .iter()
        .map(|(name, value)| (name.as_str(), value))
        .collect()
    ;

    params.sort_by(|left, right| left.0.cmp(right.0));

    hasher.push_u64(params.len() as u64);

    for (name, value) in params {
        hasher.push_str(name);

        // A tag per variant, so `Int(3)`, `Float(3.0)`, `Bool(true)` and `Text("3")` are four
        // different parameters rather than four spellings of the same bytes.
        match value {
            ParamValue::Int(value) => {
                hasher.push_u64(1);
                hasher.push_u64(*value as u64);
            }
            ParamValue::Float(value) => {
                hasher.push_u64(2);
                hasher.push_f32(*value);
            }
            ParamValue::Bool(value) => {
                hasher.push_u64(3);
                hasher.push_u64(*value as u64);
            }
            ParamValue::Text(value) => {
                hasher.push_u64(4);
                hasher.push_str(value.as_str());
            }
        }
    }
}

/// Emitted when an ActionSet is pinned into the manifest, or forgotten by it.
/// 
/// The manifest is the state; this says only that it moved. A consumer that mirrors the
/// manifest - a save writer, a debug overlay, the FFI bridge - reacts to this instead of polling,
/// and decides for itself what the change means for whatever it keeps on disk.
#[derive(Message, Debug, Clone)]
pub struct ActionSetManifestChanged {
    /// The entry as it now stands, or as it stood immediately before it was removed.
    pub entry: ActionSetManifestEntry,

    /// Which of the two happened.
    pub change: ManifestChange,
}

/// How the manifest moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestChange {
    /// A set was validated and pinned, whether or not it replaced an earlier pin.
    Pinned,

    /// The asset for a set was removed, so its pin was dropped.
    Forgotten,
}
