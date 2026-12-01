/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! The AI Server pipeline, end to end, through the public API only.
//! 
//! Everything else in this crate tests a piece: the channel bookkeeping, the status enum, the
//! registry bijection. This one boots a real Cranium app, drives it through the same entry points a
//! host uses, and follows a decision all the way out - spawn, decision, context encoding, blob
//! hand-off, release.
//! 
//! It exists because the pieces can each be right while the pipeline is wrong. The class of bug it
//! is meant to catch is "the message never arrives" or "the payload is never accounted for", neither
//! of which any unit test can see.
//! 
//! Living in `tests/` is part of the point: an integration test is a separate crate, so it can only
//! reach the `pub` surface - which is exactly the surface a C host gets through the DLL. If a
//! refactor makes the host path unreachable from outside, this stops compiling.
//! 
//! One test per file, deliberately. The channel slot and the blob store are process-global, and a
//! test binary gets its own copy of them, so this file needs no locking and cannot be disturbed by
//! the in-crate tests that share those statics.
//! 
//! The decision engine lives in `FixedUpdate`, so the app is ticked with a short sleep between
//! updates: a tight `app.update()` loop would spin without ever reaching a fixed step.

use cranium_core::bevy::platform::thread::sleep;
use cranium_core::bevy::prelude::*;

use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs, ActionTemplate};
use cranium_core::actionset::ActionSet;
use cranium_core::ai::AIController;
use cranium_core::considerations::{
    AcceptsConsiderationRegistrations, ConsiderationData, ConsiderationInputs, ConsiderationOutputs,
};
use cranium_core::context::Context;
use cranium_core::context_fetchers::{
    AcceptsContextFetcherRegistrations, ContextFetcherInputs, ContextFetcherOutputs,
};
use cranium_core::reflectmap::{BasicReflectTypemarkersPlugin, F32Marker, ReflectMap};
use cranium_core::smart_object::{ActionSetStore, SmartObjects};
use cranium_core::types::{ActionScore, CraniumList, ThreadSafeRef};

use cranium_api::ApiChannelsPlugin;
use cranium_bevy_plugin::CraniumPlugin;
use cranium_ffi::{ApiOutMsg, FFIIngestedString, NativeHostIdType};

const ACTION_SET: &str = "test::Set";
const ACTION_NAME: &str = "test::Action";
const ACTION_KEY: &str = "test::Handler";
const CONTEXT_FETCHER: &str = "test::OneContext";
const CONSIDERATION: &str = "test::Fixed";

/// The host's own ids - arbitrary, and deliberately not 0 or 1 in every slot.
const HOST_ACTION_ID: u64 = 7;
const HOST_AGENT_ID: u64 = 4;
const REQUEST_KEY: u64 = 42;

const SPAWN_REQUEST_KEY: u64 = 1;
const REGISTRATION_REQUEST_KEY: u64 = 0;

/// How long to keep ticking while waiting for the server to answer.
const MAX_TICKS: usize = 100;

/// The host's declared intent; the observer below turns it into the `SmartObjects` the engine reads.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct TestAgent {
    actionset: String,
}

/// Exactly one candidate Context, carrying a value the host can look for in the payload.
fn one_context(_inputs: ContextFetcherInputs) -> ContextFetcherOutputs {
    let mut map = ReflectMap::default();
    map.insert::<F32Marker>("distance".into(), 42.0);

    CraniumList::from([ThreadSafeRef::new(Context { map })])
}

fn fixed_score(_inputs: ConsiderationInputs) -> ConsiderationOutputs {
    Some(0.5 as ActionScore)
}

fn do_nothing(_inputs: ActionHandlerInputs, _commands: Commands) {}

fn attach_smart_objects(
    trigger: On<Add, TestAgent>,
    agents: Query<&TestAgent>,
    mut commands: Commands,
) {
    let entity = trigger.event_target();

    let Ok(agent) = agents.get(entity) else {
        return;
    };

    commands.entity(entity).insert(SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from([ThreadSafeRef::new(
            agent.actionset.clone(),
        )])),
    });
}

fn setup_actionset(mut store: ResMut<ActionSetStore>) {
    let actions = CraniumList::from([ActionTemplate::new(
        ACTION_NAME,
        CONTEXT_FETCHER,
        CraniumList::from([ConsiderationData::new(CONSIDERATION, "Linear", 0., 1.)]),
        1.,
        ACTION_KEY,
        None,
        None,
    )]);

    let actionset = ActionSet::new_raw(ACTION_SET, actions);

    store.map_by_name.insert(actionset.name.to_owned(), actionset);
}

/// Drains everything the server has sent so far.
/// 
/// A zero timeout, because this is a poll: `try_get_message_with_timeout` is the only non-blocking
/// read the host API offers, and by contract it returns immediately when there is nothing waiting.
fn drain(mut on_message: impl FnMut(ApiOutMsg)) {
    while let Some(msg) = cranium_api::try_get_message_with_timeout(0) {
        on_message(msg);
    }
}

