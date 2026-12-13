/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
use core::{fmt::Display, str::Utf8Error};

use crate::{TriviallyFFIReadable, context::FfiBlob, host_id::NativeHostIdType};

// We need this import or Cargo complains about panic unwinding vOv
use cranium_core::bevy::{platform::sync::Arc, prelude::*};

/// The key a host correlates a reply with, on both channels.
/// 
/// Spelled out rather than re-exported from core because cbindgen resolves aliases through source it
/// has parsed, and an alias whose definition it cannot see reaches the C header as
/// `typedef RequestKey RequestKey;` - which no compiler accepts. Parsing the crate that owns the
/// definition is not an option either: cbindgen panics on that crate's generic containers.
/// 
/// The check below fails to compile if core's key type ever stops being a `u64`.
pub type RequestKey = u64;

const _: fn(cranium_core::types::RequestKey) -> RequestKey = |key| key;

/// Alias for the standard Cranium representation of string data across FFI boundaries. 
/// This is the thing Cranium's DLL/SO interfaces consume directly.
/// 
/// Under the hood, this is a raw C-style string, represented as a pointer. 
pub type FFIRawString = *const core::ffi::c_char;

/// Alias for the standard Cranium representation of FFI string data safely 
/// shepherded into the safe confines of Cranium's own invariants.
pub type FFIIngestedString = Arc<String>;

pub type FFISafeInString<'a> = safer_ffi::prelude::char_p::Ref<'a>;
pub type FFISafeOutString = safer_ffi::string::String;

/// Alias for an FFI-friendly Vec representation.
pub type FFIVec<T> = safer_ffi::vec::Vec<T>;

#[repr(C)]
#[derive(Debug, Clone)]
pub struct FFISpawnRequest<I: Into<NativeHostIdType> + TriviallyFFIReadable + Clone> {
    pub host_id: I,
    pub components: FFIRawString,
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct FFIDespawnRequest<I: Into<NativeHostIdType> + TriviallyFFIReadable + Clone> {
    pub host_id: I,
}

/// One target of a batched decision request.
/// 
/// `request_key` rides on the item rather than on the call, because that is what `ActionChosen` and
/// `NoActionChosen` are correlated by, and one batch may legitimately carry several keys.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct FFIDecisionRequest<I: Into<NativeHostIdType> + TriviallyFFIReadable + Clone> {
    pub host_id: I,
    pub request_key: RequestKey,
}

/// One (Action key, host id) pairing for batched registration or unregistration.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct FFIActionIdPair<I: Into<NativeHostIdType> + TriviallyFFIReadable + Clone> {
    pub action_key: FFIRawString,
    pub host_id: I,
}


/// Turns a normal Rust &str into Cranium's FFI-friendly representation.
/// 
/// IMPORTANT: The input string should contain at least one nul 
/// (i.e. '\0', unquoted) at the end to fit the expected format.
/// 
/// Because of this restriction, the function is unsafe - failing to 
/// ensure the input is nul-terminated will result in a panic!
///  
/// Primarily intended as a convenience for testing FFI calls from Rust 
/// because it's a pretty gnarly piece of boilerplate in those scenarios. 
pub unsafe fn ffi_raw_string_from_str_unchecked(inp: &str) -> FFIRawString {
    core::ffi::CStr::from_bytes_until_nul(
        inp.as_bytes()
    )
    .map_err(|err| {
        #[cfg(feature = "logging")]
        cranium_core::bevy::log::error!("Error converting Rust string {} to FFI string - {}", inp, err)
    })
    .map(|s| s.as_ptr())
    .unwrap()
}

/// Turns a normal Rust &str into Cranium's FFI-friendly representation.
///  
/// Primarily intended as a convenience for testing FFI calls from Rust 
/// because it's a pretty gnarly piece of boilerplate in those scenarios. 
pub fn ffi_raw_string_from_str(inp: &str) -> FFISafeOutString {
    FFISafeOutString::from(inp)
}

