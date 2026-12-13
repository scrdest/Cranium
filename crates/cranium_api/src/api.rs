/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
use core::time::Duration;
use core::{sync::atomic};

use cranium_core::bevy::prelude::*;
#[cfg(feature = "logging")]
use cranium_core::bevy::log;

use cranium_bevy_plugin::CraniumPlugin;
use cranium_ffi::{
    ApiInMsg, ApiOutMsg, ApiStatus, EntityOperation, NativeHostIdType, RequestKey,
    ffi_trait::*,
    FFIActionIdPair, FFIDecisionRequest, FFIIngestedString, FFIRawString, FFISpawnRequest,
};

use crate::channels;
use crate::heartbeat::SHOULD_HEARTBEAT;
use crate::heartbeat::AutoRunHeartbeatPlugin;

/// Triggers AutoRunHeartbeat events, keeping the AutoRun-ing Cranium instance alive.
/// This function is expected to be called periodically by the user from downstream code 
/// as an alternative to driving the whole App themselves.
pub fn request_heartbeat() {
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);
}

pub fn create_app() -> App {
    let mut app = App::new();
    app.add_plugins(CraniumPlugin::default());

    #[cfg(feature = "logging")]
    let log_level = option_env!("CRANIUM_LOG_LEVEL")
        .and_then(|s| {
            match s {
                "DEBUG" => Some(log::Level::DEBUG),
                "INFO" => Some(log::Level::INFO),
                "WARN" => Some(log::Level::WARN),
                "ERROR" => Some(log::Level::ERROR),
                _ => None
            }
        })
        .unwrap_or(log::Level::INFO);

    #[cfg(feature = "logging")]
    app.add_plugins(
        log::LogPlugin { 
            level: log_level, 
            custom_layer: |_| None, 
            filter: "wgpu=error,bevy_render=info,bevy_ecs=info".to_string(),
            fmt_layer: |_| None,
        }
    );
    app
}

pub fn _tick_world(app: &mut App) -> &mut App {
    app.update();
    app
}

pub fn configure_for_autorun(mut app: App) -> App {
    let run_rate = option_env!("CRANIUM_AUTORUN_RATE_MILLISECONDS")
        .map(|s| s.trim().parse::<u64>().ok()).flatten()
        .unwrap_or(200) // 200ms by default
    ; 

    app.add_plugins((
        MinimalPlugins.set(cranium_core::bevy::app::ScheduleRunnerPlugin::run_loop(core::time::Duration::from_millis(run_rate))),
        AutoRunHeartbeatPlugin,
        crate::plugin::ApiChannelsPlugin::<NativeHostIdType>::with_default_bounds(),
    ));
    
    app
}

pub fn autorun(mut app: App) {
    app
    .run();

    // The server has stopped - either an explicit `cranium_shutdown` or the heartbeat timeout - and
    // every payload it handed out belongs to an instance that no longer exists. This is a library:
    // the host process very much survives, and may start another server later, so holding those
    // payloads would be both a leak and a trap - a stale handle must never be able to read into the
    // next instance. Clearing here means a host that forgot a release pays for it once, at teardown.
    let reclaimed = cranium_ffi::BlobStore::clear();

    if reclaimed > 0 {
        #[cfg(feature = "logging")]
        log::warn!(
            "Cranium shut down with {} context payload(s) never released by the host; reclaimed them.",
            reclaimed
        );
        let _ = reclaimed;
    }

    // Same reasoning for the channels themselves: retiring them is what lets a host start another
    // server in this process, and it makes any call made in the meantime report `NotStarted` instead
    // of queueing into a channel nobody is reading. The outbound half stays readable, so a host that
    // is still draining messages does not lose them.
    channels::retire();
}

pub fn create_and_autorun() {
    let app = configure_for_autorun(create_app());
    #[cfg(feature = "logging")]
    log::info!("Created a Cranium Server app, running...");
    autorun(app);
}

pub fn shutdown() -> ApiStatus {
    channels::send_inbound(ApiInMsg::Shutdown)
}

pub fn await_message() -> Option<ApiOutMsg> {
    let receiver = channels::outbound_receiver()?;
    receiver.recv().ok().map(|msg| msg.into())
}

pub fn try_get_message_with_timeout(timeout_milliseconds: u32) -> Option<ApiOutMsg> {
    let receiver = channels::outbound_receiver()?;
    receiver
        .recv_timeout(Duration::from_millis(timeout_milliseconds.into()))
        .ok()
        .map(|msg| msg.into())
}

pub fn try_get_message_with_default_timeout() -> Option<ApiOutMsg> {
    try_get_message_with_timeout(1000)
}

/// Declares how this host wants `Context`s serialized on their way out.
/// 
/// Call once at startup, after the server is live. Cranium answers with
/// `ApiOutMsg::ContextFfiNegotiated`, which reports what it will *actually* send: asking for a format
/// that was not compiled into the library falls back to one that was, rather than failing.
pub fn write_context_ffi_preferences(format: u16, mode: u16) -> ApiStatus {
    channels::send_inbound(ApiInMsg::ContextFfiPreferences { format, mode })
}

pub fn write_ping() -> ApiStatus {
    channels::send_inbound(ApiInMsg::Ping)
}

