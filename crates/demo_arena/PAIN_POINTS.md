# Demo 1 - Pain Points and Papercuts

Findings from building `cranium-demo-arena`, a small 2D arena fight, against the Cranium API as it
stands. Everything here was hit by an actual demo, in order of how much time it cost. Each entry
says what happened, what the workaround is, and what would remove the papercut.

This is the most valuable thing the demo produces. A demo that only demonstrates is a brochure;
one that trips over the API is a test.

## The API punishes you for a decision that came up empty

**Symptom.** A hard panic on the first tick of any arena where one agent cannot see another:

```
Requested resource bevy_ecs::message::messages::Messages<cranium_core::events::NoDecisionMessage>
does not exist in the `World`.
```

**Cause.** Cranium writes `NoDecisionMessage` when an AI finds nothing worth doing, but nothing in
`CraniumPlugin` registers that message resource. The host has to call
`app.add_message::<NoDecisionMessage>()`, and only discovers this by crashing.

**Workaround.** Register it by hand in the host app.

**Fix.** `CraniumPlugin` should register its own message types. A library that writes a message
should own its registration; the host has no way to know the set in advance.

## Picked Actions never reach an ActionHandler unless the host installs a second plugin

**Symptom.** Decisions log perfectly:

```
decision_engine: AI 507v0 - Picking Action "Advance" w/ Score 1.0.
```

...four hundred thousand times, and the handler is never called. Nothing warns. The AI is
thinking and the body never moves.

**Cause.** Handlers are dispatched through `ActionTracker` entities by
`tick_based_action_tracker_handler`, which lives in `TickBasedActionTrackerPlugin`. Nothing in
`bevy_plugin` adds that plugin - the type is referenced nowhere outside its own definition - and a
tracker only becomes dispatchable if it was spawned with `use_ticker: true`, which comes from
`UserDefaultActionTrackerSpawnConfig`.

**Workaround.** Two extra lines in the host:

```rust
app.add_plugins(TickBasedActionTrackerPlugin)
   .insert_resource(UserDefaultActionTrackerSpawnConfig {
       config: Some(ActionTrackerSpawnConfig::builder().set_use_ticker(true).build())
   });
```

**Fix.** If `CraniumPlugin` is the batteries-included entry point, it should install a working
dispatch path by default - or the docs should say, in one place, that the ticking flavour of
dispatch is opt-in and show the three lines that opt in. Right now the failure mode is silent, and
the only diagnostic is a `debug!` that most hosts have filtered out.

## Nothing tells you which resource is missing

The panic above reads `<Enable the debug feature to see the name>`. Adding Bevy's `debug` feature
turned it into the actual type name in one build. A demo should not have to recompile the engine to
learn what to insert.

## `ThreadSafeRef` is public only through a type alias

`cranium_core::thread_safe_wrapper` is a private module. The type is reachable as
`cranium_core::types::ThreadSafeRef` (re-exported), and as `ActionContextRef`,
`ActionTemplateRef`, `ActionSetsRef`. That works, but it is undiscoverable: the compiler says
"module is private", and the fix is to read the source. Either make the module public or re-export
the name at the crate root where people will look for it.

## Registration traits must be imported or the methods appear not to exist

`register_context_fetcher`, `register_consideration`, `register_action_handler` and
`register_map_marker` are provided by `Accepts*Registrations` / `RegisterReflectMapMarker`.
Without the imports, the compiler reports "no method named ... found for `&mut App`", which reads
as *the API does not have this*, not *you are missing an import*. Either inherent methods on `App`,
or a prelude that carries the traits, would remove an entire class of confusion.

Related: there is no prelude module in `cranium-core` at all - every demo file starts with ten lines
of `use cranium_core::...`.

## `Context` can only address an Entity

The demo's marker is `type Value = Entity`, which is fine while everything an agent might act on is
an entity in front of it. It stops being fine the moment you want an agent to act on a *remembered*
position: a Last Known Position has no entity to point at, so the context map has nowhere to put it.

**Fix.** A position/point marker (or a target slot that is entity-or-cell) in the standard markers,
so memory-driven Actions do not have to invent one.

## Action assets load asynchronously, but spawning does not

Loading an ActionSet is a Bevy asset operation: `LoadActionSetRequest` in, `ActionSetLoaded` or
`ActionSetLoadingTimeout` out, with validation committing to `ActionSetStore` on a later frame.
Nothing in the API lets a host say "spawn my agents once the ActionSet exists".