/// Fallibly turns the FFIRawString into something slightly more Rust-palatable. 
/// 
/// This is intended purely for internal use for abstraction and boilerplate reduction.
pub unsafe fn try_ingest_string_from_ffi_raw_string<'a>(inp: FFIRawString) -> Result<FFIIngestedString, Utf8Error> {
    // We copy this over to an owned String ASAP to make sure nobody can mess up the data 
    // the pointer is pointer-ing to; after that point, we have ensured a nice safe value.
    unsafe { core::ffi::CStr::from_ptr(inp) }.to_str().map(|s| Arc::new(s.to_string())) }


/// This is a safer_ffi-backed variant of ingest_string_from_ffi_raw_string. 
/// Unlike its non-safer_ffi sibling, it is *entirely* safe.
pub fn safer_ingest_string_from_ffi_raw_string<'a>(inp: FFISafeInString) -> FFIIngestedString {
    // We copy this over to an owned String ASAP to make sure nobody can mess up the data 
    // the pointer is pointer-ing to; after that point, we have ensured a nice safe value.
    Arc::new(inp.to_string())
}

pub fn safe_output_string_from_rust_string(inp: String) -> FFISafeOutString {
    FFISafeOutString::from(inp)
}


/// A tiny reimplementation of Option<T> with a guaranteed repr(C) 
/// and trivial conversion from/to classic Option<T>.
#[repr(C)]
#[derive(Clone)]
pub enum FFIOption<T> {
    Some(T),
    None
}

impl<T> FFIOption<T> {
    pub fn is_some(&self) -> bool {
        match self {
            Self::Some(_) => true,
            Self::None => false,
        }
    }

    pub fn is_none(&self) -> bool {
        match self {
            Self::Some(_) => false,
            Self::None => true,
        }
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for FFIOption<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Some(arg0) => f.debug_tuple("Some").field(arg0).finish(),
            Self::None => write!(f, "None"),
        }
    }
}

impl<T> From<Option<T>> for FFIOption<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            None => FFIOption::None,
            Some(v) => FFIOption::Some(v)
        }
    }
}

impl<T> From<FFIOption<T>> for Option<T> {
    fn from(value: FFIOption<T>) -> Self {
        match value {
            FFIOption::None => Option::None,
            FFIOption::Some(v) => Option::Some(v)
        }
    }
}


/// An enum of all possible state sync operations (Host -> Cranium only!)
#[derive(Debug, Clone)]
pub enum EntityOperation {
    UpsertEntity {
        host_id: NativeHostIdType,
        components: Arc<String>, 
        request_key: RequestKey,
    },

    RemoveEntity {
        host_id: NativeHostIdType, 
        request_key: RequestKey,
    }
}


/// A value the host asked Cranium to remember.
///
/// The C entry points name the type in the function, so nothing is inferred from a tag here: this
/// enum exists only so that one message variant can carry any of the shapes across the channel.
#[derive(Debug, Clone, PartialEq)]
pub enum MemoryWriteValue {
    /// A signed integer.
    Integer(i64),
    /// An unsigned integer, for values a signed `i64` cannot carry.
    Unsigned(u64),
    /// A float.
    Float(f64),
    /// A single-precision float.
    Float32(f32),
    /// A flag.
    Bool(bool),
    /// A string.
    Text(String),
    /// A list of strings.
    TextList(Vec<String>),
    /// An entity, named by the host id the host knows it by.
    ///
    /// Cranium resolves this to a CraniumId before storing it, so a memory never holds a host id.
    HostId(NativeHostIdType),
    /// A list of entities, named by the host ids the host knows them by.
    ///
    /// Resolved as a whole: a list is one belief, and storing only the ids that happened to resolve
    /// would state something the host did not.
    HostIds(Vec<NativeHostIdType>),
}

/// An enum of all possible messages Cranium can receive from the outside world.
#[derive(Debug)]
pub enum ApiInMsg {
    /// A request to terminate the server.
    Shutdown, 

    /// Minimal probe to check if the server is responsive.
    Ping,

    /// [`EntityOperation`]s, batched together for efficiency. The workhorse variant of this enum.
    SyncBatch {
        ops: Vec<EntityOperation>,
    },

    /// Triggers Cranium to run AI decision processing for specified target Entities (by Host ID).
    RequestDecision {
        targets: Vec<(RequestKey, NativeHostIdType)>,
    },

