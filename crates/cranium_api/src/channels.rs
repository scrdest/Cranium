/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
#![cfg_attr(not(feature = "logging"), allow(unused_variables))]
// Several bindings in this module exist only to name things in `logging` diagnostics, so they are
// unused when logging is compiled out. Silencing the lint here, rather than renaming each binding
// to `_name`, keeps the diagnostics readable in the build that can actually emit them.

use alloc::vec::Vec;
use core::time::Duration;

use cranium_core::bevy::platform::collections::HashMap;
use cranium_core::bevy::platform::sync::Arc;
use cranium_core::bevy::prelude::*;
use cranium_core::bevy::{platform::sync::{Mutex, MutexGuard, OnceLock}};
#[cfg(feature = "logging")]
use cranium_core::bevy::log;
use cranium_core::ai::AIController;
use cranium_core::actions::ActionKey;
use cranium_core::events::{AiActionPickedEvent, AiDecisionRequestedMessage, NoDecisionMessage};
use cranium_core::manifest::{ActionSetManifest, ActionSetManifestEntry};
use cranium_core::smart_object::SmartObjects;
use crossbeam_channel;
use cranium_ffi::{ApiInMsg, ApiStatus, EntityOperation, HostIdType, HostMapped, NativeHostIdType, RequestKey, StagedApiOutMsg};

use crate::spawn;

pub(crate) const DEFAULT_IN_CHANNEL_BOUND: usize = 100;
pub(crate) const DEFAULT_OUT_CHANNEL_BOUND: usize = 100;
pub(crate) const MAX_FULL_TICKS_FOR_MAINTENANCE: usize = 10;


/// The channel pair of the current server, or of the one that stopped most recently.
/// 
/// Behind a lock rather than set-once, because a host is allowed to stop a server and start another
/// one - a level reload is not a reason to restart the whole process - and a `OnceLock` cannot be
/// cleared once filled.
pub(crate) struct Channels {
    /// Routes messages FROM the host TO the Cranium Bevy App. If Cranium is our 'brain', these are
    /// the 'afferent nerves'. `None` means no server is running.
    pub(crate) inbound: Option<crossbeam_channel::Sender<ApiInMsg>>,

    /// Routes messages FROM Cranium back TO the host - the 'efferent nerves'. This is what carries
    /// chosen Actions and every other `ApiOutMsg` out of the AI engine.
    /// 
    /// Outlives [`Channels::inbound`]: a host may still be draining what the server sent before it
    /// stopped, and dropping the receiver at shutdown would silently discard those messages.
    pub(crate) outbound: Option<crossbeam_channel::Receiver<StagedApiOutMsg>>,
}

fn channels() -> &'static Mutex<Option<Channels>> {
    static CHANNELS: OnceLock<Mutex<Option<Channels>>> = OnceLock::new();
    CHANNELS.get_or_init(|| Mutex::new(None))
}

fn lock_channels() -> MutexGuard<'static, Option<Channels>> {
    channels().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Publishes a freshly built channel pair.
/// 
/// Returns false when another server is still registered: two servers in one process would both be
/// reading the same input channel, so neither could be addressed unambiguously from the entry points.
pub(crate) fn install(
    inbound: crossbeam_channel::Sender<ApiInMsg>,
    outbound: crossbeam_channel::Receiver<StagedApiOutMsg>,
) -> bool {
    let mut guard = lock_channels();

    let server_is_live = guard
        .as_ref()
        .map(|channels| channels.inbound.is_some())
        .unwrap_or(false);

    match server_is_live {
        true => false,
        false => {
            *guard = Some(Channels {
                inbound: Some(inbound),
                outbound: Some(outbound),
            });
            true
        }
    }
}

/// Marks the server as stopped, so that another one can be started and calls in the meantime report
/// [`ApiStatus::NotStarted`] rather than queueing into a channel nobody is reading.
/// 
/// The outbound half is deliberately left in place: whatever the server managed to send before it
/// stopped is still the host's to read, and a host that drains until it runs dry is doing the right
/// thing. The next server replaces it.
pub(crate) fn retire() {
    if let Some(channels) = lock_channels().as_mut() {
        channels.inbound = None;
    }
}

/// A clone of the inbound sender, if a server is live.
pub(crate) fn inbound_sender() -> Option<crossbeam_channel::Sender<ApiInMsg>> {
    lock_channels()
        .as_ref()
        .and_then(|channels| channels.inbound.clone())
}

/// A clone of the outbound receiver.
/// 
/// Keeps answering after the server stops, so that a host draining messages does not lose the last
/// of them; only a new server replaces it.
/// 
/// Cloned rather than borrowed so that a blocking read never holds the lock the entry points need.
pub(crate) fn outbound_receiver() -> Option<crossbeam_channel::Receiver<StagedApiOutMsg>> {
    lock_channels()
        .as_ref()
        .and_then(|channels| channels.outbound.clone())
}

/// Hands one message to the server, without ever blocking the calling thread.
pub(crate) fn send_inbound(msg: ApiInMsg) -> ApiStatus {
    match inbound_sender() {
        Some(sender) => status_of_send(sender.try_send(msg)),
        None => ApiStatus::NotStarted,
    }
}

/// Maps a non-blocking send onto a status.
/// 
/// `try_send` hands the message back on failure and it is dropped rather than retried: blocking the
/// host's thread on the AI's queue would be a worse failure than losing one message, and a host can
/// tell what happened from the status it gets back.
fn status_of_send(result: Result<(), crossbeam_channel::TrySendError<ApiInMsg>>) -> ApiStatus {
    match result {
        Ok(()) => ApiStatus::Ok,

        Err(crossbeam_channel::TrySendError::Full(dropped)) => {
            #[cfg(feature = "logging")]
            log::error!("Cranium input queue is full - dropping {:?}.", dropped);
            let _ = dropped;
            ApiStatus::QueueFull
        }

        Err(crossbeam_channel::TrySendError::Disconnected(dropped)) => {
            #[cfg(feature = "logging")]
            log::error!("Cranium input channel is closed - dropping {:?}.", dropped);
            let _ = dropped;
            ApiStatus::ChannelClosed
        }
    }
}

/// The one thing that makes a registration pointless: this app has no registry for the id type the
/// inbound channel speaks.
const NO_HOST_ACTION_ID_MAP: &str = "this app has no HostActionIdMap for NativeHostIdType, so no ActionChosen can be emitted";


/// A Resource that represents Read access to the Input channel, 
/// i.e. accessing messages sent BY the host application TO Cranium. 
#[derive(Resource)]
pub struct ApiInputChannel {
    pub receiver: crossbeam_channel::Receiver<ApiInMsg>
}


/// A Resource that represents Write access to the Output channel, 
/// i.e. messages sent BY Cranium TO the host application.
#[derive(Resource)]
pub struct ApiOutputChannel {
    pub sender: crossbeam_channel::Sender<StagedApiOutMsg>
}


/* --  WARNING:  --
Both Resources below are not meant for public consumption; 
they are specialized tools for niche purposes only!
*/

/// A Resource that represents Write access to the Input channel. 
/// 
/// Intended for mocking purposes - NOT for production use!
#[derive(Resource)]
pub(crate) struct ApiInputChannelMock {
    /// The plugin fills this in so a test can push input through the app the same way a host would.
    /// Nothing in a release build reads it, hence the allow.
    #[allow(dead_code)]
    pub(crate) sender: crossbeam_channel::Sender<ApiInMsg>
}


/// A Resource that represents Read access to the Output channel. 
/// 
/// Intended for 'plunger' Systems that deal with clogged Output pipes.
#[derive(Resource)]
pub(crate) struct ApiOutputChannelMaintenance {
    pub(crate) receiver: crossbeam_channel::Receiver<StagedApiOutMsg>,
    pub(crate) pop_messages: bool, 
}

#[derive(Message)]
pub(crate) struct DecisionRequestedMsg<I: HostIdType> {
    /// An identifier of the request so we can tie the response back to it neatly.
    request_key: RequestKey,

    /// The AI-driven entity we are requesting an update from.
    target: I,
}


/// A request to record a belief on one AI, resolved to an entity by the handler.
#[derive(Message, Debug, Clone)]
pub(crate) struct MemoryWriteRequestMsg {
    /// The AI to write to, by host id.
    pub(crate) target: NativeHostIdType,
    /// The name of the belief.
    pub(crate) key: String,
    /// How long the belief stays valid, in Cranium ticks.
    pub(crate) ttl: u64,
    /// The value the host wrote.
    pub(crate) value: cranium_ffi::MemoryWriteValue,
}


/// This is effectively a local buffer of ApiOutMsgs we are about to emit.
/// Similar idea as Commands, but does not touch the World - just the ApiOutputChannel Resource.
#[derive(Message, Debug)]
pub(crate) struct QueuedApiOutMessage(pub(crate) StagedApiOutMsg);


