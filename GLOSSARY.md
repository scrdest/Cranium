# Glossary


### AIController
An Entity that can autonomously select and execute `Actions`.


### Pawn 
The actual thing(s) the AIController drives. 

This could be a single NPC, a squad of them, a crowd, a faction, 
or even the abstract 'game flow' for AI Directors à la Left 4 Dead. 


### Action 

A thing the AI can do - moving, spawning an entity, shooting, or picking up an item. 

Consists of an `ActionTemplate` and an `ActionContext`.


### ActionTemplate 

An abstract 'essence' of the Action, 
e.g. `Move` in `Move(somewhere)` or `PickUp` in `PickUp(something)`. 

Stores the data needed by the decision engine to turn it into an `Action`.


### Context (ActionContext) 

The 'target'/'object' of the Action. 
e.g. `(somewhere)` in `Move(somewhere)` or `(something)` in `PickUp(something)`. 

A `Context` is a `ReflectMap`: named slots, each holding a typed value. An Entity is only one of
the things a slot can hold - it can just as well be a number, a string, a nested map, or an id
belonging to your own engine. 

Slots are looked up by name, so a `ContextFetcher` gathers once whatever the Considerations
downstream will need, and each Consideration pays only for the slots it actually reads. 

Because the slots are typed and named rather than positional, a Context is also what crosses the
FFI boundary when Cranium runs as an AI Server - see `ContextFormat`. Entity slots arrive at the
host as ids *it* understands, not as Bevy handles.


### ReflectMap 

An ordered map of named, typed slots - the container a `Context` (and other Cranium payloads) is
built from. 

What may go into a slot is declared by a `ReflectMapTypeMarker` registered with
`.register_map_marker::<M>()`; the `reflectmap::optins` module carries ready-made markers for
common types (`EntityMarker`, `F32Marker`, `StringMarker`, nested `KvMap`s, ...), and
`BasicReflectTypemarkersPlugin` registers the whole standard set for you. 

Read a slot with `map.get::<M>("name".into())`, which returns `None` when the slot is absent or 
holds a different type - never a panic. `try_get::<M>` tells those two cases apart, which is worth 
it when you are debugging why a slot is not resolving.


### ActionSet 

A collection of `ActionTemplates`. Simple as that.


### SmartObject 

A thing that provides one or more `ActionSet` to appropriate `AIControllers`. 

For example, a `Cake` item may be a `SmartObject` providing an `Eat()` `ActionTemplate` to the holder. 

The `Pawn` itself will often be a `SmartObject` providing various movement/combat/interaction `Actions`. 


### ContextFetcher (CF)

A function that returns `Contexts` for an `Action` - one per candidate target, so that the 
engine can score the candidates against each other and pick the best. 

This can and likely usually will be an ECS `System` of some kind to allow for making ECS `Queries`. 

Should usually be generic to be reusable across disparate `Actions`, although specialized CFs 
can sometimes be handy, especially if optimization is important. 

Generally expected to be supplied by users to tailor the AI to a specific game.


### Consideration 

A function (Bevy `System`) that provides specific quantifiable data about the Context value. 

For example, given a `Heal(Friend)` Action, a Consideration may return the Friend's 
current `Hitpoints` or its euclidean distance to `Pawn`. 

Receives a standard set of metadata inputs - the requesting `AIController` (an `Entity`), its 
`Pawn` (`Option<Entity>`), and the `Context` being scored (a shared handle to a `ReflectMap`) - 
to facilitate building and running Queries quickly and easily. 

Considerations are generally expected to be supplied by users to tailor the AI to a specific game. 

As long as your function satisfies the `Consideration` interface (output type, handle piped inputs, 
and read-only), you can do anything you want as part of the Consideration logic.

Considerations can be exposed to Cranium using the `.register_consideration(func, key)` method on 
Apps and Worlds.


### UtilityCurve 

An arbitrary function with inputs and outputs on a unit interval (i.e. 0.0-1.0). 

Used to shape the Utility response - is higher better or worse? How fast does it change? 


### Consideration Score

The `Consideration`'s output after rescaling to a unit interval (i.e. 0.0-1.0) between 
its associated `Min` and `Max` values (as defined on the ActionTemplate) and applying 
the associated `UtilityCurve`.


### Priority

A multiplier expressing the relative 'urgency' of Actions. 

For example, healing a bleeding wound should always win over taking a nap, 
even if both Action's unmultiplied Action Scores were at maximum (1.0). 


### Action Score

The product of all `Consideration Scores` for an Action, starting at 1.0, 
followed by an num-Considerations-adjustment, and multiplying by `Priority` of the Action.

For example, if we have an `Action` with two `Considerations`, both of which returned 0.5, 
and a `Priority` of 10.0, then the final score will be `10. * (0.5 * 0.5)` => `2.5`.

(This is a lie - it will be *very slightly* higher because of the adjustment, 
but that's a bit too complicated for a quick explanation).

This is the score that ultimately decides whether an Action will be picked or not - highest wins.


### ActionState 

The lifecycle state of one Action: `Queued`, `Ready`, `Running`, `Paused`, `Succeeded`, 
`Failed` or `Cancelled`. 

An `ActionHandler` reports progress by writing an `AiActionStateChangeRequest` naming the 
Action's key; Cranium routes that to the tracker the key belongs to for that AI, and emits 
`AiActionStateChange` when it lands. Tracking is optional - an Action that completes 
immediately can skip it entirely.


### ActionTracker

An optional Entity providing a range of (even more optional) services to assist 
with managing the execution of the selected Action. 

A tracker is its own Entity, linked to its AI by an `ActionTrackerOfAi` relationship, so one 
`AIController` can have several Actions in flight at once - each with its own tracker and its own 
`ActionState`.

This may include tracking metadata about its creation and last update time, 
providing a 'tick-me' marker if you want to use an `Update()`-style loop for 
implementing your Action, a timer providing timedeltas since last tick, and more.

The default set of services provided can be customized by modifying 
the config stored in the `UserDefaultActionTrackerSpawnConfig` Resource.

This is effectively 'tooling sugar' to make it easier to build your Actions.