/// Sends one batch of entity operations down the single inbound channel.
fn send_sync_batch(ops: Vec<EntityOperation>) -> ApiStatus {
    channels::send_inbound(ApiInMsg::SyncBatch { ops })
}

pub fn request_spawn<I: Into<NativeHostIdType>>(
    host_id: I, 
    components: FFIIngestedString, 
    request_key: RequestKey,
) -> ApiStatus {
    // As a UX convenience, spawning entities is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    send_sync_batch(vec![
        EntityOperation::UpsertEntity { 
            host_id: host_id.into(), 
            components: components,
            request_key: request_key,
        }
    ])
}

pub fn request_despawn<I: Into<NativeHostIdType>>(
    host_id: I,
    request_key: RequestKey,
) -> ApiStatus {
    // As a UX convenience, despawning entities is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    send_sync_batch(vec![
        EntityOperation::RemoveEntity { 
            host_id: host_id.into(), 
            request_key: request_key,
        }
    ])
}

/// Handles spawning/updating data for a batch of host entities. 
/// 
/// Returns the status of the batch as a whole, and how many items were accepted for processing. 
/// 
/// In a normal happy-path case, the count is the length of the input batch. In case of a syntax error
/// the count stops at the last item before the first bad one, and nothing after it is processed - so
/// the count also tells you which item was rejected (it is a count, i.e. 1-based, not an index).
/// 
/// Nothing is accepted unless the whole batch reached the server, so a failed send reports 0.
pub fn request_spawn_batch<I: Into<NativeHostIdType> + Clone>(
    items: &[(I, FFIIngestedString)],
    request_key: RequestKey,
) -> (ApiStatus, u64) {
    // As a UX convenience, spawning entities is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    let ops = items
        .iter()
        .map(|(host_id, components)| EntityOperation::UpsertEntity { 
            host_id: host_id.clone().into(), 
            components: components.clone(), 
            request_key: request_key,
        })
        .collect();

    let status = send_sync_batch(ops);

    (status, accepted(status, items.len()))
}

/// Handles despawning Entities for a batch of host entities.
/// 
/// See [`request_spawn_batch`] for what the count means.
pub fn request_despawn_batch<I: Into<NativeHostIdType> + Clone>(
    items: &[I], 
    request_key: RequestKey,
) -> (ApiStatus, u64) {
    // As a UX convenience, despawning entities is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    let ops = items
        .iter()
        .map(|host_id| EntityOperation::RemoveEntity { 
            host_id: host_id.clone().into(), 
            request_key: request_key,
        })
        .collect();

    let status = send_sync_batch(ops);

    (status, accepted(status, items.len()))
}

/// Declares the host's own ID for one of Cranium's Action keys.
/// 
/// `ActionChosen` carries the host's identifier for the chosen Action, and Cranium has no way to 
/// invent one - so every Action key an AI can actually pick must be registered before a decision 
/// is requested. Without a registration Cranium logs the unresolvable key and sends nothing, rather 
/// than emitting an id the host could not map back to an Action.
/// 
/// Register the whole catalogue of pickable actions once, at startup. Re-registering replaces the
/// previous pairing (and logs if it displaced one, in either direction).
/// 
/// The acknowledgement (`ApiOutMsg::HostActionIdRegistered` or `HostActionIdRejected`) carries the
/// `request_key` back, so a burst of registrations can be matched to replies.
pub fn register_host_action_id<I: Into<NativeHostIdType>, S: Into<String>>(
    action_key: S, 
    host_id: I,
    request_key: RequestKey,
) -> ApiStatus {
    channels::send_inbound(ApiInMsg::RegisterHostActionId { 
        action_key: action_key.into(), 
        host_id: host_id.into(), 
        request_key: request_key,
    })
}

/// Withdraws a pairing declared by [`register_host_action_id`].
/// 
/// The reply's `was_registered` says whether the registry actually held that pairing, which is how a
/// host can tell a successful withdrawal from a stale id or a mistyped key.
pub fn unregister_host_action_id<I: Into<NativeHostIdType>, S: Into<String>>(
    action_key: S,
    host_id: I,
    request_key: RequestKey,
) -> ApiStatus {
    channels::send_inbound(ApiInMsg::UnregisterHostActionId {
        action_key: action_key.into(),
        host_id: host_id.into(),
        request_key: request_key,
    })
}

/// Declares several Action key pairings in one call. Answered with one reply per pair.
pub fn register_host_action_batch<I: Into<NativeHostIdType> + Clone, S: AsRef<str>>(
    items: &[(S, I)],
    request_key: RequestKey,
) -> (ApiStatus, u64) {
    let pairs = items
        .iter()
        .map(|(action_key, host_id)| (action_key.as_ref().to_string(), host_id.clone().into()))
        .collect();

    let status = channels::send_inbound(ApiInMsg::RegisterHostActionIdBatch { pairs, request_key });

    (status, accepted(status, items.len()))
}

/// Withdraws several Action key pairings in one call. Answered with one reply per pair.
pub fn unregister_host_action_batch<I: Into<NativeHostIdType> + Clone, S: AsRef<str>>(
    items: &[(S, I)],
    request_key: RequestKey,
) -> (ApiStatus, u64) {
    let pairs = items
        .iter()
        .map(|(action_key, host_id)| (action_key.as_ref().to_string(), host_id.clone().into()))
        .collect();

    let status = channels::send_inbound(ApiInMsg::UnregisterHostActionIdBatch { pairs, request_key });

    (status, accepted(status, items.len()))
}

