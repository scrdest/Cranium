/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! The meat of the AI - the logic that glues all the Utility concepts together to output Action choices.

use core::borrow::Borrow;

use bevy::prelude::*;
use bevy::tasks::ParallelSlice;

use crate::actions;
use crate::ai::{AIController};
use crate::context_fetchers::{ContextFetcherKeyToSystemMap};
use crate::considerations::{ConsiderationKeyToSystemMap};
use crate::curves::{SupportedUtilityCurve, UtilityCurve, UtilityCurveRegistry, resolve_curve_from_name};
use crate::errors::NoCurveMatchStrategyConfig;
use crate::events::{AiActionPickedEvent, AiActionPickedMessage, AiActionPickedPayload, AiDecisionRequestedMessage, AiDecisionRequestsBuffer, NoDecisionMessage};
use crate::lods::{AILevelOfDetail};
use crate::pawn::Pawn;
use crate::smart_object::ActionSetStore;
use crate::traces::DecisionTraces;
use crate::types::{self, ActionContextRef, ActionScore, ActionTemplateRef, MessageOrderKey};


/// Runtime configuration for how the Decision Engine behaves.
#[derive(Resource, Debug, Clone)]
pub struct DecisionEngineConfig {
    write_picked_message: bool,

    emit_picked_event: bool,

    /// Maximum number of decision requests to score per tick.
    /// 
    /// `None` (the default) means no cap: every request pending on a tick is processed on that
    /// tick. Setting a budget spreads a spike across several ticks instead of blowing the frame, at
    /// the cost of latency - and of eventually overflowing the deferred queue, which is sized by
    /// [`set_deferred_capacity`](Self::set_deferred_capacity).
    max_decisions_per_tick: Option<usize>,

    /// How many unprocessed requests the deferred (carry-over) queue may hold.
    /// 
    /// Only meaningful alongside a decision budget: with no budget nothing is ever deferred.
    /// It is always at least one tick's budget, since a queue that cannot hold one tick's leftovers
    /// could not hold anything at all. Once full, the *oldest* requests are the ones evicted, so a
    /// generous value lets a spiky workload catch up instead of shedding work.
    max_deferred_requests: usize,

    /// Maximum number of *threads* the decision loop may use, if parallelism is enabled.
    /// 
    /// If the `parallelism` feature is not enabled, this effectively becomes locked to Some(1) 
    /// regardless of what the value here is. Otherwise, `None` auto-scales to your CPU count 
    /// and `Some(x)` limits the thread bool to at most `x` threads. Broadly, higher is faster, 
    /// and `Some(1)` can be used to ensure deterministic order of outputs at the cost of throughput.
    max_decisions_tasks: Option<usize>,
}

/// The deferred queue defaults to holding 4096 requests.
pub const DEFAULT_MAX_DEFERRED_REQUESTS: usize = 4096;

impl Default for DecisionEngineConfig {
    fn default() -> Self {
        Self {
            write_picked_message: true,
            emit_picked_event: true,
            max_decisions_per_tick: None,
            max_deferred_requests: DEFAULT_MAX_DEFERRED_REQUESTS,
            max_decisions_tasks: None,
        }
    }
}

impl DecisionEngineConfig {
    /// How many decision requests one tick may process, if capped.
    /// 
    /// A budget of zero would mean no progress ever, so it is clamped to one.
    pub fn decision_budget(&self) -> Option<usize> {
        self.max_decisions_per_tick.map(|budget| budget.max(1))
    }

    /// Caps how many decision requests are processed per tick.
    /// 
    /// Requests over budget wait in the deferred queue (served oldest-first, and only with budget
    /// left over after the current tick's arrivals). Lower it below the backlog and the queue will
    /// eventually start evicting the oldest requests - that is the intended backpressure.
    pub fn set_decision_budget(&mut self, budget: usize) -> &mut Self {
        self.max_decisions_per_tick = Some(budget.max(1));
        self
    }

    /// Removes the per-tick decision budget; every pending request is processed on its own tick.
    pub fn set_decision_budget_unlimited(&mut self) -> &mut Self {
        self.max_decisions_per_tick = None;
        self
    }

    /// How many unprocessed requests the deferred queue may hold.
    /// 
    /// This never reports less than [`decision_budget`](Self::decision_budget), even if a smaller
    /// value was set: a queue smaller than one tick's budget could not hold a tick's leftovers.
    pub fn effective_deferred_capacity(&self) -> usize {
        let budget = self.decision_budget().unwrap_or(0);

        self.max_deferred_requests.max(budget).max(1)
    }

    /// Sets the deferred queue size, i.e. how much backlog may survive between ticks.
    pub fn set_deferred_capacity(&mut self, capacity: usize) -> &mut Self {
        self.max_deferred_requests = capacity;
        self
    }

    pub fn get_max_decision_tasks(&self) -> Option<usize> {
        self.max_decisions_tasks.map(|v| v.max(1))
    }

    /// Sets how many threads the decision loop may use.
    ///
    /// `None` hands the choice back to the loop (it scales to the pool), `Some(n)` caps it at `n`
    /// threads - clamped to at least one, because zero threads is not a throughput setting.
    /// `Some(1)` is the serial evaluation: one chunk, one task, one thread.
    ///
    /// Only consulted when the `parallelism` feature is compiled in; without it the loop is
    /// locked to a single task whatever this says.
    pub fn set_max_decision_tasks(&mut self, tasks: Option<usize>) -> &mut Self {
        self.max_decisions_tasks = tasks.map(|v| v.max(1));
        self
    }
}

