/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! The part that makes this an example of Cranium rather than an example of Bevy.
//! 
//! One loop, four moving parts:
//! 
//! - a **ContextFetcher** answers "who could this agent act on?" - here, every enemy it can see,
//!   one `Context` per candidate;
//! - a **Consideration** scores each `(Action, Context)` pair in `0..1` from the agent's own state;
//! - the **ActionSet** is the menu: which Actions exist, which fetcher feeds them, and which
//!   Considerations weigh them up;
//! - an **ActionHandler**, once Cranium picks the winner, turns the chosen Context into something
//!   the game systems understand.
//! 
//! Everything Cranium does not decide - what a route is, what a shot does - belongs to the game.
//! That split is the point of the demo: the AI never touches movement or damage, it only picks.

use bevy::prelude::*;
use std::collections::HashMap;
use cranium_core::actions::{AcceptsActionHandlerRegistrations, ActionHandlerInputs};
use cranium_core::action_runtime::ActionTracker;
use cranium_core::ai::AIController;
use cranium_core::considerations::ConsiderationInputs;
use cranium_core::context_fetchers::ContextFetcherInputs;
use cranium_core::considerations::AcceptsConsiderationRegistrations;
use cranium_core::context::Context;
use cranium_core::context_fetchers::AcceptsContextFetcherRegistrations;
use cranium_core::events::{AiActionDispatchToUserCode, AiDecisionRequested};
use cranium_core::reflectmap::{ReflectMap, ReflectMapTypeMarker, RegisterReflectMapMarker};
use cranium_core::smart_object::{ActionSetStore, SmartObjects};
use cranium_core::types::{CraniumList, ThreadSafeRef};

use crate::agents::{Agent, Position, Team};
use crate::grid::Arena;

/// Names are namespaced the way a library would: two plugins can both call a Consideration
/// "Distance" without one quietly replacing the other.
pub const ACTIONSET: &str = "arena::ArenaActions";
pub(crate) const FETCHER_NEAREST_ENEMY: &str = "arena::NearestEnemy";
const CONSIDERATION_DISTANCE: &str = "arena::DistanceToTarget";
pub(crate) const CONSIDERATION_HUNTING: &str = "arena::Hunting";
pub(crate) const ACTION_SEARCH: &str = "arena::Search";
pub(crate) const FETCHER_REMEMBERED: &str = "arena::RememberedEnemies";
pub(crate) const FETCHER_IDLE: &str = "arena::IdleSelf";
pub(crate) const CONSIDERATION_ALWAYS: &str = "arena::Always";
pub(crate) const ACTION_WANDER: &str = "arena::Wander";
const ACTION_ADVANCE: &str = "arena::Advance";
pub(crate) const TARGET_KEY: &str = "target";

/// Marks a `Context` entry that holds the entity this Action would act on.
/// 
/// The demo defines its own marker rather than sharing one, because a marker is a *name* for a
/// slot in a context map: two codebases sharing a marker share a wire format, and nothing else in
/// this demo should be load-bearing for another game.
#[derive(TypePath)]
pub struct TargetMarker;

impl ReflectMapTypeMarker for TargetMarker {
    type Value = Entity;

    const NAME: &'static str = "ArenaTarget";
}

/// What an Action wants done, in the game's vocabulary.
/// 
/// Cranium hands the handler a `Context`; converting that into an intent component is the
/// handler's whole job. The systems downstream never know a decision was involved.
#[derive(Component, Debug, Clone, Copy)]
pub struct MoveToward(pub Entity);

/// Registers everything this demo contributes to Cranium.
/// 
/// Called once, from `main`, so the registration list reads as a table of contents for the AI.
pub fn register(app: &mut App) -> &mut App {
    app.register_map_marker::<TargetMarker>()
        .register_context_fetcher(remembered_enemy_contexts, FETCHER_REMEMBERED)
        .register_consideration(hunting, CONSIDERATION_HUNTING)
        .register_action_handler(search_handler, ACTION_SEARCH)
        .register_context_fetcher(idle_context, FETCHER_IDLE)
        .register_consideration(always, CONSIDERATION_ALWAYS)
        .register_action_handler(wander_handler, ACTION_WANDER)
        .register_context_fetcher(nearest_enemy_contexts, FETCHER_NEAREST_ENEMY)
        .register_consideration(distance_to_target, CONSIDERATION_DISTANCE)
        .register_action_handler(advance_handler, ACTION_ADVANCE)
}