    /// Records a belief on one AI, on the host authority.
    ///
    /// `key` names the belief, `ttl` says how many Cranium ticks it stays believed, and `value`
    /// carries both the data and its type. The AI is addressed by host id; one that has never been
    /// written to gets a memory on this call.
    MemoryWrite {
        /// The AI to write to, by host id.
        target: NativeHostIdType,
        /// The name of the belief.
        key: String,
        /// How long the belief stays valid, in Cranium ticks.
        ttl: u64,
        /// The believed value.
        value: MemoryWriteValue,
    },

    /// Declares how the host wants `Context`s serialized on their way out.
    /// 
    /// Sent once at startup. Cranium answers with `ApiOutMsg::ContextFfiNegotiated` saying what it 
    /// will *actually* do, because the requested format may not have been compiled into this build.
    /// Unknown or unsupported tags are not an error: they fall back to the default and the reply 
    /// reports the fallback, so a newer host still gets a usable answer from an older library.
    ContextFfiPreferences {
        /// [`ContextFormat`](crate::context::ContextFormat) tag.
        format: u16,
        /// [`ContextFfiMode`](crate::context::ContextFfiMode) tag.
        mode: u16,
    },

    /// Declares the host's own identifier for one of Cranium's Action keys.
    /// 
    /// Cranium cannot invent an identifier for your Actions: `ActionChosen` has to carry *your* id 
    /// for the Action, so the pairing has to be declared before any AI that can pick that Action is 
    /// asked to decide. Until a key is registered, Cranium will not emit `ActionChosen` for it at 
    /// all - it logs the unresolvable key instead of shipping an id the host cannot interpret. 
    /// 
    /// Idempotent: re-registering a key replaces the previous pairing (and logs if it displaced 
    /// something in either direction). See `cranium_register_host_action_*` for the C entry points.
    RegisterHostActionId {
        /// The `action_key` of the Action, as it appears in your ActionSets.
        action_key: String,
        /// Whatever your application calls this Action.
        host_id: NativeHostIdType,
        /// Echoed back in the acknowledgement, so a burst of registrations can be matched to replies
        /// without relying on the pairs themselves.
        request_key: RequestKey,
    },

    /// Withdraws a pairing declared by [`ApiInMsg::RegisterHostActionId`].
    /// 
    /// Only removes the pair if the map holds exactly this pairing; a mismatch (the id or the key
    /// currently belongs to something else) changes nothing and says so in the reply. Half-removing a
    /// two-way mapping would leave entries pointing at keys that no longer point back.
    UnregisterHostActionId {
        action_key: String,
        host_id: NativeHostIdType,
        request_key: RequestKey,
    },

    /// Registers several pairings in one message. Answered with one acknowledgement per pair.
    RegisterHostActionIdBatch {
        pairs: Vec<(String, NativeHostIdType)>,
        request_key: RequestKey,
    },

    /// Withdraws several pairings in one message. Answered with one reply per pair.
    UnregisterHostActionIdBatch {
        pairs: Vec<(String, NativeHostIdType)>,
        request_key: RequestKey,
    },

    /// Asks for the current contents of the Action ID registry.
    /// 
    /// Answered with `HostActionIdsListed` (carrying the total) followed by one `HostActionIdEntry`
    /// per pair, so the host can size whatever it is filling in before the entries arrive.
    ListHostActionIds {
        request_key: RequestKey,
    },

    /// Asks for the manifest of committed ActionSets.
    /// 
    /// Answered with `ActionSetManifestListed` (carrying the total) followed by one
    /// `ActionSetManifestEntry` per committed set, so the host can size whatever it is filling in
    /// before the entries arrive. A world with no ActionSet loader reports a count of zero.
    RequestActionSetManifest {
        request_key: RequestKey,
    },

    /// Asks for the allocator state, so the host can persist it.
    /// 
    /// Answered with [`ApiOutMsg::IdStateSaved`]: the watermark, how many recycled indices travel,
    /// and the payload as a blob under
    /// [`BLOB_FORMAT_IDS_STATE`](crate::context::BLOB_FORMAT_IDS_STATE). Persisting the watermark
    /// alone is legitimate - that is safe resume, and it costs only the wasted slots.
    SaveIdState {
        request_key: RequestKey,
    },