**Workaround.** The demo gates its own startup on the store containing the set, and spawns the
first round when it appears.

**Fix.** A state or a documented "ready" signal, so the ordering problem is solved once instead of
in every host.

## No failure signal from an Action's own execution

An ActionHandler produces intents; if the world refuses the intent (the target cell is occupied,
the path is gone, the shot does not land) there is no first-class way to tell Cranium. The demo
works around this by dropping the intent component and letting the next decision re-pick, which is
coarse: the AI forgets *why* it failed and may choose the same Action again immediately.

A per-Action "last attempt failed / reason" input to scoring would let Actions learn from a bump
without the host reimplementing it in its own components.

## Enabling the loader collides with `DefaultPlugins`

**Symptom.** With `include_actionset_loader` enabled, the app dies during plugin setup because
`AssetPlugin` is added twice - once by `DefaultPlugins`, once by `ActionSetAssetPlugin`.

**Cause.** `ActionSetAssetPlugin` adds `AssetPlugin` unconditionally.

**Fix.** Guard it: `if !app.is_plugin_added::<AssetPlugin>()`. A library that depends on a Bevy
plugin should never assume it is the one adding it - `AssetPlugin` in particular is almost
always already present in any app that will use this loader.

## Systems that take `Res<Foo>` must not run before `Foo` exists

**Symptom.** A wall of `Parameter Res<Arena> failed validation: Resource does not exist` once
the ActionSet started arriving as an asset, because the arena is now created on a later frame.

**Cause.** Gating spawning on an async load pushed arena creation out of `Startup`, and every
system that reads the arena still ran from frame one.

**Workaround.** `.run_if(resource_exists::<Arena>)` on each such system.

**Note.** This is the same root cause as the async-load entry above: anything that waits on an
asset reorders the host startup, and Bevy does not help you notice. A `#[derive(Resource)]`
that arrives late is indistinguishable from one that never arrives until the panic or the
validation spam tells you.
## A belief being refreshed is logged as a fault

**Symptom.** The log filled with `reflectmap: Overwrote preexisting value for key ("arena::hive::ContactSlot", "enemy:4294966767")!` at frame rate - 6144 of 7621 lines in one 47 second run, eighty-one percent of it.

**Cause.** `ReflectMap::insert` and `insert_dyn` warn on every overwrite. Overwriting a value is how a *belief* is refreshed: an agent that can see an enemy rewrites that contact every tick it looks at it. The warn level says somebody did something wrong, and here nobody did.

**Fix.** Both paths now `trace!`. A caller that cares whether it overwrote something can compare the old value it gets back; the map cannot guess.

## The clock default is a nominal second, and nothing checks it against the host

**Symptom.** A help request stayed fresh forever; a TTL meant to be twelve seconds expired in under two; freshness ramps measured in seconds behaved as if they were zero.

**Cause.** `DEFAULT_SECONDS_PER_TICK` is `1.0`, while `CraniumClockPlugin` advances one tick per `FixedUpdate` - sixty-four of them a second in this app. So `age_seconds` reported a second per tick, Cranium time ran sixty-four times faster than the wall clock, and a request restamped every tick always looked one tick old.

**Workaround.** `CraniumClock::set_seconds_per_tick` once at startup, from the same constant the TTLs use.

**Fix.** Default the ratio to the fixed timestep, or warn once when it disagrees with the step by more than a little. Being off by sixty-four times is not a tuning detail, and it is invisible: each age looks plausible on its own.

## The decision engine needs a `CraniumClock` that it does not install

**Symptom.** `cargo test -p cranium-core` fails in the crate's own test suite,
`decision_trace.rs::a_focused_decision_records_a_trace_and_an_unfocused_one_does_not`:
`Parameter Res<CraniumClock> failed validation: Resource does not exist` in
`decision_loop::decision_engine`.

**Cause.** `decision_engine` takes `Res<CraniumClock>` (for the tick it stamps on a decision trace),
and the clock resource is installed by `CraniumClockPlugin`, `HysteresisPlugin` and the memory
plugin - not by whatever plugin adds the decision loop. An app built from the decision loop alone -
which is exactly what a headless unit test does - gets a system that fails validation on its first
run instead of a decision.

