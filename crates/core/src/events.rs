/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Assorted Event types used by Cranium.

use alloc::collections::VecDeque;

use bevy::{ecs::{entity::{EntityHashMap, EntityHashSet}, message::MessageId}, prelude::*};
use crate::{decision_loop::DecisionEngineConfig, types::MessageOrderKey};
use crate::types::{self, ActionContextRef, RequestKey};

/// The core details about the action selection decision. 
/// 
/// This primarily exists to enable both Message- and Event-based implementations 
/// for signalling action-picking outcomes.
#[derive(Debug, Clone)]
pub struct AiActionPickedPayload {
    /// Identifier for the handling event (e.g. "GoTo"). 
    /// This is effectively a link to the *implementation* of the action. 
    pub action_key: crate::types::ActionKey,

    /// Human-readable primary identifier; one action_key may handle distinct action_names 
    /// (e.g. action_key "GoTo" may cover action_names "Walk", "Run", "Flee", etc.).
    /// In other words, this is what this action represents *semantically*, and is less likely
    /// to change for technical purposes.
    pub action_name: String,

    /// Pack-qualified identity of the Action that was picked.
    /// 
    /// This is the handle for matching a decision against anything that cites an Action by
    /// content - a running Activity, a Want, a contract - where `action_name` is prose and
    /// `action_key` names the handler.
    pub action_id: crate::identifiers::ActionId,

    /// The Context of the Action, i.e. the static input(s) we scored against.
    pub action_context: crate::types::ActionContextRef,

    /// The Utility score; this is so that we can decide whether to possibly 
    /// override this with a higher-priority Action later on.
    pub action_score: crate::types::ActionScore,

    /// Identifier of the request that has originally triggered this decision. 
    /// Used to tie the reponse back to the request that led to it.
    pub request_key: Option<RequestKey>,

    /// Whether the Action's template declared its context single-valued (an opt-in optimisation).
    /// 
    /// Carried on the decision rather than re-derived downstream: the decision engine is the only
    /// place holding the template, and a consumer that guessed would be guessing about a promise the
    /// ActionSet author made.
    pub single_valued_context: bool,
}

/// An Event that signals the decision engine picked the new best Action
/// for a specific AI Entity and provides details about it (abstract ID, 
/// context, etc.).
/// 
/// Primarily expected to be raised by the decision_process() System 
/// and listened to by consumers for remapping into more Action-specific logic
/// (e.g. raising an Event for a *specific* Action implementation).
/// 
/// This and AiActionPickedMessage are effectively siblings - this is the Observer version, 
/// for use-cases that favor sparse, broadcast processing of decisions.
#[derive(EntityEvent, Debug)]
pub struct AiActionPickedEvent {
    /// The AI that picked this Action for execution. 
    pub entity: Entity,

    /// The tick the request was scored in and its index within that tick's batch, for re-sorting
    /// to deterministic order. See [`MessageOrderKey`].
    pub message_order_key: MessageOrderKey,

    /// The actual details of the decisions.
    pub payload: AiActionPickedPayload
}

impl AiActionPickedEvent {
    pub fn new(
        ai_owner: Entity,
        message_order_key: MessageOrderKey, 
        action_key: crate::types::ActionKey,
        action_name: String,
        action_id: crate::identifiers::ActionId,
        action_context: ActionContextRef,
        action_score: crate::types::ActionScore,
        request_key: Option<RequestKey>,
        single_valued_context: bool,
    ) -> Self {
        
        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "Creating a new AiActionPickedEvent event for {:?} with key {:?} ({:?})",
            ai_owner,
            action_key,
            action_name
        );

        let wrapped_ctx = action_context;

        let payload = AiActionPickedPayload {
            action_key: action_key,
            action_name: action_name,
            action_id: action_id,
            action_context: wrapped_ctx,
            action_score: action_score,
            request_key: request_key,
            single_valued_context: single_valued_context,
        };

        Self {
            entity: ai_owner,
            message_order_key: message_order_key,
            payload
        }
    }
}

