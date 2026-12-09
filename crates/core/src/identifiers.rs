/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Identifiers for key types.
//! 
//! These are, broadly speaking, simple newtype wrappers whose main purpose is to 
//! future-proof the library and allow for the implementations of assorted Traits 
//! that will not 'leak' into the underlying, wrapped type.
//! 
//! Barring exceptional circumstances, all identifiers will be cheap and easy to 
//! convert into at least a reference to their respective underlying types.

use core::borrow::Borrow;

use bevy::prelude::*;
use bevy::reflect::{Reflect};

#[cfg(any(feature = "actionset_loader"))]
use serde::{Serialize, Deserialize};


#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(transparent))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextFetcherIdentifier(pub String);

impl ContextFetcherIdentifier {
    pub fn from_string(value: String) -> Self {
        Self(value)
    }
}

impl<IS: Into<String>> From<IS> for ContextFetcherIdentifier {
    fn from(value: IS) -> Self {
        Self::from_string(value.into())
    }
}

impl ContextFetcherIdentifier {
    /// The identifier as a string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Borrow<str> for ContextFetcherIdentifier {
    fn borrow(&self) -> &str {
        self.0.borrow()
    }
}

impl Borrow<str> for &ContextFetcherIdentifier {
    fn borrow(&self) -> &str {
        self.0.borrow()
    }
}

impl Borrow<String> for ContextFetcherIdentifier {
    fn borrow(&self) -> &String {
        self.0.borrow()
    }
}

impl Borrow<String> for &ContextFetcherIdentifier {
    fn borrow(&self) -> &String {
        self.0.borrow()
    }
}


#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(transparent))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CurveIdentifier(String);

impl CurveIdentifier {
    pub fn from_string(value: String) -> Self {
        Self(value)
    }
}

impl<IS: Into<String>> From<IS> for CurveIdentifier {
    fn from(value: IS) -> Self {
        Self::from_string(value.into())
    }
}

impl CurveIdentifier {
    /// The identifier as a string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Borrow<str> for CurveIdentifier {
    fn borrow(&self) -> &str {
        self.0.borrow()
    }
}

impl Borrow<str> for &CurveIdentifier {
    fn borrow(&self) -> &str {
        self.0.borrow()
    }
}

impl Borrow<String> for CurveIdentifier {
    fn borrow(&self) -> &String {
        self.0.borrow()
    }
}

impl Borrow<String> for &CurveIdentifier {
    fn borrow(&self) -> &String {
        self.0.borrow()
    }
}


#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(transparent))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConsiderationIdentifier(String);


impl ConsiderationIdentifier {
    pub fn from_string(value: String) -> Self {
        Self(value)
    }
}

impl<IS: Into<String>> From<IS> for ConsiderationIdentifier {
    fn from(value: IS) -> Self {
        Self::from_string(value.into())
    }
}

impl Borrow<str> for ConsiderationIdentifier {
    fn borrow(&self) -> &str {
        self.0.borrow()
    }
}

impl ConsiderationIdentifier {
    /// The identifier as a string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl core::fmt::Display for ConsiderationIdentifier {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.fmt(f)
    }
}


/// The separator between the owning Pack and the name inside a pack-qualified identifier.
/// 
/// A qualified identifier carries at most one separator: `pack:action`.
pub const NAMESPACE_SEPARATOR: char = ':';

/// The precedence a `Pack`-tier registration receives when its author does not name one.
/// 
/// Chosen so that content can be raised or lowered on either side without renumbering: the
/// `Unscoped` tier always sorts below every Pack, and `Builtin` always sorts above them.
pub const DEFAULT_PACK_PRIORITY: u16 = 100;

/// Longest accepted identifier, in bytes.
/// 
/// Ids are authored by hand, hashed into fingerprints and shown in logs; an unbounded identifier
/// is a typo rather than a name.
pub const MAX_IDENTIFIER_LEN: usize = 128;

