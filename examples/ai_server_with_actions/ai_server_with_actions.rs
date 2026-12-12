/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! A complete AI Server round-trip: spawn, decide, execute, answer - with a real ActionSet.
//! 
//! This is the bigger sibling of `examples/ai_server`, which deliberately stays minimal and only
//! demonstrates the transport (startup, negotiation, message traffic). Here we additionally give
//! the server something to decide *with* - one ActionSet, one ContextFetcher, one Consideration,
//! one ActionHandler - and register the ids that make `ActionChosen` deliverable.
//! 
//! # Why this example links Cranium in-process
//! 
//! An ActionSet is not self-contained data. `context_fetcher`, `consideration` and `action_key` are
//! *names resolved at runtime* against registries of Rust systems compiled into the app, so a JSON
//! asset is a list of references to implementations, not the implementations themselves.
//! 
//! A pure-DLL host cannot supply those, and the engine intentionally ships no built-in
//! implementations of them: the core is generic, and every real use case slots in on top of it.
//! So this example plays both roles in one process - it *builds the server app in Rust*, then drives
//! it through the same message contract a C host would use. The messages, the ids, the call order
//! and the payload bytes are identical; only the linkage differs (`ai_server` is the pure-DLL one).
//! 
//! ```text
//! host side (this file, bottom)              server side (this file, top)
//! ---------------------------------------------------------------------------
//! spawn  {"AIController": {},            -> entity + HostMapped (our id 4)
//!         "DemoAgent": {...},                Add<DemoAgent> observer attaches SmartObjects
//!         "DemoPosition": {...}}
//! register action id (1 -> key)          -> HostActionIdMap entry
//! request decision (4)                   -> decision engine -> best Action
//!                                        -> ActionTracker -> ActionHandler runs
//! <- ActionChosen{ agent 4, action 1, context payload }
//! ```

use std::thread;
use std::time::{Duration, Instant};

use cranium::bevy::prelude::*;
use cranium::prelude::*;

use cranium::action_state::{ActionState, AiActionStateChangeRequest};
use cranium::actionset::ActionSet;
use cranium::considerations::ConsiderationData;
use cranium::reflectmap::{BasicReflectTypemarkersPlugin, EntityMarker, F32Marker};
use cranium::smart_object::{ActionSetStore, SmartObjects};

use cranium_ffi::{ApiOutMsg, RequestKey};


/* ============================================================================
 * The server side: everything below runs inside the Cranium app, in Rust.
 * ==========================================================================*/

/// Which ActionSet this agent gets.
/// 
/// The host declares *intent* ("this thing is an agent, using the demo set"), and the glue below
/// turns that into the `SmartObjects` component the decision engine reads. That split is forced:
/// `SmartObjects` holds refcounted handles, so it is not something a spawn payload could carry.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct DemoAgent {
    actionset: String,
}

/// A 2D position, owned by this example rather than by Cranium.
/// 
/// An AI Server can only reason about state it has been told about, and it can only be told about
/// state using types it has registered - so a host wanting distance-based decisions needs *some*
/// position component. This one is ours.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct DemoPosition {
    x: f32,
    y: f32,
}