/// Correction formula as per the GDC 2015 "Building a Better Centaur AI" 
/// presentation by Dave Mark and Mike Lewis.
/// 
/// Ensures that we do not penalize Actions for having multiple Considerations 
/// by giving scores a small bonus for each Consideration scored.
/// 
/// The input should be the raw score, the product of Consideration scores 
/// with respective Curves applied but WITHOUT the Priority multiplier on top.
/// 
/// The output is guaranteed to remain clamped within the 0-1 range; 
/// the adjustment only applies to scores below the maximum.
/// 
/// Example w/ 5 Considerations:
/// - Input 0.900 => Output = 0.972
/// - Input 0.500 => Output = 0.700
/// - Input score 1.000 => Output score = 1.000
/// 
/// Example w/ 10 Considerations:
/// - Input 0.900 => Output = 0.981
/// - Input 0.500 => Output = 0.725
/// - Input score 1.000 => Output score = 1.000
/// 
fn consideration_adjustment(
    score: types::ActionScore,
    num_considerations: usize,
) -> types::ActionScore {

    // If a score is at zero (or below, somehow), there's no saving it anyway.
    if score <= types::MIN_CONSIDERATION_SCORE {
        // We could return raw score as well, but we'll safeguard the expected range here.
        return types::MIN_CONSIDERATION_SCORE
    }

    // The formula doesn't adjust scores above 1.0 anyway; 
    // saves us some unnecessary calculations.
    if score >= types::MAX_CONSIDERATION_SCORE {
        // We could return raw score as well, but we'll safeguard the expected range here.
        return types::MAX_CONSIDERATION_SCORE
    }
    
    // Division by zero workaround.
    if num_considerations == 0 {
        return score
    }

    let floaty_num_considerations = num_considerations as f32;
    let modification_factor = 1. - (1. / floaty_num_considerations);
    let makeup_val = (1. - score) * modification_factor;
    let adjusted_score = score + (makeup_val * score);

    #[cfg(feature = "logging")]
    bevy::log::debug!(
        "Adjusted raw score {:?} w/ {:?} Considerations (float: {:?}) to {:?}",
        score,
        num_considerations,
        floaty_num_considerations,
        adjusted_score,
    );

    adjusted_score
}




/// Core AI decision loop. 
/// 
/// Finds the `Action` with the highest Utility Score and triggers an `ActionPickedEvent`.
/// 
/// Note that this is an Observer that runs for an *individual* `AiController`. 
/// Running all AIs at all times by default would be a waste of compute.
/// 
/// We iterate through all available ActionTemplates (from all available sources), 
/// then - after filtering out obvious non-starters - fetch potential `Contexts` for 
/// them to form a full-fledged candidate `Action`. 
/// 
/// We then apply Considerations specified in the ActionTemplate for each candidate 
/// in sequence, each returning a raw score, which is then adjusted using UtilityCurves 
/// to calculate the true Axis Score.
/// 
/// The final score for an Action is a product of all Axis Scores starting from 1.0 
/// (a classic simple fold/reduce type function), strictly non-increasing. There is 
/// also a nonlinear 'bonus' applied rewarding Actions with more Considerations to 
/// adjust for the downward drift adding extra Considerations incurs.
/// 
/// This is a gauntlet; any candidate whose value drops to zero is eliminated instantly, 
/// as is any candidate whose score dips below the frontrunner. Considerations may be 
/// expensive (multiple raycasts, complex formulas, etc.) so we avoid paying for those 
/// we are never going to actually use.
/// 
/// ContextFetchers, Considerations, and Curves used by this system can all be provided 
/// by the user or by third-party plugins! 
/// 
/// We refer to them by String keys in SmartObject definitions and resolve them at runtime 
/// using a couple of custom Resources provided by Cranium; see `app.register_consideration()`, 
/// `app.register_context_fetcher()` and `app.register_utility_curve()` for API details.
/// 
/// Input comes from [`AiDecisionRequestsBuffer`] rather than straight from the message stream:
/// the queue owns the per-tick budget and the carry-over backlog, and it has already collapsed
/// duplicate requests by `(AI, Pawn)`. This system only ever scores the batch it is handed.
pub fn decision_engine(
    world_ref: &World,
    request_queue: Res<AiDecisionRequestsBuffer>,
    actionset_store: Res<ActionSetStore>,
    context_fetcher_system_map: Res<ContextFetcherKeyToSystemMap>,
    consideration_system_map: Res<ConsiderationKeyToSystemMap>,
    decision_engine_config: Res<DecisionEngineConfig>,
    clock: Res<crate::clock::CraniumClock>,
    entity_checker: Query<Entity, With<AIController>>,
    lod_query: Query<Option<&AILevelOfDetail>>,
    pawn_query: Query<Option<&Pawn>>,
    utility_curve_registry: Option<Res<UtilityCurveRegistry>>,
    no_match_strategy_config: Option<Res<NoCurveMatchStrategyConfig>>,
    decision_traces: Option<Res<DecisionTraces>>,
    parallel_commands: ParallelCommands,
) {
    let maybe_thread_pool = bevy::tasks::ComputeTaskPool::try_get();

    // The order key is stamped per *request*, here, before the batch is handed to the pool.
    //
    // It cannot be derived inside the worker: the only index a chunked map hands out is the
    // chunk's, which every request in that chunk shares - and with a single task (a build
    // without `parallelism`, or `Some(1)`) the whole batch is one chunk and the key would be a
    // constant. Stamping the request's own position in the batch gives every pick a distinct key
    // that is monotonic in the order the decisions were asked for, whichever worker answers
    // first - so a consumer can sort on the key alone and get the batch order back.
    let tick = clock.tick();

    let request_pool: Vec<(&AiDecisionRequestedMessage, MessageOrderKey)> = request_queue
        .batch
        .iter()
        .enumerate()
        .map(|(index, request)| (request, (tick, index)))
        .collect();

    match maybe_thread_pool {
        Some(thread_pool) => {
            #[cfg(feature = "logging")]
            bevy::log::debug!("decision_engine: ComputeTaskPool available, parallelizing...");

            let max_tasks = if cfg!(feature = "parallelism") {
                // If the parallelism feature is enabled, this evaluation can be concurrent.
                // 
                // The cost of enabling this is nondeterminism (or extra work to ensure determinism):
                // we cannot know which worker thread gets which job, and which job finishes first. 
                // 
                // So, two runs on the same RNG seed might wind up different just because the hardware 
                // happened to evaluate things in a slightly different order between the two runs.
                // 
                // This is quite nasty if you want reproducible tests or P2P multiplayer, so you need 
                // to explicitly opt-in to confirm you know and accept the risk to get 
                decision_engine_config.get_max_decision_tasks()
            } else {
                // Locked to single thread - slower, but deterministic.
                Some(1)
            };

            request_pool.par_splat_map(
                thread_pool,
                max_tasks,
                |_chunk_index, rq_chunk| {
                    for (request, message_order_key) in rq_chunk.iter() {
                        parallel_commands.command_scope(|mut commands| {
                            run_decision_for_request(
                                request,
                                *message_order_key,
                                world_ref,
                                &actionset_store,
                                &context_fetcher_system_map,
                                &consideration_system_map,
                                &decision_engine_config,
                                &entity_checker,
                                &lod_query,
                                &pawn_query,
                                &utility_curve_registry,
                                &no_match_strategy_config,
                                &decision_traces,
                                &mut commands,
                            );
                        })
                    }
                
            });
        }

        None => {
            #[cfg(feature = "logging")]
            bevy::log::debug!("decision_engine: ComputeTaskPool unavailable, using sequential path...");
            
            parallel_commands.command_scope(|mut commands| {
                for (request, message_order_key) in request_pool.iter() {
                    // Factored out the per-request logic to a separate function:
                    run_decision_for_request(
                        request,
                        *message_order_key,
                        world_ref,
                        &actionset_store,
                        &context_fetcher_system_map,
                        &consideration_system_map,
                        &decision_engine_config,
                        &entity_checker,
                        &lod_query,
                        &pawn_query,
                        &utility_curve_registry,
                        &no_match_strategy_config,
                        &decision_traces,
                        &mut commands,
                    );
                }
            })
        }
    }
}