/// The reasons an authored identifier can be rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentifierError {
    /// The identifier is empty.
    Empty,

    /// The identifier is longer than [`MAX_IDENTIFIER_LEN`].
    TooLong {
        /// Length of the rejected identifier.
        len: usize,
        /// The cap it exceeded.
        max: usize,
    },

    /// The identifier carries more than one namespace separator.
    TooManySeparators,

    /// The identifier starts with a separator, so there is no Pack.
    EmptyPack,

    /// The identifier ends with a separator, so there is no name.
    EmptyName,

    /// A Pack identifier carried a namespace separator of its own.
    PackIsNamespaced,

    /// The identifier carries a character that is not legal in an identifier.
    IllegalCharacter {
        /// The offending character.
        character: char,
        /// Its byte offset within the identifier.
        index: usize,
    },
}

impl core::fmt::Display for IdentifierError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Empty => write!(f, "identifier is empty"),
            Self::TooLong { len, max } => {
                write!(f, "identifier is {len} bytes, the limit is {max}")
            }
            Self::TooManySeparators => write!(
                f,
                "identifier carries more than one '{}' separator",
                NAMESPACE_SEPARATOR
            ),
            Self::EmptyPack => write!(f, "identifier has no Pack before the separator"),
            Self::EmptyName => write!(f, "identifier has no name after the separator"),
            Self::PackIsNamespaced => {
                write!(f, "a Pack identifier cannot carry a namespace separator")
            }
            Self::IllegalCharacter { character, index } => write!(
                f,
                "character {character:?} at byte {index} is not legal in an identifier"
            ),
        }
    }
}

/// Splits an identifier into its optional `(pack, name)` halves, rejecting malformed shapes.
/// 
/// This deliberately does not check the characters within each half; [`validate_segment`] does
/// that once the halves are known.
fn split_namespaced(value: &str) -> Result<Option<(&str, &str)>, IdentifierError> {
    if value.is_empty() {
        return Err(IdentifierError::Empty);
    }

    if value.len() > MAX_IDENTIFIER_LEN {
        return Err(IdentifierError::TooLong {
            len: value.len(),
            max: MAX_IDENTIFIER_LEN,
        });
    }

    let mut parts = value.split(NAMESPACE_SEPARATOR);
    let first = parts.next().unwrap_or_default();

    let Some(second) = parts.next() else {
        return Ok(None);
    };

    if parts.next().is_some() {
        return Err(IdentifierError::TooManySeparators);
    }

    if first.is_empty() {
        return Err(IdentifierError::EmptyPack);
    }

    if second.is_empty() {
        return Err(IdentifierError::EmptyName);
    }

    Ok(Some((first, second)))
}

/// Checks the characters a single identifier segment may carry.
/// 
/// Segments are ASCII alphanumeric plus `_`, `-` and `.`; anything else means the author either
/// pasted the wrong thing or is trying to smuggle a path into a key.
fn validate_segment(segment: &str) -> Result<(), IdentifierError> {
    for (index, character) in segment.char_indices() {
        let legal = character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.');

        if !legal {
            return Err(IdentifierError::IllegalCharacter { character, index });
        }
    }

    Ok(())
}

/// The identity of the Pack a piece of content belongs to.
/// 
/// A Pack id is a single unscoped segment: the left half of a `pack:action` identifier.
#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(transparent))]
pub struct PackId(String);

impl PackId {
    /// Wraps a string without validating it.
    /// 
    /// For authored content use [`PackId::parse`]; this exists for values that are already known
    /// good, such as one half of a previously validated identifier.
    pub fn from_string(value: String) -> Self {
        Self(value)
    }

    /// Validates and wraps an authored Pack id.
    pub fn parse(value: &str) -> Result<Self, IdentifierError> {
        if split_namespaced(value)?.is_some() {
            return Err(IdentifierError::PackIsNamespaced);
        }

        validate_segment(value)?;

        Ok(Self(String::from(value)))
    }

