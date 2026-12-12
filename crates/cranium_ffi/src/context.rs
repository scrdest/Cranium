/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Wire types for serialized [`Context`](cranium_core::types::Context)s.
//! 
//! This module is deliberately **types and bytes only**. Turning a `Context` into a payload needs 
//! the marker registry, the app's type registry and the app's declared host-ID registry, all of 
//! which live in `cranium-api` — so the gathering lives there, in `context_payload::encode_context`,
//! and calls [`encode_payload`] here once it has a body.
//! 
//! The split matters because a payload body can only be built correctly by something that knows how 
//! to resolve entity slots to *host* ids; if this crate tried to do that itself it would have to 
//! either depend on `cranium-api` (a cycle) or abstract the host-ID type away behind a callback, 
//! which would lose the compile-time link to the app's declared `I`.
//! 
//! Formats: JSON (human-readable default), CBOR and MessagePack. All three are self-describing, so a 
//! consumer can walk a payload without linking Cranium or knowing any of its types — and so no 
//! "framing" concept is needed to skip entries it does not understand.

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

use serde::ser::{SerializeSeq, SerializeStruct};
use serde::{Serialize, Serializer};

use cranium_core::bevy::reflect::serde::TypedReflectSerializer;
use cranium_core::bevy::reflect::{PartialReflect, TypeRegistry};

/// The version of this crate's FFI surface (not the crate's semver).
/// 
/// Bump this only when a change would break a consumer that *exists*. Cranium has not cut a tagged
/// release yet, so the surface is still version 1 and evolves in place: there is no released ABI to
/// stay compatible with, and a bump would invent a compatibility promise nobody is relying on.
/// 
/// Once there is a release, the rule becomes: any change that could make an older consumer misparse -
/// a field type, a variant's shape, a payload schema - gets a bump and a changelog line, so a host can
/// compare against the value its bindings were generated for and refuse to load a mismatch. That turns
/// a class of silent data corruption into a startup error.
/// 
pub const CRANIUM_API_VERSION: u32 = 1;

/// The wire version of the context payload schema. Stamped into every payload; independent of 
/// [`CRANIUM_API_VERSION`] because the schema may evolve without changing the carrying enum's ABI.
pub const CONTEXT_PAYLOAD_VERSION: u16 = 1;

/// A serialization format Cranium can encode a `Context` into.
/// 
/// All supported formats are self-describing. That is also why Postcard is not offered: it would 
/// need per-entry length framing to be skippable, and it only pays off for Rust-to-Rust consumers, 
/// which CBOR and MessagePack already serve.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFormat {
    /// Human-readable. The default: works with no extra features and no schema.
    Json = 0,
    /// Compact binary, self-describing, decodable from every mainstream language.
    Cbor = 1,
    /// Compact binary, self-describing; a common choice for game state already.
    MessagePack = 2,
}

impl ContextFormat {
    /// JSON, because a host that has done nothing should still be able to read what Cranium says.
    pub const DEFAULT: Self = Self::Json;

    /// The stable tag stamped into payloads and accepted by the negotiation API.
    pub const fn tag(self) -> u16 {
        self as u16
    }

    /// Inverse of [`Self::tag`]. Returns `None` for unknown tags rather than guessing.
    pub const fn from_tag(tag: u16) -> Option<Self> {
        match tag {
            0 => Some(Self::Json),
            1 => Some(Self::Cbor),
            2 => Some(Self::MessagePack),
            _ => None,
        }
    }

    /// True if the corresponding backend was compiled into this build.
    pub const fn is_supported(self) -> bool {
        match self {
            Self::Json => cfg!(feature = "json_support"),
            Self::Cbor => cfg!(feature = "cbor_support"),
            Self::MessagePack => cfg!(feature = "msgpack_support"),
        }
    }

    /// Bitmask of every format this build supports, for `cranium_context_formats_supported`.
    pub const fn supported_mask() -> u32 {
        let mut mask = 0;
        if cfg!(feature = "json_support") { mask |= 1 << 0; }
        if cfg!(feature = "cbor_support") { mask |= 1 << 1; }
        if cfg!(feature = "msgpack_support") { mask |= 1 << 2; }
        mask
    }
}