/// A Message that signals the decision engine picked the new best Action
/// for a specific AI Entity and provides details about it (abstract ID, 
/// context, etc.).
/// 
/// Primarily expected to be sent by the decision_process() System 
/// and listened to by consumers for remapping into more Action-specific logic
/// (e.g. raising an Event for a *specific* Action implementation).
/// 
/// This and AiActionPickedEvent are effectively siblings - this is the Message version, 
/// for use-cases that favor batch processing of decisions.
#[derive(Message, Debug, Clone)]
pub struct AiActionPickedMessage {
    /// The AI that picked this Action for execution. 
    pub entity: Entity,

    /// The tick the request was scored in and its index within that tick's batch, for re-sorting
    /// to deterministic order. See [`MessageOrderKey`].
    pub message_order_key: MessageOrderKey,

    /// The actual details of the decisions.
    pub payload: AiActionPickedPayload
}

impl AiActionPickedMessage {
    pub fn new(
        ai_owner: Entity,
        action_key: crate::types::ActionKey,
        action_name: String,
        action_id: crate::identifiers::ActionId,
        action_context: ActionContextRef,
        action_score: crate::types::ActionScore,
        request_key: Option<RequestKey>,
        single_valued_context: bool,
    ) -> Self {
        
        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "Creating a new AiActionPickedEvent event for {:?} with key {:?} ({:?})",
            ai_owner,
            action_key,
            action_name
        );

        let wrapped_ctx = action_context;

        let payload = AiActionPickedPayload {
            action_key: action_key,
            action_name: action_name,
            action_id: action_id,
            action_context: wrapped_ctx,
            action_score: action_score,
            request_key: request_key,
            single_valued_context: single_valued_context,
        };

        Self {
            entity: ai_owner,
            // Not from the decision loop, so it has no place in request order: sort it after
            // everything that came out of the loop rather than in front of the whole batch.
            message_order_key: (u64::MAX, 0),
            payload
        }
    }
}

/// Supporting Event for triggering a decision_process() for an AI.
/// 
/// Should generally NOT be raised more than once per Entity per tick 
/// or you are likely running the same calculation multiple times.
/// 
/// Historically, this has been the direct trigger; since Cranium v0.4 onwards, 
/// this is only a convenience method for writing an AiDecisionRequestedMessage 
/// to be processed at the next tick of the usual, predictable AI schedule stage.
#[derive(EntityEvent)]
pub struct AiDecisionRequested {
    pub entity: types::AiEntity,
    pub request_key: Option<RequestKey>,
    pub smart_objects: Option<crate::types::SmartObjects>,
    pub pawn: Option<crate::types::PawnEntity>,
}


/// A Message that triggers a decision_process() for an AI.
/// 
/// This is the real core trigger for decision_process() to fire.
/// 
/// Within a tick, a decision request is idempotent per `(AI, Pawn)`: duplicates are collapsed by
/// the request queue, so asking twice does not score the same ActionSet twice.
/// 
/// Under a configured decision budget, a request may also be carried over to a later tick instead
/// of being processed on the tick it arrives - see [`AiDecisionRequestsBuffer`].
#[derive(Message, Clone)]
pub struct AiDecisionRequestedMessage {
    /// The AI that should make a decision
    pub entity: types::AiEntity,
    
    /// Soft-required: a list of SmartObjects to source Actions from. 
    /// This CAN be None, but that will almost certainly lead to an empty decision 
    /// (which can be fine for testing or if your application just doesn't check on its side it has any).
    pub smart_objects: Option<types::SmartObjects>,

    /// Optional: Correlation key
    pub request_key: Option<RequestKey>,

    /// Optional: The Pawn this request is for. 
    pub pawn: Option<types::PawnEntity>,
}

impl AiDecisionRequestedMessage {
    pub fn new(
        entity: types:: AiEntity,
        request_key: Option<RequestKey>,
        smart_objects: Option<types:: SmartObjects>,
        pawn: Option<types:: AiEntity>,
    ) -> Self {
        Self {
            entity,
            request_key,
            smart_objects,
            pawn,
        }
    }
}

/// A small auxiliary Resource tracking the global AiDecisionRequestedMessage 'cursor' 
/// to enable Change Detection-based conditional triggering for downstream systems.
#[derive(Debug, Default, Resource)]
pub struct LastAiDecisionRequested {
    pub id: Option<MessageId<AiDecisionRequestedMessage>>
}