impl DemoPosition {
    fn distance_to(&self, other: &Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

/// Marks the thing agents are interested in. A stand-in for any piece of world state a host
/// considers relevant - a pickup, a cover point, a threat, whatever.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct DemoTarget;

const DEMO_ACTIONSET: &str = "demo::ApproachSet";
const DEMO_ACTION_NAME: &str = "demo::Approach";
const DEMO_ACTION_KEY: &str = "demo::ApproachHandler";
const DEMO_CONTEXT_FETCHER: &str = "demo::TargetContext";
const DEMO_CONSIDERATION: &str = "demo::DistanceToTarget";

/// The host's own id for the demo Action. See `register_host_action_id` on the host side.
const HOST_ACTION_ID_APPROACH: u64 = 1;


/// Builds the server's app.
/// 
/// `cranium_api::create_app()` gives us the standard Cranium app; everything we add here is the
/// application-specific half of the AI, and `configure_for_autorun` bolts on the channel plumbing
/// plus the heartbeat that make it an AI Server.
fn create_server_app() -> App {
    let mut app = cranium_api::create_app();

    app
    // Types a spawn payload may reference by name. Anything the host sends has to be registered
    // here or it is rejected by name at spawn time.
    .register_type::<DemoAgent>()
    .register_type::<DemoPosition>()
    .register_type::<DemoTarget>()

    // Registers markers for the basic Rust types (f32, u64, Entity, String...).
    // CraniumPlugin does not add this for you, and without it every context entry is dropped at
    // encode time as "unregistered marker" - which looks like an empty context on the host's side.
    .add_plugins(BasicReflectTypemarkersPlugin)

    // Runs Actions that take one or more ticks. Optional: without it Cranium still decides, it just
    // never calls your ActionHandler.
    .add_plugins(TickBasedActionTrackerPlugin)

    // The three implementation slots this example fills.
    // 
    // The 'demo::' prefixes are a convention, not a requirement - they quasi-namespace the
    // registrations so multiple plugins cannot silently collide on a plain name.
    .register_consideration(distance_consideration, DEMO_CONSIDERATION)
    .register_context_fetcher(target_context_fetcher, DEMO_CONTEXT_FETCHER)
    .register_action_handler(approach_action_handler, DEMO_ACTION_KEY)

    .add_systems(Startup, (setup_demo_actionset, setup_action_tracker_config))
    .add_observer(attach_smart_objects)
    ;

    cranium_api::configure_for_autorun(app)
}

/// Puts the demo ActionSet where the decision engine looks it up: `Res<ActionSetStore>`, by name.
/// 
/// The store is what an AI's `SmartObjects` references are resolved against, so an ActionSet that is
/// only an `Asset` is not yet usable - it has to be mirrored into the store first. (That is exactly
/// what `cranium-actionset-loader` does for ActionSets loaded from disk.)
fn setup_demo_actionset(
    mut store: ResMut<ActionSetStore>,
) {
    let actions = CraniumList::from([
        ActionTemplate::new(
            DEMO_ACTION_NAME,
            DEMO_CONTEXT_FETCHER,
            CraniumList::from([
                // Raw scores in [min, max] are rescaled to 0..1, then run through the curve.
                // AntiLinear means "nearer is better", which is the whole point of this Action.
                ConsiderationData::new(DEMO_CONSIDERATION, "AntiLinear", 0., 200.),
            ]),
            1.,
            DEMO_ACTION_KEY,
            None,
            None,
        )
    ]);

    let actionset = ActionSet::new_raw(DEMO_ACTIONSET, actions);

    store.map_by_name.insert(actionset.name.to_owned(), actionset);
}

fn setup_action_tracker_config(
    mut config: ResMut<UserDefaultActionTrackerSpawnConfig>,
) {
    config.with_config_builder(|builder|
        builder
        .set_use_ticker(true)
        .set_use_timers(false)
    );
}

/// Turns the host's declared intent into the component the AI actually consumes.
/// 
/// This is the seam where "what the host told us" becomes "what Cranium knows" - and it is
/// deliberately server-side, because the mapping (host intent -> ActionSets) is application policy.
fn attach_smart_objects(
    trigger: On<Add<DemoAgent>>,
    agents: Query<&DemoAgent>,
    mut commands: Commands,
) {
    let entity = trigger.event_target();

    let Ok(agent) = agents.get(entity) else {
        return;
    };

    commands.entity(entity).insert(SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from([
            ThreadSafeRef::new(agent.actionset.clone())
        ]))
    });
}


/* ============================================================================
 * The ContextFetcher, the Consideration, and the ActionHandler.
 * ==========================================================================*/