    /// The Pack id as a string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Whether this Pack id carries no content.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<IS: Into<String>> From<IS> for PackId {
    fn from(value: IS) -> Self {
        Self::from_string(value.into())
    }
}

impl core::fmt::Display for PackId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.fmt(f)
    }
}

/// The identity of a single Action definition.
/// 
/// `ActionTemplate::name` is prose for humans and `ActionTemplate::action_key` names the Rust
/// handler that runs the Action; neither can identify a *definition*, so anything that cites an
/// Action - a Want, a contract, a save, a history entry - cites this instead.
/// 
/// The authored form is `pack:action`. An identifier without a separator is legal and lands in
/// the `Unscoped` tier, which keeps ActionSets authored before ids existed loading unchanged.
#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq, Default)]
#[cfg_attr(any(feature = "actionset_loader"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "actionset_loader"), serde(transparent))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActionId(String);

impl ActionId {
    /// Wraps a string without validating it.
    /// 
    /// For authored content use [`ActionId::parse`]; this exists for values that are already
    /// known good, such as an id read back from a save.
    pub fn from_string(value: String) -> Self {
        Self(value)
    }

    /// Validates and wraps an authored Action id.
    /// 
    /// Accepts `name` (unscoped) and `pack:name` (Pack-qualified), rejecting empty halves, more
    /// than one separator, and any character that is not ASCII alphanumeric, `_`, `-` or `.`.
    pub fn parse(value: &str) -> Result<Self, IdentifierError> {
        match split_namespaced(value)? {
            Some((pack, name)) => {
                validate_segment(pack)?;
                validate_segment(name)?;
            }
            None => validate_segment(value)?,
        }

        Ok(Self(String::from(value)))
    }

    /// Derives an unscoped id from a human-readable Action name.
    /// 
    /// This is the legacy path: ActionSets authored before ids existed carry none, so the raw
    /// bridge derives one from the name rather than refusing to load. The name is lowercased,
    /// non-alphanumeric runs collapse to a single `_`, leading and trailing separators are
    /// trimmed, and an otherwise empty result becomes `unnamed`.
    /// 
    /// Derived ids are stable for a given name but are not a substitute for authoring one: two
    /// names that slug to the same value collide, and non-ASCII characters are dropped.
    pub fn from_name(name: &str) -> Self {
        let mut slug = String::with_capacity(name.len());
        let mut after_separator = true;

        for character in name.chars() {
            if character.is_ascii_alphanumeric() {
                slug.push(character.to_ascii_lowercase());
                after_separator = false;
            } else if !after_separator {
                slug.push('_');
                after_separator = true;
            }
        }

        while slug.ends_with('_') {
            slug.pop();
        }

        if slug.is_empty() {
            return Self(String::from("unnamed"));
        }

        if slug.len() > MAX_IDENTIFIER_LEN {
            slug.truncate(MAX_IDENTIFIER_LEN);

            while slug.ends_with('_') {
                slug.pop();
            }
        }

        Self(slug)
    }

    /// The Pack this id belongs to, or `None` when it is unscoped.
    pub fn pack(&self) -> Option<&str> {
        match split_namespaced(self.0.as_str()) {
            Ok(Some((pack, _name))) => Some(pack),
            _ => None,
        }
    }

    /// The name half of this id: everything after the separator, or the whole id when unscoped.
    pub fn name(&self) -> &str {
        match split_namespaced(self.0.as_str()) {
            Ok(Some((_pack, name))) => name,
            _ => self.0.as_str(),
        }
    }