/// Asks for everything currently in the Action ID registry.
/// 
/// Answered with `ApiOutMsg::HostActionIdsListed` (carrying the total) followed by that many
/// `HostActionIdEntry` messages, so a host can size its array before the entries arrive.
pub fn list_host_actions(request_key: RequestKey) -> ApiStatus {
    channels::send_inbound(ApiInMsg::ListHostActionIds { request_key })
}

/// Asks for the manifest of committed ActionSets.
/// 
/// Answered with `ApiOutMsg::ActionSetManifestListed` (carrying the total) followed by that many
/// `ActionSetManifestEntry` messages. The manifest describes what the loader committed, so a
/// world without the ActionSet loader answers with a count of zero.
pub fn request_action_set_manifest(request_key: RequestKey) -> ApiStatus {
    channels::send_inbound(ApiInMsg::RequestActionSetManifest { request_key })
}

/// Asks for the id allocator state, so the host can persist it.
/// 
/// Answered by `IdStateSaved`, correlated by `request_key`. The recycled indices arrive as a blob the
/// host reads and then releases, like any other payload. Persisting only the watermark is a legal
/// choice: that is safe resume, and it costs nothing but the indices it stops recycling.
pub fn save_id_state(request_key: RequestKey) -> ApiStatus {
    channels::send_inbound(ApiInMsg::SaveIdState { request_key })
}

/// Continues minting from state the host saved earlier.
/// 
/// `bytes` may be null when `len` is zero, which restores the watermark alone. A payload this build
/// cannot read is refused rather than reinterpreted, and the watermark is honoured regardless, so a
/// refused payload degrades to safe resume instead of restarting the index space.
pub fn restore_id_state(
    next_index: u32,
    bytes: *const u8,
    len: usize,
    request_key: RequestKey,
) -> ApiStatus {
    let payload = match unsafe { slice_from_raw(bytes, len) } {
        Some(slice) => slice.to_vec(),
        None => return ApiStatus::InvalidArgument,
    };

    channels::send_inbound(ApiInMsg::RestoreIdState {
        next_index,
        bytes: payload,
        request_key,
    })
}

pub fn request_decision<I: Into<NativeHostIdType>>(host_id: I, request_key: RequestKey) -> ApiStatus {
    // As a UX convenience, querying AIs is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    channels::send_inbound(ApiInMsg::RequestDecision { 
        targets: vec![(request_key, host_id.into())],
    })
}

/// Requests decisions for several AIs in one call.
/// 
/// Each target carries its own `request_key`, because that is what `ActionChosen`/`NoActionChosen`
/// are correlated by. Replies arrive individually, exactly as they do for single requests.
/// 
/// Two requests for the same AI in the same tick are collapsed into one decision by the request
/// queue, so the second key will not be answered - request once per AI per tick.
pub fn request_decision_batch(
    targets: &[(RequestKey, NativeHostIdType)],
) -> (ApiStatus, u64) {
    // As a UX convenience, querying AIs is treated as a heartbeat signal too.
    SHOULD_HEARTBEAT.store(true, atomic::Ordering::Release);

    let status = channels::send_inbound(ApiInMsg::RequestDecision { 
        targets: targets.to_vec(),
    });

    (status, accepted(status, targets.len()))
}

/// How many of `total` items the server took, given the status of the send that carried them.
fn accepted(status: ApiStatus, total: usize) -> u64 {
    match status.is_ok() {
        true => total as u64,
        false => 0,
    }
}

/// Borrows a host-provided array for the duration of one call.
/// 
/// # Safety
/// 
/// `items` must be null, or point at `count` initialised, properly aligned values that stay valid and
/// unmodified for the duration of the call. Cranium never takes ownership of the array, so the host
/// remains responsible for freeing it - with its own allocator, which is the point of borrowing it.
unsafe fn slice_from_raw<'a, T>(items: *const T, count: usize) -> Option<&'a [T]> {
    if count == 0 {
        // Deliberately not `from_raw_parts`: an empty batch may legitimately carry a null pointer.
        return Some(&[]);
    }

    if items.is_null() {
        return None;
    }

    // SAFETY: the caller's contract covers both the pointer and the length.
    Some(unsafe { core::slice::from_raw_parts(items, count) })
}

/// Writes the accepted count if the host asked for it, and passes the status through.
fn report(out_queued: *mut u64, status: ApiStatus, queued: u64) -> ApiStatus {
    if !out_queued.is_null() {
        // SAFETY: the caller promised a writable `u64` when it passed a non-null pointer.
        unsafe { *out_queued = queued; }
    }

    status
}

/// Reads an Action key off the wire, or reports why it could not be read.
fn ingest_action_key(raw: FFIRawString) -> Option<String> {
    if raw.is_null() {
        return None;
    }

    match unsafe {
        // SAFETY: a non-null `FFIRawString` is a nul-terminated C string by contract - see the docs
        // on core::ffi::CStr::from_ptr for the invariants the caller has to uphold.
        raw.try_ffi_read_unsafe()
    } {
        Ok(action_key) => Some(action_key.as_str().to_string()),
        Err(e) => {
            #[cfg(feature = "logging")]
            log::error!("Error parsing an Action key - {:?}", e);
            let _ = e;
            None
        }
    }
}