/// Finds candidate Contexts for `demo::Approach`.
/// 
/// A ContextFetcher answers "what could this Action be done *to*?". Here: every viable target in
/// the world. We return one Context per target, which is what lets the engine score several
/// candidates for the same ActionTemplate.
/// 
/// Note that this is an ordinary read-only Bevy system: `Query`s and `Res`s are fair game, and the
/// injected `ContextFetcherInputs` carry the requesting AI (and its Pawn, if any).
fn target_context_fetcher(
    inputs: ContextFetcherInputs,
    positions: Query<&DemoPosition>,
    targets: Query<(Entity, &DemoPosition), With<DemoTarget>>,
) -> ContextFetcherOutputs {
    let (ai, _pawn, _params) = inputs.0;

    let maybe_ai_pos = positions.get(ai).ok();

    let mut contexts = Vec::new();

    for (target, target_pos) in targets.iter() {
        let mut map = ReflectMap::default();

        // An Entity slot: Cranium resolves it through the host-ID registry on the way out, so the
        // host receives *its own* id for this target rather than a meaningless Bevy handle.
        map.insert::<EntityMarker>("target".into(), target);

        // A cheap scalar alongside it, so the Consideration does not have to redo the query work.
        if let Some(ai_pos) = maybe_ai_pos {
            map.insert::<F32Marker>("distance".into(), ai_pos.distance_to(target_pos));
        }

        contexts.push(ThreadSafeRef::new(Context { map }));
    }

    contexts
}

/// Scores `demo::Approach` for one Context by returning the raw distance to the target.
/// 
/// The Consideration deliberately returns an *unbounded raw value* rather than a 0..1 score: the
/// ActionSet declares the interesting range (0..200) and the curve, so designers can retune the
/// Action without touching this function.
fn distance_consideration(
    inputs: ConsiderationInputs,
) -> ConsiderationOutputs {
    let (_ai, _pawn, ctx, _action, _params) = inputs.0;

    // Returning None disqualifies this candidate, which is *not* the same as scoring it zero.
    ctx.map.get::<F32Marker>("distance".into()).copied()
}

/// What the server does when `demo::Approach` is picked.
/// 
/// Action handlers receive only `(ai, pawn, context)` plus `Commands`, so anything they need to say
/// has to go out through an event, a message, or a component write. In a real integration this is
/// where you would kick off movement in your own engine and report progress back through
/// `AiActionStateChangeRequest` - which is how a multi-tick Action says "still going" or "done".
/// 
/// Here it completes immediately, which also keeps the demo from re-triggering it every tick.
fn approach_action_handler(
    inputs: ActionHandlerInputs,
    mut commands: Commands,
) {
    let (ai, _pawn, ctx) = inputs;

    let target = ctx.map.get::<EntityMarker>("target".into()).cloned();

    bevy::log::info!(
        "demo::Approach - AI {:?} heads for target {:?}",
        ai, target
    );

    commands.write_message(AiActionStateChangeRequest {
        entity: ai,
        action: DEMO_ACTION_KEY.to_string(),
        to_state: ActionState::Succeeded,
    });
}


/* ============================================================================
 * The host side: everything below is what a non-Rust integration would do.
 * ==========================================================================*/