/// Loosely, what kind of payload a blob holds.
/// 
/// Only meaningful for [`FfiBlob::format`]: context payloads use a [`ContextFormat`] tag (0-2, with 
/// 0 being the default), and everything text-shaped uses this tag. Kept out of the `ContextFormat` 
/// enum on purpose — text is not a `Context` encoding, and a host negotiating context formats should 
/// not have to reason about it.
pub const BLOB_FORMAT_TEXT: u16 = u16::MAX;

/// The tag a serialised allocator state travels under.
/// 
/// Like [`BLOB_FORMAT_TEXT`], kept out of [`ContextFormat`] on purpose: an id watermark and its
/// recycled indices are not a `Context` encoding, and a host negotiating context formats should not
/// have to reason about them. The layout is fixed and versioned by its own module; see
/// [`crate::ids_state`].
pub const BLOB_FORMAT_IDS_STATE: u16 = u16::MAX - 1;

/// Whether Cranium should serialize the `Context` at all.
/// 
/// A host that only needs the action key should set [`ContextFfiMode::None`]: it then pays nothing, 
/// rather than merely paying little.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFfiMode {
    /// Do not serialize. The outgoing message carries a null blob.
    None = 0,
    /// Serialize the full payload (the default).
    Full = 1,
}

impl ContextFfiMode {
    pub const DEFAULT: Self = Self::Full;

    pub const fn tag(self) -> u16 { self as u16 }

    pub const fn from_tag(tag: u16) -> Option<Self> {
        match tag {
            0 => Some(Self::None),
            1 => Some(Self::Full),
            _ => None,
        }
    }
}

/// A `Send`-able reference to a stored payload: which one, and in what format.
/// 
/// Deliberately carries no pointer. A pointer is only meaningful at the instant the host reads it, so
/// [`BlobStore::resolve`](crate::blob::BlobStore::resolve) produces it at hand-off. Computing it
/// earlier would risk handing out a live pointer to an entry the backstop has since reclaimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobHandle {
    /// Opaque handle. Zero means "no payload".
    pub id: u64,
    /// [`ContextFormat`] tag, so the host never has to guess how to read the bytes.
    pub format: u16,
}

impl BlobHandle {
    /// The "no payload" handle.
    pub const NONE: Self = Self { id: 0, format: 0 };

    pub const fn is_none(&self) -> bool {
        self.id == 0
    }

    /// Expands into the pointer view handed to the host.
    /// 
    /// Returns [`FfiBlob::NONE`] if the payload is already gone, so a handle that was released or 
    /// swept degrades to "no payload" rather than to a dangling pointer.
    pub fn resolve(self) -> FfiBlob {
        crate::blob::BlobStore::resolve(self)
    }
}

/// A handle to an encoded payload owned by Cranium.
/// 
/// `ptr`/`len` are valid until the host calls the release function for `id`; that is the host's only
/// obligation. A GC backstop expires forgotten handles so a mistake degrades to "held too long" 
/// rather than a use-after-free.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FfiBlob {
    /// Opaque handle. Zero means "no payload" (mode `None`, or serialization failed).
    pub id: u64,
    /// Start of the payload bytes. Null when `id` is zero.
    pub ptr: *const u8,
    /// Length of the payload in bytes. Never assumed to be NUL-terminated: binary formats contain 
    /// NUL bytes, which is exactly why the length is explicit. Text blobs ([`BLOB_FORMAT_TEXT`]) 
    /// *are* NUL-terminated as a convenience, with the terminator excluded from this length, so a 
    /// C consumer may use either `%.*s` or a plain `%s`.
    pub len: u32,
    /// What kind of payload this is: a [`ContextFormat`] tag for serialized contexts, or 
    /// [`BLOB_FORMAT_TEXT`] for outbound text. Decide how to read the bytes from this, not from the 
    /// message variant: text can arrive in any message that has something to say.
    pub format: u16,
}

impl FfiBlob {
    /// The "no payload" value.
    pub const NONE: Self = Self {
        id: 0,
        ptr: core::ptr::null(),
        len: 0,
        format: 0,
    };

    pub const fn is_none(&self) -> bool {
        self.id == 0
    }

    /// True if this blob carries text rather than a serialized `Context`.
    pub const fn is_text(&self) -> bool {
        self.format == BLOB_FORMAT_TEXT
    }
}