    /// Continues minting from state the host saved earlier.
    /// 
    /// `bytes` is the payload [`ApiOutMsg::IdStateSaved`] handed out, passed back verbatim. Empty
    /// `bytes` is safe resume: the watermark applies and nothing is recycled. A payload this build
    /// cannot read is refused rather than reinterpreted, and the watermark is honoured regardless.
    RestoreIdState {
        /// The watermark the host persisted.
        next_index: u32,
        /// The saved payload, or empty for a watermark-only restore.
        bytes: Vec<u8>,
        request_key: RequestKey,
    },
}

/// A repr(C) enum of all possible things Cranium will message about externally. 
/// 
/// This is NOT what the actual Channels carry in Rust, 
/// but it IS what Cranium outputs to users.
#[repr(C)]
#[derive(Debug, Clone)]
pub enum ApiOutMsg {
    /// Server confirms it has gone online.
    CraniumStarted,

    /// Server warns that it is about to shut down. 
    CraniumTerminating,

    /// Response to a Ping request - confirms it's live and responsive.
    Pong,

    /// The core output of Cranium - selected an Action for some AI Agent. 
    ActionChosen {
        host_agent_id: NativeHostIdType, 
        /// The host's own id for the chosen Action - `HostActionIdMap` resolving the Action key
        /// back into whatever id the host registered it under.
        host_action_id: NativeHostIdType,
        /// The serialized `Context`, as a handle into the blob store.
        /// 
        /// Not a `Context`: that is a type-erased hash map with no stable layout, so passing it 
        /// across a C boundary was never meaningful. The host reads the bytes it is pointed at, then 
        /// calls `cranium_blob_release`. `is_none()` means "no payload" - either the host asked for 
        /// `ContextFfiMode::None`, or encoding failed; the decision itself is always still valid.
        host_context: crate::context::FfiBlob,
        request_key: RequestKey,
    },

    /// Feedback message sent if ActionChosen is infeasible for any reason 
    /// (e.g. the entity does not exist, is not AI-enabled, or has nothing to do)
    NoActionChosen {
        host_agent_id: NativeHostIdType, 
        request_key: RequestKey,
        comment: FfiBlob, 
    },

    // Feedback for Spawn ops
    EntitySpawnSuccessful(NativeHostIdType, RequestKey),
    EntitySpawnError(NativeHostIdType, RequestKey, FfiBlob), 

    // Feedback for Despawn ops
    EntityDespawnSuccessful(FFIOption<NativeHostIdType>, RequestKey),
    EntityDespawnError(FFIOption<NativeHostIdType>, RequestKey, FfiBlob),

    /// Cranium's answer to [`ApiInMsg::ContextFfiPreferences`]: what it will actually send.
    /// 
    /// `format` and `mode` are the values in force, which may differ from what was asked for. 
    /// `supported_mask` lets a host see the alternatives instead of negotiating by trial and error.
    ContextFfiNegotiated {
        format: u16,
        mode: u16,
        supported_mask: u32,
    },

    /// A pairing was stored. Confirms storage, not resolvability - see `StagedApiOutMsg`.
    HostActionIdRegistered {
        host_id: NativeHostIdType,
        request_key: RequestKey,
    },

    /// A pairing was withdrawn; `was_registered` is false when this exact pair was not in the map.
    HostActionIdUnregistered {
        host_id: NativeHostIdType,
        request_key: RequestKey,
        was_registered: bool,
    },

    /// A registration or unregistration was refused; `comment` says why.
    HostActionIdRejected {
        host_id: NativeHostIdType,
        request_key: RequestKey,
        comment: FfiBlob,
    },

    /// Header for an enumeration: `count` entries follow.
    HostActionIdsListed {
        request_key: RequestKey,
        count: u64,
    },

    /// One entry of an enumeration; `index` counts from 0.
    HostActionIdEntry {
        index: u64,
        host_id: NativeHostIdType,
        action_key: FfiBlob,
        request_key: RequestKey,
    },

    /// Header for a manifest enumeration: `count` entries follow.
    ActionSetManifestListed {
        request_key: RequestKey,
        count: u64,
    },

    /// One committed ActionSet. The text fields arrive as payloads the host releases; `pack` is
    /// a null payload when the ids in the set do not agree on one.
    ActionSetManifestEntry {
        index: u64,
        request_key: RequestKey,
        action_set: FfiBlob,
        pack: FfiBlob,
        version: u32,
        content_hash: u64,
        action_count: u32,
    },