/// Stores one Action key pairing and acknowledges it - or refuses it, with a reason.
/// 
/// A refusal is as important to report as an acknowledgement: without a registry the host would never
/// receive an `ActionChosen`, and a typo'd key would look exactly like a decision engine with nothing
/// to say.
fn register_host_action_id(
    map: Option<&mut HostActionIdMap<NativeHostIdType>>,
    action_key: String,
    host_id: NativeHostIdType,
    request_key: RequestKey,
    message_queue: &mut MessageWriter<QueuedApiOutMessage>,
) {
    match map {
        Some(map) => {
            map.insert(host_id.clone(), action_key.clone());

            message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdRegistered {
                host_id,
                request_key,
            }));
        }

        None => {
            message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdRejected {
                host_id,
                request_key,
                comment: Arc::new(NO_HOST_ACTION_ID_MAP.to_string()),
            }));
        }
    }
}

/// Withdraws one pairing, reporting whether the map actually held it.
fn unregister_host_action_id(
    map: Option<&mut HostActionIdMap<NativeHostIdType>>,
    action_key: String,
    host_id: NativeHostIdType,
    request_key: RequestKey,
    message_queue: &mut MessageWriter<QueuedApiOutMessage>,
) {
    match map {
        Some(map) => {
            let was_registered = map.remove(&host_id, &action_key);

            message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdUnregistered {
                host_id,
                request_key,
                was_registered,
            }));
        }

        None => {
            message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdRejected {
                host_id,
                request_key,
                comment: Arc::new(NO_HOST_ACTION_ID_MAP.to_string()),
            }));
        }
    }
}

/// Answers an enumeration: the total first, so the host can size its array, then one entry per pair.
fn list_host_action_ids(
    map: Option<&HostActionIdMap<NativeHostIdType>>,
    request_key: RequestKey,
    message_queue: &mut MessageWriter<QueuedApiOutMessage>,
) {
    let Some(map) = map else {
        message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdRejected {
            host_id: NativeHostIdType::U64(0),
            request_key,
            comment: Arc::new(NO_HOST_ACTION_ID_MAP.to_string()),
        }));
        return;
    };

    let entries: Vec<(Arc<ActionKey>, Arc<NativeHostIdType>)> = map
        .iter()
        .map(|(action_key, host_id)| (action_key.clone(), host_id.clone()))
        .collect();

    message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdsListed {
        request_key,
        count: entries.len() as u64,
    }));

    for (index, (action_key, host_id)) in entries.into_iter().enumerate() {
        message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::HostActionIdEntry {
            index: index as u64,
            host_id: host_id.as_ref().clone(),
            action_key: Arc::new(action_key.as_ref().clone()),
            request_key,
        }));
    }
}

/// Answers a manifest enumeration: the total first, so the host can size its array, then one
/// entry per committed ActionSet.
/// 
/// A world without the ActionSet loader has no manifest resource and reports a count of zero: the
/// manifest describes what was loaded, so nothing-loaded and no-such-machinery are the same answer
/// to the question being asked.
fn list_action_set_manifest(
    manifest: Option<&ActionSetManifest>,
    request_key: RequestKey,
    message_queue: &mut MessageWriter<QueuedApiOutMessage>,
) {
    let entries: &[ActionSetManifestEntry] = match manifest {
        Some(manifest) => manifest.entries(),
        None => &[],
    };

    message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::ActionSetManifestListed {
        request_key,
        count: entries.len() as u64,
    }));

    for (index, entry) in entries.iter().enumerate() {
        message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::ActionSetManifestEntry {
            index: index as u64,
            request_key,
            action_set: Arc::new(entry.action_set.clone()),
            pack: entry.pack.clone().map(Arc::new),
            version: entry.version,
            content_hash: entry.content_hash,
            action_count: entry.action_count,
        }));
    }
}

/// A System that applies host-written beliefs to the AI they name.
///
/// The AI is looked up by host id, and its memory is created on the first write: an agent that
/// was never told anything owns nothing, which is why `get_memory` treats a missing component and
/// a missing belief as the same answer. Writes are grouped per entity first, so two first-writes
/// in one frame land in one memory instead of racing into two components.
///
/// A value that names an entity arrives as a host id and is resolved to its Cranium identity here,
/// before anything is stored: the memory holds identities, never the host's own vocabulary.
pub(crate) fn memory_write_msg_handler(
    host_id_registry: Option<Res<HostIdToEntityRegistry<NativeHostIdType>>>,
    cranium_ids: Res<cranium_core::ids::CraniumEntityMap>,
    clock: Res<cranium_core::clock::CraniumClock>,
    mut memories: Query<&mut cranium_core::memories::MemoryComponent>,
    mut commands: Commands,
    mut requests: MessageReader<MemoryWriteRequestMsg>,
) {
    // The FFI speaks `NativeHostIdType`; an app declared with a different host id type has no
    // registry these ids could be resolved against, so there is nothing to write to.
    let Some(host_id_registry) = host_id_registry else {
        return;
    };
    let now = cranium_core::memories::MemoryTick(clock.tick());

    let mut by_entity: HashMap<Entity, Vec<MemoryWriteRequestMsg>> = HashMap::new();

    for request in requests.read().cloned() {
        match host_id_registry.0.get(&request.target).copied() {
            Some(entity) => by_entity.entry(entity).or_default().push(request),
            None => {
                #[cfg(feature = "logging")]
                log::warn!(
                    "Memory write for an unrecognized/untracked Entity ignored. HostId: {:?}",
                    request.target
                );
            }
        }
    }

    for (entity, writes) in by_entity {
        // Host ids in the values are resolved here, at the boundary: what goes into the memory is a
        // CraniumId, so a host-side rename cannot leave a belief pointing at nothing later.
        let resolved: Vec<(String, u64, crate::memory::MemoryValue)> = writes
            .iter()
            .filter_map(|write| {
                let value = crate::memory::resolve(&write.value, |host_id| {
                    host_id_registry
                        .0
                        .get(host_id)
                        .and_then(|entity| cranium_ids.id_of(*entity))
                });

                match value {
                    Some(value) => Some((write.key.clone(), write.ttl, value)),
                    None => {
                        #[cfg(feature = "logging")]
                        log::warn!(
                            "Memory write naming an unrecognized/untracked Entity ignored. Key: {}",
                            write.key
                        );

                        None
                    }
                }
            })
            .collect();

        if resolved.is_empty() {
            continue;
        }

        let apply_all = |memory: &cranium_core::memories::Memory| {
            for (key, ttl, value) in &resolved {
                crate::memory::apply_write(
                    value,
                    memory,
                    key.clone().into(),
                    cranium_core::memories::MemoryTtl(*ttl),
                    now,
                );
            }
        };

        match memories.get_mut(entity) {
            Ok(component) => apply_all(&component.0),
            Err(_) => {
                let memory = cranium_core::memories::Memory::new();

                apply_all(&memory);

                commands
                    .entity(entity)
                    .insert(cranium_core::memories::MemoryComponent(memory));
            }
        }
    }
}