    /// The registration tier this id implies.
    /// 
    /// Inferred from the shape of the id, never stored separately: an unscoped id is `Unscoped`,
    /// and a Pack-qualified id is `Pack` at [`DEFAULT_PACK_PRIORITY`]. Neither shape can produce
    /// `Builtin`, which only an explicit registration can claim.
    pub fn tier(&self) -> KeyTier {
        match self.pack() {
            Some(pack) => KeyTier::Pack {
                id: PackId::from_string(String::from(pack)),
                priority: DEFAULT_PACK_PRIORITY,
            },
            None => KeyTier::Unscoped,
        }
    }

    /// The id as a string slice.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Whether this id carries no content.
    /// 
    /// An empty id is the serde default for content authored before ids existed; the raw bridge
    /// fills it from the Action's name before the ActionSet becomes runtime state.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<IS: Into<String>> From<IS> for ActionId {
    fn from(value: IS) -> Self {
        Self::from_string(value.into())
    }
}

impl core::fmt::Display for ActionId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.fmt(f)
    }
}

/// Which registration a key belongs to, and therefore who wins when two of them collide.
/// 
/// Tiers are derived from the shape of a key, not passed alongside it, so publishing content
/// never requires naming a number: only overriding precedence does.
#[derive(Reflect, Clone, Debug, Hash, PartialEq, Eq)]
pub enum KeyTier {
    /// Shipped with Cranium. Wins every collision, and rejects registrations that would replace it.
    Builtin,

    /// Shipped by a Pack of authored content. Precedence is the Pack's priority.
    Pack {
        /// The Pack that owns the registration.
        id: PackId,
        /// Precedence among Packs; higher wins.
        priority: u16,
    },

    /// Unscoped registrations: content authored before namespacing, and quick local experiments.
    /// Sorts below every Pack.
    Unscoped,
}

impl KeyTier {
    /// Infers the tier of a key from its shape.
    /// 
    /// `pack:thing` is `Pack` at [`DEFAULT_PACK_PRIORITY`]; `thing` is `Unscoped`. `Builtin` is
    /// never inferred - it has to be claimed explicitly by Cranium itself.
    pub fn of(key: &str) -> Result<Self, IdentifierError> {
        match split_namespaced(key)? {
            Some((pack, name)) => {
                validate_segment(pack)?;
                validate_segment(name)?;

                Ok(Self::Pack {
                    id: PackId::from_string(String::from(pack)),
                    priority: DEFAULT_PACK_PRIORITY,
                })
            }
            None => {
                validate_segment(key)?;

                Ok(Self::Unscoped)
            }
        }
    }

    /// Replaces the inferred priority.
    /// 
    /// Only meaningful for `Pack`: `Builtin` has no priority to set and `Unscoped` always sorts
    /// below every Pack regardless of the value given.
    pub fn with_priority(self, priority: u16) -> Self {
        match self {
            Self::Pack { id, .. } => Self::Pack { id, priority },
            other => other,
        }
    }

    /// How strongly this tier claims a key, as a comparable pair.
    /// 
    /// Higher wins. Two `Pack` tiers with equal priority are a *conflict* rather than an
    /// ordering, so callers must compare the Packs themselves in that case; this returns the
    /// pair rather than implementing `Ord` precisely so that equal-looking tiers cannot be
    /// silently ordered against each other.
    pub fn precedence(&self) -> (u8, u16) {
        match self {
            Self::Builtin => (2, u16::MAX),
            Self::Pack { priority, .. } => (1, *priority),
            Self::Unscoped => (0, 0),
        }
    }
}

impl core::fmt::Display for KeyTier {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Builtin => write!(f, "builtin"),
            Self::Pack { id, priority } => write!(f, "pack {id} (priority {priority})"),
            Self::Unscoped => write!(f, "unscoped"),
        }
    }
}

/// What a registration should do about the key it claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionOutcome {
    /// The key was not taken.
    Vacant,

    /// The incoming registration takes the key.
    Replaced,

    /// The existing registration keeps the key and the incoming one is dropped.
    Rejected,
}