/// This is the actual logic the Decision Engine runs for each request, factored out 
/// to keep the thing from becoming too much of a behemoth. This is NOT a proper System, 
/// this is a plain old function that is called by a System.
fn run_decision_for_request(
    event: &AiDecisionRequestedMessage,
    message_order_key: MessageOrderKey, 
    world_ref: &World, 
    actionset_store: &Res<ActionSetStore>,
    context_fetcher_system_map: &Res<ContextFetcherKeyToSystemMap>,
    consideration_system_map: &Res<ConsiderationKeyToSystemMap>,
    decision_engine_config: &Res<DecisionEngineConfig>,
    entity_checker: &Query<Entity, With<AIController>>, 
    lod_query: &Query<Option<&AILevelOfDetail>>, 
    pawn_query: &Query<Option<&Pawn>>,
    utility_curve_registry: &Option<Res<UtilityCurveRegistry>>,
    no_match_strategy_config: &Option<Res<NoCurveMatchStrategyConfig>>,
    decision_traces: &Option<Res<DecisionTraces>>,
    commands: &mut Commands,
) {
    #[cfg(feature = "logging")]
    bevy::log::debug!(
        "decision_engine: Running Decision Engine for Entity {} (Request: {:?})", 
        event.entity,
        event.request_key,
    );

    let audience = event.entity;

    let exist_check = entity_checker.get(audience);

    if exist_check.is_err() {
        // Early termination - the AI the decision was requested for either got despawned or the request 
        // was malformed and was pointed at something that was not an AI in the first place.
        #[cfg(feature = "logging")]
        bevy::log::debug!("decision_engine: Decision request target {:?} is not an AI - ignoring the request.", audience);
        
        commands.write_message(
            NoDecisionMessage {
                entity: Some(event.entity),
                request_key: event.request_key,
                comment: Some("decision_engine: Target is not an AI!\0"),
                message_order_key: message_order_key,
            }
        );
        return;
    }
    
    let lod_level = lod_query
        .get(audience)
        .ok()
        .flatten()
        .map(|lod| lod.get_current_lod())
    ;

    let is_disabled = lod_level.map(|lod| lod.is_inactive() ).unwrap_or(false);
    if is_disabled {
        // Early termination - this AI is disabled; generally we'd hope AiDecisionRequested would not even
        // fire in the first place, but weird things can sometimes happen in sufficiently big projects...
        #[cfg(feature = "logging")]
        bevy::log::debug!("decision_engine: AI {:?} disabled by LOD - ignoring decision request.", audience);
        commands.write_message(
            NoDecisionMessage {
                entity: Some(event.entity),
                request_key: event.request_key,
                comment: Some("decision_engine: Target LOD is below the processing threshold.\0"),
                message_order_key: message_order_key,
            }
        );
        return;
    }
    
    // Best score reached for this AI, globally
    // If any batch Score dips below this, we can discard the whole batch immediately 
    // as it cannot possibly beat the current best.
    let mut best_scoring_triple: Option<(ActionScore, ActionTemplateRef, ActionContextRef)> = None;
    
    let maybe_smartobjects = &event.smart_objects;
    let maybe_pawn = pawn_query.get(audience).ok().flatten().cloned();
    
    // 1. Gather ActionSets from Smart Objects
    let smartobjects = match maybe_smartobjects {
        None => {
            // Early return - we have no real options in this case.
            // Note that there is no notion of available Actions *NOT* tied to a SO; at
            // minimum, you'd have a SO with the key representing *the Controller itself*.
            #[cfg(feature = "logging")]
            bevy::log::debug!("decision_engine: AI {:?} - no SmartObjects available, idling", audience);
            commands.write_message(NoDecisionMessage {
                entity: Some(event.entity),
                request_key: event.request_key.clone(),
                comment: Some("decision_engine: Target has no SmartObjects available.\0"),
                message_order_key: message_order_key,
            });
            return;
        }
        Some(sos) => sos
    };

    let available_actions = smartobjects.actionset_refs.iter().filter_map(
        |actionset_key| {
            let maybe_act = actionset_store.map_by_name.get(
                // This is a bit funny - we're double as-ref-ing to convert the Cranium 
                // type to a standard Arc<T>, then again to convert the Arc<T> to &T.
                actionset_key
                .as_ref()
                .as_ref()
            ).or_else(|| {
                #[cfg(feature = "logging")]
                bevy::log::warn!("decision_engine: Unrecognized ActionSet key: {actionset_key:?}");
                None 
            });
            maybe_act
        }
    )
    .flat_map(|acts| {
        acts.actions
        .iter()
        .cloned()
    });

    #[cfg(feature = "logging")]
    bevy::log::debug!(
        "decision_engine: AI {:?} - available Actions are: {:#?}", 
        audience, &smartobjects.actionset_refs
    );

    // Resolved once per decision: an unfocused AI pays one comparison and nothing else, and
    // never builds a drawer - so an untraced decision pays nothing at all for tracing.
    let mut active_trace = decision_traces
        .as_ref()
        .filter(|traces| traces.is_focused_on(audience.entity()))
        .map(|traces| crate::traces::ActiveTrace::new(traces.granularity()))
    ;

    // Flags to abandon a Decision Engine run entirely due to a serious error 
    // (most likely, a poisoned lock).
    //
    // Instead of a boolean, it holds an optional 'reason' field, and if it is 
    // populated, it is considered to be set (i.e. trigger an abort).
    //
    // Aborting means that the AI will NOT be making a decision at all.
    // The system will emit a NoDecisionMessage as usual for such a scenario.
    let mut abort_processing = None;

    // 2. Emit a request for Context for each ActionTemplate.
    for action_template in available_actions {
        if let Some(trace) = active_trace.as_mut() {
            trace.counters.candidates_seen += 1;
        }

        if abort_processing.is_some() {
            // abort_processing functions as a flag to abandon this run entirely
            break
        }

        if !action_template.is_within_lod_range(&lod_level) {
            #[cfg(feature = "logging")]
            bevy::log::debug!(
                "decision_engine: AI {:?} - skipping Template {:?} - current LOD {:?} does not allow for processing.", 
                &action_template.name, &audience, &lod_level,
            );
            continue;
        }

        // Best score reached for this ActionTemplate
        // This is a bit more 'local' than the per-AI score
        let mut best_scoring_template: Option<(ActionTemplateRef, ActionScore)> = None;

        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "decision_engine: AI {:?} - requesting Contexts for Template {:?} from CF {:?}", 
            &audience, &action_template.name, &action_template.context_fetcher_name,
        );
        
        // Request Contexts using registered ContextFetcher Systems
        let cf_system = context_fetcher_system_map.mapping
            .get(&action_template.context_fetcher_name.0)
        ;

        let contexts = match cf_system {
            Some(system_guard) => {
                let entity_res = {
                    let res = system_guard.write().map(|mut cf_system| {
                        cf_system.run_readonly(
                            (
                                audience,
                                maybe_pawn.clone().map(|p| p.to_entity()).flatten(),
                                action_template.context_fetcher_params.clone(),
                            ),
                            world_ref,
                        )
                    });

                    if let Err(err) = res {
                        let err_msg = format!(
                            "decision_engine: AI {:?} - ContextFetcher '{:?}' errored - lock poisoned ({:?})!", 
                            &audience, 
                            &action_template.context_fetcher_name, 
                            &err,
                        );

                        #[cfg(feature = "logging")]
                        bevy::log::error!(err_msg);

                        abort_processing = Some(err_msg);
                        break;
                    }

                    // If we got here at all, we know this is safe to unwrap. 
                    // The expect() is pro-forma - if we hit it, something got badly messed up in the code.
                    res.expect("decision_engine: ContextFetcher lock guard errored out without aborting - this should not be possible!")
                };

                if let Err(_err) = entity_res {
                    // If we got here, the error comes from a ContextFetcher.
                    // That means it's bad (user needs to fix their code), but not fatal 
                    // (other CFs can happily keep running; even this one may work for
                    //  other inputs depending on the nature of the issue)

                    #[cfg(feature = "logging")]
                    bevy::log::error!(
                        "decision_engine: AI {:?} - ContextFetcher '{:?}' errored: {:?}", 
                        &audience, 
                        &action_template.context_fetcher_name, 
                        &_err,
                    );

                    continue;
                }

                entity_res.expect("decision_engine: ContextFetcher result is Err - this should not be possible!")
            },
            None => {
                #[cfg(feature = "logging")]
                bevy::log::error!(
                    "decision_engine: AI {:?} - ContextFetcher key '{:?}' could not be resolved to a System!", 
                    &audience, 
                    &action_template.context_fetcher_name, 
                );
                continue;
            }
        };

        for ctx in contexts {
            if let Some(trace) = active_trace.as_mut() {
                trace.sink.note_scanned(&action_template.id);
            }

            // A flag that indicates the whole processed Context is unusable; 
            // when true, this loop should continue out to the next value and
            // any nested loop should break ASAP to avoid wasting processing.
            let mut skip_this_context = false;

            let ctx_ref = ctx;
            
            #[cfg(feature = "logging")]
            bevy::log::debug!("decision_engine: AI {:?} - processing Ctx {:?} for Action {:?}", 
                &audience,
                &ctx_ref, 
                &action_template,
            );

            let curr_best_for_ai = best_scoring_triple
                .as_ref()
                .map(|tup| tup.0)
            ;

            // We do not unwrap curr_best_for_ai fully to be clearer when it's null vs zero.
            if let Some(some_curr_best) = &curr_best_for_ai {
                if some_curr_best >= &action_template.priority {
                    // Priority forms a ceiling for maximum final score.
                    // At Priority 1, the max score is 1.0; at 2 -> 2.0; at 5 -> 5.0 etc.
                    // If we have a Priority 1 Action and the high score is 2.2, we will never beat it.
                    // 
                    // Note that in general, a lower-Priority template can still win over a higher-Priority one; 
                    // this would happen if the high-Priority score gets cut down heavily by its Considerations.
                    // 
                    // For example, a P1 Idle can beat P5 Heal if IsHurt Consideration for the latter returns 0 
                    // (and so the final score for Heal is 5.0 * 0.0 => 0.0)
                    // 
                    // Here, we are tracking the top SCORE, not top PRIORITY processed, so skipping is valid.
                    if let Some(trace) = active_trace.as_mut() {
                        trace.counters.below_ceiling += 1;

                        let subject =
                            trace.sink.subject(&action_template.id, &ctx_ref, trace.granularity);

                        trace.sink.consider(crate::traces::TraceEntry {
                            subject: subject,
                            outcome: crate::traces::TraceOutcome::BelowCeiling {
                                priority: action_template.priority,
                                ceiling: *some_curr_best,
                            },
                        });
                    }

                    continue;
                }
            }

            // The current total score for this AI + Action
            let mut curr_score = types::MAX_CONSIDERATION_SCORE;
            let mut consideration_count: usize = 0;

            for (cons_cnt, cons) in action_template.considerations.iter().enumerate() {
                // We'll use the Registry resource if we have one and fall back to the hardcoded pool if we do not.
                let mut maybe_resolved_curve: Option<SupportedUtilityCurve> = utility_curve_registry
                    .as_ref()
                    .map(|curve_mapping| 
                        curve_mapping.get_curve_by_name(&cons.curve_name)
                    )
                    .flatten()
                    .or_else(|| resolve_curve_from_name(&cons.curve_name))
                ;

                if maybe_resolved_curve.is_none() {
                    let curve_miss_strategy = no_match_strategy_config
                        .as_ref()
                        .map(|conf| conf.get_current_value())
                    ;

                    match curve_miss_strategy {
                        None => {
                            // This is a duplicate of the SkipActionWithLog strategy as indicated by the Default impl. 
                            // We COULD create a fallback value earlier, but that would cost us an extra 
                            // `.clone()` that we can kinda do without here just as well.
                            #[cfg(feature = "logging")]
                            bevy::log::warn!(
                                "decision_engine: AI {:?} - failed to resolve Curve key {:?} to a SupportedUtilityCurve, skipping ActionTemplate {:?}!", 
                                &audience,
                                &cons.curve_name,
                                &action_template.name,
                            );
                            break;
                        },

                        Some(crate::errors::NoCurveMatchStrategy::Panic) => {
                            #[cfg(feature = "logging")]
                            bevy::log::error!(
                                "decision_engine: AI {:?} - Failed to resolve Curve key {:?} to a SupportedUtilityCurve, panicking!", 
                                &audience,
                                &cons.curve_name
                            );
                            panic!("decision_engine: Failed to resolve Curve key to a SupportedUtilityCurve!");
                        },

                        Some(crate::errors::NoCurveMatchStrategy::SkipConsiderationWithLog) => {
                            #[cfg(feature = "logging")]
                            bevy::log::warn!(
                                "decision_engine: AI {:?} - failed to resolve Curve key {:?} to a SupportedUtilityCurve, skipping Consideration {:?}!", 
                                &audience,
                                &cons.curve_name,
                                &cons.consideration_name,
                            );
                            continue;
                        },

                        Some(crate::errors::NoCurveMatchStrategy::SkipActionWithLog) => {
                            #[cfg(feature = "logging")]
                            bevy::log::warn!(
                                "decision_engine: AI {:?} - failed to resolve Curve key {:?} to a SupportedUtilityCurve, skipping ActionTemplate {:?}!", 
                                &audience,
                                &cons.curve_name,
                                &action_template.name,
                            );
                            break;
                        },

                        Some(crate::errors::NoCurveMatchStrategy::DefaultCurveWithLog(curve_resolver)) => {
                            let resolved = curve_resolver(cons.curve_name.borrow());
                            
                            #[cfg(feature = "logging")]
                            bevy::log::warn!(
                                "AI {:?} - Curve key {:?} resolved using fallback Curve {:?}", 
                                &audience,
                                &cons.curve_name,
                                &resolved,
                            );

                            maybe_resolved_curve = Some(resolved)
                        },

                        Some(crate::errors::NoCurveMatchStrategy::DefaultCurveWithoutLog(curve_resolver)) => {
                            let resolved = curve_resolver(cons.curve_name.borrow());
                            maybe_resolved_curve = Some(resolved)
                        },
                    }
                }

                // We can safely unwrap this as any handling/panicking has been done earlier.
                let resolved_curve = maybe_resolved_curve.unwrap();

                let consideration_system = consideration_system_map.mapping
                    .get(&cons.consideration_name)
                ;

                match consideration_system {
                    None => {
                        #[cfg(feature = "logging")]
                        bevy::log::error!(
                            "decision_engine: AI {:?} - Failed to resolve Consideration '{:}' to a System!", 
                            &audience,
                            &cons.consideration_name
                        );
                        break;
                    },

                    Some(system_guard) => {
                        let system_state = system_guard.write();
                        
                        let run_res = {
                            let res = system_state
                                .map(|mut consideration_system| {
                                    consideration_system.run_readonly(
                                    (
                                            audience.entity(),
                                            maybe_pawn.clone().map(|p| p.to_entity()).flatten(),
                                            ctx_ref.clone(),
                                            action_template.clone(),
                                            cons.params.clone(),
                                        ),
                                        world_ref,
                                    )
                                })
                            ;

                            if let Err(err) = res {
                                let err_msg = format!(
                                    "AI {:?} - Consideration '{:}' errored - lock poisoned ({:?})!", 
                                    &audience, 
                                    &cons.consideration_name, 
                                    err,
                                );

                                #[cfg(feature = "logging")]
                                bevy::log::error!(err_msg);
                                
                                abort_processing = Some(err_msg);
                                break;
                            };

                            // Only really needed if we don't break on poisoned locks.
                            res.expect("decision_engine: Consideration failed - lock poisoned!")
                        };

                        let raw_score = match run_res {
                            Err(_err) => {
                                #[cfg(feature = "logging")]
                                bevy::log::error!(
                                    "decision_engine: AI {:?} - Consideration '{:}' errored: {:?}", 
                                    &audience, 
                                    &cons.consideration_name, 
                                    &_err
                                );
                                curr_score = types::MIN_CONSIDERATION_SCORE;
                                break;
                            },
                            Ok(maybe_val) => maybe_val.unwrap_or_else(|| {
                                // A None return value signifies something went wrong, but it's not worth crashing over. 
                                // 
                                // Usually, this is an issue with either the Context or the Pawn not satisfying the Consideration 
                                // invariants (for example, a Consideration requires a Pawn, but it is null, or the Contexts should 
                                // all have SomeRandomComponent but the ContextFetcher returned one without it somehow).
                                #[cfg(feature = "logging")]
                                bevy::log::info!(
                                    "decision_engine: AI {:?} - Consideration '{:}' returned a None score, indicating a nonfatal error. Defaulting to zero score.", 
                                    &audience, 
                                    &cons.consideration_name, 
                                );
                                types::MIN_CONSIDERATION_SCORE
                            })
                        };
                        
                        if raw_score <= types::MIN_CONSIDERATION_SCORE {
                            // A zero score is valid, but we already know this Context is a lost cause.
                            // This may arise either from a 'normal' zero or a None due to error; 
                            // either way, we handle it the same - this Context is not valid, skip.
                            #[cfg(feature = "logging")]
                            bevy::log::info!(
                                "decision_engine: AI {:?} - Consideration '{:}' score is zero, skipping further eval.", 
                                &audience, 
                                &cons.consideration_name, 
                            );
                            curr_score = types::MIN_CONSIDERATION_SCORE;
                            
                            if let Some(trace) = active_trace.as_mut() {
                                trace.sink.note_dropped(&action_template.id);
                                trace.counters.cut += 1;

                                let subject = trace.sink.subject(
                                    &action_template.id,
                                    &ctx_ref,
                                    trace.granularity,
                                );

                                trace.sink.consider(crate::traces::TraceEntry {
                                    subject: subject,
                                    outcome: crate::traces::TraceOutcome::Cut {
                                        consideration: cons.consideration_name.clone(),
                                        progress: curr_score,
                                    },
                                });
                            }

                            skip_this_context = true; 
                            break
                        }

                        let (true_min, true_max) = match cons.min <= cons.max {
                            true => (cons.min, cons.max),
                            false => {
                                #[cfg(feature = "logging")]
                                bevy::log::error!(
                                    "decision_engine: Min/Max values for Consideration {:?} in Action {:?} 
                                    were flipped, min={:?} > max={:?}. 
                                    They have been flipped back so Min<=Max for you for now. 
                                    This fixup is not guaranteed to be in place in future versions of the library!",
                                    cons.consideration_name,
                                    &action_template.name,
                                    cons.min,
                                    cons.max,
                                );
                                (cons.max, cons.min)
                            }
                        };

                        let true_span = true_max - true_min;
                        if true_span == 0. {
                            #[cfg(feature = "logging")]
                            bevy::log::warn!(
                                "decision_engine: Span of Min/Max values for Consideration {:?} 
                                in Action {:?} is zero! min={:?}, max={:?}. 
                                This would result in a division-by-zero and will instead be  
                                interpreted as a disabled Consideration and ignored. If you did not  
                                expect both values to be equal, you should investigate the Action spec.",
                                cons.consideration_name,
                                &action_template.name,
                                cons.min,
                                cons.max,
                            );
                            continue;
                        }

                        // Remap the raw Consideration score (arbitrary value) to a unit interval. 
                        // Values outside of range get saturated to min/max (as appropriate), so 
                        // e.g. if min = -1 and raw_score = -5, we read the raw_score as just -1.
                        // Similarly if max = -4 and raw_score = -1, we read the raw_score as just -4.
                        let clamped = raw_score.clamp(true_min, true_max);
                        let rescaled_score = (clamped - true_min) / (true_max - true_min);

                        // Apply the Curve mapping to the raw score.
                        let score = resolved_curve.sample_safe(rescaled_score);

                        // The actual (raw) score is the product of all Consideration scores so far.
                        curr_score *= score;

                        #[cfg(feature = "logging")]
                        bevy::log::debug!(
                            "decision_engine: AI {:?} - Consideration '{:}' for Action {:?}:  
                            - Raw score => {:?}
                            - Rescaled w/ min/max => {:?}
                            - Adjusted w/ Curve {:?} => {:?}
                            - Current running total score for Action => {:?}",
                            audience,
                            cons.consideration_name,
                            &action_template.name,
                            raw_score,
                            rescaled_score,
                            cons.curve_name,
                            score,
                            curr_score,
                        );

                        if curr_score < types::MIN_CONSIDERATION_SCORE {
                            #[cfg(feature = "logging")]
                            bevy::log::debug!(
                                "decision_engine: AI {:?} - Consideration '{:}' for Action {:?} - curr_score {:?} is below the minimum acceptable value of {}, discarding the Context.",
                                audience,
                                cons.consideration_name,
                                &action_template.name,
                                curr_score,
                                types::MIN_CONSIDERATION_SCORE,
                            );
                            skip_this_context = true; break;
                        }

                        // There is a superior Context for this ActionTemplate.
                        // We don't need to bother checking other Considerations for this Context, 
                        // as it will not get picked anyway.
                        let curr_beats_old_best = match &best_scoring_template {
                            None => true,
                            Some((_old_best_tmpl, old_best_score)) => &curr_score > old_best_score,
                        };

                        if !curr_beats_old_best {
                            #[cfg(feature = "logging")]
                            bevy::log::debug!(
                                "decision_engine: AI {:?} - Consideration '{:}' for Action {:?} - curr_score {:?} is below the template best of {:?}, discarding the Context.",
                                audience,
                                cons.consideration_name,
                                &action_template.name,
                                curr_score,
                                best_scoring_template,
                            );
                            skip_this_context = true; break;
                        }

                        // We need to know how many Considerations we have processed for later.
                        // Enumerate starts at zero, so we need to add one to adjust.
                        consideration_count = cons_cnt + 1;
                    }
                }
            }

            if skip_this_context {
                continue;
            }

            let curr_beats_old_best = match &best_scoring_template {
                None => true,
                Some((_old_best_tmpl, old_best_score)) => &curr_score > old_best_score,
            };

            if curr_beats_old_best {
                // Update best Context score for Template to skip sub-optimals
                let _ = best_scoring_template.insert((
                    action_template.to_owned(), 
                    curr_score.to_owned()
                ));
            }

            let adjusted_score = consideration_adjustment(
                curr_score, 
                consideration_count,
            );

            // todo: add a parametrizeable amount of randomness for break-evens
            let prioritized_score = adjusted_score * action_template.priority;

            match prioritized_score > curr_best_for_ai.unwrap_or(types::MIN_CONSIDERATION_SCORE) {
                false => {
                    #[cfg(feature = "logging")]
                    bevy::log::debug!(
                        "decision_engine: AI {:?} - Score for Action {:?} = {:?} is below the current best of {:?}. Ignoring.",
                        &audience,
                        &action_template.name,
                        prioritized_score,
                        curr_best_for_ai,
                    );
                },
                true => {
                    #[cfg(feature = "logging")]
                    bevy::log::debug!(
                        "decision_engine: AI {:?} - Score for Action {:?} = {:?} beats the current best of {:?}. Promoting to new best.",
                        &audience,
                        &action_template.name,
                        prioritized_score,
                        curr_best_for_ai,
                    );

                    // Update frontrunner.
                    if let Some(trace) = active_trace.as_mut() {
                        trace.counters.scored += 1;

                        if let Some((old_score, old_template, old_context)) = best_scoring_triple.as_ref() {
                            let subject = trace.sink.subject(
                                &old_template.id,
                                old_context,
                                trace.granularity,
                            );

                            trace.sink.consider(crate::traces::TraceEntry {
                                subject: subject,
                                outcome: crate::traces::TraceOutcome::Displaced {
                                    score: *old_score,
                                    by: prioritized_score,
                                },
                            });
                        }
                    }

                    best_scoring_triple = Some((prioritized_score, action_template.clone(), ctx_ref))
                }
            }
        }
    }

    if let Some(_abort_reason) = abort_processing {
        commands.write_message(NoDecisionMessage {
            entity: Some(event.entity),
            request_key: event.request_key.clone(),
            comment: Some("decision_engine: Decision Engine run aborted due to a serious error!\0"),
            message_order_key: message_order_key,
        });
        return;
    }
    
    match best_scoring_triple {
        None => {
            #[cfg(feature = "logging")]
            bevy::log::info!(
                "decision_engine: AI {:?} - no suitable Actions found.",
                &audience,
            );
            commands.write_message(NoDecisionMessage {
                entity: Some(event.entity),
                request_key: event.request_key.clone(),
                comment: Some("No suitable Actions found!\0"),
                message_order_key: message_order_key, 
            });
        }
        Some(best_tuple) => {
            let (
                best_score, 
                best_template, 
                best_context
            ) = best_tuple;

            #[cfg(feature = "logging")]
            bevy::log::info!(
                "decision_engine: AI {:?} - Picking Action {:?} w/ Score {:?}.", 
                &audience,
                &best_template.name,
                &best_score,
            );

            let payload = AiActionPickedPayload {
                action_key: best_template.action_key.to_owned(),
                action_name: best_template.name.to_owned(),
                action_id: best_template.id.to_owned(),
                action_context: best_context.to_owned(),
                action_score: best_score,
                request_key: event.request_key,
                // The template is the only place this declaration lives; carry it on the decision so
                // the FFI layer can honour it without reaching back into the ActionSet.
                single_valued_context: best_template.single_valued_context,
            };

            // Already gated on focus: no drawer exists unless this AI is the one traced.
            if let (Some(trace), Some(traces)) =
                (active_trace.as_mut(), decision_traces.as_ref())
            {
                traces.store(trace.finish(
                    crate::traces::next_decision_id(),
                    audience.entity(),
                    &best_template.id,
                    &best_context,
                    best_score,
                ));
            }

            if decision_engine_config.emit_picked_event {
                let pick_evt = AiActionPickedEvent {
                    entity: audience.entity(),
                    message_order_key: message_order_key, 
                    payload: payload.clone(),
                };

                commands.trigger(pick_evt);
            }

            if decision_engine_config.write_picked_message {
                let pick_msg = AiActionPickedMessage {
                    entity: audience.entity(),
                    message_order_key: message_order_key, 
                    payload: payload.clone(),
                };

                commands.write_message(pick_msg);
            }
        }
    }
}