/// Renders a host identifier the way the host itself wrote it.
/// 
/// [`HostIdType`](crate::HostIdType) deliberately carries no `Display` bound, so the wire 
/// representation is expressed separately: numeric ids render as digits, `String` ids as themselves,
/// and [`NativeHostIdType`](crate::NativeHostIdType) variants as their inner value — a host that 
/// sent `42` should get `42` back, not `U64(42)`.
/// 
/// Implement this for a custom host-ID type to make it usable in a serialized `Context`.
pub trait HostIdRender {
    fn render(&self) -> String;
}

impl HostIdRender for String {
    fn render(&self) -> String {
        self.clone()
    }
}

impl HostIdRender for &'static str {
    fn render(&self) -> String {
        (*self).to_string()
    }
}

macro_rules! render_numeric {
    ($($t:ty),* $(,)?) => { $(
        impl HostIdRender for $t {
            fn render(&self) -> String {
                self.to_string()
            }
        }
    )* };
}
render_numeric!(u16, u32, u64, usize, i32, i64);

impl HostIdRender for crate::host_id::NativeHostIdType {
    fn render(&self) -> String {
        match self {
            Self::U64(value) => value.to_string(),
            Self::U32(value) => value.to_string(),
            Self::I64(value) => value.to_string(),
            Self::I32(value) => value.to_string(),
        }
    }
}

/// What went wrong while encoding, if anything.
#[derive(Debug)]
pub enum EncodeError {
    /// The requested format exists but its backend was not compiled into this build.
    FormatNotCompiled(ContextFormat),
    /// The underlying serializer refused the payload.
    Serialization { format: ContextFormat, error: String },
}

/// One slot's value, on its way out.
pub enum EntryValue<'a> {
    /// Serialized natively through the type registry.
    Reflect(&'a dyn PartialReflect),
    /// Already rendered as text: a resolved host id, or the single-value collapse.
    Text(String),
}

/// One slot, ready to be encoded.
pub struct EntryRef<'a> {
    /// The marker's developer-facing name (`ReflectMapTypeMarker::NAME`).
    pub marker: &'a str,
    /// The slot name.
    pub key: &'a str,
    /// The *wire* type of `value`. For a resolved host id this is `"string"`, not the runtime type.
    pub type_path: &'a str,
    pub value: EntryValue<'a>,
}

/// The body of a payload: one bare value, or a keyed map of entries.
/// 
/// Self-describing formats distinguish these by type on the wire, so no explicit shape tag is 
/// needed: `body` is a string, or an array of entries.
pub enum BodyRef<'a> {
    Single(String),
    Multi(&'a [EntryRef<'a>]),
}

/// Serializes a prepared body into bytes in the requested format.
/// 
/// Callers are expected to be `cranium-api`'s `encode_context`, which knows how to gather and 
/// resolve entries; this function has no opinion about where they came from.
pub fn encode_payload(
    format: ContextFormat,
    dropped: u32,
    truncated: bool,
    body: BodyRef<'_>,
    registry: &TypeRegistry,
) -> Result<Vec<u8>, EncodeError> {
    let payload = PayloadSer {
        format,
        dropped,
        truncated,
        body: &body,
        registry,
    };

    #[cfg(feature = "json_support")]
    if format == ContextFormat::Json {
        return serde_json::to_vec(&payload).map_err(|error| EncodeError::Serialization {
            format,
            error: error.to_string(),
        });
    }

    #[cfg(feature = "cbor_support")]
    if format == ContextFormat::Cbor {
        let mut buffer = Vec::new();
        return ciborium::into_writer(&payload, &mut buffer)
            .map(|()| buffer)
            .map_err(|error| EncodeError::Serialization {
                format,
                error: error.to_string(),
            });
    }

    #[cfg(feature = "msgpack_support")]
    if format == ContextFormat::MessagePack {
        return rmp_serde::to_vec_named(&payload).map_err(|error| EncodeError::Serialization {
            format,
            error: error.to_string(),
        });
    }

    Err(EncodeError::FormatNotCompiled(format))
}

// ---------------------------------------------------------------- serialization

struct PayloadSer<'ctx, 'val> {
    format: ContextFormat,
    dropped: u32,
    truncated: bool,
    body: &'ctx BodyRef<'val>,
    registry: &'ctx TypeRegistry,
}