/// The `(AI, Pawn)` pairs accounted for within a single tick.
/// 
/// Note that this is per-tick state, not something that survives between ticks: two requests for the
/// same pair on *different* ticks are two legitimate decisions.
#[derive(Default)]
struct RequestedTargets {
    seen: EntityHashMap<EntityHashSet>,
}

impl RequestedTargets {
    /// Notes this request's `(AI, Pawn)` pair. Returns false if it was already accounted for.
    fn insert(&mut self, msg: &AiDecisionRequestedMessage) -> bool {
        // We use EntityHash[Map/Set] for these, which are optimized for, well, Entities, 
        // and not so much for Option<Entity> - so we'll use PLACEHOLDERs as nulls for efficiency.
        let safe_pawn = msg.pawn.unwrap_or(Entity::PLACEHOLDER);

        match self.seen.get_mut(&msg.entity) {
            Some(pawns) => pawns.insert(safe_pawn),
            None => {
                self.seen.insert(msg.entity, EntityHashSet::from([safe_pawn]));
                true
            }
        }
    }
}

/// The decision-request queues that feed `decision_engine`, plus the batch it works on.
/// 
/// Requests arrive as [`AiDecisionRequestedMessage`]s, which Bevy double-buffers and therefore
/// expires - anything we do not process on the tick it arrives has to be copied somewhere of our
/// own or it is simply gone. That is what `deferred` is for, and it is also what makes a per-tick
/// budget possible at all: we can stop partway through a backlog and pick it up next tick.
/// 
/// The flow, per Cranium tick:
/// 
/// 1. [`drain_decision_requests_into_buffer`] moves new messages into `buffer` (Current), collapsing
///    intra-tick duplicates by `(AI, Pawn)`.
/// 2. [`select_decision_batch`] moves up to the budget into `batch`: Current first, then Deferred,
///    dropping Deferred requests that Current has already accounted for.
/// 3. `decision_engine` only ever looks at `batch`.
/// 4. [`maintain_decision_requests_buffer`] carries anything Current did not get to into Deferred,
///    ejecting the oldest entries once the ring is full, then empties `batch`.
/// 
/// `buffer` and `batch` are plain `Vec`s that are cleared but never freed, so steady-state ticking
/// does not reallocate. Only `deferred` survives between ticks, which is why only it needs to be a
/// bounded ring.
/// 
/// Dropping requests is unavoidable: if the incoming pressure is genuinely higher than the budget,
/// the alternative is unbounded memory or a "queue full, not accepting requests" channel. The ring
/// exists so that a *spiky* workload with a generous ring size can still catch up eventually.
#[derive(Default, Resource)]
pub struct AiDecisionRequestsBuffer {
    /// Requests waiting to be batched, in arrival order.
    pub buffer: Vec<AiDecisionRequestedMessage>,

    /// Backlog carried over from previous ticks, oldest first. Bounded by
    /// [`DecisionEngineConfig::effective_deferred_capacity`].
    pub deferred: VecDeque<AiDecisionRequestedMessage>,

    /// The requests selected for processing on this tick.
    pub batch: Vec<AiDecisionRequestedMessage>,
}

/// Moves newly written [`AiDecisionRequestedMessage`]s into the queue, collapsing duplicates.
/// 
/// This is the library's only reader of decision requests: `decision_engine` reads the queue instead,
/// so that a budgeted tick can leave work for a later tick without the message itself expiring.
pub fn drain_decision_requests_into_buffer(
    mut reader: MessageReader<AiDecisionRequestedMessage>,
    mut queue: ResMut<AiDecisionRequestsBuffer>,
    mut last_seen: ResMut<LastAiDecisionRequested>,
) {
    let mut seen = RequestedTargets::default();

    for (msg, msg_id) in reader.read_with_id() {
        // Deduplicate requests (within the same tick) by target. Multiple requests for the same
        // (AI, Pawn) pair would otherwise score the same ActionSet several times over.
        if !seen.insert(msg) {
            #[cfg(feature = "logging")]
            bevy::log::debug!(
                "drain_decision_requests_into_buffer: Skipping duplicate decision request for Entity {:?} (Pawn {:?})",
                msg.entity, msg.pawn
            );
            continue;
        }

        #[cfg(feature = "logging")]
        bevy::log::debug!("drain_decision_requests_into_buffer: Drained message {msg_id:?} into buffer...");

        queue.buffer.push(msg.clone());
        last_seen.id = Some(msg_id);
    }
}