/// A System that handles receiving and applying updates from the user application to the Cranium app.
pub(crate) fn process_input_messages(
    in_channel: ResMut<ApiInputChannel>, 
    mut exit_writer: MessageWriter<AppExit>,
    mut message_queue: MessageWriter<QueuedApiOutMessage>, 
    mut decisions_requested_writer: MessageWriter<DecisionRequestedMsg<NativeHostIdType>>,
    mut memory_writes: MessageWriter<MemoryWriteRequestMsg>,
    mut removal_rq_writer: MessageWriter<HostEntityRequestRemovalMessage<NativeHostIdType>>,
    mut upsert_rq_writer: MessageWriter<spawn::HostSpawnRequestMsg<NativeHostIdType>>,
    mut ffi_settings: ResMut<ContextFfiSettings>,
    // Optional: only a world that ran the ActionSet loader has a manifest to report.
    action_set_manifest: Option<Res<ActionSetManifest>>,
    // Optional because the map is only inserted for the host-ID type the plugin was declared with,
    // and the inbound channel is always `NativeHostIdType`. An app that declared a custom host-ID
    // type therefore has no map here - and would have had no ActionChosen output to fill anyway.
    mut host_action_ids: Option<ResMut<HostActionIdMap<NativeHostIdType>>>,
    // Optional for the same reason: a world without the id plugin has no allocator to save or
    // restore, and saying so is better than reporting a state that would restart the index space.
    mut id_allocator: Option<ResMut<cranium_core::ids::CraniumIdAllocator>>,
) {
    in_channel.receiver.try_iter().enumerate().for_each(|(i, msg)| {
        #[cfg(feature = "logging")]
        log::debug!("Received input message {:?} - {:?}", i, msg);
        match msg {
            ApiInMsg::ContextFfiPreferences { format, mode } => {
                // The host's request is a preference, not a demand: a format that was not compiled
                // into this build falls back to the default rather than failing the negotiation.
                let (resolved_format, resolved_mode) = resolve_ffi_preference(format, mode);

                ffi_settings.format = resolved_format;
                ffi_settings.mode = resolved_mode;

                #[cfg(feature = "logging")]
                log::info!(
                    "Context FFI negotiation - host asked for format {:?} / mode {:?}, using {:?} / {:?}.",
                    format,
                    mode,
                    resolved_format,
                    resolved_mode,
                );

                message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::ContextFfiNegotiated {
                    format: resolved_format.tag(),
                    mode: resolved_mode.tag(),
                    supported_mask: cranium_ffi::ContextFormat::supported_mask(),
                }));
            },

            ApiInMsg::SaveIdState { request_key } => {
                match id_allocator.as_deref_mut() {
                    Some(allocator) => {
                        let state = allocator.snapshot();

                        message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::IdStateSaved {
                            next_index: state.next_index,
                            recycled: state.recycled_count() as u32,
                            state: cranium_ffi::ids_state::store(&state),
                            request_key,
                        }));
                    }
                    None => {
                        #[cfg(feature = "logging")]
                        log::error!("SaveIdState requested, but this world has no CraniumIdAllocator.");

                        message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::IdStateSaved {
                            next_index: 0,
                            recycled: 0,
                            state: cranium_ffi::context::BlobHandle::NONE,
                            request_key,
                        }));
                    }
                }
            }

            ApiInMsg::RestoreIdState { next_index, bytes, request_key } => {
                // Empty bytes are safe resume, not a missing payload: the watermark still applies and
                // nothing is recycled. A payload this build cannot read is refused the same way -
                // degraded to the watermark rather than to an index space starting over underneath
                // ids that are already live.
                let decoded = if bytes.is_empty() {
                    Some(cranium_core::ids::CraniumIdAllocatorState::from_parts(next_index, &[], &[]))
                } else {
                    cranium_ffi::ids_state::decode(&bytes)
                };

                let mut accepted = decoded.is_some();
                let mut dropped = 0usize;

                if let Some(allocator) = id_allocator.as_deref_mut() {
                    let state = decoded.unwrap_or_else(|| {
                        cranium_core::ids::CraniumIdAllocatorState::from_parts(next_index, &[], &[])
                    });

                    dropped = allocator.restore(state);
                } else {
                    accepted = false;
                }

                #[cfg(feature = "logging")]
                if !accepted {
                    log::error!(
                        "RestoreIdState - refused ({} bytes of payload); {} entries dropped.",
                        bytes.len(),
                        dropped,
                    );
                }

                let (in_force, recycled) = match id_allocator.as_deref() {
                    Some(allocator) => (allocator.next_index(), allocator.free_list().len() as u32),
                    None => (0, 0),
                };

                message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::IdStateRestored {
                    next_index: in_force,
                    recycled,
                    dropped: dropped as u32,
                    accepted,
                    request_key,
                }));
            }

            ApiInMsg::RegisterHostActionId { action_key, host_id, request_key } => {
                register_host_action_id(
                    host_action_ids.as_deref_mut(),
                    action_key,
                    host_id,
                    request_key,
                    &mut message_queue,
                );
            },

            ApiInMsg::RegisterHostActionIdBatch { pairs, request_key } => {
                for (action_key, host_id) in pairs {
                    register_host_action_id(
                        host_action_ids.as_deref_mut(),
                        action_key,
                        host_id,
                        request_key,
                        &mut message_queue,
                    );
                }
            },

            ApiInMsg::UnregisterHostActionId { action_key, host_id, request_key } => {
                unregister_host_action_id(
                    host_action_ids.as_deref_mut(),
                    action_key,
                    host_id,
                    request_key,
                    &mut message_queue,
                );
            },

            ApiInMsg::UnregisterHostActionIdBatch { pairs, request_key } => {
                for (action_key, host_id) in pairs {
                    unregister_host_action_id(
                        host_action_ids.as_deref_mut(),
                        action_key,
                        host_id,
                        request_key,
                        &mut message_queue,
                    );
                }
            },

            ApiInMsg::ListHostActionIds { request_key } => {
                list_host_action_ids(host_action_ids.as_deref(), request_key, &mut message_queue);
            },

            ApiInMsg::RequestActionSetManifest { request_key } => {
                list_action_set_manifest(
                    action_set_manifest.as_deref(),
                    request_key,
                    &mut message_queue,
                );
            },

            ApiInMsg::Ping => {
                message_queue.write(QueuedApiOutMessage(StagedApiOutMsg::Pong));
                #[cfg(feature = "logging")]
                log::debug!("Queued up a Pong response");
            },

            ApiInMsg::Shutdown => {
                #[cfg(feature = "logging")]
                log::debug!("Cranium exiting on host's request..."); 
                exit_writer.write(AppExit::Success);
            },

            ApiInMsg::SyncBatch { ops } => {
                #[cfg(feature = "logging")]
                log::debug!("Processing an inbound batch of operations..."); 
                ops.iter().for_each(
                    |raw_op| {
                        match raw_op {
                            EntityOperation::RemoveEntity { 
                                host_id ,
                                request_key
                            } => {
                                removal_rq_writer.write(
                                    HostEntityRequestRemovalMessage { 
                                        target_host_id: host_id.clone(),
                                        request_key: request_key.clone(),
                                    });
                            },
                            EntityOperation::UpsertEntity { 
                                host_id, 
                                components , 
                                request_key, 
                            } => {
                                upsert_rq_writer.write(spawn::HostSpawnRequestMsg { 
                                    host_id: host_id.clone(), 
                                    payload: components.clone(), 
                                    request_key: *request_key,
                                });
                            }
                        }
                    }
                );
            }

            ApiInMsg::RequestDecision { targets } => {
                decisions_requested_writer.write_batch(
                    // Same thing - we'll let the downstream readers figure out how to handle these.
                    targets.iter().map(|t| DecisionRequestedMsg { 
                        request_key: t.0.clone(), 
                        target: t.1.clone(), 
                    })
                );
            },

            ApiInMsg::MemoryWrite { target, key, ttl, value } => {
                memory_writes.write(MemoryWriteRequestMsg { target, key, ttl, value });
            },
        };
    });
}


pub(crate) fn process_queued_output_messages<const TIMEOUT_MILISECONDS: u64>(
    out_channel: ResMut<ApiOutputChannel>,
    mut message_queue: MessageReader<QueuedApiOutMessage>, 
    mut blob_sweeper: ResMut<BlobSweepSchedule>,
) {
    // Housekeeping for the payload store: reclaim anything the host forgot to release. Throttled
    // inside the schedule, so on most frames this is one comparison and no lock.
    blob_sweeper.maybe_sweep(cranium_core::bevy::platform::time::Instant::now());

    for (queued_msg, msg_id) in message_queue.read_with_id() {
        let output_message = &queued_msg.0;

        let result = out_channel.sender.send_timeout(
            output_message.clone(), 
            Duration::from_millis(TIMEOUT_MILISECONDS)
        );

        match result {
            Ok(_) => {
                #[cfg(feature = "logging")]
                log::debug!("Sent a message (ID: {}) to the API output channel - {:?}", msg_id, queued_msg);
            }
            Err(err) => {
                #[cfg(feature = "logging")]
                log::error!("Failed to send a message (ID: {}) to the API output channel - Error: {}", msg_id, err);
                // Stop processing messages on the first failure; we'll get 'em next time!
                break;
            }
        }
    }
}

/// This represents queueing up a HostMapped entity for (1) resolution & (2) removal. 
/// 
/// Neither of these two is guaranteed to happen at this stage yet - the host may request 
/// Cranium to delete a host object Cranium does not track (for some reason), or which cannot 
/// be safely removed due to something else depending on it (unlikely, but possible).
/// 
/// TL;DR: This is just a polite 'stop tracking this please' request. 
/// The ACTUAL deletion is handled by an Observer (HostEntityRemovalTriggered) later (if we are lucky).
#[derive(Message)]
pub(crate) struct HostEntityRequestRemovalMessage<T: HostIdType> {
    pub(crate) target_host_id: T,
    pub request_key: RequestKey,
}

/// This represents that we have decided that a HostMapped Cranium Entity needs to go. 
/// 
/// This is a separate Message to enable Other Stuff to monitor for this specific situation, 
/// generally for the purpose of detaching from the targetted Entity cleanly.
/// 
/// The core cleanup is guaranteed to only run at the end of the update schedule.
#[derive(Message)]
pub(crate) struct HostEntityRemovalTriggered {
    pub(crate) entity: Entity,
    pub request_key: RequestKey,
}

#[derive(Resource)]
pub struct HostIdToEntityRegistry<T: HostIdType>(pub HashMap<T, Entity>);

// Hand-written rather than derived: `#[derive(Default)]` would require `T: Default`, which no host-ID
// type has any reason to implement. An empty map needs no default id.
impl<T: HostIdType> Default for HostIdToEntityRegistry<T> {
    fn default() -> Self {
        Self(HashMap::default())
    }
}