**Fix.** `init_resource::<CraniumClock>()` in the decision-loop plugin (it is the one taking the
dependency), or make the clock a `Option<Res<_>>` and skip the stamp. Left as-is it is a failing
test in the shipped suite, which is worse than either.

## An ActionHandler runs every fixed step, not once per decision

**Symptom.** Nearly two thousand `call for help` writes in forty-five seconds from two agents: one request, restamped dozens of times a second.

**Cause.** The handler fires each time the tracker ticks the current Action, and the Action stays current until the next decision - half a second here, thirty-two fixed steps. Anything a handler writes is written that many times.

**Workaround.** Make the write idempotent: `request_support` refuses to file while a call is already on the board.

**Fix.** Say it in the docs, or give handlers a once-per-decision hook separate from the per-step one. The natural reading - the handler runs when the Action is picked - is the one that is wrong.

## Putting a second thing in a Context is a registration, not a special case

**Symptom.** Giving agents a facing meant editing every Consideration and ContextFetcher that asks "can I see that": `CanShoot`, `NearestEnemy` and cover planning each had to add `&Facing` to its own query and re-derive visibility itself.

**Cause.** This is a choice the demo made, not a limit of the library. A `Context` is a `ReflectMap`, and a `ReflectMap` holds whatever the Action needs - a heading, a `(Entity, Heading)` pair, a cell - as long as the type has a marker: a `TypePath` struct implementing `ReflectMapTypeMarker`, with a `NAME`, registered once with the app. That marker is what tells the map how to decode the slot. The demo had exactly one (`TargetMarker`) and chose not to grow it, so facing went on the agent as a component instead.

**Note.** Both are defensible, and it is worth knowing which one you are choosing. The price of the component is that every consumer asks the ECS for the heading itself. The price of the marker is five lines plus a registration, and forgetting the registration fails at runtime rather than at compile time, which is the trap.

## `None` from a Consideration is coerced to the minimum, not to a configured default

**Symptom.** Every decision logged `Consideration 'arena::AnswerCall' returned a None score, indicating a nonfatal error. Defaulting to zero score.` for an agent that simply had no call to answer.

**Cause.** Two halves. The first was the demo mistake: a Consideration contract is to return a normalisable number every time, and `None` means "I could not evaluate this" - not "the answer is zero". `answer_call` used it for "nobody is asking", which is the ordinary state of the world. The second is the library: the decision loop coerces `None` to `MIN_CONSIDERATION_SCORE`, and there is no way for the ActionSet to say what the default should be for this Consideration.

**Fix.** The demo answers `Some(0.)` when there is nothing to answer. The library-side improvement is a `default` in the Consideration parameters, applied when the function cannot evaluate, so that "an unusable Context is worth 0.0 here and 1.0 there" is expressible in data rather than in the return type.

## A ContextFetcher cannot take ResMut

**Symptom.** A fetcher that wanted to pick one waypoint at random - `mut chaos: ResMut<SearchChaos>` - refused to compile: `the trait bound ResMut<'_, SearchChaos>: ReadOnlySystemParam is not satisfied`.

**Cause.** `register_context_fetcher` requires a **read-only** set of system params, because fetchers run while the decision loop is enumerating candidates and the loop is not allowed to mutate the world. Considerations are under the same rule. Nothing in the signature or the docs says so; the error names `ReadOnlySystemParam`, which is a trait you have to go and look up before the constraint becomes legible.