/// Decides which requests actually get scored this tick and stages them in `batch`.
/// 
/// Current requests go first, so a decision raised this tick is never delayed while an older
/// backlog is worked through. Only if the budget is not exhausted by Current is the remainder spent
/// on Deferred, which is what bounds how much a single spiky tick can cost.
/// 
/// With no budget configured the Current queue is drained entirely, and so is the backlog (in
/// that order) - an uncapped tick means "everything pending, this tick", which also means a
/// backlog never accumulates in the first place.
/// 
/// A Deferred request whose `(AI, Pawn)` pair is already accounted for by this tick is dropped
/// without consuming budget - it would re-score something the batch covers anyway, and dropping the
/// older copy also stops one stuck request from being decided twice. That is a duplicate, not an
/// eviction: it costs nothing and it does not count against the budget.
pub fn select_decision_batch(
    mut queue: ResMut<AiDecisionRequestsBuffer>,
    config: Res<DecisionEngineConfig>,
) {
    let AiDecisionRequestsBuffer { buffer: current, deferred, batch } = &mut *queue;

    // Invariant: `maintain_decision_requests_buffer` empties the batch every tick we process one.
    debug_assert!(
        batch.is_empty(),
        "the decision batch should have been emptied by the maintenance system"
    );

    let budget = config.decision_budget();

    // Take the *prefix* of Current, so what stays behind is an ordered tail to carry over.
    // `drain` rather than repeated `remove(0)`, which would be quadratic.
    let from_current = match budget {
        None => current.len(),
        Some(budget) => budget.min(current.len()),
    };

    batch.extend(current.drain(..from_current));

    // With no budget there is nothing to hold back, so this is effectively unbounded and the
    // loop below simply empties the backlog - still deduplicated against this tick's batch.
    let mut budget_left = match budget {
        None => usize::MAX,
        Some(budget) => budget - from_current,
    };

    if budget_left == 0 || deferred.is_empty() {
        return;
    }

    // Everything in the batch is accounted for on this tick.
    let mut accounted = RequestedTargets::default();
    for msg in batch.iter() {
        accounted.insert(msg);
    }

    let mut _duplicates = 0usize;

    while budget_left > 0 {
        let Some(msg) = deferred.pop_front() else {
            break;
        };

        if !accounted.insert(&msg) {
            // Already covered by this tick: count it as handled, but do not spend budget on it.
            _duplicates += 1;
            continue;
        }

        batch.push(msg);
        budget_left -= 1;
    }

    #[cfg(feature = "logging")]
    if _duplicates > 0 {
        bevy::log::debug!(
            "select_decision_batch: dropped {} deferred duplicate(s), {} request(s) still waiting.",
            _duplicates, deferred.len()
        );
    }
}

/// Carries this tick's unprocessed requests into the deferred ring and recycles the tick buffers.
/// 
/// Carried requests are appended *behind* the existing backlog: they are newer than what is already
/// waiting, but older than the next tick's arrivals, which get first claim on the budget. The ring
/// ejects from the front, so under sustained overload it is always the oldest requests that go.
pub fn maintain_decision_requests_buffer(
    mut queue: ResMut<AiDecisionRequestsBuffer>,
    config: Res<DecisionEngineConfig>,
) {
    let AiDecisionRequestsBuffer { buffer: current, deferred, batch } = &mut *queue;

    let capacity = config.effective_deferred_capacity();
    let _carried = current.len();
    let mut _ejected = 0usize;

    for msg in current.drain(..) {
        // Ring semantics: when the ring is full, the oldest entry makes room for the newest one.
        while deferred.len() >= capacity {
            deferred.pop_front();
            _ejected += 1;
        }

        deferred.push_back(msg);
    }

    batch.clear();

    #[cfg(feature = "logging")]
    if _carried > 0 || _ejected > 0 {
        bevy::log::debug!(
            "maintain_decision_requests_buffer: carried {} request(s) over, ejected {} too-old request(s), backlog is now {}.",
            _carried, _ejected, deferred.len()
        );
    }
}