#[derive(Resource)]
pub struct EntityToHostIdRegistry<T: HostIdType>(pub(crate) HashMap<Entity, T>);

impl<T: HostIdType> Default for EntityToHostIdRegistry<T> {
    fn default() -> Self {
        Self(HashMap::default())
    }
}

/// How the AI Server serializes a `Context` on its way out to the host.
/// 
/// A plain `Resource`, so a host tunes it after adding the plugin:
/// `app.insert_resource(ContextFfiSettings { format: ContextFormat::Cbor, ..Default::default() })`.
#[derive(Resource, Debug, Clone, Copy)]
pub struct ContextFfiSettings {
    pub format: cranium_ffi::ContextFormat,
    /// Whether to serialize at all. `None` means the host only wants the action key.
    pub mode: cranium_ffi::ContextFfiMode,
    /// Ceiling on a single payload; oversize contexts shed entries and set `truncated`.
    pub max_bytes: usize,
}

/// Resolves a host's `ContextFfiPreferences` against what this build can actually deliver.
/// 
/// Out of the message handler so it can be tested without an `App`: every interesting case here is
/// about what happens when the host asks for something this build cannot produce, and that is not a
/// thing a scheduling test should have to set up.
fn resolve_ffi_preference(
    format: u16,
    mode: u16,
) -> (cranium_ffi::ContextFormat, cranium_ffi::ContextFfiMode) {
    let resolved_format = cranium_ffi::ContextFormat::from_tag(format)
        .filter(|format| format.is_supported())
        // Fall back to whatever *this* build can actually produce, not blindly to JSON: a build with
        // `json_support` off would otherwise "negotiate" a format it cannot encode.
        .or_else(|| {
            [
                cranium_ffi::ContextFormat::Json,
                cranium_ffi::ContextFormat::Cbor,
                cranium_ffi::ContextFormat::MessagePack,
            ]
            .into_iter()
            .find(|format| format.is_supported())
        })
        // Nothing compiled at all; report the default and let the encode step fail loudly.
        .unwrap_or(cranium_ffi::ContextFormat::DEFAULT);

    let resolved_mode = cranium_ffi::ContextFfiMode::from_tag(mode)
        .unwrap_or(cranium_ffi::ContextFfiMode::DEFAULT);

    (resolved_format, resolved_mode)
}

#[cfg(test)]
mod negotiation_test {
    use super::*;

    use cranium_ffi::{ContextFfiMode, ContextFormat};

    #[test]
    fn an_available_format_is_honoured() {
        for format in [ContextFormat::Json, ContextFormat::Cbor, ContextFormat::MessagePack] {
            if !format.is_supported() {
                continue;
            }

            let (resolved, mode) =
                resolve_ffi_preference(format.tag(), ContextFfiMode::Full.tag());

            assert_eq!(resolved, format);
            assert_eq!(mode, ContextFfiMode::Full);
        }
    }

    #[test]
    fn an_unavailable_format_falls_back_to_one_that_is() {
        let unavailable = [ContextFormat::Json, ContextFormat::Cbor, ContextFormat::MessagePack]
            .into_iter()
            .find(|format| !format.is_supported());

        let Some(unavailable) = unavailable else {
            // Every backend is compiled into this build, so there is no fallback to exercise.
            return;
        };

        let (resolved, _) = resolve_ffi_preference(unavailable.tag(), ContextFfiMode::Full.tag());

        assert!(resolved.is_supported(), "negotiated a format this build cannot encode");
        assert_ne!(resolved, unavailable);
    }

    #[test]
    fn an_unknown_tag_falls_back_rather_than_failing() {
        let (format, mode) = resolve_ffi_preference(999, 999);

        assert_eq!(format, ContextFormat::DEFAULT);
        assert_eq!(mode, ContextFfiMode::DEFAULT);
    }

    #[test]
    fn asking_for_no_serialization_is_honoured() {
        let (_, mode) =
            resolve_ffi_preference(ContextFormat::DEFAULT.tag(), ContextFfiMode::None.tag());

        assert_eq!(mode, ContextFfiMode::None);
    }
}

/// Pace-keeping for the blob store's backstop.
/// 
/// The host is meant to release every payload it is handed; this exists for when it isn't. Sweeping
/// walks the whole store under a lock, so it is *throttled* rather than run every frame: on the 
/// output pump's hot path, the difference between "every frame" and "every few seconds" is the 
/// difference between a lock per message and one nobody notices.
/// 
/// A host that would rather drive this itself can still call `cranium_blob_sweep`; the two do not
/// conflict, they just both take the store's lock for a moment.
#[derive(Resource, Debug)]
pub struct BlobSweepSchedule {
    /// How old an unreleased payload must be before it is reclaimed.
    pub deadline: core::time::Duration,
    /// How often the check runs.
    pub interval: core::time::Duration,
    /// When the last actual sweep happened. `None` means "never", so the first check is always due.
    last_sweep: Option<cranium_core::bevy::platform::time::Instant>,
}

impl Default for BlobSweepSchedule {
    fn default() -> Self {
        Self {
            deadline: cranium_ffi::BLOB_DEFAULT_DEADLINE,
            interval: core::time::Duration::from_secs(10),
            last_sweep: None,
        }
    }
}

impl BlobSweepSchedule {
    /// True when a sweep is due. Pure, so the policy is testable without a clock or a store.
    pub fn should_sweep(&self, now: cranium_core::bevy::platform::time::Instant) -> bool {
        match self.last_sweep {
            Some(last) => now.duration_since(last) >= self.interval,
            None => true,
        }
    }

    /// Sweeps if due, returning how many payloads were reclaimed.
    pub fn maybe_sweep(&mut self, now: cranium_core::bevy::platform::time::Instant) -> usize {
        if !self.should_sweep(now) {
            return 0;
        }

        self.last_sweep = Some(now);
        cranium_ffi::BlobStore::sweep(self.deadline)
    }
}

#[cfg(test)]
mod blob_sweep_test {
    use super::*;

    use cranium_core::bevy::platform::time::Instant;

    #[test]
    fn the_first_check_is_always_due() {
        let schedule = BlobSweepSchedule::default();

        assert!(schedule.should_sweep(Instant::now()));
    }

    #[test]
    fn a_check_inside_the_interval_is_skipped() {
        let start = Instant::now();
        let mut schedule = BlobSweepSchedule::default();
        schedule.last_sweep = Some(start);

        let half_interval = schedule.interval / 2;

        assert!(!schedule.should_sweep(start + half_interval));
    }

    #[test]
    fn a_check_past_the_interval_is_due() {
        let start = Instant::now();
        let mut schedule = BlobSweepSchedule::default();
        schedule.last_sweep = Some(start);

        let interval = schedule.interval;

        assert!(schedule.should_sweep(start + interval));
    }

    #[test]
    fn a_skipped_check_does_not_postpone_the_next_sweep() {
        let start = Instant::now();
        let mut schedule = BlobSweepSchedule::default();
        schedule.last_sweep = Some(start);

        let half_interval = schedule.interval / 2;
        let interval = schedule.interval;

        // A call that is not due must leave the schedule untouched, or a busy frame loop would push
        // the next real sweep out forever.
        assert_eq!(schedule.maybe_sweep(start + half_interval), 0);
        assert!(schedule.should_sweep(start + interval));
    }
}

impl Default for ContextFfiSettings {
    fn default() -> Self {
        Self {
            format: cranium_ffi::ContextFormat::DEFAULT,
            mode: cranium_ffi::ContextFfiMode::DEFAULT,
            max_bytes: 64 * 1024,
        }
    }
}

/// Serializes a context for the FFI boundary, stores the bytes and returns a handle to them.
/// 
/// This never surfaces an error. A serialization failure is logged and becomes `FfiBlob::NONE`,
/// because a decision whose context could not be encoded is still worth delivering — the host loses
/// the context, not the action.
fn encode_context_for_ffi<I: HostIdType + cranium_ffi::HostIdRender>(
    context: &cranium_core::types::Context,
    markers: &cranium_core::reflectmap::ReflectMapMarkerRegistry,
    registry: &cranium_core::bevy::reflect::TypeRegistry,
    host_ids: &EntityToHostIdRegistry<I>,
    settings: &ContextFfiSettings,
    single_valued: bool,
) -> cranium_ffi::BlobHandle {
    if settings.mode == cranium_ffi::ContextFfiMode::None {
        return cranium_ffi::BlobHandle::NONE;
    }

    let encode_settings = crate::context_payload::ContextEncodeSettings {
        format: settings.format,
        single_valued,
        max_bytes: settings.max_bytes,
    };

    match crate::context_payload::encode_context(
        context,
        markers,
        registry,
        &encode_settings,
        host_ids,
    ) {
        Ok(encoded) => cranium_ffi::BlobStore::store(encoded.bytes, settings.format),
        Err(err) => {
            #[cfg(feature = "logging")]
            cranium_core::bevy::log::error!(
                "decision_output_handler - context encoding failed, sending the decision with no context payload: {:?}",
                err
            );
            let _ = err;
            cranium_ffi::BlobHandle::NONE
        }
    }
}