/// Reads a Components spec off the wire, or reports why it could not be read.
fn ingest_components(raw: FFIRawString) -> Option<FFIIngestedString> {
    if raw.is_null() {
        return None;
    }

    match unsafe {
        // SAFETY: see `ingest_action_key`.
        raw.try_ffi_read_unsafe()
    } {
        Ok(components) => Some(components),
        Err(e) => {
            #[cfg(feature = "logging")]
            log::error!("Error parsing a Components spec - {:?}", e);
            let _ = e;
            None
        }
    }
}

/// Returns the ABI version of this Cranium build.
/// 
/// A host should compare this against the value its own bindings were generated for, and refuse to 
/// load the library if they disagree. That turns a whole class of subtle, silent misparsing - where 
/// the two sides disagree about the layout of [`ApiOutMsg`] - into a clean startup failure.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_api_version() -> u32 {
    cranium_ffi::CRANIUM_API_VERSION
}

/// Releases the payload behind `blob_id`, which came from an `ApiOutMsg::ActionChosen`.
/// 
/// This is the host's only obligation with respect to a context payload. Calling it twice, or for a
/// handle that has already been swept, returns `false` and is harmless.
/// 
/// Slot indices ARE recycled - that is what keeps the store's memory proportional to peak concurrent
/// payloads rather than to every allocation ever made. What makes a stale id safe is the generation
/// tag packed above the slot index: every issuance advances it, so a handle minted for an earlier
/// occupant of a recycled slot fails the identity check and reads as 'already released' instead of
/// resolving to some other agent's context.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_blob_release(blob_id: u64) -> bool {
    cranium_ffi::BlobStore::release(blob_id)
}

/// How many payloads Cranium is still holding. Diagnostics only.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_blob_live_count() -> u64 {
    cranium_ffi::BlobStore::live_count() as u64
}

/// Reclaims payloads the host forgot to release, older than `max_age_seconds`.
/// 
/// The backstop for a leaked handle. Hosts may call this on a timer; a build that never does simply
/// holds payloads until exit, which is a leak rather than a crash.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_blob_sweep(max_age_seconds: u64) -> u64 {
    cranium_ffi::BlobStore::sweep(core::time::Duration::from_secs(max_age_seconds)) as u64
}