**Fix.** The right answer is the one that keeps randomness out of the fetcher entirely: fetch every candidate, and let a Consideration score them by dice (the demo's `arena::WaypointDice` hashes the asking agent, the candidate and the tick). That is what the scoring model is for, and it needs no state at all. The wrong answer, which I tried first and reverted, is making the shared RNG atomic so that a read-only param can still advance it.

## An ActionHandler takes exactly two parameters

**Symptom.** A `Turn` handler that wanted to set `Facing` directly - `fn turn_handler(inputs: ActionHandlerInputs, agents: Query<&mut Facing>, memories: Query<&MemoryComponent>, clock: Res<CraniumClock>)` - refused to compile: `expected function that takes 2 arguments, but it takes 4`.

**Cause.** `register_action_handler` accepts a function of `(ActionHandlerInputs, Commands)` and nothing else, while `register_consideration` and `register_context_fetcher` happily take any number of system parameters. The asymmetry is invisible from the call site: all three read as `register_*(fn, NAME)`, and only one of them is signature-constrained.

**Fix.** The demo writes an intent component and applies it in a separate system (`brain::face_targets`). That turned out better than a direct write - the intent carries "not applied yet" so the apply step needs no deferred command, which is exactly the window where a queued removal lands on a respawned entity - but it was discovered by the compiler rather than by the design.

## A curve name that does not resolve drops the whole Action

**Symptom.** `TakeCover` and `Advance` stopped being picked entirely. The arena looked lively, because the other five Actions carried on.

**Cause.** The ActionSet said `curve: "InverseLinear"`, and the registry only knows `AntiLinear`. The decision loop warns `failed to resolve Curve key CurveIdentifier("InverseLinear") to a SupportedUtilityCurve, skipping ActionTemplate "TakeCover"!` at WARN level - once per decision, per agent - and carries on. None of those lines is an error, and the symptom (an Action that is never chosen) is two steps from its cause.

**Fix.** Use the documented names: `Linear`, `AntiLinear`, `Square`, `AntiSquare`, `Triangle`, `AntiTriangle`, `QuadGauss`, `AntiQuadGauss`, `ExponentialIn`, `AntiExponentialIn`, `ConstZero`, `ConstHalf`, `ConstMax`, `AtLeast`, `LessThan`, `Equals`, `NotEquals`. A data-driven ActionSet should fail at load time for an unresolvable key: the failure mode is an Action that quietly does not exist, and no host checks for that.

## Picks arrive out of order, and nothing says so

**Symptom.** Two runs of the same seed and the same arena produced the same first few shots and then
diverged, with the diverging events being the *same* events in a different order. Once the sim was
moved to `FixedUpdate` the divergence still happened, at a tick where the same agent had picked
`Shoot` in one run and `Reinforce` in the other.

**Cause.** `decision_engine` scores a tick's request batch with `par_splat_map` and writes
`AiActionPickedMessage` from inside the parallel chunks. The picks in a tick are therefore
unordered: correct, since each request is scored independently, but the *arrival order* depends on
which chunk finished first. A host that records history in arrival order - the natural thing to do,
and what the hysteresis API invites - gets a different history in every run, and hysteresis is
driven by that history. Logging `AiActionPickedMessage` order was what showed it: identical picks,
swapped order, same tick.

**Fix.** The host sorts each tick's picks by entity before recording them. Cranium could also say so
in the docs for `AiActionPickedMessage` - "order within a tick is not guaranteed" - because the
failure is silent, and it only shows up as "the same seed plays differently on Tuesday".

This turned out to be half the story: sorting the record is not enough, because the handlers have
already run in arrival order by the time a host gets to sort anything. See the next section.

## A seed is not reproducible while decision scoring is parallel, and the host cannot fix it

**Symptom.** The same binary, the same seed, the same arena, run twice: round 0 finished in 930
ticks in one process and 2172 in the next. Both runs agreed exactly up to `contact t438 shot t439`
and then diverged - same opening, different fight. Every measurement taken across runs was
therefore comparing two samples of a random variable, which is exactly what a demo exists to
measure and exactly what it cannot measure in that state.

**Cause.** `decision_engine` scores a tick's batch with
`par_splat_map(thread_pool, None, ...)`. `None` lets rayon cut the batch by whatever the worker
count happens to be, and each request runs `run_decision_for_request` inside its own
`command_scope`. Those scopes are applied in worker-finish order, so when two agents both write an
intent on the same tick, *which intent the world sees first* is scheduling, not rules. Sorting the
emitted messages cannot help: by then the handlers have run.

**Fix.** Pin the pool to one task - `par_splat_map(thread_pool, Some(1), ...)`. Verified by
running the same seed twice and diffing: byte-identical round lines, including the pick mix.

That is a bandage, not a design. The right shape is for parallelism to be **opt-in**, because a
host that wants to reproduce a fight and a host that wants to run a thousand agents per tick are
after different things, and only one of them can have `None` here:

1. **Bottleneck.** `Some(1)` behind a feature flag or a `DecisionEngineConfig` field, so the fast
   path and the reproducible path are both one line away. Cheap, honest, and enough for any demo.
2. **Provide the key.** Enumerate the request batch and pass the request's index into
   `run_decision_for_request`, carrying it through to whatever it writes. A stable index is a
   natural sort key for downstream consumers, and it makes "the same seed plays differently" a
   thing a host can debug instead of a thing it has to work around.

The throughput argument for the parallel path is real but narrow: six agents do not need it, six
hundred do. Defaulting a library to the non-reproducible option makes every user of it discover
the problem the way this demo did - by measuring something for a week and finding the noise floor
was the library.

## An archetype transition reorders queries, so presentation must not move entities

**Symptom.** Agents were asked for decisions in a different order in different runs, for no visible
reason: same seed, same spawn order, same tick.

**Cause.** `render::attach_agent_sprites` inserted `(Sprite, Transform)` onto the agents themselves
from `Update`. Each insertion moves the entity to a new archetype, and query iteration follows
table and archetype order - so a presentation system running on the frame clock was silently
reordering the simulation's queries, differently on every run.

**Fix.** Move the insertion onto the tick clock (it is now in `FixedUpdate`, in the observation
phase). More generally: a system that adds or removes components on simulation entities is a
simulation system, whatever it is for. Spawning a child entity instead of mutating the agent would
be the version that cannot go wrong.

## Personality is per-host, and every host writes it again

**Symptom.** Every agent behaved identically in identical situations; the squad never split into a bold one and a careful one.

**Cause.** The old DM version of the library had a `Personality` - named floats rolled per agent from a template - and Considerations read it for per-agent variance. Cranium has no equivalent, so a Consideration can only answer from the shared state of the world, and six agents pick the same Action in the same circumstances.

**Fix.** The demo writes the forty lines itself: `agents::Personality`, one `courage` trait, read by `arena::Commitment`. It is the sort of thing every game reimplements: named floats per agent, queryable from a Consideration, defaulting to a neutral 1.0 rather than 0.0 so a missing trait does not zero an Action. A core `Personality` plus a `WeightedByPersonality` wrapper would remove that duplication for every host.

## An ActionHandler cannot say which Action it is handling

**Symptom.** Two Actions share one handler - `Search` and `Advance` are both "walk to this cell" - and
when the walk finishes the host wants to close out *that* Action in the `ActionHistory`. It cannot:
`ActionHandlerInputs` is `(AiEntity, PawnEntityRef, ActionContextRef)`, so the intent component the
handler writes (`AdvanceTo { cell }`) has no room to carry the id that asked for it.

**Workaround.** Four resources - `TurnIdentity`, `SliceIdentity`, `SearchIdentity`, `AdvanceIdentity` -
each an `Option<ActionId>` learned from the first `AiActionPickedMessage` that names the Action, then
threaded as `Res<_>` into whichever system does the completing. There is no `ActionSet::find_by_key`
to look an id up by its authored `action_key`, so "learn it from a pick and hope a pick happens"
is the only way to get one at all.

**Fix.** Put the Action's identity in `ActionHandlerInputs` (the template ref, or just the id), and
let a host resolve an `ActionId` from an `ActionSet` by key. Everything the demo does with
`*Identity` resources is a workaround for those two missing lines, and the workaround has a tell: an
Action no agent has ever picked has no id, so "complete this Action when its intent is satisfied"
silently stops working the first time the pick stops happening.

## `ActionHistory::conclude` closes whatever is running, which is usually not what you meant

**Symptom.** Agents got *worse at turning* after a walk-planner learned to report that it had
arrived. A `Turn` on a target was zeroed for its whole recency window afterwards, so for a second
after reaching any cover cell an agent that had just turned to look at an enemy could not turn.

**Cause.** `conclude(Outcome)` closes the incumbent entry, whatever it is - and `Shoot` and `Turn` are
picked "in place" without cancelling the walk, so by the time the agent arrives the incumbent is the
`Turn`, not the `Advance` whose walk just ended. `recency_penalty` then saw a *completed* `Turn` and
did exactly what it is for. `conclude_action(&ActionId, Outcome)` is the version that says which
Action ended, and it is right there in the same module.

**Fix.** The demo only ever calls `conclude_action` now, and `conclude` is left to "a new pick
superseded the old one", which is the only case where "whatever is running" is guaranteed to be the
right entry. Naming it `conclude_incumbent` (or requiring an `ActionId` for both) would make the
trap visible at the call site; the doc comment on `conclude` invites exactly the misuse above.

## Hysteresis is per (Action, Context), and there is no Action-level cooldown

**Symptom.** An agent that picked `Slice` - walk to a corner and look down its blind side - picked it
again, and again, sixty-six percent of all decisions: clear one corner, turn, and the *next* corner
has a blind side too. Per-corner hysteresis could not stop it because the agent never re-picked the
same corner; it cycled through the neighbours, and each one's penalty had expired by the time it
came round.

**Cause.** Both stock considerations (`recency_penalty` and `incumbent_affinity`) key on
(Action, Context). "Do not do this Action again for N ticks, whatever you aim it at" is not
expressible in either.

**Workaround.** A Consideration that walks `history.entries()` itself and returns 0 when the Action
appears within the last N ticks. That works - `entries()` is public and the entries carry `tick` -
but it is a loop over a history the host was told not to interpret, and it has a silent cliff:
`HISTORY_CAPACITY` is 8 *entries*, not a time window, so a host that decides more often than once
per N/8 ticks gets a cooldown that quietly gets shorter as its thinking rate goes up.

**Fix.** A stock `cranium:cooldown` consideration - the Action's own last pick, not the Context's - or
a `most_recent_any(&ActionId)` next to `most_recent(&ActionId, &Context)`. Whichever, key it on time
(ticks since), not on how many entries happen to still be in the buffer.

**Done.** Both: `cranium:cooldown` (window in ticks from the pick, any target) and
`ActionHistory::most_recent_any` are in `crates/core/src/hysteresis.rs` on `feature/demo1` - see
"Where the fixes for 0.5 already live" at the end.

## Two generic considerations every host writes: minimum distance, and stick to the goal

**Symptom.** A `Search` that may pick any remembered cover cell within range "searches" by walking
three cells to cover A, deciding again, walking three cells back to cover B, and repeating, until
something interrupts. Then, with a minimum-distance term added (0 inside four cells of where the
agent stands), the same beat at a two-cell amplitude: walk one step, the far cell becomes legal and
the near cell illegal, turn round.

**Cause.** Two different gaps. First, nothing in the library scores a candidate on *being somewhere
else*: every stored candidate is a fixed point in the map, and a cell the agent is standing next to
is worth exactly as much as one across the room. Second, a hard minimum distance on a moving frame
of reference is a hysteresis machine: the set of legal targets changes every step, so the argmax
flickers. What was missing is not a bigger radius but a commitment - while an Action is running
towards a context, that context is the one it is scoring.

**On minimum distance.** This one is the demo's, and stays the demo's. "Distance" is a game
question, not a library one: 2D or 3D, Chebyshev or Euclidean or squared-Euclidean for a cheaper
comparison, as the crow flies or over a navmesh, and if over a navmesh, what a tile costs and what
a tile even is. Baking a distance metric into the core means picking one game's answer for every
game, and the answer that fits an arena of cells fits nothing else. A game template kit - which
could just as well wrap Cranium as wrap another AI library - is where a metric belongs.

**Workaround.** Two demo considerations. `arena::FarEnough` (distance from the asking agent, 0 below
four cells, ramping to 1 at six), and a commitment term (0 for every context but the incumbent's,
when this Action is the incumbent) - the latter leaning on `ActionHistory::incumbent()` and
`hysteresis::same_context`, which are exactly the right primitives and were pleasant to discover.
The incumbent's own cell has to be exempted from `FarEnough`, or the walk cancels itself once it
gets within the minimum distance.

**Fix.** The commitment half is generic and belongs in the library: `cranium:commit_to_goal`,
shipped. The distance half stays in the game: `arena::FarEnough` lives in `crates/demo_arena`.
What is worth a line in the hysteresis docs is the interaction - "a gate that depends on where the
agent is will oscillate unless the Action it gates is sticky" - because nothing in the library says
so and the oscillation only shows up as "it keeps pacing between two points".

**Done.** `cranium:commit_to_goal` is in `crates/core/src/hysteresis.rs` on `feature/demo1`, and the
demo's `arena::HoldGoal` is gone; `arena::FarEnough` stays where it is, by design. See
"Where the fixes for 0.5 already live" at the end.

## `same_context` is structural, so a volatile Context silently turns hysteresis off

**Symptom.** None yet, which is why it is worth writing down. `recency_penalty`, `incumbent_affinity`
and the demo's `HoldGoal` all decide "is this the same target I had before" with
`hysteresis::same_context`, which compares the two `ReflectMap`s structurally.

**Cause.** A Context that carries anything volatile - a tick, a freshly sampled position, an
`Entity` that has been respawned this round - compares unequal to itself across two decisions. For
`recency_penalty` that means the penalty never fires; for a commitment term it means every
candidate is a stranger and everything is vetoed. Neither failure says anything: the map compares
unequal and the score just comes out different.

**Fix.** A line in the `Context` docs - "what is in the map is the identity of the target; anything
that changes between decisions belongs in the pawn, not in the context" - and, ideally, a debug
assert or a warning the first time a Context fails to equal the one recorded for the same Action a
tick ago.

## Picking a new Action does not cancel the old one, and nothing says which Actions may run together

**Symptom.** The demo's agents shoot and turn *without* abandoning their walk, and everything else
replaces it. Both halves of that sentence are a hard-coded name check in the host:
`brain::record_decisions` carries `let in_place = action_name == "Shoot" || action_name == "Turn";`
and clears the intent components of every other Action on a pick.

**Cause.** Two gaps in one place. A pick spawns a new `ActionTracker` for the AI and leaves the
previous one `Running`: nothing in `actiontracker_triggered_spawner` cancels or despawns it, so an
Action that has not decided to finish goes on ticking its handler alongside the new one. Whether
that is wanted is a question about *capabilities* - Walk and Run both claim the agent's legs;
Shoot and Heal both claim its hands; Walk and Shoot do not overlap - and the library has no way to
say any of it. `ActionTemplate` has no claims field, and nothing maps an Action to what it drives
in the world. So the host decides per pick, by name, and the name check is the entire model.

**Workaround.** Two things in `record_decisions`. On every pick the demo despawns every other
tracker the AI owns (they otherwise accumulate - a Patrol, an Advance and an Idle handler all
ticking at once, the Idle one deleting the Route the Patrol one had just planned), and `in_place`
decides which pick leaves the walk alone, with the intents kept in components the one place can
remove (`AdvanceTo`, `ShootAt`, `SeekCover`).

**Fix.** A `claims: [..]` on the `ActionTemplate` - opaque capability keys - and one rule in the
tracker spawner: a new tracker cancels any live tracker of the same AI whose claims intersect.
Empty means exclusive, which is what a single-Action AI wants anyway; `["legs"]` on Walk and Run
makes those two exclusive with each other and compatible with `["hands"]`; a host that wants "walk
and chew bubblegum" says so in the data instead of by clearing components by name.

## Commitment to the running Action: what the kit has, and what it does not

Related to the entry above and to "An ActionHandler cannot say which Action it is handling".

- `cranium:incumbent_affinity` is the existing tool for "do not cancel needlessly": 1.0 for the
  Action that is running, 1.0 minus the margin for everything else, so a rival has to beat it by
  that margin to take over. A *score* margin is the right shape for preemption - a shot at a visible
  enemy should win - but it is also all there is.
- `cranium:recency_penalty` (do not redo a failed or finished Action on this target),
  `cranium:cooldown` (do not redo this Action at all for N ticks) and `cranium:commit_to_goal` (stay
  on the target of the Action that is running) are the rest of the kit, and they are enough to stop
  thrashing.
- **The gap is that nobody tells the host a pick is a continuation.** The decision loop has no notion
  of "the same Action again": every 32-tick decision emits the same `AiActionPickedMessage` whether
  the agent is switching or simply carrying on, so the demo concludes the incumbent as `Cancelled`
  and records a fresh entry every time - the history churns even when nothing changed, and any host
  logic keyed on "an Action ended" fires on every decision. A pick that re-selects the incumbent
  Action on the same Context could be marked as such (`AiActionPickedMessage::continues_incumbent`,
  or simply not emitting a pick at all), and then "commitment" is a fact rather than a score
  margin the host has to reverse-engineer.
- **And nobody can ask what is running.** `ActionTracker` carries
  `ScoredAction { action: Action { action_key, context, name }, score }` - the key, not the
  `ActionId` - and an `ActionHandler` is handed `ActionHandlerInputs`, which carries no Action at
  all. So the host learns ids from picks and keeps them in its own resources, which is what makes
  "is this the same run?" hard to answer in the first place.

## A raw zero vetoes, even when the Consideration's own range says zero is mid-scale

**Symptom.** A knife-fight stalemate: two enemies two cells apart on opposite sides of a wall, for
several hundred ticks, both picking `TakeCover` every decision and never firing. `Shoot` is zero
without line of sight, which is intended. What is not intended is that `Turn` - the Action whose
whole job is to put the nose on an enemy the agent remembers - was vetoed too, so nothing ever
turned the agent towards the corner the enemy was behind.

**Cause.** Two Considerations of `Turn` answered zero for a target behind masonry:
`arena::OffAxis` ("no point turning towards something the wall would hide anyway") and
`arena::Reveal` (it counted contacts *visible* from the heading, using `sees_avoiding`, rather
than contacts *in the cone*). Both are defensible-looking answers to the question they were
written to ask; neither is a reason to forbid the Action. But the decision loop tests the **raw**
score: `if raw_score <= MIN_CONSIDERATION_SCORE` discards the Context *before* the min/max
remap and the curve (decision_loop.rs ~line 820), and `MIN_CONSIDERATION_SCORE` is 0.0. So for
`arena::OffAxis`, whose actionset entry is `min: -1.0, max: 1.0, Linear`, the raw value 0 - the
*centre* of its own declared range - silently vetoed the Action, and the debug log said only
"Consideration 'arena::OffAxis' score is zero, skipping further eval.", which reads as if the
Consideration had returned its floor.

**Workaround.** Never return 0 from a Consideration unless you mean "this Action is impossible":
`arena::OffAxis` now returns the angle-based value whether or not a wall is in the way, and
`arena::Reveal` counts `vision::in_cone` (a new cone-only predicate split out of `sees_avoiding`)
instead of what the wall lets through. Both are in the demo's `brain.rs`/`vision.rs`.

**Fix.** Decide the veto on the *mapped* score, or on an explicit `Option<f32>`/"vetoed" outcome,
rather than on the raw value; and when the raw zero does discard a Context, say so in the log -
the message should name the raw value and the declared range so that `min: -1.0` returning 0 is
recognisable as the surprise it is. (A Consideration that wants to say "uninteresting, not
forbidden" currently has to know to return 0.01 instead of 0.0.)

## Where the fixes for 0.5 already live

Everything below is fixed on `feature/demo1` and has to reach the branch staging 0.5.0. None of it
needs the demo to come with it.

- **`cranium:cooldown` and `cranium:commit_to_goal`** - `crates/core/src/hysteresis.rs`: the two
  considerations, their keys (`COOLDOWN_KEY`, `COMMIT_TO_GOAL_KEY`), `DEFAULT_COOLDOWN_WINDOW_TICKS`,
  `ActionHistory::most_recent_any`, and their registration in `HysteresisPlugin`. Tests in
  `crates/core/tests/hysteresis.rs` (`a_cooldown_*`, `committing_to_the_goal_*`). These close the
  "Hysteresis is per (Action, Context)" entry and the commitment half of "Two generic
  considerations". Uncommitted on the working tree at the time of writing; in the diff as
  `hysteresis.rs` + `tests/hysteresis.rs` only, no other core file touched.
- **Decision-loop determinism and the threading track** - commit `0ed4018` ("Improvements to the
  decision-sorting; parallelism track for the demo"): `crates/core/src/types.rs` (`MessageOrderKey`),
  `crates/core/src/events.rs` (`message_order_key` on `AiActionPickedEvent`, `AiActionPickedMessage`
  and `NoDecisionMessage`; hand-built messages carry `(u64::MAX, 0)` so they sort last), and
  `crates/core/src/decision_loop.rs` (`DecisionEngineConfig::get_max_decision_tasks` and the
  `par_splat_map` batch bound, which is what makes a seed reproducible again). This is the fix for
  "Picks arrive out of order, and nothing says so" and the reproducibility half of "A seed is not
  reproducible while decision scoring is parallel". It also carries the demo-side half of the commit
  (`crates/demo_arena`), which is safe to drop when cherry-picking.
- **The small core fixes already in earlier commits** - `0f7e2e1` (the `ReflectMap` overwrite warn
  dropped to `trace!`, the hysteresis module's first cut, `cranium_api/src/channels.rs`), which is
  the fix for "A belief being refreshed is logged as a fault".

## Discoverability is the recurring theme

Seventeen of the entries above are the same complaint in different clothes: the type is public but the
path is not the obvious one; the method exists but the trait is not imported; the plugin exists but
is not the one you added; the resource is missing but unnamed. None of these is a design flaw in the
AI - they are documentation and packaging flaws, and each one cost time during the demo build.