/// An Observer system that turns AiActionPickedEvents into user code dispatches.
/// 
/// This and `trigger_dispatch_to_user_actions_messagebased` are two different impls 
/// for the same core purpose, triggering the dispatch machinery (running on its own schedule).
pub fn trigger_dispatch_to_user_actions_eventbased(
    trigger: On<crate::events::AiActionPickedEvent>,
    mut writer: MessageWriter<crate::events::AiActionDispatchToUserCode>,
) {
    let event = trigger.event();
    let action_key = &event.payload.action_key;

    #[cfg(feature = "logging")]
    bevy::log::debug!(
        "dispatch_to_user_actions - Running for Action {:?} for Pick Event {:?}",
        action_key, event
    );

    let message = crate::events::AiActionDispatchToUserCode::new(
        event.entity, 
        action_key.to_owned(), 
        event.payload.action_name.to_owned(), 
        event.payload.action_context.to_owned(), 
        event.payload.action_score
    );

    writer.write(message);
}

/// A Message-processing system that turns AiActionPickedMessages into user code dispatches.
/// 
/// This and `trigger_dispatch_to_user_actions_eventbased` are two different impls 
/// for the same core purpose, triggering the dispatch machinery (running on its own schedule).
/// 
/// This is a pretty thin translation layer between two Messages, mainly for the purpose of allowing 
/// this bridge and the dispatch to live in well-defined stages of the overall schedule.
pub fn trigger_dispatch_to_user_actions_messagebased(
    mut reader: MessageReader<crate::events::AiActionPickedMessage>,
    mut writer: MessageWriter<crate::events::AiActionDispatchToUserCode>,
) {
    for msg in reader.read() {
        let action_key = &msg.payload.action_key;

        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "dispatch_to_user_actions - Running for Action {:?} for Pick msg {:?}",
            action_key, msg
        );

        let message = crate::events::AiActionDispatchToUserCode::new(
            msg.entity, 
            action_key.to_owned(), 
            msg.payload.action_name.to_owned(), 
            msg.payload.action_context.to_owned(), 
            msg.payload.action_score
        );

        writer.write(message);
    }
}

pub fn handle_dispatch_to_user_actions(
    pawn_query: Query<Option<&Pawn>>,
    mut commands: Commands,
    mut reader: MessageReader<crate::events::AiActionDispatchToUserCode>,
    mut callback_registry: ResMut<actions::ActionHandlerKeyToSystemMap>,
) {
    for msg in reader.read() {
        let action_key = &msg.action_key;
    
        #[cfg(feature = "logging")]
        bevy::log::debug!(
            "dispatch_to_user_actions - Running for Action {:?} for message {:?}",
            &action_key, &msg
        );

        let callback = match callback_registry.mapping.get_mut(action_key) {
            Some(cb) => cb,
            None => {
                #[cfg(feature = "logging")]
                bevy::log::error!(
                    "dispatch_to_user_actions - Could not resolve ActionKey {:?} to a registered ActionPickCallback, skipping!",
                    action_key
                );
                continue;
            }
        };

        let ai = msg.entity;
        let ctx = msg.action_context.clone();
        let pawn = pawn_query
            .get(ai)
            .ok().flatten()
            .map(|p| p.clone().to_entity())
            .flatten()
        ;

        callback.call((ai, pawn, ctx), commands.reborrow());
    }
}