impl KeyTier {
    /// Decides what a registration at `incoming` should do when `existing` already holds its key.
    /// 
    /// The rule is deterministic by construction: no outcome depends on which registration arrived
    /// first, with one deliberate exception. Two `Pack` registrations at the same priority are
    /// broken by the lexical order of their Pack ids rather than by arrival, so the winner is the
    /// same in every process; two `Unscoped` registrations stay last-write-wins, because that tier
    /// is the local-experiment one where a re-registration is the whole point.
    /// 
    /// A `Builtin` never yields to anything and never replaces another `Builtin`.
    pub fn resolve(existing: Option<&KeyTier>, incoming: &KeyTier) -> CollisionOutcome {
        let Some(existing) = existing else {
            return CollisionOutcome::Vacant;
        };

        let (existing_class, existing_priority) = existing.precedence();
        let (incoming_class, incoming_priority) = incoming.precedence();

        if incoming_class != existing_class {
            return if incoming_class > existing_class {
                CollisionOutcome::Replaced
            } else {
                CollisionOutcome::Rejected
            };
        }

        if incoming_priority != existing_priority {
            return if incoming_priority > existing_priority {
                CollisionOutcome::Replaced
            } else {
                CollisionOutcome::Rejected
            };
        }

        match (existing, incoming) {
            // Same Pack re-registering: the newer registration is the author's edit.
            (
                KeyTier::Pack { id: existing_id, .. },
                KeyTier::Pack { id: incoming_id, .. },
            ) => {
                if existing_id == incoming_id {
                    CollisionOutcome::Replaced
                } else if incoming_id.as_str() < existing_id.as_str() {
                    // Lexical, not arrival order: every process resolves the pair the same way.
                    CollisionOutcome::Replaced
                } else {
                    CollisionOutcome::Rejected
                }
            }

            // Two unscoped registrations: last write wins.
            (KeyTier::Unscoped, KeyTier::Unscoped) => CollisionOutcome::Replaced,

            // Builtins are shipped with the library; one cannot displace another.
            _ => CollisionOutcome::Rejected,
        }
    }
}

/// Which registry a claim belongs to.
/// 
/// Keys are only unique within a registry: a Consideration and an ActionHandler may legitimately
/// share a name, so claims are kept per kind rather than in one flat namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegistryKind {
    /// ActionHandler registrations, keyed by `ActionKey`.
    ActionHandlers,
    /// Consideration registrations, keyed by `ConsiderationIdentifier`.
    Considerations,
    /// ContextFetcher registrations, keyed by `ContextFetcherIdentifier`.
    ContextFetchers,
    /// UtilityCurve registrations, keyed by `UtilityCurveKey`.
    Curves,
}

/// The tier currently claiming each registered key.
/// 
/// Kept beside the registries rather than inside them so that lookups stay untouched: nothing on
/// the hot path needs to know the provenance of a key, only registration does.
#[derive(Resource, Default)]
pub struct KeyClaims(pub crate::types::CraniumKvMap<(RegistryKind, String), KeyTier>);

/// Decides whether a registration may claim `key`, and records the claim if it may.
/// 
/// Returns `(allowed, incoming_tier, existing_tier)` so the caller can log a rejection with both
/// sides named instead of just dropping it.
pub fn adjudicate_key_claim(
    world: &mut World,
    kind: RegistryKind,
    key: &str,
) -> (bool, KeyTier, Option<KeyTier>) {
    let incoming = KeyTier::of(key).unwrap_or(KeyTier::Unscoped);
    let claim_key = (kind, String::from(key));

    let mut claims = world.get_resource_or_init::<KeyClaims>();
    let existing = claims.0.get(&claim_key).cloned();

    match KeyTier::resolve(existing.as_ref(), &incoming) {
        CollisionOutcome::Rejected => (false, incoming, existing),
        CollisionOutcome::Vacant | CollisionOutcome::Replaced => {
            claims.0.insert(claim_key, incoming.clone());

            (true, incoming, existing)
        }
    }
}