/// A System that simply converts DecisionRequestedMsgs into Observer triggers 
/// for processing Decisions for each AI (which ultimately get emitted back as
/// AiActionPickedEvent Events and turned into ApiOutMsg::ActionChosen Messages).
/// 
/// Note that a request is NOT guaranteed to trigger an AI decision! 
/// 
/// Cranium reserves the right to suppress requests that do not target 
/// an actual AI-enabled Entity or have no possible Actions to evaluate; 
/// then of course even if the Decision Engine runs, we may still wind up 
/// not finding any valid Actions for the current state of the AI agent.
pub(crate) fn decision_requested_msg_handler<I: HostIdType + 'static>(
    host_id_registry: Res<HostIdToEntityRegistry<I>>,
    clock: Res<cranium_core::clock::CraniumClock>,
    so_query: Query<&SmartObjects, With<AIController>>, 
    mut in_messages: MessageReader<DecisionRequestedMsg<I>>,
    mut ai_requests: MessageWriter<AiDecisionRequestedMessage>,
    mut failure_messages: MessageWriter<NoDecisionMessage>,
) {
    in_messages.read_with_id().for_each(|(msg, msg_id)| {
        host_id_registry
        .0
        .get(&msg.target)
        .or_else(|| {
            #[cfg(feature = "logging")]
            log::error!("Decision requested for an unrecognized/untracked Entity! MsgId: {:?} | RqKey: {:?} | HostId: {:?}", 
                msg_id, 
                msg.request_key, 
                msg.target
            );
            failure_messages.write(NoDecisionMessage {
                entity: None,
                request_key: Some(msg.request_key.clone()),
                message_order_key: (clock.tick(), msg_id.id), 
                comment: Some("Decision requested for an unrecognized/untracked Entity!\0")
            });
            None
        })
        .map(|local_entity| {
            let smart_objects = so_query
                .get(*local_entity)
                .map(|so_data| so_data)
                .ok()
            ;
            
            match smart_objects {
                Some(sos) => {
                    #[cfg(feature = "logging")]
                    log::debug!(
                        "Triggered a Decision request for Entity {} with {} SmartObject ActionSets.", 
                        local_entity,
                        sos.actionset_refs.len()
                    );

                    ai_requests.write(AiDecisionRequestedMessage { 
                        entity: *local_entity,
                        request_key: Some(msg.request_key.clone()),
                        smart_objects: Some(sos.clone()),
                        pawn: None,
                    });
                },

                None => {
                    #[cfg(feature = "logging")]
                    log::debug!(
                        "Ignored a Decision request for Entity {} - no SmartObjects available.", 
                        local_entity,
                    );
                    failure_messages.write(NoDecisionMessage {
                        entity: Some(*local_entity),
                        request_key: Some(msg.request_key.clone()),
                        message_order_key: (clock.tick(), msg_id.id), 
                        comment: Some("No SmartObjects available.\0")
                    });
                }
            };
        });
    });
}

/// A bijection between the host's own Action ids and Cranium's Action keys.
/// 
/// The two maps are halves of one relation, and every mutation goes through the pair-level primitives
/// below - neither half is ever written on its own. A half-edge left pointing at something that no
/// longer points back is precisely the state that quietly turns one host id into two Actions (or one
/// Action into two ids), and nothing looks wrong until a decision arrives under the wrong id.
#[derive(Resource)]
pub struct HostActionIdMap<I: HostIdType + 'static> {
    /// One half-edge of the relation: Action key -> host id.
    key_to_host_id_map: HashMap<Arc<ActionKey>, Arc<I>>,

    /// The other half-edge: host id -> Action key.
    host_id_to_key_map: HashMap<Arc<I>, Arc<ActionKey>>,
}

impl<I: HostIdType + 'static> Default for HostActionIdMap<I> {
    /// Written by hand rather than derived: the map has no opinion about the id type, and deriving
    /// would demand `I: Default` - which `NativeHostIdType` deliberately is not, since there is no
    /// sensible "empty" host id.
    fn default() -> Self {
        Self {
            key_to_host_id_map: HashMap::new(),
            host_id_to_key_map: HashMap::new(),
        }
    }
}