/// Run condition for the systems that consume the decision queues.
/// 
/// This is deliberately not `resource_changed::<LastAiDecisionRequested>`: with a budget, a tick that
/// brings in no new requests can still have a backlog worth working through. "Nothing to do" now
/// means "nothing queued", not "nothing arrived".
pub fn has_pending_decision_work(queue: Res<AiDecisionRequestsBuffer>) -> bool {
    !queue.batch.is_empty() || !queue.buffer.is_empty()
}

/// Compatibility bridge for callers still raising the EntityEvent form.
///
/// NOTE: this reintroduces a flush hop — `Commands::trigger` is deferred, so the
/// request reaches the queue only after the next sync point. Prefer the Message
/// form in new code, and write it with a `MessageWriter`, not `Commands`.
pub fn bridge_decision_request_event(
    on: On<AiDecisionRequested>,
    mut writer: MessageWriter<AiDecisionRequestedMessage>,
) {
    let e = on.event();
    writer.write(AiDecisionRequestedMessage {
        entity: e.entity,
        request_key: e.request_key.clone(),
        smart_objects: e.smart_objects.clone(),
        pawn: on.pawn.clone(),
    });
}


/// An Event that signals that Cranium is handing off to the user code by running 
/// any registered ActionHandlers.
/// 
/// Primarily used as a trigger to kick off a System that handles calling an appropriate 
/// user function from the registry - the registry is NonSend, so we are doing this in 
/// a separate System to not force the main decision logic to run on the main thread.
#[derive(Message, Debug)]
pub struct AiActionDispatchToUserCode {
    /// The AI that picked this Action for execution. 
    pub entity: Entity,

    /// Identifier for the handling event (e.g. "GoTo"). 
    /// This is effectively a link to the *implementation* of the action. 
    pub action_key: crate::types::ActionKey,

    /// Human-readable primary identifier; one action_key may handle distinct action_names 
    /// (e.g. action_key "GoTo" may cover action_names "Walk", "Run", "Flee", etc.).
    /// In other words, this is what this action represents *semantically*, and is less likely
    /// to change for technical purposes.
    pub action_name: String,

    /// The Context of the Action, i.e. the static input(s) we scored against.
    pub action_context: crate::types::ActionContextRef,

    /// The Utility score; this is so that we can decide whether to possibly 
    /// override this with a higher-priority Action later on.
    pub action_score: crate::types::ActionScore,
}

impl AiActionDispatchToUserCode {
    pub fn new(
        ai_owner: Entity,
        action_key: crate::types::ActionKey,
        action_name: String,
        action_context: ActionContextRef,
        action_score: crate::types::ActionScore,
    ) -> Self {
        
        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "Creating a new AiActionDispatchToUserCode event for {:?} with key {:?} ({:?})",
            ai_owner,
            action_key,
            action_name
        );

        let wrapped_ctx = action_context;

        Self {
            entity: ai_owner,
            action_key: action_key,
            action_name: action_name,
            action_context: wrapped_ctx,
            action_score: action_score,
        }
    }
}


#[derive(Message)]
pub struct NoDecisionMessage {
    pub entity: Option<Entity>,

    /// A correlation key for matching responses to requests; optional.
    pub request_key: Option<RequestKey>,

    /// The tick the request was scored in and its index within that tick's batch, for re-sorting
    /// to deterministic order. See [`MessageOrderKey`].
    pub message_order_key: MessageOrderKey,

    /// IMPORTANT: If used, comments are meant to be hardcoded, NUL-TERMINATED strings. 
    /// The nul at the end is critical for FFI-safety - failure to include may cause panics. 
    pub comment: Option<&'static str>,
}


#[cfg(test)]
mod tests {
    #[cfg(feature = "logging")]
    use bevy::log::LogPlugin;
    use bevy::{app::ScheduleRunnerPlugin};
    use super::*;
    use crate::{ai::AIController, types::{Context, ReflectMap, ThreadSafeRef}};

