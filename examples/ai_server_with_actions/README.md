# Example - AI Server, with Actions

## Scope

This example covers **the complete AI Server loop**: a real ActionSet is scored, an Action is picked, its
`ActionHandler` runs, and the resulting `Context` crosses back to the host as a decoded payload.

It is the bigger sibling of `examples/ai_server`, which stays minimal and demonstrates the transport only.
If you have not read that one yet, read it first - this one assumes you know the shape of the traffic and
focuses on the part that cannot be shown from a pure DLL host.

## The problem it illustrates

An ActionSet is *not* self-contained data. Its `context_fetcher`, `consideration` and `action_key` fields
are names resolved at runtime against registries of Rust systems compiled into the app. A JSON asset is
therefore a list of references to implementations, not the implementations themselves.

A pure DLL host cannot supply those implementations, and the engine ships no built-in ones on purpose -
the core is generic, and every real use case slots in on top. So this example plays both roles in one
process:

- **Server side (top half of the file)** builds a Bevy app, registers one `ContextFetcher`, one
  `Consideration` and one `ActionHandler`, puts one `ActionSet` in the store, and runs it via `autorun`.
- **Host side (bottom half)** drives it through the same message contract a C host would use: negotiate
  context format, register an action id, spawn entities, request a decision, decode the payload, release it.

The messages, ids, call order and payload bytes are identical to what the DLL produces. Only the linkage
differs; `examples/ai_server` remains the pure-DLL showcase.

## What happens

```
host                                        server
-----------------------------------------------------------------------------
spawn 4  AIController + DemoAgent + DemoPosition   -> Add<DemoAgent> observer attaches SmartObjects
spawn 5  DemoTarget + DemoPosition                 -> a candidate for the ContextFetcher
register action id 1 = demo::ApproachHandler       -> HostActionIdMap entry
request decision for 4                             -> decision engine scores demo::Approach
                                                   -> ActionTracker -> ActionHandler runs
                                                   -> ActionState::Succeeded -> tracker cleanup
<- ActionChosen { agent 4, action 1, JSON context }

spawn 6  {"DemoThingThatDoesNotExist": {}}         -> rejected: no such registered type
<- EntitySpawnError { host 6, text payload }
```

The agent sits at `(10,10)`, the target at `(100,100)`, so the raw distance is `127.28`. The ActionSet
rescores that against `0..200` with an `AntiLinear` curve, giving a score of about `0.36` - a non-degenerate
number, so you can see that the Consideration actually ran rather than returning a constant.

The decoded payload looks like this:

```json
{"version":1,"format":0,"dropped":0,"truncated":false,
 "body":[{"marker":"CraniumEntityMarker","key":"target","type_path":"string","value":"5"},
         {"marker":"CraniumF32Marker","key":"distance","type_path":"f32","value":127.27922}]}
```

Note `"value":"5"` - that is the *host's own* id for the target entity, not a Cranium handle. Cranium
resolves entity slots through its host-id registry on the way out, which is what makes a context
meaningful on the other side of the boundary.

## Notes for your own integration

- **Register the spawnable types.** Anything the host names in a spawn payload must be registered on the
  server (`register_type::<T>()`), or it is rejected by name. `Reflect` alone is enough - no serde derives -
  and a payload can only carry components, not resources.
- **`SmartObjects` cannot cross the boundary.** It holds refcounted handles, so "this is an agent using
  set X" has to be a plain component that server-side glue translates. See `attach_smart_objects`.
- **Add `BasicReflectTypemarkersPlugin`.** Without it, marker types for basic Rust types are unregistered
  and every context entry is silently dropped at encode time - which looks like an empty context.
- **Register host action ids.** `ActionChosen` carries *your* id for the Action, so every pickable key
  needs a pairing (`register_host_action_id` / `cranium_register_host_action_u64`). Without it the decision
  still happens; the message is simply never sent.
- **Wait for `CraniumStarted` before talking.** A server living in another thread has no other way to
  announce that its channels exist. Poll with a real deadline, as `await_server_start` does.
- **Release payloads.** Read `ptr`/`len`, decode, then release the handle. `Payloads still held by
  Cranium: 0` at the end of the run is the example checking its own homework. Error text is a payload
  too (`format == 0xFFFF`), so the same call releases it - this example asks for a deliberately invalid
  spawn to show that path, and `print_text` shows the read-then-release pattern.

## Running it

```
cargo run --example ai_server_with_actions
```

No DLL needs to be built or loaded first: the server is linked in as a library, which is the whole point of
the fork. Expect `Cranium ABI version 1.`, the negotiation, the rejected spawn with its error text, the two
spawn confirmations, a `demo::Approach` log line, the `ActionChosen` message with its JSON payload,
`Payloads still held by Cranium: 0`, and a clean exit.