/// Reads (and releases) a text payload, for use in failure messages.
fn text_of(blob: cranium_ffi::FfiBlob) -> String {
    if blob.is_none() {
        return String::from("(no text attached)");
    }

    // SAFETY: live until released, and released right here.
    let bytes = unsafe { core::slice::from_raw_parts(blob.ptr, blob.len as usize) };
    let text = String::from_utf8_lossy(bytes).into_owned();

    cranium_ffi::BlobStore::release(blob.id);

    text
}

#[test]
fn a_decision_reaches_the_host_and_its_payload_is_released() {
    let mut app = App::new();

    app.add_plugins((
        CraniumPlugin::default(),
        MinimalPlugins,
        BasicReflectTypemarkersPlugin,
        ApiChannelsPlugin::<NativeHostIdType>::with_default_bounds(),
    ));

    // The application half: the components a spawn payload may name, plus one of each implementation
    // slot. (`register_common_types` would add `AIController` for us; this crate is built without it,
    // which is also a fair picture of a host that registers only what it actually sends.)
    app.register_type::<AIController>();
    app.register_type::<TestAgent>();
    app.register_consideration(fixed_score, CONSIDERATION);
    app.register_context_fetcher(one_context, CONTEXT_FETCHER);
    app.register_action_handler(do_nothing, ACTION_KEY);
    app.add_systems(Startup, setup_actionset);
    app.add_observer(attach_smart_objects);

    // From here on this is the host: the same entry points a C host calls through the DLL.
    assert!(
        cranium_api::register_host_action_id(ACTION_KEY, HOST_ACTION_ID, REGISTRATION_REQUEST_KEY)
            .is_ok()
    );

    let payload = r#"{
        "AIController": {},
        "TestAgent": {"actionset": "test::Set"}
    }"#;

    assert!(
        cranium_api::request_spawn(
            HOST_AGENT_ID,
            FFIIngestedString::from(payload.to_string()),
            SPAWN_REQUEST_KEY
        )
        .is_ok()
    );

    // Spawning is processed on a tick, and a decision can only be answered once the entity exists.
    let mut seen = Vec::new();

    for _ in 0..MAX_TICKS {
        app.update();

        drain(|msg| seen.push(msg));

        if seen.iter().any(|msg| matches!(msg, ApiOutMsg::EntitySpawnSuccessful(..))) {
            break;
        }

        sleep(core::time::Duration::from_millis(2));
    }

    let spawn_errors: Vec<String> = seen
        .iter()
        .filter_map(|msg| match msg {
            ApiOutMsg::EntitySpawnError(_, _, blob) => Some(text_of(*blob)),
            _ => None,
        })
        .collect();

    assert!(
        seen.iter().any(|msg| matches!(msg, ApiOutMsg::EntitySpawnSuccessful(..))),
        "the agent was never spawned; errors: {spawn_errors:#?}, messages: {seen:#?}"
    );

    assert!(cranium_api::request_decision(HOST_AGENT_ID, REQUEST_KEY).is_ok());

    let mut chosen: Option<(NativeHostIdType, NativeHostIdType, cranium_ffi::FfiBlob, u64)> = None;

    for _ in 0..MAX_TICKS {
        app.update();

        drain(|msg| match msg {
            ApiOutMsg::ActionChosen { host_agent_id, host_action_id, host_context, request_key } => {
                chosen = Some((host_agent_id, host_action_id, host_context, request_key));
            }

            other => seen.push(other),
        });

        if chosen.is_some() {
            break;
        }

        sleep(core::time::Duration::from_millis(2));
    }

    let (agent_id, action_id, host_context, request_key) =
        chosen.expect("no ActionChosen arrived - the decision never made it out of the app");

    assert_eq!(agent_id, NativeHostIdType::U64(HOST_AGENT_ID));
    assert_eq!(action_id, NativeHostIdType::U64(HOST_ACTION_ID));
    assert_eq!(request_key, REQUEST_KEY);

    // The payload is a borrowed view into the blob store, valid until released.
    assert!(!host_context.is_none(), "the context should have been encoded and handed over");

    // SAFETY: the blob is live (we have not released it yet) and the length is authoritative.
    let bytes = unsafe { core::slice::from_raw_parts(host_context.ptr, host_context.len as usize) };
    let text = String::from_utf8_lossy(bytes);

    assert!(
        text.contains("distance"),
        "the encoded context should carry the ContextFetcher's slot, got: {text}"
    );

    // Releasing is the host's half of the contract: a payload that is never released is a leak, and
    // one that is released twice would mean the store is handing out the same id twice.
    assert!(
        cranium_ffi::BlobStore::release(host_context.id),
        "the payload was not live by the time the host released it"
    );

    assert!(
        !cranium_ffi::BlobStore::release(host_context.id),
        "the payload was still live after being released"
    );

    // No teardown: the app is driven by hand here, so the channel slot stays installed until the
    // process exits - which is about to happen, and is the only thing this test file's binary exists
    // for.
}