impl<I: HostIdType + 'static> HostActionIdMap<I> {
    pub fn get_host_id(&self, key: &ActionKey) -> Option<&Arc<I>> {
        self.key_to_host_id_map.get(key)
    }

    /// The inverse of [`HostActionIdMap::get_host_id`].
    /// 
    /// Only the bijection tests ask for this direction; production code goes Action key -> host id,
    /// because that is the direction a decision travels. Test-only rather than shipped as an accessor
    /// that nothing calls.
    #[cfg(test)]
    pub fn get_action_key(&self, key: &I) -> Option<&Arc<ActionKey>> {
        self.host_id_to_key_map.get(key)
    }

    /// Every registered pairing, in unspecified order.
    /// 
    /// Iterates the Action-key direction, which is the bijection's canonical one; both directions hold
    /// the same pairs by construction.
    pub fn iter(&self) -> impl Iterator<Item = (&Arc<ActionKey>, &Arc<I>)> {
        self.key_to_host_id_map.iter()
    }

    /// Writes both half-edges of one pairing, without looking for pairings it displaces.
    /// 
    /// This is the cheap path: two hash inserts, no lookups and no comparisons beyond what the
    /// debug assertions below cost in a debug build. It is also the *only* place that writes either
    /// map, which is what makes the bijection hold by construction instead of by everyone remembering
    /// to update both sides.
    /// 
    /// The caller must have established that neither the id nor the key is currently paired with
    /// anything else - [`HostActionIdMap::insert`] does exactly that, and is what most callers want.
    /// Takes `Arc`s rather than owned values so that a bulk load can hand over handles it already
    /// holds instead of re-creating them.
    pub(crate) fn insert_pair_unchecked(&mut self, host_id: Arc<I>, action_key: Arc<ActionKey>) {
        debug_assert!(
            self.host_id_to_key_map
                .get(&host_id)
                .map(|paired_key| paired_key.as_ref() == action_key.as_ref())
                .unwrap_or(true),
            "insert_pair_unchecked: the host id was still paired with a different Action key"
        );

        debug_assert!(
            self.key_to_host_id_map
                .get(&action_key)
                .map(|paired_id| paired_id.as_ref() == host_id.as_ref())
                .unwrap_or(true),
            "insert_pair_unchecked: the Action key was still paired with a different host id"
        );

        self.key_to_host_id_map
            .insert(action_key.clone(), host_id.clone());

        self.host_id_to_key_map
            .insert(host_id, action_key);
    }

    /// Drops both half-edges of one pairing, without checking that the map holds it.
    /// 
    /// The complement of [`HostActionIdMap::insert_pair_unchecked`]: the caller must know the pairing
    /// is present, or that neither half is. [`HostActionIdMap::remove`] is the checked version.
    pub(crate) fn remove_pair_unchecked(&mut self, host_id: &I, action_key: &ActionKey) {
        debug_assert_eq!(
            self.host_id_to_key_map.contains_key(host_id),
            self.key_to_host_id_map.contains_key(action_key),
            "remove_pair_unchecked: exactly one half of the pairing was present"
        );

        debug_assert!(
            self.host_id_to_key_map
                .get(host_id)
                .map(|paired_key| paired_key.as_ref() == action_key)
                .unwrap_or(true),
            "remove_pair_unchecked: the host id was paired with a different Action key"
        );

        debug_assert!(
            self.key_to_host_id_map
                .get(action_key)
                .map(|paired_id| paired_id.as_ref() == host_id)
                .unwrap_or(true),
            "remove_pair_unchecked: the Action key was paired with a different host id"
        );

        self.host_id_to_key_map.remove(host_id);
        self.key_to_host_id_map.remove(action_key);
    }

    /// Registers a (bijective) mapping from HostId (H) to an ActionKey (A). 
    /// 
    /// Returns self for a fluent API-style interface.
    /// 
    /// Critically, the bijective-ness means the mapping is strictly 1:1! 
    /// Any insert(H, A) inserts a unique H->A mapping and a unique A->H mapping.
    /// An ActionKey can therefore be mapped to only one HostId and vice versa. 
    /// 
    /// If either H or A are already mapped to something else, that pairing is removed whole and a
    /// warning log entry is emitted for each affected 'direction'.
    /// 
    /// Generally speaking, this would ideally not happen at all, and if it does, 
    /// we'd expect to see warnings emitted for both H->A and A->H directions. 
    pub fn insert(&mut self, host_id: I, action_key: ActionKey) -> &mut Self {
        let host_id = Arc::new(host_id);
        let action_key = Arc::new(action_key);

        // Re-pointing either side invalidates whatever pairing it was part of, and pairings only ever
        // come out whole: if host 1 moves from "Eat" to "Sleep", leaving "Eat" -> 1 behind would make
        // the map claim two Actions for one id, and a decision for "Eat" would reach the host as
        // "Sleep".
        if let Some(previous_key) = self.host_id_to_key_map.get(&host_id).cloned() {
            if previous_key.as_ref() != action_key.as_ref() {
                #[cfg(feature = "logging")]
                log::warn!(
                    "HostActionIdMap insert of HostId '{:?}'->'{:?}' is dropping a previous ActionKey mapping '{:?}'",
                    host_id.as_ref(),
                    action_key.as_ref(),
                    previous_key,
                );

                self.remove_pair_unchecked(host_id.as_ref(), previous_key.as_ref());
            }
        }

        if let Some(previous_host) = self.key_to_host_id_map.get(&action_key).cloned() {
            if previous_host.as_ref() != host_id.as_ref() {
                #[cfg(feature = "logging")]
                log::warn!(
                    "HostActionIdMap insert of ActionKey '{:?}'->'{:?}' is dropping a previous HostId mapping '{:?}'",
                    action_key.as_ref(),
                    host_id.as_ref(),
                    previous_host,
                );

                self.remove_pair_unchecked(previous_host.as_ref(), action_key.as_ref());
            }
        }

        self.insert_pair_unchecked(host_id, action_key);

        self
    }

    /// Unregisters a (bijective) mapping from HostId to an ActionKey.
    /// 
    /// Only acts if the map holds *exactly* this pairing, in both directions. A mismatched call - a
    /// stale id, a key that has since been re-pointed - changes nothing, rather than tearing two
    /// unrelated pairings in half and leaving each pointing at something that no longer points back.
    /// 
    /// Returns whether a pairing was removed.
    pub fn remove(&mut self, host_id: &I, action_key: &ActionKey) -> bool {
        let pair_is_held = self
            .host_id_to_key_map
            .get(host_id)
            .map(|mapped_key| mapped_key.as_ref() == action_key)
            .unwrap_or(false)
            && self
                .key_to_host_id_map
                .get(action_key)
                .map(|mapped_id| mapped_id.as_ref() == host_id)
                .unwrap_or(false);

        if !pair_is_held {
            #[cfg(feature = "logging")]
            log::warn!(
                "HostActionIdMap remove was asked to drop a pairing it does not hold (host id {:?}, Action key {:?}) - ignoring it.",
                host_id,
                action_key,
            );
            return false;
        }

        self.remove_pair_unchecked(host_id, action_key);

        true
    }
}
pub fn decision_output_handler<I: HostIdType + cranium_ffi::HostIdRender + 'static + Into<NativeHostIdType>> (
    trigger: On<AiActionPickedEvent>,
    query: Query<&HostMapped<I>>,
    host_action_id_registry: Res<HostActionIdMap<I>>,
    host_id_registry: Res<EntityToHostIdRegistry<I>>,
    markers: Res<cranium_core::reflectmap::ReflectMapMarkerRegistry>,
    type_registry: Res<AppTypeRegistry>,
    ffi_settings: Res<ContextFfiSettings>,
    mut message_queue: MessageWriter<QueuedApiOutMessage>,
) {
    let tgt = trigger.event_target();
    let host_mapped_agent_id = query.get(tgt).and_then(|comp| {
        Ok(comp.host_id.clone())
    }).map_err(|err| {
        #[cfg(feature = "logging")]
        log::error!(
            "decision_output_handler - failed to locate a HostMapped component on the AiActionPickedEvent Target {:?}.
            Error: '{}'.  
            ActionChosen message will not be send due to invariant violation. ",
            tgt,
            err, 
        )
    });

    let host_mapped_context = &trigger.payload.action_context;

    let host_mapped_action = host_action_id_registry.get_host_id(&trigger.payload.action_key).or_else(|| {
        #[cfg(feature = "logging")]
        log::error!(
            "decision_output_handler - failed to match a HostId for an AiActionPickedEvent Action {:?}. 
            ActionChosen message will not be send due to invariant violation. ",
            &trigger.payload.action_key,
        );
        None
    });

    match (host_mapped_agent_id, host_mapped_context, host_mapped_action) {
        (Ok(agent_id), context, Some(action)) => {
            let context = context.as_ref().as_ref().to_owned();

            let host_context = encode_context_for_ffi(
                &context,
                &markers,
                &type_registry.read(),
                &host_id_registry,
                &ffi_settings,
                // The ActionSet author's opt-in, carried here by the decision engine. Cranium still
                // only honours it if the claim holds at encode time.
                trigger.payload.single_valued_context,
            );

            message_queue.write(
                QueuedApiOutMessage(
                    StagedApiOutMsg::ActionChosen { 
                        host_agent_id: agent_id.into(), 
                        host_action_id: action.as_ref().to_owned().into(), 
                        host_context,
                        request_key: trigger.payload.request_key.unwrap_or_default(),
                    }
                )
            );
        }
        _ => ()
    }
    ;
}


pub fn decision_failed_handler<I: HostIdType + 'static + Into<NativeHostIdType>> (
    query: Query<&HostMapped<I>>,
    mut input_msgs: MessageReader<NoDecisionMessage>,
    mut message_queue: MessageWriter<QueuedApiOutMessage>,
) {
    let messages = input_msgs.read().filter_map(|msg| {
        let maybe_host_mapped_agent_id = msg.entity.map(|entity| {
            query
            .get(entity)
            .and_then(|comp| {
                Ok(comp.host_id.clone())
            })
        });

        match maybe_host_mapped_agent_id {
            None => {
                #[cfg(feature = "logging")]
                log::error!(
                    "No known Entity for RequestKey {:?}; cannot send a valid NoActionChosen message!", 
                    msg.request_key
                );
                None
            },
            
            Some(host_mapped_agent_id) => match host_mapped_agent_id {
                Err(e) => {
                    // This is an edge-case scenario, where either the Entity got despawned between operations, 
                    // or where the HostMapped component got corrupted somehow (e.g. another command removed it).

                    // TODO: Consider emitting an alternative message type for such cases to provide SOME feedback 
                    //       to callers even in a weird scenario like this.

                    #[cfg(feature = "logging")]
                    log::error!(
                        "Failed to resolve Entity {:?} to HostId for RequestKey {:?}; cannot send a valid NoActionChosen message! Error: {}", 
                        msg.entity,
                        msg.request_key,
                        e
                    );
                    None
                },

                Ok(host_id) => {
                    Some(
                        QueuedApiOutMessage(
                            StagedApiOutMsg::NoActionChosen { 
                                host_agent_id: host_id.into(), 
                                request_key: msg.request_key.unwrap_or_default(),
                                comment: msg.comment.map(|m| Arc::new(m.to_string())),
                            },
                        )
                    )
                }
            }
            
        }
    })
    ;

    message_queue.write_batch(messages);
}


/// A maintenance system that tries to save clogged output channels by popping oldest messages off of it. 
pub fn check_output_channel_for_clogs(
    out_channel: ResMut<ApiOutputChannelMaintenance>,
    mut channel_full_ticks: Local<usize>,
) {
    let is_full = out_channel.receiver.capacity().unwrap_or_default() > 0 && out_channel.receiver.is_full();
    match is_full {
        true => *channel_full_ticks = channel_full_ticks.saturating_add(1),
        false => *channel_full_ticks = 0,
    }

    if *channel_full_ticks > MAX_FULL_TICKS_FOR_MAINTENANCE {
        match out_channel.pop_messages {
            true => {
                // Pop a message from the channel to hopefully unclog it.
                #[cfg(feature = "logging")]
                log::warn!("Cranium output channel clogged! Attempting a receive...");
                let drop_msg = out_channel.receiver.recv();
                if let Ok(dropped) = drop_msg {
                    #[cfg(feature = "logging")]
                    log::warn!("Output unclog: dropping message {:?}", dropped)
                };
            },
            false => {
                // Just alert that we're full up.
                #[cfg(feature = "logging")]
                log::warn!(
                    "Cranium output channel clogged! Messages will not be produced until some have been received!"
                );
            }
        }
    }
}

#[cfg(test)]
mod host_action_id_map_test {
    use super::*;

    use cranium_core::bevy::platform::sync::Arc;

    fn host(id: u64) -> NativeHostIdType {
        NativeHostIdType::U64(id)
    }

    fn empty() -> HostActionIdMap<NativeHostIdType> {
        HostActionIdMap::default()
    }