    /// The allocator state, for the host to persist.
    /// 
    /// `recycled` says how many indices the payload carries; `state.is_none()` means this world has
    /// no allocator to report. The host reads the bytes it is pointed at, then calls
    /// `cranium_blob_release`.
    IdStateSaved {
        next_index: u32,
        recycled: u32,
        state: FfiBlob,
        request_key: RequestKey,
    },

    /// The state now in force after a restore.
    /// 
    /// `accepted` is false when the payload was refused - a foreign version, a truncated body - in
    /// which case `next_index` reflects a watermark-only restore. `dropped` counts the payload's
    /// entries the allocator discarded as unusable, so a host can tell a clean load from one that
    /// silently lost recycling entries.
    IdStateRestored {
        next_index: u32,
        recycled: u32,
        dropped: u32,
        accepted: bool,
        request_key: RequestKey,
    },

}

impl Display for ApiOutMsg {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EntitySpawnError(id, rqkey, err) => {
                f.write_str(&format!(
                    "EntitySpawnError(HostId: {:?}, RequestKey: {:?}, Error: '{}')",
                    id, rqkey, render_text(err)
                ))
            },
            Self::EntityDespawnError(id, rqkey, err) => {
                f.write_str(&format!(
                    "EntityDespawnError(HostId: {:?}, RequestKey: {:?}, Error: '{}')",
                    id, rqkey, render_text(err)
                ))
            },
            Self::NoActionChosen { host_agent_id, request_key, comment } => {
                f.write_str(&format!(
                    "NoActionChosen(HostId: {:?}, RequestKey: {:?}, Comment: '{}')",
                    host_agent_id, 
                    request_key, 
                    render_text(comment)
                ))
            },
            _ => f.write_str(&format!("{:?}", self)),
        }
    }
}



/// Renders a text payload for logging without ever handing out a pointer.
/// 
/// Reading through the store means a message whose payload was already released renders as 
/// `<released>`, instead of dereferencing memory `Display` has no way of knowing the host is done 
/// with.
fn render_text(blob: &FfiBlob) -> String {
    if blob.is_none() {
        return "<none>".to_string();
    }

    match crate::blob::BlobStore::with_bytes(blob.id, |bytes| String::from_utf8_lossy(bytes).into_owned()) {
        Some(text) => text,
        None => "<released>".to_string(),
    }
}

/// This is an 'unbaked' ApiOutMsg that can be used in Messages, but requires FFI-zation. 
/// Critically, this type is NOT repr(C) and is not trying to be. 
/// Types may be mapped into C-friendly types when converting this to an ApiOutMsg.
#[derive(Debug, Clone)]
pub enum StagedApiOutMsg {
    /// Server confirms it has gone online.
    CraniumStarted,

    /// Server warns that it is about to shut down. 
    CraniumTerminating,

    /// Response to a Ping request - confirms it's live and responsive.
    Pong,

    /// The core output of Cranium - selected an Action for some AI Agent. 
    ActionChosen {
        host_agent_id: NativeHostIdType, 
        /// The host's own id for the chosen Action - `HostActionIdMap` resolving the Action key
        /// back into whatever id the host registered it under.
        host_action_id: NativeHostIdType,
        /// Already encoded and stored: the decision handler is the last place that has the marker
        /// registry, the type registry and the host-id registry in hand, so it serializes there and
        /// passes only a handle along the channel. This type stays out of `repr(C)`, so nothing here
        /// crosses the ABI; the handle itself is what [`ApiOutMsg::ActionChosen`] exposes.
        host_context: crate::context::BlobHandle, 
        request_key: RequestKey,
    },

    /// Feedback message sent if ActionChosen is infeasible for any reason 
    /// (e.g. the entity does not exist, is not AI-enabled, or has nothing to do)
    NoActionChosen {
        host_agent_id: NativeHostIdType, 
        request_key: RequestKey,
        comment: Option<Arc<String>>,
    },

    // Feedback for Spawn ops
    EntitySpawnSuccessful(NativeHostIdType, RequestKey),
    EntitySpawnError(NativeHostIdType, RequestKey, Arc<String>), 