    #[derive(Debug, Default, Event)]
    struct TestActionEvent;

    fn setup_test_entity(
        mut commands: Commands,
    ) {
        let entity_cmds = commands.spawn(
            AIController::default()
        );

        let entity = entity_cmds.id();

        let mut ctx2_reflectmap = ReflectMap::default();
        ctx2_reflectmap.insert::<crate::reflectmap::I32Marker>("_foo".into(), 1);
        ctx2_reflectmap.insert::<crate::reflectmap::I32Marker>("_bar".into(), 2);

        let ctx2 = ThreadSafeRef::new(Context {
            map: ctx2_reflectmap
        });

        commands.trigger(AiActionPickedEvent {
            entity: entity.into(),
            message_order_key: (0, 0),
            payload: AiActionPickedPayload { 
                action_name: "TestAction".into(),
                action_id: crate::identifiers::ActionId::from_name("TestAction"),
                action_key: "TestActionEvent".into(),
                action_context: ctx2,
                action_score: 1.,
                request_key: None,
                single_valued_context: false,
            }
        });
    }

    fn dispatch_events(
        trigger: On<AiActionPickedEvent>,
        mut commands: Commands,
    ) {
        let evt = trigger.event();
        let actionkey = evt.payload.action_key.as_str();

        match actionkey {
            "TestActionEvent" => { commands.trigger(TestActionEvent) }
            _ => { panic!("Unrecognized Action Key: {}", actionkey) }
        };
    }

    fn handle_event(
        trigger: On<TestActionEvent>
    ) {
        let _evt = trigger.event();
        #[cfg(feature = "logging")]
        bevy::log::debug!("Processing event {:?}", _evt);
    }

    #[test]
    fn test_run_action() {
        let mut app = App::new();

        app
        .add_plugins((
            MinimalPlugins.set(ScheduleRunnerPlugin::run_once()),
            #[cfg(feature = "logging")]
            LogPlugin { 
                level: bevy::log::Level::DEBUG, 
                custom_layer: |_| None, 
                filter: "wgpu=error,bevy_render=info,bevy_ecs=info".to_string(),
                fmt_layer: |_| None,
            }
        ))
        .add_systems(Startup, setup_test_entity)
        .add_observer(dispatch_events)
        .add_observer(handle_event)
        ;

        app.run();
    }
}

#[cfg(test)]
mod request_queue_tests {
    use super::*;

    /// Stands in for `decision_engine`: records the batch it was handed, per tick.
    #[derive(Resource, Default)]
    struct ProcessedBatches {
        batches: Vec<Vec<Option<Entity>>>
    }

    fn record_batch(
        queue: Res<AiDecisionRequestsBuffer>,
        mut processed: ResMut<ProcessedBatches>,
    ) {
        processed.batches.push(queue.batch.iter().map(|msg| msg.pawn).collect());
    }

    /// One `update()` is one Cranium tick: Request (drain, then select), Process (recorded by the
    /// stand-in above) and Maintain. Scoring itself is not part of these tests - the question here
    /// is only whose requests get scored when.
    fn test_app(budget: Option<usize>, capacity: usize) -> App {
        let mut app = App::new();

        let mut config = DecisionEngineConfig::default();

        if let Some(budget) = budget {
            config.set_decision_budget(budget);
        }

        config.set_deferred_capacity(capacity);

        app
        .add_plugins(MinimalPlugins)
        .add_message::<AiDecisionRequestedMessage>()
        .init_resource::<AiDecisionRequestsBuffer>()
        .init_resource::<LastAiDecisionRequested>()
        .init_resource::<ProcessedBatches>()
        .insert_resource(config)
        .add_systems(Update, (
            drain_decision_requests_into_buffer,
            select_decision_batch,
            record_batch,
            maintain_decision_requests_buffer,
        ).chain())
        ;

        app
    }

    fn request(ai: Entity, pawn: Option<Entity>) -> AiDecisionRequestedMessage {
        AiDecisionRequestedMessage {
            entity: ai,
            smart_objects: None,
            request_key: None,
            pawn: pawn,
        }
    }