    #[test]
    fn the_pair_primitives_move_both_half_edges_together() {
        let mut map = empty();

        // What `insert` does once it has cleared the way, and what a bulk load would call directly.
        map.insert_pair_unchecked(Arc::new(host(1)), Arc::new("demo::Eat".to_string()));

        assert_eq!(map.iter().count(), 1);
        assert!(map.get_action_key(&host(1)).is_some());
        assert!(map.get_host_id(&"demo::Eat".to_string()).is_some());

        map.remove_pair_unchecked(&host(1), &"demo::Eat".to_string());

        assert_eq!(map.iter().count(), 0);
        assert!(map.get_action_key(&host(1)).is_none());
        assert!(map.get_host_id(&"demo::Eat".to_string()).is_none());
    }

    #[test]
    fn a_registered_pair_is_visible_from_both_directions() {
        let mut map = empty();

        map.insert(host(1), "demo::Eat".to_string());

        assert_eq!(
            map.get_action_key(&host(1)).map(|key| key.as_ref().as_str()),
            Some("demo::Eat")
        );
        assert_eq!(
            map.get_host_id(&"demo::Eat".to_string()).map(|id| id.as_ref().clone()),
            Some(host(1))
        );
    }

    #[test]
    fn re_registering_replaces_both_directions() {
        let mut map = empty();

        map.insert(host(1), "demo::Eat".to_string());
        map.insert(host(1), "demo::Sleep".to_string());

        assert_eq!(
            map.get_action_key(&host(1)).map(|key| key.as_ref().as_str()),
            Some("demo::Sleep")
        );
        // The old key must not still point at the id, or a decision for it would be unanswerable.
        assert!(map.get_host_id(&"demo::Eat".to_string()).is_none());
    }

    #[test]
    fn removing_a_registered_pair_succeeds_and_clears_both_directions() {
        let mut map = empty();
        map.insert(host(1), "demo::Eat".to_string());

        assert!(map.remove(&host(1), &"demo::Eat".to_string()));

        assert!(map.get_action_key(&host(1)).is_none());
        assert!(map.get_host_id(&"demo::Eat".to_string()).is_none());
        assert_eq!(map.iter().count(), 0);
    }

    #[test]
    fn removing_a_mismatched_pair_changes_nothing() {
        let mut map = empty();
        map.insert(host(1), "demo::Eat".to_string());
        map.insert(host(2), "demo::Sleep".to_string());

        // Host 1 does not map to "demo::Sleep", so this call names a pairing the map does not hold.
        // Removing the two directions independently would tear both real pairings in half.
        assert!(!map.remove(&host(1), &"demo::Sleep".to_string()));

        assert_eq!(
            map.get_action_key(&host(1)).map(|key| key.as_ref().as_str()),
            Some("demo::Eat")
        );
        assert_eq!(
            map.get_action_key(&host(2)).map(|key| key.as_ref().as_str()),
            Some("demo::Sleep")
        );
        assert_eq!(map.iter().count(), 2);
    }

    #[test]
    fn removing_an_unregistered_pair_reports_failure() {
        let mut map = empty();

        assert!(!map.remove(&host(7), &"demo::Nothing".to_string()));
    }

    #[test]
    fn iterating_sees_every_registered_pair() {
        let mut map = empty();
        map.insert(host(1), "demo::Eat".to_string());
        map.insert(host(2), "demo::Sleep".to_string());
        map.insert(host(3), "demo::Work".to_string());

        let mut keys: Vec<String> = map.iter().map(|(key, _)| key.as_ref().clone()).collect();
        keys.sort();

        assert_eq!(keys, vec!["demo::Eat", "demo::Sleep", "demo::Work"]);
    }
}

#[cfg(test)]
mod channel_lifecycle_test {
    use super::*;

    /// Serialises these tests: the channel slot is process-global, and they each install and uninstall.
    fn test_guard() -> MutexGuard<'static, ()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();

        GUARD
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn server() -> (
        crossbeam_channel::Sender<ApiInMsg>,
        crossbeam_channel::Receiver<ApiInMsg>,
        crossbeam_channel::Sender<StagedApiOutMsg>,
        crossbeam_channel::Receiver<StagedApiOutMsg>,
    ) {
        let (in_snd, in_rcv) = crossbeam_channel::bounded(4);
        let (out_snd, out_rcv) = crossbeam_channel::bounded(4);

        (in_snd, in_rcv, out_snd, out_rcv)
    }

    #[test]
    fn a_call_with_no_server_reports_not_started() {
        let _guard = test_guard();
        retire();

        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::NotStarted);
    }

    #[test]
    fn a_call_into_a_live_server_is_accepted_and_delivered() {
        let _guard = test_guard();
        retire();

        let (in_snd, in_rcv, _out_snd, out_rcv) = server();
        assert!(install(in_snd, out_rcv));

        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::Ok);
        assert!(matches!(in_rcv.try_recv(), Ok(ApiInMsg::Ping)));

        retire();
    }

    #[test]
    fn a_second_server_is_refused_while_one_is_live() {
        let _guard = test_guard();
        retire();

        let (in_snd, _in_rcv, _out_snd, out_rcv) = server();
        assert!(install(in_snd, out_rcv));

        let (second_in, _second_in_rcv, _second_out, second_out_rcv) = server();
        assert!(!install(second_in, second_out_rcv));

        retire();
    }

    #[test]
    fn a_server_can_be_replaced_once_the_previous_one_is_released() {
        let _guard = test_guard();
        retire();

        // The restart path: a host that stops the AI and starts it again must not panic.
        let (in_snd, _in_rcv, _out_snd, out_rcv) = server();
        assert!(install(in_snd, out_rcv));

        retire();

        let (in_snd, in_rcv, _out_snd, out_rcv) = server();
        assert!(install(in_snd, out_rcv));

        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::Ok);
        assert!(matches!(in_rcv.try_recv(), Ok(ApiInMsg::Ping)));

        retire();
    }

    #[test]
    fn a_server_app_can_be_built_again_after_the_previous_one_stops() {
        let _guard = test_guard();
        retire();

        {
            // The same construction a host gets from `cranium_create_and_autorun`, minus the run loop.
            let mut first = crate::configure_for_autorun(crate::create_app());
            first.update();

            // This is the moment `autorun` releases the channels: the app has stopped, and the host
            // is allowed to start another one without restarting its own process.
            retire();
        }

        let mut second = crate::configure_for_autorun(crate::create_app());
        second.update();

        retire();
    }

    #[test]
    fn stopping_a_server_leaves_what_it_already_sent_readable() {
        let _guard = test_guard();
        retire();

        let (in_snd, _in_rcv, out_snd, out_rcv) = server();
        assert!(install(in_snd, out_rcv));

        out_snd.send(StagedApiOutMsg::Pong).unwrap();

        retire();

        // New work is refused...
        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::NotStarted);

        // ...but a host still draining messages finds the last ones instead of losing them.
        let receiver = outbound_receiver().expect("the outbound half should survive a stop");
        assert!(matches!(receiver.try_recv(), Ok(StagedApiOutMsg::Pong)));
    }

    #[test]
    fn a_full_queue_is_reported_rather_than_blocking() {
        let _guard = test_guard();
        retire();

        // A rendezvous channel has no room to accept anything without a reader.
        let (in_snd, _in_rcv) = crossbeam_channel::bounded(0);
        let (_out_snd, out_rcv) = crossbeam_channel::bounded(4);
        assert!(install(in_snd, out_rcv));

        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::QueueFull);

        retire();
    }

    #[test]
    fn a_closed_channel_is_reported_as_closed() {
        let _guard = test_guard();
        retire();

        let (in_snd, in_rcv) = crossbeam_channel::bounded(4);
        let (_out_snd, out_rcv) = crossbeam_channel::bounded(4);
        assert!(install(in_snd, out_rcv));

        drop(in_rcv);

        assert_eq!(send_inbound(ApiInMsg::Ping), ApiStatus::ChannelClosed);

        retire();
    }
}

#[cfg(test)]
mod registration_ack_test {
    use super::*;

    /// Builds the smallest app that can run the inbound handler and the outbound pump.
    /// 
    /// `with_registry` decides whether the app has a `HostActionIdMap` at all - which is exactly the
    /// difference between an acknowledgement and a refusal.
    fn app(with_registry: bool) -> (
        App,
        crossbeam_channel::Sender<ApiInMsg>,
        crossbeam_channel::Receiver<StagedApiOutMsg>,
    ) {
        let mut app = App::new();

        let (in_snd, in_rcv) = crossbeam_channel::bounded(8);
        let (out_snd, out_rcv) = crossbeam_channel::bounded(8);

        app.insert_resource(ApiInputChannel { receiver: in_rcv });
        app.insert_resource(ApiInputChannelMock { sender: in_snd });
        app.insert_resource(ApiOutputChannel { sender: out_snd });
        app.insert_resource(ContextFfiSettings::default());
        app.insert_resource(BlobSweepSchedule::default());

        if with_registry {
            app.insert_resource(HostActionIdMap::<NativeHostIdType>::default());
        }

        app.add_message::<QueuedApiOutMessage>();
        app.add_message::<cranium_core::events::NoDecisionMessage>();
        app.add_message::<DecisionRequestedMsg<NativeHostIdType>>();
        app.add_message::<MemoryWriteRequestMsg>();
        app.add_message::<HostEntityRequestRemovalMessage<NativeHostIdType>>();
        app.add_message::<crate::spawn::HostSpawnRequestMsg<NativeHostIdType>>();

        app.add_systems(Update, (process_input_messages, process_queued_output_messages::<10>).chain());

        // Handed back out through the mock resource: that resource is the injection point tests are
        // meant to use, and reading it here is what keeps it from being a write-only field.
        let in_snd = app.world().resource::<ApiInputChannelMock>().sender.clone();

        (app, in_snd, out_rcv)
    }