    // Feedback for Despawn ops
    EntityDespawnSuccessful(FFIOption<NativeHostIdType>, RequestKey),
    EntityDespawnError(FFIOption<NativeHostIdType>, RequestKey, Arc<String>), 

    /// Cranium's answer to [`ApiInMsg::ContextFfiPreferences`]: what it will actually send.
    ContextFfiNegotiated {
        format: u16,
        mode: u16,
        supported_mask: u32,
    },

    /// A pairing from [`ApiInMsg::RegisterHostActionId`] (or its batch form) was stored.
    /// 
    /// This confirms storage, not resolvability: an ActionSet may not have loaded yet, and a key that
    /// no template ever uses is still a legal key. What it does catch is everything that would
    /// otherwise be silent - a server with no registry, or a key mangled on the way in.
    /// 
    /// The pair is identified by `request_key` + `host_id`; the Action key is not echoed back, because
    /// the host is the one that sent it and a reply that carries it would hand out a payload the host
    /// would then be obliged to release.
    HostActionIdRegistered {
        host_id: NativeHostIdType,
        request_key: RequestKey,
    },

    /// A pairing was withdrawn. `was_registered` is false when the map did not hold this exact pair.
    HostActionIdUnregistered {
        host_id: NativeHostIdType,
        request_key: RequestKey,
        was_registered: bool,
    },

    /// A registration or unregistration was refused, with a reason in `comment`.
    HostActionIdRejected {
        host_id: NativeHostIdType,
        request_key: RequestKey,
        comment: Arc<String>,
    },

    /// Header for an enumeration: `count` entries follow, in order.
    HostActionIdsListed {
        request_key: RequestKey,
        count: u64,
    },

    /// One entry of an enumeration. `index` counts from 0.
    HostActionIdEntry {
        index: u64,
        host_id: NativeHostIdType,
        action_key: Arc<String>,
        request_key: RequestKey,
    },

    /// Header for a manifest enumeration: `count` entries follow.
    ActionSetManifestListed {
        request_key: RequestKey,
        count: u64,
    },

    /// One committed ActionSet, text unbaked. `pack` is `None` when the ids disagree.
    ActionSetManifestEntry {
        index: u64,
        request_key: RequestKey,
        action_set: Arc<String>,
        pack: Option<Arc<String>>,
        version: u32,
        content_hash: u64,
        action_count: u32,
    },

    /// The allocator state, already encoded and stored: the handler is the last place holding the
    /// allocator, so it encodes there and passes only a handle along the channel.
    IdStateSaved {
        next_index: u32,
        recycled: u32,
        state: crate::context::BlobHandle,
        request_key: RequestKey,
    },

    /// The state now in force after a restore; see [`ApiOutMsg::IdStateRestored`].
    IdStateRestored {
        next_index: u32,
        recycled: u32,
        dropped: u32,
        accepted: bool,
        request_key: RequestKey,
    },

}

