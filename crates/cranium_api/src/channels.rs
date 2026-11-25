/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
use core::time::Duration;

use cranium_core::bevy::platform::collections::{HashMap, HashSet};
use cranium_core::bevy::platform::sync::Arc;
use cranium_core::bevy::prelude::*;
use cranium_core::bevy::{platform::sync::{OnceLock}};
use cranium_core::bevy::log;
use cranium_core::ai::AIController;
use cranium_core::actions::ActionKey;
use cranium_core::events::{AiActionPickedEvent, AiDecisionRequestedMessage, NoDecisionMessage};
use cranium_core::smart_object::SmartObjects;
use crossbeam_channel;
use cranium_ffi::{ApiInMsg, EntityOperation, HostIdType, HostMapped, NativeHostIdType, RequestKey, StagedApiOutMsg};

use crate::spawn;

pub(crate) const DEFAULT_IN_CHANNEL_BOUND: usize = 100;
pub(crate) const DEFAULT_OUT_CHANNEL_BOUND: usize = 100;
pub(crate) const MAX_FULL_TICKS_FOR_MAINTENANCE: usize = 10;


/// The Channel that routes messages FROM the host TO the Cranium Bevy App. 
/// 
/// If Cranium is our 'brain', this would be our 'afferent nerves'.
/// 
/// This is used e.g. to sync state updates from the user to the AI engine.
pub(crate) static IN_CHANNEL: OnceLock<crossbeam_channel::Sender<ApiInMsg>> = OnceLock::new();


/// The Channel that routes messages FROM Cranium back TO the user. 
/// 
/// If Cranium is our 'brain', this would be our 'efferent nerves'.
/// 
/// This is used to exfiltrate data such as chosen Actions out of the AI engine and into the host.
pub(crate) static OUT_CHANNEL: OnceLock<crossbeam_channel::Receiver<StagedApiOutMsg>> = OnceLock::new();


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


/// This is effectively a local buffer of ApiOutMsgs we are about to emit.
/// Similar idea as Commands, but does not touch the World - just the ApiOutputChannel Resource.
#[derive(Message, Debug)]
pub(crate) struct QueuedApiOutMessage(pub(crate) StagedApiOutMsg);


/// A System that handles receiving and applying updates from the user application to the Cranium app.
pub(crate) fn process_input_messages(
    in_channel: ResMut<ApiInputChannel>, 
    mut exit_writer: MessageWriter<AppExit>,
    mut message_queue: MessageWriter<QueuedApiOutMessage>, 
    mut decisions_requested_writer: MessageWriter<DecisionRequestedMsg<NativeHostIdType>>,
    mut removal_rq_writer: MessageWriter<HostEntityRequestRemovalMessage<NativeHostIdType>>,
    mut upsert_rq_writer: MessageWriter<spawn::HostSpawnRequestMsg<NativeHostIdType>>,
    mut ffi_settings: ResMut<ContextFfiSettings>,
    // Optional because the map is only inserted for the host-ID type the plugin was declared with,
    // and the inbound channel is always `NativeHostIdType`. An app that declared a custom host-ID
    // type therefore has no map here - and would have had no ActionChosen output to fill anyway.
    mut host_action_ids: Option<ResMut<HostActionIdMap<NativeHostIdType>>>,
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

            ApiInMsg::RegisterHostActionId { action_key, host_id } => {
                match host_action_ids.as_mut() {
                    Some(map) => {
                        map.insert(host_id, action_key);
                        #[cfg(feature = "logging")]
                        log::debug!("Registered a Host ID for an Action key");
                    }
                    None => {
                        // Never silent: this is the difference between "the host never gets an
                        // ActionChosen" and "the host gets one it can interpret".
                        #[cfg(feature = "logging")]
                        log::error!(
                            "Received a Host Action ID registration, but this app has no HostActionIdMap for NativeHostIdType - ignoring it, and ActionChosen messages will not be emitted."
                        );
                    }
                }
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
        };
    });
}


/// Stashes Arc<T>'d FFI strings until the reader can confirm their receipt.
#[derive(Resource)]
pub(crate) struct SentMessageStore {
    pub(crate) stash: HashMap<RequestKey, Arc<String>>,
    pub(crate) insert_time: HashSet<(u64, RequestKey)>, 
}