    /// Writes requests the way a producer would, before the tick that consumes them.
    fn write(app: &mut App, msgs: &[AiDecisionRequestedMessage]) {
        let mut messages = app
            .world_mut()
            .resource_mut::<Messages<AiDecisionRequestedMessage>>()
        ;

        for msg in msgs {
            messages.write(msg.clone());
        }
    }

    fn spawn_pawns(app: &mut App, count: usize) -> Vec<Entity> {
        (0..count).map(|_| app.world_mut().spawn_empty().id()).collect()
    }

    /// The pawns of the batch handed to the engine on the most recent tick; these identify the
    /// requests, since they are the only field these tests vary.
    fn last_batch(app: &App) -> Vec<Option<Entity>> {
        app.world()
            .resource::<ProcessedBatches>()
            .batches
            .last()
            .cloned()
            .unwrap_or_default()
    }

    fn deferred_pawns(app: &App) -> Vec<Option<Entity>> {
        app.world()
            .resource::<AiDecisionRequestsBuffer>()
            .deferred
            .iter()
            .map(|msg| msg.pawn)
            .collect()
    }

    fn requests_for(ai: Entity, pawns: &[Entity]) -> Vec<AiDecisionRequestedMessage> {
        pawns.iter().map(|pawn| request(ai, Some(*pawn))).collect()
    }

    fn pawns_as_options(pawns: &[Entity]) -> Vec<Option<Entity>> {
        pawns.iter().map(|pawn| Some(*pawn)).collect()
    }

    #[test]
    fn without_a_budget_everything_is_processed_on_its_own_tick() {
        let mut app = test_app(None, 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 5);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();

        assert_eq!(last_batch(&app), pawns_as_options(&pawns));
        assert!(deferred_pawns(&app).is_empty(), "nothing should be deferred without a budget");
    }

    #[test]
    fn a_budget_processes_only_a_prefix_and_carries_the_rest() {
        let mut app = test_app(Some(2), 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 5);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();

        assert_eq!(last_batch(&app), vec![Some(pawns[0]), Some(pawns[1])]);
        assert_eq!(
            deferred_pawns(&app),
            vec![Some(pawns[2]), Some(pawns[3]), Some(pawns[4])],
            "the unprocessed tail is carried over, in order"
        );
    }

    #[test]
    fn the_backlog_is_worked_through_on_subsequent_ticks() {
        let mut app = test_app(Some(2), 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 5);

        write(&mut app, &requests_for(ai, &pawns));

        app.update();
        assert_eq!(last_batch(&app), vec![Some(pawns[0]), Some(pawns[1])]);

        // No new requests: a budgeted tick still has work to do.
        app.update();
        assert_eq!(last_batch(&app), vec![Some(pawns[2]), Some(pawns[3])]);

        app.update();
        assert_eq!(last_batch(&app), vec![Some(pawns[4])]);

        app.update();
        assert!(last_batch(&app).is_empty(), "the backlog should be exhausted");
        assert!(deferred_pawns(&app).is_empty());
    }

    #[test]
    fn new_requests_take_priority_over_the_backlog() {
        let mut app = test_app(Some(2), 8);
        let ai = app.world_mut().spawn_empty().id();
        let old = spawn_pawns(&mut app, 4);
        let new = spawn_pawns(&mut app, 2);

        write(&mut app, &requests_for(ai, &old));
        app.update();
        assert_eq!(deferred_pawns(&app), vec![Some(old[2]), Some(old[3])]);

        write(&mut app, &requests_for(ai, &new));
        app.update();

        // Current first: the fresh pair consumes the whole budget and the backlog is untouched.
        assert_eq!(last_batch(&app), vec![Some(new[0]), Some(new[1])]);
        assert_eq!(deferred_pawns(&app), vec![Some(old[2]), Some(old[3])]);
    }