/// Bitmask of the context formats this build can produce: bit `N` is set when 
/// `ContextFormat::from_tag(N)` is available.
/// 
/// Lets a host pick a format it can decode without first being told "no" by a negotiation round-trip,
/// and is also reported in `ApiOutMsg::ContextFfiNegotiated` for hosts that prefer to read it there.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_context_formats_supported() -> u32 {
    cranium_ffi::ContextFormat::supported_mask()
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_create_and_autorun() {
    create_and_autorun();
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_shutdown() -> ApiStatus {
    shutdown()
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_keepalive() {
    request_heartbeat();
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_await_message() -> cranium_ffi::FFIOption<ApiOutMsg> {
    await_message().into()
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_try_get_message_with_timeout(timeout_milliseconds: u32) -> cranium_ffi::FFIOption<ApiOutMsg> {
    try_get_message_with_timeout(timeout_milliseconds).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_try_get_message_with_default_timeout() -> cranium_ffi::FFIOption<ApiOutMsg> {
    try_get_message_with_default_timeout().into()
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_write_ping() -> ApiStatus {
    write_ping()
}

/// Declares the host's preferred context format and mode; see [`write_context_ffi_preferences`].
#[unsafe(no_mangle)]
pub extern "C" fn cranium_write_context_ffi_preferences(format: u16, mode: u16) -> ApiStatus {
    write_context_ffi_preferences(format, mode)
}

/// Asks for the Action ID registry's contents; see [`list_host_actions`].
/// 
/// Answered on the outbound channel with one `HostActionIdsListed` followed by that many
/// `HostActionIdEntry` messages. Each entry's Action key is a payload handle the host releases.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_list_host_actions(request_key: RequestKey) -> ApiStatus {
    list_host_actions(request_key)
}

/// Asks for the id allocator state; see [`save_id_state`].
/// 
/// Answered on the outbound channel by `IdStateSaved`, carrying the watermark and a payload handle
/// the host releases once it has persisted the bytes.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_ids_save(request_key: RequestKey) -> ApiStatus {
    save_id_state(request_key)
}

/// Restores a previously saved id allocator state; see [`restore_id_state`].
/// 
/// `bytes` is the payload `IdStateSaved` handed out, passed back verbatim, and may be null with
/// `len` zero to restore the watermark alone. Answered by `IdStateRestored`.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_ids_restore(
    next_index: u32,
    bytes: *const u8,
    len: usize,
    request_key: RequestKey,
) -> ApiStatus {
    restore_id_state(next_index, bytes, len, request_key)
}

// One of the great joys of C is that we have no generics, so we need to implement a wrapper function 
// for every single one of the types that we want to support. This macro automates that somewhat, making 
// it easier to add new supported types or functions in the future.
// 
// It currently requires writing out the names of all the implemented functions, as I couldn't be bothered 
// to add in `paste` as a dependency and I kind of like the explicitness. 
/// Requests a spawn (or an update) of one host entity.
/// 
/// `components` is a nul-terminated JSON-ish Components spec; Cranium copies it during the
/// call, so the host may free it as soon as this returns.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_u64(
    host_id: u64, 
    components: FFIRawString, 
    request_key: RequestKey
) -> ApiStatus {
    match ingest_components(components) {
        Some(components) => request_spawn(host_id, components, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_u64(host_id: u64, request_key: RequestKey) -> ApiStatus {
    request_despawn(host_id, request_key)
}

/// Requests spawns/updates for a batch of host entities.
/// 
/// `items` must point at `count` readable values; the array is borrowed for the duration of
/// the call and never freed by Cranium. `out_queued` may be null, or point at a `u64` that
/// receives how many items were accepted (see [`request_spawn_batch`]).
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_batch_u64(
    items: *const FFISpawnRequest<u64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    // A batch stops at the first item that cannot be read, which is what makes the reported
    // count double as the position of the offending item.
    let mut parsed = Vec::new();

    for item in items {
        match ingest_components(item.components) {
            Some(components) => parsed.push((item.host_id.clone(), components)),
            None => break,
        }
    }

    let (status, _) = request_spawn_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests despawns for a batch of host entities; see the spawn variant for the contract.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_batch_u64(
    items: *const u64,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let (status, queued) = request_despawn_batch(items, request_key);

    report(out_queued, status, queued)
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_u64(host_id: u64, request_key: RequestKey) -> ApiStatus {
    request_decision(host_id, request_key)
}

/// Requests decisions for several AIs in one call.
/// 
/// `items` must point at `count` readable values; the array is borrowed and never freed by
/// Cranium. Each item carries its own `request_key`, which is what the reply is matched by.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_batch_u64(
    items: *const FFIDecisionRequest<u64>,
    count: usize,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let targets: Vec<(RequestKey, NativeHostIdType)> = items
        .iter()
        .map(|item| (item.request_key, item.host_id.clone().into()))
        .collect();

    let (status, queued) = request_decision_batch(&targets);

    report(out_queued, status, queued)
}

/// Declares this host's identifier for one of Cranium's Action keys; see
/// [`register_host_action_id`].
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_u64(
    action_key: FFIRawString,
    host_id: u64,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => register_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Withdraws a pairing declared by the matching register call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_u64(
    action_key: FFIRawString,
    host_id: u64,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => unregister_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Declares several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_batch_u64(
    items: *const FFIActionIdPair<u64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = register_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Withdraws several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_batch_u64(
    items: *const FFIActionIdPair<u64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = unregister_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests a spawn (or an update) of one host entity.
/// 
/// `components` is a nul-terminated JSON-ish Components spec; Cranium copies it during the
/// call, so the host may free it as soon as this returns.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_u32(
    host_id: u32, 
    components: FFIRawString, 
    request_key: RequestKey
) -> ApiStatus {
    match ingest_components(components) {
        Some(components) => request_spawn(host_id, components, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_u32(host_id: u32, request_key: RequestKey) -> ApiStatus {
    request_despawn(host_id, request_key)
}

/// Requests spawns/updates for a batch of host entities.
/// 
/// `items` must point at `count` readable values; the array is borrowed for the duration of
/// the call and never freed by Cranium. `out_queued` may be null, or point at a `u64` that
/// receives how many items were accepted (see [`request_spawn_batch`]).
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_batch_u32(
    items: *const FFISpawnRequest<u32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    // A batch stops at the first item that cannot be read, which is what makes the reported
    // count double as the position of the offending item.
    let mut parsed = Vec::new();

    for item in items {
        match ingest_components(item.components) {
            Some(components) => parsed.push((item.host_id.clone(), components)),
            None => break,
        }
    }

    let (status, _) = request_spawn_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests despawns for a batch of host entities; see the spawn variant for the contract.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_batch_u32(
    items: *const u32,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let (status, queued) = request_despawn_batch(items, request_key);

    report(out_queued, status, queued)
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_u32(host_id: u32, request_key: RequestKey) -> ApiStatus {
    request_decision(host_id, request_key)
}

/// Requests decisions for several AIs in one call.
/// 
/// `items` must point at `count` readable values; the array is borrowed and never freed by
/// Cranium. Each item carries its own `request_key`, which is what the reply is matched by.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_batch_u32(
    items: *const FFIDecisionRequest<u32>,
    count: usize,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let targets: Vec<(RequestKey, NativeHostIdType)> = items
        .iter()
        .map(|item| (item.request_key, item.host_id.clone().into()))
        .collect();

    let (status, queued) = request_decision_batch(&targets);

    report(out_queued, status, queued)
}

/// Declares this host's identifier for one of Cranium's Action keys; see
/// [`register_host_action_id`].
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_u32(
    action_key: FFIRawString,
    host_id: u32,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => register_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Withdraws a pairing declared by the matching register call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_u32(
    action_key: FFIRawString,
    host_id: u32,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => unregister_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Declares several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_batch_u32(
    items: *const FFIActionIdPair<u32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = register_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Withdraws several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_batch_u32(
    items: *const FFIActionIdPair<u32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = unregister_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests a spawn (or an update) of one host entity.
/// 
/// `components` is a nul-terminated JSON-ish Components spec; Cranium copies it during the
/// call, so the host may free it as soon as this returns.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_i64(
    host_id: i64, 
    components: FFIRawString, 
    request_key: RequestKey
) -> ApiStatus {
    match ingest_components(components) {
        Some(components) => request_spawn(host_id, components, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_i64(host_id: i64, request_key: RequestKey) -> ApiStatus {
    request_despawn(host_id, request_key)
}

/// Requests spawns/updates for a batch of host entities.
/// 
/// `items` must point at `count` readable values; the array is borrowed for the duration of
/// the call and never freed by Cranium. `out_queued` may be null, or point at a `u64` that
/// receives how many items were accepted (see [`request_spawn_batch`]).
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_batch_i64(
    items: *const FFISpawnRequest<i64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    // A batch stops at the first item that cannot be read, which is what makes the reported
    // count double as the position of the offending item.
    let mut parsed = Vec::new();

    for item in items {
        match ingest_components(item.components) {
            Some(components) => parsed.push((item.host_id.clone(), components)),
            None => break,
        }
    }

    let (status, _) = request_spawn_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests despawns for a batch of host entities; see the spawn variant for the contract.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_batch_i64(
    items: *const i64,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let (status, queued) = request_despawn_batch(items, request_key);

    report(out_queued, status, queued)
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_i64(host_id: i64, request_key: RequestKey) -> ApiStatus {
    request_decision(host_id, request_key)
}

/// Requests decisions for several AIs in one call.
/// 
/// `items` must point at `count` readable values; the array is borrowed and never freed by
/// Cranium. Each item carries its own `request_key`, which is what the reply is matched by.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_batch_i64(
    items: *const FFIDecisionRequest<i64>,
    count: usize,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let targets: Vec<(RequestKey, NativeHostIdType)> = items
        .iter()
        .map(|item| (item.request_key, item.host_id.clone().into()))
        .collect();

    let (status, queued) = request_decision_batch(&targets);

    report(out_queued, status, queued)
}

/// Declares this host's identifier for one of Cranium's Action keys; see
/// [`register_host_action_id`].
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_i64(
    action_key: FFIRawString,
    host_id: i64,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => register_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Withdraws a pairing declared by the matching register call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_i64(
    action_key: FFIRawString,
    host_id: i64,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => unregister_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Declares several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_batch_i64(
    items: *const FFIActionIdPair<i64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = register_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Withdraws several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_batch_i64(
    items: *const FFIActionIdPair<i64>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = unregister_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests a spawn (or an update) of one host entity.
/// 
/// `components` is a nul-terminated JSON-ish Components spec; Cranium copies it during the
/// call, so the host may free it as soon as this returns.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_i32(
    host_id: i32, 
    components: FFIRawString, 
    request_key: RequestKey
) -> ApiStatus {
    match ingest_components(components) {
        Some(components) => request_spawn(host_id, components, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_i32(host_id: i32, request_key: RequestKey) -> ApiStatus {
    request_despawn(host_id, request_key)
}

/// Requests spawns/updates for a batch of host entities.
/// 
/// `items` must point at `count` readable values; the array is borrowed for the duration of
/// the call and never freed by Cranium. `out_queued` may be null, or point at a `u64` that
/// receives how many items were accepted (see [`request_spawn_batch`]).
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_spawn_batch_i32(
    items: *const FFISpawnRequest<i32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    // A batch stops at the first item that cannot be read, which is what makes the reported
    // count double as the position of the offending item.
    let mut parsed = Vec::new();

    for item in items {
        match ingest_components(item.components) {
            Some(components) => parsed.push((item.host_id.clone(), components)),
            None => break,
        }
    }

    let (status, _) = request_spawn_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Requests despawns for a batch of host entities; see the spawn variant for the contract.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_despawn_batch_i32(
    items: *const i32,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let (status, queued) = request_despawn_batch(items, request_key);

    report(out_queued, status, queued)
}

#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_i32(host_id: i32, request_key: RequestKey) -> ApiStatus {
    request_decision(host_id, request_key)
}

/// Requests decisions for several AIs in one call.
/// 
/// `items` must point at `count` readable values; the array is borrowed and never freed by
/// Cranium. Each item carries its own `request_key`, which is what the reply is matched by.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_request_decision_batch_i32(
    items: *const FFIDecisionRequest<i32>,
    count: usize,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let targets: Vec<(RequestKey, NativeHostIdType)> = items
        .iter()
        .map(|item| (item.request_key, item.host_id.clone().into()))
        .collect();

    let (status, queued) = request_decision_batch(&targets);

    report(out_queued, status, queued)
}

/// Declares this host's identifier for one of Cranium's Action keys; see
/// [`register_host_action_id`].
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_i32(
    action_key: FFIRawString,
    host_id: i32,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => register_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Withdraws a pairing declared by the matching register call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_i32(
    action_key: FFIRawString,
    host_id: i32,
    request_key: RequestKey,
) -> ApiStatus {
    match ingest_action_key(action_key) {
        Some(action_key) => unregister_host_action_id(action_key, host_id, request_key),
        None => ApiStatus::InvalidArgument,
    }
}

/// Declares several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_register_host_action_batch_i32(
    items: *const FFIActionIdPair<i32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = register_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

/// Withdraws several Action key pairings in one call; answered with one reply per pair.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_unregister_host_action_batch_i32(
    items: *const FFIActionIdPair<i32>,
    count: usize,
    request_key: RequestKey,
    out_queued: *mut u64,
) -> ApiStatus {
    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return report(out_queued, ApiStatus::InvalidArgument, 0),
    };

    let mut parsed = Vec::new();

    for item in items {
        match ingest_action_key(item.action_key) {
            Some(action_key) => parsed.push((action_key, item.host_id.clone())),
            None => break,
        }
    }

    let (status, _) = unregister_host_action_batch(&parsed, request_key);

    report(out_queued, status, accepted(status, parsed.len()))
}

// Memory writes: one entry point per (host id type, value type) pair, because C has no generics.
//
// Nine value types across four host id types, written out rather than generated: the C header comes
// from cbindgen, which parses source and cannot see what a macro would expand to, so an entry point
// this file does not spell out is missing from the header a host compiles against.

/// Records a belief on one AI, on the authority of the host.
///
/// `key` names the belief and `ttl` is how many Cranium ticks it stays believed. Writing the same
/// key again replaces the previous belief of the same type.
fn request_memory_write(
    target: NativeHostIdType,
    key: String,
    ttl: u64,
    value: cranium_ffi::MemoryWriteValue,
) -> ApiStatus {
    channels::send_inbound(ApiInMsg::MemoryWrite { target, key, ttl, value })
}

// A belief name is a plain string, but it is copied out of the host buffer the same way an Action
// key is, so the host may free its string as soon as the call returns.
fn ingest_memory_key(raw: FFIRawString) -> Option<String> {
    ingest_action_key(raw)
}

/// Defines one entry point for a value that crosses as a plain scalar.
/// Records an `f64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_f64(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: f64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `f32` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_f32(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: f32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float32(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `i64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_i64(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: i64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Integer(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `u64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_u64(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: u64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Unsigned(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `bool` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_bool(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: bool,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Bool(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a string belief on one AI, on the authority of the host.
///
/// `key` and `value` are nul-terminated; both are copied during the call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_string(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: FFIRawString,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    match ingest_memory_key(value) {
        Some(value) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Text(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a list-of-strings belief on one AI, on the authority of the host.
///
/// `items` must point at `count` readable nul-terminated strings; the array is borrowed for
/// the duration of the call and never freed by Cranium. Every entry shares one deadline.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_string_list(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    items: *const FFIRawString,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return ApiStatus::InvalidArgument,
    };

    let mut values = Vec::with_capacity(items.len());

    for item in items {
        match ingest_memory_key(*item) {
            Some(value) => values.push(value),
            None => return ApiStatus::InvalidArgument,
        }
    }

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::TextList(values),
    )
}

/// Records a belief naming an entity, on the authority of the host.
///
/// `value` is one of the host's own ids. It is resolved to the Cranium identity that entity
/// carries and stored as that; a write naming an id Cranium does not know is refused rather
/// than stored pointing at nothing.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_host_id(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    value: u64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::HostId(value.into()),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a belief naming a list of entities, on the authority of the host.
///
/// `values` must point at `count` readable host ids; the array is borrowed for the duration
/// of the call and never freed by Cranium. Ids are resolved to Cranium identities before
/// anything is stored, and a list naming an id Cranium does not know is refused whole -
/// storing the subset that resolved would state a set the host never sent.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u64_host_id_list(
    host_id: u64,
    key: FFIRawString,
    ttl: u64,
    values: *const u64,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let values = match unsafe { slice_from_raw(values, count) } {
        Some(values) => values,
        None => return ApiStatus::InvalidArgument,
    };

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::HostIds(
            values.iter().map(|value| (*value).into()).collect(),
        ),
    )
}

/// Records an `f64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_f64(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: f64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `f32` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_f32(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: f32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float32(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `i64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_i64(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: i64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Integer(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `u64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_u64(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: u64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Unsigned(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `bool` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_bool(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: bool,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Bool(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a string belief on one AI, on the authority of the host.
///
/// `key` and `value` are nul-terminated; both are copied during the call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_string(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: FFIRawString,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    match ingest_memory_key(value) {
        Some(value) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Text(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a list-of-strings belief on one AI, on the authority of the host.
///
/// `items` must point at `count` readable nul-terminated strings; the array is borrowed for
/// the duration of the call and never freed by Cranium. Every entry shares one deadline.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_string_list(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    items: *const FFIRawString,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return ApiStatus::InvalidArgument,
    };

    let mut values = Vec::with_capacity(items.len());

    for item in items {
        match ingest_memory_key(*item) {
            Some(value) => values.push(value),
            None => return ApiStatus::InvalidArgument,
        }
    }

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::TextList(values),
    )
}

/// Records a belief naming an entity, on the authority of the host.
///
/// `value` is one of the host's own ids. It is resolved to the Cranium identity that entity
/// carries and stored as that; a write naming an id Cranium does not know is refused rather
/// than stored pointing at nothing.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_host_id(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    value: u32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::HostId(value.into()),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a belief naming a list of entities, on the authority of the host.
///
/// `values` must point at `count` readable host ids; the array is borrowed for the duration
/// of the call and never freed by Cranium. Ids are resolved to Cranium identities before
/// anything is stored, and a list naming an id Cranium does not know is refused whole -
/// storing the subset that resolved would state a set the host never sent.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_u32_host_id_list(
    host_id: u32,
    key: FFIRawString,
    ttl: u64,
    values: *const u32,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let values = match unsafe { slice_from_raw(values, count) } {
        Some(values) => values,
        None => return ApiStatus::InvalidArgument,
    };

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::HostIds(
            values.iter().map(|value| (*value).into()).collect(),
        ),
    )
}

/// Records an `f64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_f64(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: f64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `f32` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_f32(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: f32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float32(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `i64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_i64(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: i64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Integer(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `u64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_u64(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: u64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Unsigned(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `bool` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_bool(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: bool,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Bool(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a string belief on one AI, on the authority of the host.
///
/// `key` and `value` are nul-terminated; both are copied during the call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_string(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: FFIRawString,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    match ingest_memory_key(value) {
        Some(value) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Text(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a list-of-strings belief on one AI, on the authority of the host.
///
/// `items` must point at `count` readable nul-terminated strings; the array is borrowed for
/// the duration of the call and never freed by Cranium. Every entry shares one deadline.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_string_list(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    items: *const FFIRawString,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return ApiStatus::InvalidArgument,
    };

    let mut values = Vec::with_capacity(items.len());

    for item in items {
        match ingest_memory_key(*item) {
            Some(value) => values.push(value),
            None => return ApiStatus::InvalidArgument,
        }
    }

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::TextList(values),
    )
}

/// Records a belief naming an entity, on the authority of the host.
///
/// `value` is one of the host's own ids. It is resolved to the Cranium identity that entity
/// carries and stored as that; a write naming an id Cranium does not know is refused rather
/// than stored pointing at nothing.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_host_id(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    value: i64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::HostId(value.into()),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a belief naming a list of entities, on the authority of the host.
///
/// `values` must point at `count` readable host ids; the array is borrowed for the duration
/// of the call and never freed by Cranium. Ids are resolved to Cranium identities before
/// anything is stored, and a list naming an id Cranium does not know is refused whole -
/// storing the subset that resolved would state a set the host never sent.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i64_host_id_list(
    host_id: i64,
    key: FFIRawString,
    ttl: u64,
    values: *const i64,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let values = match unsafe { slice_from_raw(values, count) } {
        Some(values) => values,
        None => return ApiStatus::InvalidArgument,
    };

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::HostIds(
            values.iter().map(|value| (*value).into()).collect(),
        ),
    )
}

/// Records an `f64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_f64(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: f64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `f32` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_f32(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: f32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Float32(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `i64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_i64(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: i64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Integer(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `u64` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_u64(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: u64,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Unsigned(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records an `bool` belief on one AI, on the authority of the host. `key` is a
/// nul-terminated belief name, `ttl` counts Cranium ticks, and an AI that has never been
/// written to gets a memory on this call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_bool(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: bool,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Bool(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a string belief on one AI, on the authority of the host.
///
/// `key` and `value` are nul-terminated; both are copied during the call.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_string(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: FFIRawString,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    match ingest_memory_key(value) {
        Some(value) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::Text(value),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a list-of-strings belief on one AI, on the authority of the host.
///
/// `items` must point at `count` readable nul-terminated strings; the array is borrowed for
/// the duration of the call and never freed by Cranium. Every entry shares one deadline.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_string_list(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    items: *const FFIRawString,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let items = match unsafe { slice_from_raw(items, count) } {
        Some(items) => items,
        None => return ApiStatus::InvalidArgument,
    };

    let mut values = Vec::with_capacity(items.len());

    for item in items {
        match ingest_memory_key(*item) {
            Some(value) => values.push(value),
            None => return ApiStatus::InvalidArgument,
        }
    }

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::TextList(values),
    )
}

/// Records a belief naming an entity, on the authority of the host.
///
/// `value` is one of the host's own ids. It is resolved to the Cranium identity that entity
/// carries and stored as that; a write naming an id Cranium does not know is refused rather
/// than stored pointing at nothing.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_host_id(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    value: i32,
) -> ApiStatus {
    match ingest_memory_key(key) {
        Some(key) => request_memory_write(
            host_id.into(),
            key,
            ttl,
            cranium_ffi::MemoryWriteValue::HostId(value.into()),
        ),
        None => ApiStatus::InvalidArgument,
    }
}

/// Records a belief naming a list of entities, on the authority of the host.
///
/// `values` must point at `count` readable host ids; the array is borrowed for the duration
/// of the call and never freed by Cranium. Ids are resolved to Cranium identities before
/// anything is stored, and a list naming an id Cranium does not know is refused whole -
/// storing the subset that resolved would state a set the host never sent.
#[unsafe(no_mangle)]
pub extern "C" fn cranium_memory_write_i32_host_id_list(
    host_id: i32,
    key: FFIRawString,
    ttl: u64,
    values: *const i32,
    count: usize,
) -> ApiStatus {
    let key = match ingest_memory_key(key) {
        Some(key) => key,
        None => return ApiStatus::InvalidArgument,
    };

    let values = match unsafe { slice_from_raw(values, count) } {
        Some(values) => values,
        None => return ApiStatus::InvalidArgument,
    };

    request_memory_write(
        host_id.into(),
        key,
        ttl,
        cranium_ffi::MemoryWriteValue::HostIds(
            values.iter().map(|value| (*value).into()).collect(),
        ),
    )
}
