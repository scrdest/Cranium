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

## Discoverability is the recurring theme

Seventeen of the entries above are the same complaint in different clothes: the type is public but the
path is not the obvious one; the method exists but the trait is not imported; the plugin exists but
is not the one you added; the resource is missing but unnamed. None of these is a design flaw in the
AI - they are documentation and packaging flaws, and each one cost time during the demo build.