/// Cranium owns its memory, so a payload is read-then-released.
/// 
/// `host_context` is a borrowed view into Cranium's blob store, not an owned value: `ptr`/`len` are
/// only valid until the release call. Forgetting the release does not crash anything, it just
/// wastes memory until Cranium's sweep reclaims it a minute later.
fn handle_message(msg: &ApiOutMsg) {
    match msg {
        ApiOutMsg::ActionChosen { 
            host_agent_id, 
            host_action_id, 
            host_context, 
            request_key 
        } => {
            println!(
                "ActionChosen - agent: {:?}, action: {:?} (request_key: {:?})",
                host_agent_id, host_action_id, request_key,
            );

            if host_context.is_none() {
                println!("  (no context payload attached)");
                return;
            }

            // SAFETY: `ptr`/`len` describe a live buffer owned by Cranium, released below and not
            // invalidated in between.
            let bytes = unsafe { core::slice::from_raw_parts(host_context.ptr, host_context.len as usize) };

            match host_context.format {
                // JSON is the only format this example decodes; we asked for it below.
                0 => {
                    println!("  context (JSON): {}", String::from_utf8_lossy(bytes));
                    println!("  ^ 'target' is *our* id for the target entity, not a Cranium handle.");
                }
                other => println!("  context (format tag {}): {} bytes", other, bytes.len()),
            }

            release(*host_context);
        }

        // Error text is a payload too, so it obeys the same lifetime rule as a context. There is no
        // second convention to remember and nothing that expires behind your back.
        ApiOutMsg::EntitySpawnError(host_id, request_key, text) => {
            println!("EntitySpawnError - host id {:?} (request_key: {:?})", host_id, request_key);
            print_text(text);
        }

        ApiOutMsg::EntityDespawnError(host_id, request_key, text) => {
            println!("EntityDespawnError - host id {:?} (request_key: {:?})", host_id, request_key);
            print_text(text);
        }

        ApiOutMsg::NoActionChosen { host_agent_id, request_key, comment } => {
            println!("NoActionChosen - agent {:?} (request_key: {:?})", host_agent_id, request_key);
            print_text(comment);
        }

        other => println!("Received a message: {}", other),
    }
}

/// Reads and releases a text payload.
/// 
/// Text is NUL-terminated as a convenience, so a C host may use it as a plain string; the length is
/// still authoritative, and it does not count the terminator.
fn print_text(blob: &cranium_ffi::FfiBlob) {
    if blob.is_none() {
        println!("  (no text attached)");
        return;
    }

    // SAFETY: as above - live until released, and released right here.
    let bytes = unsafe { core::slice::from_raw_parts(blob.ptr, blob.len as usize) };

    println!("  {}", String::from_utf8_lossy(bytes));

    release(*blob);
}

fn release(blob: cranium_ffi::FfiBlob) {
    if !cranium_ffi::BlobStore::release(blob.id) {
        // Already swept, or already released. Not an error - just nothing left to free.
        println!("  (payload was already gone)");
    }
}

fn spawn_demo_entity(host_id: u64, components: &str, request_key: RequestKey) {
    let status = cranium_api::request_spawn(
        host_id,
        cranium_ffi::FFIIngestedString::from(components.to_string()),
        request_key,
    );

    // `NotStarted` means the server is not up yet (retry), `ChannelClosed` means it is gone (restart
    // it) - which is exactly the distinction a plain bool could not express.
    if !status.is_ok() {
        println!("Failed to send a spawn request for host id {} - {:?}!", host_id, status);
    }
}