pub(crate) fn process_queued_output_messages<const TIMEOUT_MILISECONDS: u64>(
    out_channel: ResMut<ApiOutputChannel>,
    time: Res<Time<Real>>, 
    mut string_stash: ResMut<SentMessageStore>,
    mut message_queue: MessageReader<QueuedApiOutMessage>, 
    mut blob_sweeper: ResMut<BlobSweepSchedule>,
) {
    // Housekeeping for the payload store: reclaim anything the host forgot to release. Throttled
    // inside the schedule, so on most frames this is one comparison and no lock.
    blob_sweeper.maybe_sweep(cranium_core::bevy::platform::time::Instant::now());

    for (queued_msg, msg_id) in message_queue.read_with_id() {
        let output_message = &queued_msg.0;

        /* 
           This is quite funky, so it deserves an explanation:
           
           We want to be able to send strings out to the C consumer world.
           Therefore, we cannot drop Arcs of the strings until we know the 
           DLL consumer no longer uses them.

           Now, we could just leak the strings, but that would mean gradually 
           polluting more and more of the host RAM with strings nobody needs.

           Instead, we stash 'em in a Resource which holds an owned Arc<T> of 
           these FFI strings, which prevents them from being dropped too early. 

           HOWEVER, they still exist in something we can audit and clean up, 
           either via a housekeeping/GC-type process, or by giving consumers an 
           explicit 'hey I don't need this no more' DLL method.

           Because we are using Arcs across the board, this also means any 
           OTHER references to those strings (e.g. in Messages) remain valid 
           until they are dropped there as well, so the consumer cannot mess up 
           the memory that is still used by Cranium proper even if they wash their 
           hands off of that string - that just means THEY no longer prevent the cleanup. 
        */
        match output_message.get_message_for_stashing() {
            None => (),
            Some((msgstring, request_key)) => {
                string_stash.stash
                .entry(request_key)
                .insert(msgstring)
                ;

                // Track insertion time so that we can expire any super old keys. 
                string_stash.insert_time
                .insert((time.elapsed_wrapped().as_secs(), request_key))
                ;
            }
        }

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

pub fn stashed_message_housekeeping<const MAX_STRING_AGE_SECONDS: u64>(
    time: Res<Time<Real>>, 
    mut string_stash: ResMut<SentMessageStore>,
) {
    let now = time.elapsed_wrapped().as_secs();

    let removes: Vec<(u64, u64)> = string_stash.insert_time.iter().filter_map(|(ins_time, key)| {
        let delta = now - ins_time;
        match delta > MAX_STRING_AGE_SECONDS {
            true => Some((ins_time.clone(), key.clone())),
            false => None,
        }
    }).collect();

    for (rem_time, rem_key) in removes {
        string_stash.stash.remove(&rem_key);
        string_stash.insert_time.remove(&(rem_time, rem_key));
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
                        comment: Some("No SmartObjects available.\0")
                    });
                }
            };
        });
    });
}

#[derive(Default, Resource)]
pub struct HostActionIdMap<I: HostIdType + 'static> {
    pub(crate) key_to_host_id_map: HashMap<Arc<ActionKey>, Arc<I>>,
    pub(crate) host_id_to_key_map: HashMap<Arc<I>, Arc<ActionKey>>,
}

impl<I: HostIdType + 'static> HostActionIdMap<I> {
    pub fn get_host_id(&self, key: &ActionKey) -> Option<&Arc<I>> {
        self.key_to_host_id_map.get(key)
    }

    pub fn get_action_key(&self, key: &I) -> Option<&Arc<ActionKey>> {
        self.host_id_to_key_map.get(key)
    }

    /// Registers a (bijective) mapping from HostId (H) to an ActionKey (A). 
    /// 
    /// Returns self for a fluent API-style interface.
    /// 
    /// Critically, the bijective-ness means the mapping is strictly 1:1! 
    /// Any insert(H, A) inserts a unique H->A mapping and a unique A->H mapping.
    /// An ActionKey can therefore be mapped to only one HostId and vice versa. 
    /// 
    /// If either H or A are already mapped to something else, the old relationship will
    /// be replaced and a warning log entry will be emitted for each affected 'direction'.
    /// 
    /// Generally speaking, this would ideally not happen at all, and if it does, 
    /// we'd expect to see warnings emitted for both H->A and A->H directions. 
    pub fn insert(&mut self, host_id: I, action_key: ActionKey) -> &mut Self {
        let arc_action_key = Arc::new(action_key);
        let arc_host_id = Arc::new(host_id);

        self.key_to_host_id_map
            .insert(arc_action_key.clone(), arc_host_id.clone())
            .map(|old| {
                #[cfg(feature = "logging")]
                log::warn!(
                    "HostActionIdMap insert of ActionKey '{:?}'->'{:?}' is overwriting a previous HostId mapping '{:?}'",
                    arc_action_key.as_ref(),
                    arc_host_id.as_ref(),
                    old,
                )
            }
        );

        self.host_id_to_key_map
            .insert(arc_host_id.clone(), arc_action_key.clone())
            .map(|old| {
                #[cfg(feature = "logging")]
                log::warn!(
                    "HostActionIdMap insert of HostId '{:?}'->'{:?}' is overwriting a previous ActionKey mapping '{:?}'",
                    arc_host_id.as_ref(),
                    arc_action_key.as_ref(), 
                    old,
                )
            }
        );
        self
    }

    /// Unregisters a (bijective) mapping from HostId to an ActionKey.
    pub fn remove(&mut self, host_id: &I, action_key: &ActionKey) -> (Option<Arc<ActionKey>>, Option<Arc<I>>) {
        let keypop = self.host_id_to_key_map.remove(host_id);
        let hostpop = self.key_to_host_id_map.remove(action_key);
        (keypop, hostpop)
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