/// Hands Cranium every enemy this agent can see, one `Context` each.
/// 
/// Visibility is the raycast: a candidate behind cover is not a candidate, which is what makes
/// cover worth walking to. The nearest visible enemy is first, and Cranium scores the rest
/// equally - ordering is a courtesy to whoever debugs this, not a hint to the scorer.
fn nearest_enemy_contexts(
    inputs: ContextFetcherInputs,
    agents: Query<(Entity, &Position, &Team), With<Agent>>,
    arena: Res<Arena>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let Ok((_, position, team)) = agents.get(ai) else {
        return Vec::new();
    };

    let mut visible: Vec<(i32, Entity)> = agents
        .iter()
        .filter(|(_, _, other_team)| other_team.0 != team.0)
        .filter(|(_, candidate, _)| arena.has_line_of_sight(position.cell(), candidate.cell()))
        .map(|(entity, candidate, _)| (Arena::distance(position.cell(), candidate.cell()), entity))
        .collect();

    visible.sort_by_key(|(distance, _)| *distance);
    visible.truncate(4);

    visible
        .into_iter()
        .map(|(_, entity)| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), entity);

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// How far the agent would have to travel to reach the context's target, as a score.
/// 
/// Raw distance in cells; the Action's `min`/`max` and the curve do the normalising, which keeps
/// the Consideration honest about what it measures and leaves the tuning in the ActionSet.
fn distance_to_target(
    inputs: ConsiderationInputs,
    agents: Query<&Position, With<Agent>>,
) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let here = agents.get(ai).ok()?;
    let there = agents.get(*target).ok()?;

    Some(Arena::distance(here.cell(), there.cell()) as f32)
}

/// Turns the chosen Context into an intent component on the agent.
fn advance_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        warn!("advance_handler: AI {ai:?} picked Advance with no target in context");
        return;
    };

    debug!("advance_handler: AI {ai:?} advancing on {target:?}");

    // The agent may have died between the decision and the dispatch. The intent is dropped
    // rather than applied to an entity that no longer exists.
    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };
    agent.insert(MoveToward(*target));
}
/// Asks every agent for a decision on a fixed cadence.
/// 
/// Not every frame: a decision costs more than a movement step, and an AI that re-decides sixty
/// times a second looks less deliberate than one that thinks twice a second and commits.
pub fn request_decisions(
    time: Res<Time>,
    mut elapsed: Local<f32>,
    agents: Query<Entity, (With<Agent>, With<AIController>)>,
    mut commands: Commands,
) {
    const PERIOD: f32 = 0.5;

    *elapsed += time.delta_secs();

    if *elapsed < PERIOD {
        return;
    }

    *elapsed = 0.;

    let smart_objects = SmartObjects {
        actionset_refs: ThreadSafeRef::new(CraniumList::from([ThreadSafeRef::new(
            ACTIONSET.to_string(),
        )])),
    };

    for entity in agents.iter() {
        commands.trigger(AiDecisionRequested {
            entity,
            request_key: None,
            smart_objects: Some(smart_objects.clone()),
            pawn: None,
        });
    }
}

/// One remembered enemy: where it was last seen, when, and whether it is in sight now.
/// 
/// The timestamp is what makes the memory useful. A position without a time is a guess about
/// the present; a position with a time is a fact about the past, and the search can widen
/// accordingly as it ages.
#[derive(Debug, Clone, Copy)]
pub struct Sighting {
    pub cell: (i32, i32),
    pub last_seen: f32,
    pub visible: bool,
}

/// What each agent remembers about each enemy it has seen.
/// 
/// Keyed by (observer, target): two agents looking at the same enemy remember it separately, and
/// neither can read the other memory. A shared map would be omniscience with extra steps.
#[derive(Resource, Default)]
pub struct SightMemory {
    pub entries: HashMap<(Entity, Entity), Sighting>,
}

/// The dice a searching agent rolls.
/// 
/// One shared xorshift, seeded from the round seed, so a run stays reproducible: an agent that
/// searches by sampling has to sample *something*, and reproducible beats magical.
#[derive(Resource)]
pub struct SearchChaos {
    state: u64,
}

impl SearchChaos {
    pub fn seeded(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E3779B97F4A7C15,
        }
    }

    /// A number in `0..1`, from the usual xorshift scramble.
    pub fn unit(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;

        (self.state >> 40) as f32 / (1u32 << 24) as f32
    }

    /// A number in `-1..1`.
    pub fn signed(&mut self) -> f32 {
        self.unit() * 2. - 1.
    }
}