/// Waits for the server thread to bring its channels up and announce itself.
/// 
/// A host that talks to a Cranium server running in another thread has no way to be *notified* that
/// the channels exist yet - the very first message on the output channel is `CraniumStarted`, so
/// polling for it is the handshake. (A C host gets this for free: `cranium_await_message()` blocks
/// until the server is up, because the two live in separate processes and the DLL is loaded first.)
fn await_server_start(max_wait: Duration) -> bool {
    let deadline = Instant::now() + max_wait;

    loop {
        match cranium_api::try_get_message_with_timeout(100) {
            Some(ApiOutMsg::CraniumStarted) => return true,
            Some(msg) => println!("Received a message: {}", msg),
            None => {
                // `try_get_message_with_timeout` returns immediately while the channel does not
                // exist yet, so a host that polls without sleeping just spins.
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn main() {
    println!("Cranium ABI version {}.", cranium_ffi::CRANIUM_API_VERSION);
    println!(
        "Context formats compiled into this build: mask {:#05b}",
        cranium_ffi::ContextFormat::supported_mask()
    );

    // Preallocate the payload table for our concurrency ceiling, so minting never reallocates while 
    // the server runs. The table grows on demand otherwise; 56 bytes per slot means this is ~55 KB.
    cranium_ffi::BlobStore::reserve(1_024);

    // Start the server on its own thread; it runs its own Bevy schedule entirely.
    let server = thread::spawn(|| {
        cranium_api::autorun(create_server_app());
    });

    if !await_server_start(Duration::from_secs(20)) {
        println!("Cranium did not start in time; giving up.");
        return;
    }

    // Ask for JSON contexts. This is a preference, not a demand: the server answers with what it
    // will actually send, which is what makes a host/library version mismatch survivable.
    cranium_api::write_context_ffi_preferences(
        cranium_ffi::ContextFormat::Json.tag(),
        cranium_ffi::ContextFfiMode::Full.tag(),
    );

    // Declare our own id for the Action. Cranium cannot invent one: `ActionChosen` has to carry an
    // id *we* can map back to an implementation, so every pickable Action key needs a pairing.
    // Without this, the decision still happens - the message is simply never sent.
    // 
    // The registration is acknowledged with `HostActionIdRegistered` (or refused with
    // `HostActionIdRejected`), which is how a typo'd key becomes visible instead of silently quiet.
    cranium_api::register_host_action_id(DEMO_ACTION_KEY, HOST_ACTION_ID_APPROACH, 0);

    // Spawn our world model: one agent, one target. The components are named by type, with their
    // fields; anything unregistered is rejected with an error message naming the type.
    println!("Spawning an agent (host id 4) and a target (host id 5)...");

    spawn_demo_entity(
        4,
        r#"{
            "AIController": {},
            "DemoAgent": {"actionset": "demo::ApproachSet"},
            "DemoPosition": {"x": 10.0, "y": 10.0}
        }"#,
        1,
    );

    spawn_demo_entity(
        5,
        r#"{
            "DemoTarget": {},
            "DemoPosition": {"x": 100.0, "y": 100.0}
        }"#,
        2,
    );

    // Deliberately wrong: no such type is registered on the server, so this comes back as an
    // `EntitySpawnError` carrying a text payload. Errors travel as payloads too.
    println!("Spawning an entity with an unregistered component type, to show the error path...");
    spawn_demo_entity(
        6,
        r#"{"DemoThingThatDoesNotExist": {}}"#,
        3,
    );

    // Wait for both spawns to be confirmed. A real host would wait for its own ids rather than
    // counting messages; the important part is that a decision is only requested once the entities
    // (and therefore their SmartObjects) actually exist.
    let mut confirmed = 0;
    while confirmed < 2 && !server.is_finished() {
        if let Some(msg) = cranium_api::try_get_message_with_default_timeout() {
            if matches!(msg, ApiOutMsg::EntitySpawnSuccessful(..)) {
                confirmed += 1;
            }
            handle_message(&msg);
        }
    }

    // Ask for a decision. The request key is ours to make up; every response echoes it back, which
    // is what makes out-of-order replies harmless.
    println!("Requesting a decision for agent 4...");
    cranium_api::request_decision(4u64, 42);

    let mut decided = false;
    while !decided && !server.is_finished() {
        if let Some(msg) = cranium_api::try_get_message_with_default_timeout() {
            decided = matches!(msg, ApiOutMsg::ActionChosen { .. });
            handle_message(&msg);
        }
    }

    // Did we leak? Every payload handed over above should have been released by now.
    println!("Payloads still held by Cranium: {}", cranium_ffi::BlobStore::live_count());

    // Cranium keeps itself alive on a heartbeat; a silent host is treated as a dead one.
    cranium_api::request_heartbeat();
    cranium_api::shutdown();

    // `autorun` reclaims any unreleased payloads as it tears down, so a host that forgot a release
    // pays for it once, here, rather than leaking into the next server instance.
    let _ = server.join();
}