impl Into<ApiOutMsg> for StagedApiOutMsg {
    fn into(self) -> ApiOutMsg {
        match self {
            Self::CraniumStarted => ApiOutMsg::CraniumStarted,
            Self::CraniumTerminating => ApiOutMsg::CraniumTerminating,
            Self::Pong => ApiOutMsg::Pong,
            Self::ActionChosen { 
                host_agent_id, 
                host_action_id, 
                host_context, 
                request_key 
            } => {
                ApiOutMsg::ActionChosen { 
                    host_agent_id, 
                    host_action_id, 
                    // Resolved here, at hand-off, so the pointer is fresh even if this message sat in
                    // the queue for a while.
                    host_context: host_context.resolve(), 
                    request_key: request_key
                }
            },

            Self::ContextFfiNegotiated { format, mode, supported_mask } => {
                ApiOutMsg::ContextFfiNegotiated { format, mode, supported_mask }
            },
            Self::IdStateSaved { next_index, recycled, state, request_key } => {
                ApiOutMsg::IdStateSaved {
                    next_index,
                    recycled,
                    // Resolved at hand-off, like every other payload handle.
                    state: state.resolve(),
                    request_key,
                }
            },
            Self::IdStateRestored { next_index, recycled, dropped, accepted, request_key } => {
                ApiOutMsg::IdStateRestored { next_index, recycled, dropped, accepted, request_key }
            },
            Self::HostActionIdRegistered { host_id, request_key } => {
                ApiOutMsg::HostActionIdRegistered { host_id, request_key }
            },
            Self::HostActionIdUnregistered { host_id, request_key, was_registered } => {
                ApiOutMsg::HostActionIdUnregistered { host_id, request_key, was_registered }
            },
            Self::HostActionIdRejected { host_id, request_key, comment } => {
                ApiOutMsg::HostActionIdRejected {
                    host_id,
                    request_key,
                    comment: crate::blob::BlobStore::store_text(&comment).resolve(),
                }
            },
            Self::HostActionIdsListed { request_key, count } => {
                ApiOutMsg::HostActionIdsListed { request_key, count }
            },
            Self::HostActionIdEntry { index, host_id, action_key, request_key } => {
                ApiOutMsg::HostActionIdEntry {
                    index,
                    host_id,
                    action_key: crate::blob::BlobStore::store_text(&action_key).resolve(),
                    request_key,
                }
            },
            Self::ActionSetManifestListed { request_key, count } => {
                ApiOutMsg::ActionSetManifestListed { request_key, count }
            }
            Self::ActionSetManifestEntry {
                index,
                request_key,
                action_set,
                pack,
                version,
                content_hash,
                action_count,
            } => {
                ApiOutMsg::ActionSetManifestEntry {
                    index,
                    request_key,
                    action_set: crate::blob::BlobStore::store_text(&action_set).resolve(),
                    pack: match pack {
                        Some(value) => crate::blob::BlobStore::store_text(&value).resolve(),
                        None => FfiBlob::NONE,
                    },
                    version,
                    content_hash,
                    action_count,
                }
            }
            Self::NoActionChosen { host_agent_id, request_key, comment } => {
                ApiOutMsg::NoActionChosen { 
                    host_agent_id, 
                    request_key, 
                    // Text travels as a payload like everything else, so the host releases it when 
                    // it is done with it.
                    comment: match comment {
                        Some(v) => crate::blob::BlobStore::store_text(&v).resolve(),
                        None => FfiBlob::NONE
                    } 
                }
            },
            Self::EntitySpawnSuccessful(id, request_key) => {
                ApiOutMsg::EntitySpawnSuccessful(id, request_key)
            },
            Self::EntitySpawnError(id, request_key, errmsg) => {
                ApiOutMsg::EntitySpawnError(
                    id, 
                    request_key, 
                    crate::blob::BlobStore::store_text(&errmsg).resolve(), 
                )
            },
            Self::EntityDespawnSuccessful(id, request_key) => {
                ApiOutMsg::EntityDespawnSuccessful(id, request_key)
            },
            Self::EntityDespawnError(id, request_key, errmsg) => {
                ApiOutMsg::EntityDespawnError(
                    id, 
                    request_key, 
                    crate::blob::BlobStore::store_text(&errmsg).resolve(),
                )
            },
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// See [`crate::blob::test_store_guard`]: every case here touches the process-wide store.
    fn test_guard() -> cranium_core::bevy::platform::sync::MutexGuard<'static, ()> {
        crate::blob::test_store_guard()
    }

    fn staged_spawn_error(host_id: u64, request_key: RequestKey, text: &str) -> StagedApiOutMsg {
        // A caller may already have terminated its string; that terminator must not reach the host as
        // part of the payload.
        StagedApiOutMsg::EntitySpawnError(
            NativeHostIdType::from(host_id),
            request_key,
            Arc::new(format!("{}\0", text)),
        )
    }

    /// Text has to arrive as a payload the host releases, not as a pointer into an `Arc` whose 
    /// lifetime the host has to guess.
    #[test]
    fn baked_text_arrives_as_a_releasable_payload() {
        let _guard = test_guard();
        crate::blob::BlobStore::clear();

        let baked: ApiOutMsg = staged_spawn_error(7, 42, "Unknown type: DemoThing").into();

        // Matched by reference: the message stays usable for the `Display` assertion below.
        let ApiOutMsg::EntitySpawnError(host_id, request_key, blob) = &baked else {
            panic!("expected an EntitySpawnError, got {:?}", baked);
        };

        assert!(matches!(host_id, NativeHostIdType::U64(7)), "got: {:?}", host_id);
        assert_eq!(*request_key, 42);
        assert!(blob.is_text(), "text carries BLOB_FORMAT_TEXT so a host can tell it apart");
        assert!(!blob.is_none());
        assert_eq!(
            blob.len as usize, "Unknown type: DemoThing".len(),
            "the message text is the payload; the NUL does not count"
        );

        // Readable while live, and Display agrees.
        assert!(format!("{}", baked).contains("Unknown type: DemoThing"));

        assert!(crate::blob::BlobStore::release(blob.id));
    }

    /// `Display` must never dereference a pointer the host may already have released. Reading through 
    /// the store is what makes a stale message render instead of crashing.
    #[test]
    fn display_of_a_released_payload_is_honest_not_unsafe() {
        let _guard = test_guard();
        crate::blob::BlobStore::clear();

        let baked: ApiOutMsg = staged_spawn_error(8, 43, "Payload was bad").into();

        let ApiOutMsg::EntitySpawnError(_, _, blob) = baked else {
            panic!("expected an EntitySpawnError");
        };

        assert!(crate::blob::BlobStore::release(blob.id));

        let rendered = format!("{}", baked);
        assert!(rendered.contains("<released>"), "got: {}", rendered);
    }

    /// Two messages that happen to carry the same `RequestKey` own independent payloads: neither can 
    /// invalidate the other, and releasing one leaves the other readable.
    #[test]
    fn messages_sharing_a_request_key_have_independent_payloads() {
        let _guard = test_guard();
        crate::blob::BlobStore::clear();

        let first: ApiOutMsg = staged_spawn_error(1, 0, "first failure").into();
        let second: ApiOutMsg = staged_spawn_error(2, 0, "second failure").into();

        let (ApiOutMsg::EntitySpawnError(_, _, first_blob), ApiOutMsg::EntitySpawnError(_, _, second_blob)) = (&first, &second) else {
            panic!("expected two EntitySpawnErrors");
        };

        assert!(format!("{}", first).contains("first failure"), "the first message must still be readable");
        assert!(format!("{}", second).contains("second failure"));

        // Distinct handles, and neither release affects the other.
        assert_ne!(first_blob.id, second_blob.id);
        assert!(crate::blob::BlobStore::release(first_blob.id));
        assert!(format!("{}", second).contains("second failure"));

        assert!(crate::blob::BlobStore::release(second_blob.id));
    }

    #[test]
    fn a_comment_less_no_action_chosen_carries_the_null_payload() {
        let _guard = test_guard();
        crate::blob::BlobStore::clear();

        let baked: ApiOutMsg = StagedApiOutMsg::NoActionChosen {
            host_agent_id: NativeHostIdType::from(9u64),
            request_key: 44,
            comment: None,
        }.into();

        let ApiOutMsg::NoActionChosen { comment, .. } = baked else {
            panic!("expected a NoActionChosen");
        };

        assert!(comment.is_none(), "no comment means a null payload, not a dangling one");
        assert!(format!("{}", baked).contains("Comment: '<none>'"));
    }

    /// A manifest entry carries its name as a payload the host releases, and an unscoped set
    /// carries the null payload for its pack rather than a dangling pointer.
    #[test]
    fn a_manifest_entry_bakes_its_text_and_nulls_an_absent_pack() {
        let _guard = test_guard();
        crate::blob::BlobStore::clear();

        let baked: ApiOutMsg = StagedApiOutMsg::ActionSetManifestEntry {
            index: 0,
            request_key: 5,
            action_set: Arc::new("ruin".to_string()),
            pack: None,
            version: 7,
            content_hash: 0x1234,
            action_count: 3,
        }
        .into();

        let ApiOutMsg::ActionSetManifestEntry {
            action_set, pack, version, content_hash, action_count, ..
        } = &baked
        else {
            panic!("expected an ActionSetManifestEntry, got {:?}", baked);
        };

        assert!(action_set.is_text(), "the set name travels as text");
        assert!(pack.is_none(), "no pack means a null payload, not a dangling one");
        assert_eq!(*version, 7);
        assert_eq!(*content_hash, 0x1234);
        assert_eq!(*action_count, 3);
    }
}
