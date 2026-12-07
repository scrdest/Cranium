# Example - AI Server

## Scope

This example covers **the transport, and nothing else**: process/thread setup, the message handshake, 
negotiation, spawns, request/response bookkeeping, settlement and shutdown. It deliberately registers 
no ActionSet, no ContextFetcher, no Consideration and no ActionHandler, so there is nothing here to 
actually decide with - the AI Server starts, is driven, and shuts down cleanly.

That is on purpose: those implementations are Rust systems compiled into the server, so a pure DLL host 
cannot supply them. If you want to see the *whole* loop - an ActionSet being scored and picked, an 
ActionHandler running, and a real `Context` payload arriving on the host side - read 
`examples/ai_server_with_actions` instead. It is the same message contract, with a working AI attached.

Keep the fork-when-it-grows rule in mind: examples that grow past their intended scope get forked 
rather than becoming multi-purpose, so each one keeps demonstrating one thing well.

## What's this?

This example showcases how you can use the "AI Server" deployment style for Cranium. 

While we're using Rust for convenience, the AI Server API is entirely a native dynamic library 
(i.e. a DLL on Windows, an SO for Linux, etc.). You should be able to use it with any language 
or runtime - as long as you can call arbitrary DLLs (or equivalents) from it.

## Why bother?

As a quick recap - "AI Server" means that you run a separate dedicated Bevy app for Cranium. 

This app is entirely self-contained and isolated; it is purely a sandbox for the Cranium AI engine. 
This means it has no access to or knowledge of the context that you're using it in - unless you provide it! 

All it does is sit around, wait for AI decision requests, and when one comes - use the world-state you've 
updated it with most recently to calculate the best course of action.

I'm not selling it very well, huh?

Except all this also means Cranium does not *require* access to your app's guts to operate! 

As long as you have a way of updating Cranium about the relevant bits of state of your application 
via the exposed `cranium_api` methods, you can integrate Cranium's AI engine *anywhere*. 

A Python roguelike? A game in a Lua-based engine? A C++ desktop app? A custom Rust game engine? Embedded? 

Anything goes (as long as you can talk to the API in your environment)!


## The Scenario

We won't be doing anything serious here as this example is mainly meant to showcase the setup required. 

We'll create a Cranium AI Server and do a bit of back-and-forth communication with it, 
then we'll let it gracefully shut down using its heartbeat-timeout functionality.

## Context payloads

When Cranium picks an action it may attach that action's `Context` - the inputs it scored against - 
so your app can act on them. That payload crosses the boundary as **bytes plus a handle**, never as a 
Cranium type, so you do not need Rust (or any Cranium headers) to read it:

1. **Ask what this build can do**, at startup: `cranium_context_formats_supported()` returns a 
   bitmask, and/or `cranium_write_context_ffi_preferences(format, mode)` declares your preference. 
   Cranium answers with `ApiOutMsg::ContextFfiNegotiated`, reporting what it will *actually* send - a 
   format the library was not compiled with falls back rather than failing.

2. **On `ApiOutMsg::ActionChosen`**, `host_context` is a *borrowed* view: read `ptr`/`len` and decode 
   according to `format`. `host_context.is_none()` means no payload was attached (you asked for 
   `ContextFfiMode::None`, or encoding failed) - the decision itself is still valid.

3. **Call `cranium_blob_release(host_context.id)` when you are done.** That is the only obligation. 
   Forgetting it crashes nothing - Cranium sweeps forgotten payloads after about a minute - but you 
   are holding that memory until then. `cranium_blob_sweep(0)` forces it early, e.g. at shutdown, and 
   `cranium_blob_live_count()` answers "did I leak anything?".

4. **Check `cranium_api_version()` against what your bindings were generated for** and refuse to load 
   on a mismatch. This is a DLL: disagreeing about the message layout means silently misreading data, 
   so it is worth a startup check.

The payload is self-describing, so any JSON/CBOR/MessagePack reader works. The envelope is 
`{"version", "format", "dropped", "truncated", "body"}`, and `body` is either a single value (an 
ActionSet that opted into single-valued contexts) or an array of entries, each 
`{"marker", "key", "type_path", "value"}`.

`dropped` counts slots Cranium could not include - an unregistered marker, a value type with no 
serializer, an entity it could not map to one of your ids - so a nonzero value is worth logging rather 
than ignoring. `truncated` means the payload hit its size ceiling and entries were shed.

### Text comes back the same way

Error text - `EntitySpawnError`, `EntityDespawnError`, and the `comment` on `NoActionChosen` - is a
payload too, with `format == 0xFFFF` (`BLOB_FORMAT_TEXT`). Read it the same way and **release it the
same way**; there is no second convention to remember. Two details:

* The bytes are NUL-terminated as a convenience, so a C host can print one with `%s` - but `len` is
  authoritative and does not count the terminator. `printf("%.*s", (int)len, ptr)` is the safe idiom.
* Text is a payload on the same terms as a context: it stays valid until you release it, and once
  released it reads as `<released>` rather than as whatever memory occupies that address. Two messages
  that happen to share a `request_key` own independent payloads.

Text that is never released is swept like a context (about a minute), so a leak costs memory, not
correctness.

### When a payload handle dies

A handle stays readable from the moment you receive it until one of two things happens: you release it,
or Cranium's backstop reclaims it (about a minute after it was created, if you never released it). No
other message, decision or entity operation can invalidate a handle you are holding - not even the
thousandth payload minted a microsecond after yours.

Once the backstop has reclaimed an entry, `cranium_blob_release` returns false and the payload reads as
`<released>`. That is not an error; there is simply nothing left to free.