    fn drain(receiver: &crossbeam_channel::Receiver<StagedApiOutMsg>) -> Vec<StagedApiOutMsg> {
        receiver.try_iter().collect()
    }

    #[test]
    fn a_registration_is_acknowledged_with_its_request_key() {
        let (mut app, in_snd, out_rcv) = app(true);

        in_snd
            .send(ApiInMsg::RegisterHostActionId {
                action_key: "demo::Eat".to_string(),
                host_id: NativeHostIdType::U64(42),
                request_key: 7,
            })
            .unwrap();

        app.update();

        let messages = drain(&out_rcv);

        match messages.as_slice() {
            [StagedApiOutMsg::HostActionIdRegistered { host_id, request_key }] => {
                assert_eq!(host_id, &NativeHostIdType::U64(42));
                assert_eq!(request_key, &7);
            }
            other => panic!("expected one acknowledgement, got {:?}", other),
        }
    }

    #[test]
    fn a_registration_without_a_registry_is_refused_rather_than_ignored() {
        let (mut app, in_snd, out_rcv) = app(false);

        in_snd
            .send(ApiInMsg::RegisterHostActionId {
                action_key: "demo::Eat".to_string(),
                host_id: NativeHostIdType::U64(42),
                request_key: 7,
            })
            .unwrap();

        app.update();

        let messages = drain(&out_rcv);

        match messages.as_slice() {
            [StagedApiOutMsg::HostActionIdRejected { host_id, request_key, comment }] => {
                assert_eq!(host_id, &NativeHostIdType::U64(42));
                assert_eq!(request_key, &7);
                assert!(!comment.is_empty());
            }
            other => panic!("expected one refusal, got {:?}", other),
        }
    }

    #[test]
    fn unregistering_reports_whether_the_pair_was_actually_there() {
        let (mut app, in_snd, out_rcv) = app(true);

        in_snd
            .send(ApiInMsg::UnregisterHostActionId {
                action_key: "demo::NeverRegistered".to_string(),
                host_id: NativeHostIdType::U64(1),
                request_key: 9,
            })
            .unwrap();

        app.update();

        let messages = drain(&out_rcv);

        match messages.as_slice() {
            [StagedApiOutMsg::HostActionIdUnregistered { was_registered, request_key, .. }] => {
                assert!(!was_registered, "nothing was registered, so nothing could be withdrawn");
                assert_eq!(request_key, &9);
            }
            other => panic!("expected one withdrawal reply, got {:?}", other),
        }
    }

    #[test]
    fn an_enumeration_announces_its_size_before_its_entries() {
        let (mut app, in_snd, out_rcv) = app(true);

        in_snd
            .send(ApiInMsg::RegisterHostActionIdBatch {
                pairs: vec![
                    ("demo::Eat".to_string(), NativeHostIdType::U64(1)),
                    ("demo::Sleep".to_string(), NativeHostIdType::U64(2)),
                ],
                request_key: 3,
            })
            .unwrap();

        in_snd.send(ApiInMsg::ListHostActionIds { request_key: 4 }).unwrap();

        app.update();

        let messages = drain(&out_rcv);

        // Two acknowledgements for the batch, then the header and its two entries.
        assert_eq!(messages.len(), 5, "got {:?}", messages);

        match &messages[2] {
            StagedApiOutMsg::HostActionIdsListed { request_key, count } => {
                assert_eq!(request_key, &4);
                assert_eq!(count, &2);
            }
            other => panic!("expected the enumeration header, got {:?}", other),
        }

        let entries: Vec<&StagedApiOutMsg> = messages[3..].iter().collect();

        for (index, entry) in entries.iter().enumerate() {
            match entry {
                StagedApiOutMsg::HostActionIdEntry { index: reported, request_key, .. } => {
                    assert_eq!(reported, &(index as u64));
                    assert_eq!(request_key, &4);
                }
                other => panic!("expected an entry, got {:?}", other),
            }
        }
    }
}

#[cfg(test)]
mod memory_write_test {
    use super::*;
    use cranium_core::clock::CraniumClock;
    use cranium_core::ids::CraniumId;
    use cranium_core::memories::{get_memory, MemoryComponent, MemoryTick};
    use crate::memory::U64Slot;

    fn test_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_message::<MemoryWriteRequestMsg>();

        let entity = app.world_mut().spawn_empty().id();

        let mut registry = HostIdToEntityRegistry::<NativeHostIdType>::default();
        registry.0.insert(NativeHostIdType::from(7u64), entity);

        app.insert_resource(registry)
            .init_resource::<cranium_core::ids::CraniumEntityMap>()
            .init_resource::<CraniumClock>()
            .add_systems(PreUpdate, memory_write_msg_handler);

        (app, entity)
    }

    fn write(app: &mut App, target: u64, value: cranium_ffi::MemoryWriteValue) {
        app.world_mut().write_message(MemoryWriteRequestMsg {
            target: NativeHostIdType::from(target),
            key: "threat".into(),
            ttl: 5,
            value,
        });
    }

    /// The whole path a host write takes: host id to entity, entity to memory, memory to a belief
    /// that can be read back. This is the hop the value tests cannot cover.
    #[test]
    fn a_queued_write_lands_on_the_ai_it_names() {
        let (mut app, entity) = test_app();

        write(&mut app, 7u64, cranium_ffi::MemoryWriteValue::Unsigned(3));
        app.update();

        let component = app
            .world()
            .get::<MemoryComponent>(entity)
            .expect("the first write creates the memory");

        assert_eq!(
            get_memory::<U64Slot>(Some(component), "threat", MemoryTick(0)),
            Some(3)
        );
    }

    /// A value that names an entity arrives as a host id and is stored as the Cranium identity, so
    /// a later host-side rename cannot leave the belief pointing at nothing.
    #[test]
    fn a_host_id_value_is_stored_as_the_cranium_identity() {
        let (mut app, entity) = test_app();

        let other = app.world_mut().spawn_empty().id();
        let other_id = CraniumId::from_index_and_generation(12, 0);

        app.world_mut()
            .resource_mut::<cranium_core::ids::CraniumEntityMap>()
            .insert(other_id, other);
        app.world_mut()
            .resource_mut::<HostIdToEntityRegistry<NativeHostIdType>>()
            .0
            .insert(NativeHostIdType::from(9u64), other);

        app.world_mut().write_message(MemoryWriteRequestMsg {
            target: NativeHostIdType::from(7u64),
            key: "target".into(),
            ttl: 5,
            value: cranium_ffi::MemoryWriteValue::HostId(9u64.into()),
        });

        app.update();

        let component = app
            .world()
            .get::<MemoryComponent>(entity)
            .expect("the write created the memory");

        assert_eq!(
            get_memory::<crate::memory::CraniumIdSlot>(Some(component), "target", MemoryTick(0)),
            Some(other_id)
        );
    }

    /// Two writes to the same AI in one frame have to end up in one memory: creating the component
    /// per write would have the second insert discard the first belief.
    #[test]
    fn two_first_writes_in_one_frame_share_one_memory() {
        let (mut app, entity) = test_app();

        write(&mut app, 7u64, cranium_ffi::MemoryWriteValue::Unsigned(3));
        write(&mut app, 7u64, cranium_ffi::MemoryWriteValue::Text("closing".into()));
        app.update();

        let component = app
            .world()
            .get::<MemoryComponent>(entity)
            .expect("both writes share the memory the first of them created");

        assert_eq!(
            get_memory::<U64Slot>(Some(component), "threat", MemoryTick(0)),
            Some(3)
        );
    }

    /// A host that writes to an id it never registered is a mistake, not a crash.
    #[test]
    fn a_write_for_an_unknown_host_id_is_ignored() {
        let (mut app, _entity) = test_app();

        write(&mut app, 999u64, cranium_ffi::MemoryWriteValue::Bool(true));
        app.update();

        // Nothing was created for an id nobody registered, and -- more importantly -- nothing
        // panicked on the way to that conclusion.
        let mut memories = app.world_mut().query::<&MemoryComponent>();
        assert_eq!(memories.iter(app.world()).count(), 0);
    }
}