impl Serialize for PayloadSer<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ContextPayload", 5)?;
        state.serialize_field("version", &CONTEXT_PAYLOAD_VERSION)?;
        state.serialize_field("format", &self.format.tag())?;
        state.serialize_field("dropped", &self.dropped)?;
        state.serialize_field("truncated", &self.truncated)?;
        state.serialize_field(
            "body",
            &BodySer {
                body: self.body,
                registry: self.registry,
            },
        )?;
        state.end()
    }
}

struct BodySer<'ctx, 'val> {
    body: &'ctx BodyRef<'val>,
    registry: &'ctx TypeRegistry,
}

impl Serialize for BodySer<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.body {
            BodyRef::Single(text) => serializer.serialize_str(text),
            BodyRef::Multi(entries) => {
                let mut seq = serializer.serialize_seq(Some(entries.len()))?;
                for entry in entries.iter() {
                    seq.serialize_element(&EntrySer {
                        entry,
                        registry: self.registry,
                    })?;
                }
                seq.end()
            }
        }
    }
}

struct EntrySer<'ctx, 'val> {
    entry: &'ctx EntryRef<'val>,
    registry: &'ctx TypeRegistry,
}

impl Serialize for EntrySer<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ContextEntry", 4)?;
        state.serialize_field("marker", self.entry.marker)?;
        state.serialize_field("key", self.entry.key)?;
        state.serialize_field("type_path", self.entry.type_path)?;
        state.serialize_field(
            "value",
            &ValueSer {
                value: &self.entry.value,
                registry: self.registry,
            },
        )?;
        state.end()
    }
}

struct ValueSer<'ctx, 'val> {
    value: &'ctx EntryValue<'val>,
    registry: &'ctx TypeRegistry,
}

impl Serialize for ValueSer<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            EntryValue::Text(text) => serializer.serialize_str(text),
            // The type is carried by the entry's `type_path`, so the value itself is encoded without 
            // Bevy's per-value type annotation. That is the main size win over plain 
            // `ReflectSerializer`.
            EntryValue::Reflect(value) => {
                TypedReflectSerializer::new(*value, self.registry).serialize(serializer)
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// The format plumbing is testable without any Bevy fixtures at all, which is the point of 
    /// keeping it separate from `encode_context`.
    #[test]
    fn a_single_body_encodes_as_a_bare_string() {
        let registry = TypeRegistry::default();

        let bytes = encode_payload(
            ContextFormat::Json,
            0,
            false,
            BodyRef::Single("tree#22".to_string()),
            &registry,
        )
        .expect("encodes");

        let payload: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert_eq!(payload["version"], CONTEXT_PAYLOAD_VERSION);
        assert_eq!(payload["format"], ContextFormat::Json.tag());
        assert_eq!(payload["body"], "tree#22");
        assert_eq!(payload["dropped"], 0);
        assert_eq!(payload["truncated"], false);
    }

    #[test]
    fn an_empty_multi_body_encodes_as_an_empty_sequence() {
        let registry = TypeRegistry::default();

        let bytes = encode_payload(
            ContextFormat::Json,
            1,
            true,
            BodyRef::Multi(&[]),
            &registry,
        )
        .expect("encodes");

        let payload: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert_eq!(payload["body"].as_array().map(|a| a.len()), Some(0));
        assert_eq!(payload["dropped"], 1);
        assert_eq!(payload["truncated"], true);
    }

    #[test]
    fn an_uncompiled_format_is_reported_not_guessed() {
        // Every format this build does not support must fail loudly rather than silently emitting 
        // something else: a host that asked for CBOR and got JSON would misparse.
        for format in [ContextFormat::Json, ContextFormat::Cbor, ContextFormat::MessagePack] {
            if format.is_supported() {
                continue;
            }

            let registry = TypeRegistry::default();
            let result = encode_payload(
                format,
                0,
                false,
                BodyRef::Single("x".to_string()),
                &registry,
            );

            assert!(matches!(result, Err(EncodeError::FormatNotCompiled(_))));
        }
    }

    #[test]
    fn the_supported_mask_agrees_with_the_capabilities() {
        let mask = ContextFormat::supported_mask();
        for format in [ContextFormat::Json, ContextFormat::Cbor, ContextFormat::MessagePack] {
            let bit_set = mask & (1 << format.tag()) != 0;
            assert_eq!(bit_set, format.is_supported(), "format {format:?}");
        }
    }
}