/// How quickly a stale memory turns into a wider search, in cells per second.
pub const SEARCH_WIDENING: f32 = 0.6;

/// How long an enemy has to stay out of sight before hunting is worth anything.
pub const SEARCH_RAMP_SECONDS: f32 = 1.5;

/// Refreshes what each agent can currently see.
/// 
/// Sight is recomputed every frame: a stale `visible` flag would have agents shooting through
/// walls, and the flag is the only difference between fighting and hunting.
pub fn record_sightings(
    mut memory: ResMut<SightMemory>,
    agents: Query<(Entity, &Position, &Team), With<Agent>>,
    arena: Res<Arena>,
    clock: Res<Time>,
) {
    for entry in memory.entries.values_mut() {
        entry.visible = false;
    }

    let now = clock.elapsed_secs();

    for (observer, here, observer_team) in agents.iter() {
        for (target, there, target_team) in agents.iter() {
            if observer_team.0 == target_team.0 {
                continue;
            }

            if !arena.has_line_of_sight(here.cell(), there.cell()) {
                continue;
            }

            memory.entries.insert(
                (observer, target),
                Sighting {
                    cell: there.cell(),
                    last_seen: now,
                    visible: true,
                },
            );
        }
    }
}

/// Hands Cranium the enemies this agent remembers but cannot see.
///
/// A visible enemy is not a candidate here: that is what `arena::NearestEnemy` is for.
fn remembered_enemy_contexts(
    inputs: ContextFetcherInputs,
    memory: Res<SightMemory>,
) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    memory
        .entries
        .iter()
        .filter(|((observer, _), sighting)| *observer == ai && !sighting.visible)
        .map(|((_, target), _)| *target)
        .map(|target| {
            let mut map = ReflectMap::default();

            map.insert::<TargetMarker>(TARGET_KEY.into(), target);

            ThreadSafeRef::new(Context { map })
        })
        .collect()
}

/// How badly the agent wants to go looking, as a score.
///
/// Rises with the age of the sighting: a quarry that vanished half a second ago is worth a
/// glance, one that vanished five seconds ago is worth a sweep. Zero while it is in sight.
fn hunting(inputs: ConsiderationInputs, memory: Res<SightMemory>, clock: Res<Time>) -> Option<f32> {
    let (ai, _pawn, ctx, _action, _params) = inputs.0;

    let target = ctx.map.get::<TargetMarker>(TARGET_KEY.into())?;

    let sighting = memory.entries.get(&(ai, *target))?;

    if sighting.visible {
        return Some(0.);
    }

    let age = clock.elapsed_secs() - sighting.last_seen;

    Some((age / SEARCH_RAMP_SECONDS).clamp(0., 1.))
}

/// "Go and look where I last saw that one - and around it, in proportion to how long ago."
///
/// Carries the entity: the remembered place is looked up when the route is planned, so the
/// search footprint is always computed from the freshest sighting.
#[derive(Component, Debug, Clone, Copy)]
pub struct PatrolTo(pub Entity);

fn search_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, ctx) = inputs;

    let Some(target) = ctx.map.get::<TargetMarker>(TARGET_KEY.into()) else {
        return;
    };

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(PatrolTo(*target));
}
/// A context that needs no target: the agent itself.
/// 
/// Wander has nothing to aim at - it exists so an agent with no enemy in sight still has
/// something to do, which is the difference between a stalemate and a fight.
fn idle_context(inputs: ContextFetcherInputs) -> Vec<ThreadSafeRef<Context>> {
    let (ai, _pawn, _params) = inputs.0;

    let mut map = ReflectMap::default();

    map.insert::<TargetMarker>(TARGET_KEY.into(), ai);

    vec![ThreadSafeRef::new(Context { map })]
}

/// Always 1.0.
/// 
/// Wander is not chosen for being desirable; it is chosen because its priority is the lowest
/// in the set, so it only survives when every other Action scored nothing at all.
fn always(_inputs: ConsiderationInputs) -> Option<f32> {
    Some(1.)
}

/// Nothing to do: go somewhere else and look again.
///
/// Carries no destination: where to wander is decided when the route is planned, against the
/// arena as it is at that moment, not as it was when the decision was made.
#[derive(Component, Debug, Clone, Copy)]
pub struct WanderTo;

fn wander_handler(inputs: ActionHandlerInputs, mut commands: Commands) {
    let (ai, _pawn, _ctx) = inputs;

    let Ok(mut agent) = commands.get_entity(ai) else {
        return;
    };

    agent.insert(WanderTo);
}
