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
## Discoverability is the recurring theme

Six of the entries above are the same complaint in different clothes: the type is public but the
path is not the obvious one; the method exists but the trait is not imported; the plugin exists but
is not the one you added; the resource is missing but unnamed. None of these is a design flaw in the
AI - they are documentation and packaging flaws, and each one cost time during the demo build.