    #[test]
    fn a_deferred_duplicate_is_dropped_without_consuming_budget() {
        let mut app = test_app(Some(3), 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 5);

        // First tick: three processed, two deferred.
        write(&mut app, &requests_for(ai, &pawns));
        app.update();
        assert_eq!(deferred_pawns(&app), vec![Some(pawns[3]), Some(pawns[4])]);

        // Second tick: the same (AI, Pawn) pair the backlog is holding asks again. It is already
        // accounted for, so the deferred copy costs nothing - which leaves budget for the entry
        // behind it, which would otherwise have had to wait another tick.
        write(&mut app, &[request(ai, Some(pawns[3]))]);
        app.update();

        assert_eq!(
            last_batch(&app),
            vec![Some(pawns[3]), Some(pawns[4])],
            "the duplicate costs nothing, so the next backlog entry fits in the budget"
        );
        assert!(deferred_pawns(&app).is_empty());
    }

    #[test]
    fn the_deferred_ring_evicts_the_oldest_requests() {
        let mut app = test_app(Some(1), 3);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 5);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();

        // p0 was processed; the ring holds three, so p1 is evicted to make room for p4.
        assert_eq!(last_batch(&app), vec![Some(pawns[0])]);
        assert_eq!(
            deferred_pawns(&app),
            vec![Some(pawns[2]), Some(pawns[3]), Some(pawns[4])],
            "the oldest deferred request is the one that gets dropped"
        );
    }

    #[test]
    fn duplicate_requests_within_a_tick_are_collapsed() {
        let mut app = test_app(None, 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 2);

        write(&mut app, &[
            request(ai, Some(pawns[0])),
            request(ai, Some(pawns[0])),
            request(ai, Some(pawns[1])),
        ]);
        app.update();

        assert_eq!(last_batch(&app), vec![Some(pawns[0]), Some(pawns[1])]);
    }

    #[test]
    fn one_ai_may_be_asked_about_several_pawns_in_the_same_tick() {
        let mut app = test_app(None, 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 2);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();

        assert_eq!(last_batch(&app), vec![Some(pawns[0]), Some(pawns[1])]);
    }

    #[test]
    fn a_pawnless_request_is_keyed_by_the_ai_alone() {
        let mut app = test_app(None, 8);
        let ai = app.world_mut().spawn_empty().id();

        write(&mut app, &[request(ai, None), request(ai, None)]);
        app.update();

        assert_eq!(last_batch(&app), vec![None], "a missing Pawn is its own dedup key");
    }

    #[test]
    fn the_tick_buffers_are_recycled_by_the_maintenance_pass() {
        let mut app = test_app(Some(2), 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 3);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();

        let queue = app.world().resource::<AiDecisionRequestsBuffer>();

        assert!(queue.batch.is_empty(), "the batch is emptied every tick");
        assert!(queue.buffer.is_empty(), "the processed prefix is drained, not cleared later");
    }

    #[test]
    fn the_deferred_ring_is_never_smaller_than_the_budget() {
        let mut config = DecisionEngineConfig::default();

        config.set_decision_budget(100);
        config.set_deferred_capacity(3);

        assert_eq!(
            config.effective_deferred_capacity(),
            100,
            "a ring smaller than one tick's budget could not hold a tick's leftovers"
        );
        assert_eq!(config.decision_budget(), Some(100));

        config.set_decision_budget(0);
        assert_eq!(config.decision_budget(), Some(1), "a zero budget would never make progress");
    }

    #[test]
    fn turning_the_budget_off_flushes_the_backlog() {
        let mut app = test_app(Some(1), 8);
        let ai = app.world_mut().spawn_empty().id();
        let pawns = spawn_pawns(&mut app, 3);

        write(&mut app, &requests_for(ai, &pawns));
        app.update();
        assert_eq!(deferred_pawns(&app), vec![Some(pawns[1]), Some(pawns[2])]);

        app.world_mut()
            .resource_mut::<DecisionEngineConfig>()
            .set_decision_budget_unlimited()
        ;

        // An uncapped tick means "everything pending": the backlog must not be stranded.
        app.update();
        assert_eq!(last_batch(&app), vec![Some(pawns[1]), Some(pawns[2])]);
        assert!(deferred_pawns(&app).is_empty());
    }

    #[test]
    fn an_unlimited_budget_never_defers() {
        let config = DecisionEngineConfig::default();

        assert_eq!(config.decision_budget(), None);
        assert!(config.effective_deferred_capacity() >= 1);
    }
}
