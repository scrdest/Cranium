/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

use core::marker::PhantomData;

use cranium_core::bevy::platform::collections::HashMap;
use cranium_core::bevy::prelude::*;
use crossbeam_channel;
use cranium_ffi::{ApiInMsg, StagedApiOutMsg, HostIdType, NativeHostIdType};

use crate::spawn;
use crate::channels::*;


/// A Plugin that adds Channels for communication between Bevy worlds and external code.
#[derive(Default)]
pub struct ApiChannelsPlugin<I: HostIdType> {
    in_channel_bound: Option<usize>,
    out_channel_bound: Option<usize>,
    host_id_type: PhantomData<I>,
}

impl<I: HostIdType> ApiChannelsPlugin<I> {
    // This is roughly equivalent to a P::default() call, but if the generic 'I' 
    // type does not implement Default (and NativeHostId does not, for example), 
    // we cannot use P::default() for the job. 
    pub fn with_default_bounds() -> Self {
        Self {
            in_channel_bound: None,
            out_channel_bound: None,
            host_id_type: PhantomData,
        }
    }

    pub fn with_bounds(in_bound: Option<usize>, out_bound: Option<usize>) -> Self {
        Self {
            in_channel_bound: in_bound,
            out_channel_bound: out_bound,
            host_id_type: PhantomData,
        }
    }

    pub fn with_bounds_tuple(bounds: Option<(usize, usize)>) -> Self {
        Self {
            in_channel_bound: bounds.map(|b| b.0),
            out_channel_bound: bounds.map(|b| b.1),
            host_id_type: PhantomData,
        }
    }
}


// The `Into<NativeHostIdType>` bound is what forces every entry point to speak `NativeHostIdType`, and
// it is why the memory writers are concrete on that type rather than generic over `I`. Lifting it means
// giving the FFI layer a per-`I` instantiation strategy, not merely dropping a bound.
impl<I: HostIdType + 'static + Into<NativeHostIdType> + cranium_ffi::HostIdRender> Plugin for ApiChannelsPlugin<I> {
    fn build(&self, app: &mut App) {
        // Wire up the input channel...
        let in_bound = self.in_channel_bound.unwrap_or(DEFAULT_IN_CHANNEL_BOUND);
        let (in_snd, in_rcv) = crossbeam_channel::bounded::<ApiInMsg>(in_bound);

        // ...and the output channel.
        let out_bound = self.out_channel_bound.unwrap_or(DEFAULT_OUT_CHANNEL_BOUND);
        let (out_snd, out_rcv) = crossbeam_channel::bounded::<StagedApiOutMsg>(out_bound);

        // Both are published together, because the entry points either have a server to talk to or
        // they do not: a half-installed pair would let a host send into a channel nobody drains.
        let installed = install(in_snd.clone(), out_rcv.clone());

        assert!(
            installed,
            "ApiChannelsPlugin was built while another Cranium server is still registered in this process - shut that one down before starting another."
        );

        // Resources for handling input channel stuff.
        app.insert_resource(ApiInputChannel { receiver: in_rcv });
        app.insert_resource(ApiInputChannelMock { sender: in_snd });

        let start_sent = out_snd.send(StagedApiOutMsg::CraniumStarted);
        start_sent.expect("Failed to send initial message on the OUT channel.");
        
        // Resources for handling output channel stuff.
        app.insert_resource(ApiOutputChannel { sender: out_snd });
        app.insert_resource(ApiOutputChannelMaintenance { receiver: out_rcv, pop_messages: true });

        // Resources for mapping Host IDs to Cranium IDs and back.
        let from_host_id_reg: HashMap<I, Entity> = HashMap::new();
        let to_host_id_reg: HashMap<Entity, I> = HashMap::new();
        app.insert_resource(HostIdToEntityRegistry(from_host_id_reg));
        app.insert_resource(EntityToHostIdRegistry(to_host_id_reg));
        app.init_resource::<crate::channels::ContextFfiSettings>();
        app.init_resource::<crate::channels::BlobSweepSchedule>();

        // Same, but for ActionKeys rather than Entities
        let host_action_id_map: HostActionIdMap<I> = HostActionIdMap::default();
        app.insert_resource(host_action_id_map);

        // Wire up the systems processing the channels.
        app.add_systems(PreUpdate, 
            (
                process_input_messages, 
            )
        );

        // Output handling
        app.add_message::<QueuedApiOutMessage>();

        app.add_systems(Last, (
                check_output_channel_for_clogs,
                process_queued_output_messages::<10>,
            ).chain()
        );

        // Entity removal core pipeline.
        // 
        // Note that those are ultimately processors on a Message bus - by design, you can hook up 
        // additional consumer Systems to these buses to add additional handling for Host entity removals. 
        app.add_systems(PreUpdate, spawn::host_entity_removal_request_processor::<I>);
        
        app.add_message::<HostEntityRemovalTriggered>();
        app.add_message::<HostEntityRequestRemovalMessage<I>>();
        app.add_message::<spawn::HostDespawnResponseSuccessMsg<I>>();
        app.add_message::<spawn::HostDespawnResponseErrorMsg<I>>();

        app.add_systems(
            Last, 
            (
                spawn::host_entity_removal_executor::<I>,
                (
                    spawn::forward_despawn_error_signals,
                    spawn::forward_despawn_success_signals,
                )
            ).chain()
        );

        // Entity upsert core pipeline. 
        // 
        // Note that those are ultimately processors on a Message bus - by design, you can hook up 
        // additional consumer Systems to these buses to add additional handling for Host entity upserts. 
        app.add_message::<spawn::HostSpawnRequestMsg<I>>();
        app.add_message::<spawn::HostSpawnResponseSuccessMsg<I>>();
        app.add_message::<spawn::HostSpawnResponseErrorMsg<I>>();
        app.add_systems(
            PreUpdate, 
            (
                spawn::process_remote_spawn_entity_request::<I>,
                (
                    spawn::forward_spawn_error_signals,
                    spawn::forward_spawn_success_signals,
                )
            ).chain()
        );

        // Async decision request/response handling.
        app.add_message::<DecisionRequestedMsg::<I>>();
        app.add_message::<cranium_core::events::NoDecisionMessage>();
        app.add_message::<crate::channels::MemoryWriteRequestMsg>();
        app.add_systems(PreUpdate, decision_requested_msg_handler::<I>);
        app.add_systems(PreUpdate, crate::channels::memory_write_msg_handler);
        // The slots the FFI can write, each with the sweeper that reclaims it once expired.
        crate::memory::register_host_memory_slots(app);
        app.add_systems(PostUpdate, decision_failed_handler::<I>);
        app.add_observer(decision_output_handler::<I>);

        // Add common type registrations
        #[cfg(feature = "register_common_types")]
        app.add_plugins(crate::type_registrations::CraniumApiTypesRegistrationPlugin);
    }
}
