# AGENTS.md — Cranium (`cranium`)

> Working notes for coding agents and future contributors. This file exists so that
> nobody has to re-derive the architecture from scratch. It is descriptive, not a
> spec: when this file and the source disagree, **the source wins** — then fix this file.

Verified against the working tree on top of commit `8e50ce3` (branch
`feature/pluginize-actiontrackers`), v0.4.0, July 2025→Nov 2026 vintage. Bevy `0.20`,
edition 2024.

---

## 0. TL;DR

- `Cranium` is an **advanced game-AI** library, built on Bevy ECS but usable outside it.
  Its primary algorithm is **utility AI ("Infinite Axis Utility System")** — the AI scores
  candidate `Action`s and picks the highest — but IAUS is the core, *not* the boundary of the
  library. GOAP planners and similar paradigms are expected to land alongside it as sidecars.
- **6 crates**: `cranium` (umbrella) → `cranium-core` (engine) + `cranium-bevy-plugin`,
  `-actionset-loader`, `-api` (AI-Server/FFI), `-ffi` (shared FFI types), `-test-plugin`.
- The hot path is `crates/core/src/decision_loop.rs::decision_engine`. Read that first.
- Two integration modes: **Native AI** (`CraniumPlugin` inside your app) and **AI Server**
  (separate app + C DLL/`cdylib`, so non-Rust hosts can use it).
- `_localdocs/` is the author's private journal (**gitignored**) and contains the most
  honest statement of intent and TODO state in the project. Read it, don't commit to it.
- There is also a **Knowledge Base** copy of this project somewhere; it is known to go
  stale in places. **Trust the working tree over the KB.**

---

## 1. What this project is

An opinionated, modular, `no_std`-friendly (given `alloc`), data-driven Rust library for
advanced game AI. It is in part a port of the author's earlier AI library in another
language, which ended up needing a GOAP planner for the rare cases utility scoring could
not express — hence the deliberate framing. **Treat IAUS Utility as the primary algorithm,
not as the limit of what belongs here.** New AI machinery (GOAP planners being the named
next candidate) is meant to plug in as an additive sidecar around the same registries and
schedule stages, rather than replacing the decision loop.

Actions, their contexts (targets), the Considerations that score them, and the Curves that
shape those scores are all identified by **string keys** and resolved at runtime from
registries, so AI definitions can live in JSON/YAML/RON/TOML assets edited by designers and
modders without recompiling.

Core loop, in the author's words: gather candidate Actions → score each → pick highest →
dispatch to user code. The user's game code is reached through registered `ActionHandler`
callbacks, so Cranium never dictates how movement/combat is implemented.

Authoritative prose docs already in-repo: `README.md` (long, includes a full walkthrough),
`GLOSSARY.md` (concept definitions, read this for vocabulary), `MODULES.md` (crate summaries).
`README.md` is also `#![doc = include_str!]`'d as the crate docs, but **`doctest = false`**
in the root `Cargo.toml`, so its code samples are *not* compile-checked and do drift.

---

## 2. Environment & verified commands

Platform here: Windows 10, Git-Bash-ish shell (coreutils emulation) on PowerShell.
Toolchain: `cargo`/`rustc` 1.98.1. `test_config.toml` pins lld/clang linkers.

```sh
cargo check --workspace --all-targets     # fast feedback; ~1s warm, long cold. Exit 0, warnings only.
cargo test -p cranium-core --lib          # 37 tests: ReflectMap + persistence + action lifecycle + request queue. All pass.
cargo test -p cranium-core -p cranium-ffi -p cranium-api --all-features  # 84 tests. All pass.
cargo build -p cranium-api                # REQUIRED to produce cranium_api.dll/.so for the AI-Server example
cargo run --example e2e                   # end-to-end native-AI demo; exits on its own (~10s trailing sleep)
cargo run --example ai_server             # AI-Server demo (transport only); ~3 min by design (heartbeat timeout)
cargo run --example ai_server_with_actions # AI-Server demo with a real ActionSet; exits in ~2s, no DLL needed
```

Full CI recipe (`.github/workflows/rust.yml`), which is *not* the same as local `cargo test`:

```sh
cargo build --workspace --verbose
cargo build -p cranium-api --verbose      # separate step: normal build does not emit the cdylib
RUSTFLAGS="-L target/debug -L target/debug/deps" \
  cargo test --workspace --verbose --no-fail-fast --config ./test_config.toml
```

The `RUSTFLAGS` are load-bearing: `examples/ai_server/ai_server.rs` has `#[link(name = ...)]`
against the built `cranium_api` dylib, so a bare `cargo test --workspace` can fail to link.

Practical notes:
- **Cold builds are slow** (a full Bevy debug build; the core test binary took ~10 min cold
  here). Don't assume a hang — poll the process. Warm `cargo check` is ~1s.
- `cargo clippy` is *installed* in CI but never actually run. `rustfmt` is default-style
  (no `rustfmt.toml` in repo).
- The shell mangles ANSI: `ls -la` and `git log` emit escape codes. Prefer
  `git --no-pager ...`, and prefer tool-level file listing / a small Python script over
  shell globbing when you need a file inventory.
- CI only triggers on `master` pushes/PRs. Local feature-flag combinations are *not*
  exhaustively checked anywhere; a change that compiles on default features may break
  `--no-default-features`.

---

## 3. Repository layout

```
Cargo.toml                 workspace root + `cranium` umbrella crate + feature matrix + [[example]]s
test_config.toml           CARGO config (linker flags) — not a Cranium config, despite the name
README.md GLOSSARY.md MODULES.md LICENSE.md
src/lib.rs                 umbrella re-exports + `prelude`
examples/e2e/e2e.rs        native-AI end-to-end demo (Tracker-backed ticking action)
examples/ai_server/        AI-Server demo, SCOPE = transport only: raw `extern "C"` bindings, no rlib shortcuts
examples/ai_server_with_actions/
                           AI-Server demo, SCOPE = the full loop (ActionSet -> decision -> ActionChosen +
                           decoded Context payload). Links Cranium in-process (registrations are Rust).
                           Examples that outgrow their scope get forked, not extended.
crates/…                   the six crates below
_localdocs/                GITIGNORED journal: _notes.txt, _todos.txt, strategic_checklist.txt,
                           0.3.0-release-notes.txt, file_reference.txt (stale — predates refactors)
```

### `crates/core/` — the engine (`cranium-core`, `#![no_std]` + `alloc`)

| File | Contents |
|---|---|
| `lib.rs` | module list only. `brain` and `senses` are **commented out** (`senses.rs` still on disk, orphaned); `memories` is in the tree. Re-exports `bevy` itself as `cranium::bevy`. |
| `decision_loop.rs` | **the engine.** `decision_engine()` + `run_decision_for_request()`, `consideration_adjustment()`, `DecisionEngineConfig`, dispatch bridges. |
| `actions.rs` | `Action`, `ScoredAction`, `ActionTemplate`, `ActionPickCallback`, `ActionHandlerKeyToSystemMap`, `ActionHandlerPlugin`, `ActionTriggerEvent` guardrail trait. |
| `actionset.rs` | `ActionSet` (runtime, `Arc`'d templates) ⇄ `ActionSetRaw` (serde mirror, `serde(from/into)`). |
| `considerations.rs` | `ConsiderationData` (per-action spec), `ConsiderationInputs/Outputs`, `ConsiderationSystem` trait, registry + `register_consideration`, reinit. |
| `context_fetchers.rs` | mirror of the above for CFs: `ContextFetcherInputs/Outputs`, registry, reinit. |
| `context.rs` | `Context` = `{ map: ReflectMap }`. Doc comment is the best explanation of the "nouns" idea. |
| `curves.rs` | ~1100 lines. `UtilityCurve` trait (`sample_safe`), combinators, all Bevy `math::curve` impls, `SupportedUtilityCurve`, name resolution, `UtilityCurveRegistry`. |
| `reflectmap/` | `ReflectMap` — heterogeneously-typed hashmap. `runtime.rs` (type + trait), `registry.rs`, `markers/` (built-ins, opt-in generic markers, plugin), `persistence/` (capture/rehydrate, feature-gated). |
| `action_runtime.rs` | `ActionTracker*` component bundle, spawn/despawn observers, `ActionTrackerSpawnConfig(+Builder)`, `UserDefaultActionTrackerSpawnConfig`, `TickBasedActionTrackerPlugin`. |
| `action_state.rs` | `ActionState` enum + transitions, `AiActionStateChangeRequest` (Message) / `AiActionStateChange` (EntityEvent), `ActionStateUpdatesPlugin`. |
| `events.rs` | `AiActionPickedPayload/Event/Message`, `AiDecisionRequested(+Message)`, `AiActionDispatchToUserCode`, `NoDecisionMessage`, and `AiDecisionRequestsBuffer` (per-tick dedup, bounded deferred ring, selected batch) with its drain/select/maintain systems. |
| `smart_object.rs` | `ActionSetStore` (Resource, name→ActionSet) and `SmartObjects` (Component, list of keys). Design rationale in comments — worth reading. |
| `lods.rs` | LOD levels + `AILevelOfDetail` component. |
| `schedule.rs` | `CraniumSet` stage enum + opaque host-facing `CraniumAiStartupStage`/`CraniumAiUpdateStage`. |
| `reinit.rs` | archetype-generation tracking (`CraniumWorldStructureVersion`, `world_structure_changed`) plus the two helpers every registry refresh goes through: `stamp_world_structure_version()` and `initialize_registered_systems()`. |
| `pawn.rs` | `Pawn(Option<Entity>)`, `PawnRef`. |
| `types.rs` | All type aliases (`CraniumList`, `CraniumKvMap`, `CraniumRwLock`, `ActionScore`, …) + `std`/`nostd` split. **Change container types here, nowhere else.** |
| `identifiers.rs` | `ContextFetcherIdentifier`, `CurveIdentifier`, `ConsiderationIdentifier` newtypes. |
| `thread_safe_wrapper.rs` | `ThreadSafeRef<T>` (private module; re-exported via `types`). |
| `errors.rs` | `NoCurveMatchStrategy(+Config)`, `CurveResolverFn`. |

### Rest of the workspace

- **`crates/bevy_plugin/src/ai_plugin.rs`** — `CraniumPlugin` + `CraniumPluginBuilder`. Composes
  the core plugins, initialises resources, registers messages/observers, wires the schedule,
  and selects exactly one dispatch backend. Default = ActionTracker backend.
- **`crates/actionset_loader/src/loader.rs`** — `ActionSetLoaderBackend` trait + one impl per
  format (json/toml/yaml/ron/cbor/msgpack/postcard), generic `ActionSetLoader<B>: AssetLoader`,
  `ActionSetAssetPlugin<B>`, and `LoadActionSetRequest` / `ActionSetLoaded` /
  `ActionSetLoadingTimeout` events with a 2s timeout poll in `First`.
  `test_assets/simpleagent.{json,ron,yaml}` are the canonical serialized-format examples.
- **`crates/cranium_api/`** — AI-Server mode. Every C entry point returns `ApiStatus`
  (`Ok`/`NotStarted`/`ChannelClosed`/`InvalidArgument`/`QueueFull`) rather than `bool`, because a host
  has to tell "not up yet, retry" from "gone, restart". Batched calls take a borrowed
  `const T* + count` (Cranium never frees the host's array) and report how many items they accepted
  through an out-parameter. Sends never block: a full queue is `QueueFull` and the message is dropped.
  - `api.rs`: `create_app`/`configure_for_autorun`/`create_and_autorun`, `request_spawn(_batch)`,
    `request_despawn(_batch)`, `request_decision`, `shutdown`, `write_ping`, `await_message`,
    and the `#[unsafe(no_mangle)] extern "C"` exports. A macro generates the
    `_u64/_u32/_i64/_i32` variants of each.
  - `channels.rs`: `IN_CHANNEL`/`OUT_CHANNEL` `OnceLock`s, `ApiInputChannel`/`ApiOutputChannel`
    resources, `process_input_messages`, `HostActionIdMap`, decision output/failure handlers,
    clog detection, `BlobSweepSchedule` (payload backstop: 60 s deadline, checked every 10 s).
  - `spawn.rs`: host-Id→Entity upsert/despawn pipelines. **Components arrive as JSON and are
    deserialized through the Bevy `AppTypeRegistry`** using code lifted from Bevy's BRP
    (`TypedReflectDeserializer` + `insert_reflect`). Same host id ⇒ update, else spawn.
  - `heartbeat.rs`: `AutoRunHeartbeatPlugin`; server self-terminates if the host goes quiet.
  - `plugin.rs`: `ApiChannelsPlugin<I>`; wires all of the above into an App.
- **`crates/cranium_ffi/`** — `ApiInMsg`, `ApiOutMsg` (`repr(C)`), `StagedApiOutMsg` (pre-FFI),
  `EntityOperation`, `FFIOption<T>`, `FFIRawString`, `HostIdType`/`TrivialHostIdType`/
  `NativeHostIdType`, `HostMapped<T>` component. `ffi_trait.rs` for reading FFI input safely.
  `blob.rs` is the `BlobStore` that keeps every outbound payload alive (contexts *and* text);
  `context.rs` holds the wire types (`FfiBlob`, `BlobHandle`, `ContextFormat`, `BLOB_FORMAT_TEXT`,
  `CRANIUM_API_VERSION`).
- **`crates/test_plugin/`** — `CraniumTestPlugin`: MinimalPlugins + 200ms loop + exit-on-finish
  (`DespawnedAnyActionTrackers` + `exit_on_finish_all_tasks`). For the library's own tests.

---

## 4. Runtime architecture (what happens each tick)

Everything is ordered by `schedule::CraniumSet` inside `FixedUpdate`:
`Preflights → Request → Process → Dispatch → Maintain` (plus `AiInit` in `Startup`).
Hosts are only supposed to order against the opaque wrapper sets.

1. **Preflights** — `reinit_cf_queries` / `reinit_consideration_queries` call
   `System::initialize(world)` on every registered CF/Consideration, gated by
   `reinit::world_structure_changed` (compares `world.archetypes().generation()` to
   `CraniumWorldStructureVersion`). This is what keeps cached query state valid as
   archetypes are created.
2. **Request** — `drain_decision_requests_into_buffer` moves `AiDecisionRequestedMessage`s
   into `AiDecisionRequestsBuffer`, **deduplicating on `(Entity, Pawn)`** within a tick, and
   stamps `LastAiDecisionRequested`. `select_decision_batch` then fills the tick's `batch`:
   up to `DecisionEngineConfig`'s per-tick budget out of the fresh requests first, then out of
   the deferred backlog, skipping backlog entries the batch already accounts for (they cost no
   budget). (The `AiDecisionRequested` EntityEvent is only a compat bridge:
   `bridge_decision_request_event`.)
3. **Process** — `decision_loop::decision_engine`. Reads `AiDecisionRequestsBuffer.batch` and
   holds no `MessageReader` of its own, so the dedup above is the only intake. Takes
   `&World` + `ParallelCommands`, and
   `par_splat_map`s over requests when `ComputeTaskPool` exists, else runs sequentially.
   Per request: verify it's an `AIController` → check LOD (`is_inactive`) → read `Pawn` →
   gather `SmartObjects.actionset_refs` → `ActionSetStore.map_by_name` → for each template:
   LOD-range filter (`is_within_lod_range`) → run the ContextFetcher → for each Context score
   each Consideration with earl-outs (score 0 ⇒ drop context; score below current best ⇒ drop),
   rescale raw→unit via `min`/`max`, `curve.sample_safe`, multiply into running product, then
   `consideration_adjustment()` (Dave Mark/Mike Lewis multi-Consideration compensation),
   ×`priority`, keep global best. Emits `AiActionPickedEvent` and/or `AiActionPickedMessage`,
   or `NoDecisionMessage` on any failure path.
4. **Dispatch** — one of three **mutually exclusive** backends (see landmines):
   simple-observer, simple-message, or ActionTracker (default). All end in
   `handle_dispatch_to_user_actions`, which resolves `action_key` → `ActionPickCallback` and
   calls it with `(ai, Option<pawn>, ctx)` + `Commands`.
5. **Maintain** — `maintain_decision_requests_buffer` carries anything the tick's budget did
   not reach into the deferred ring (evicting the oldest entries once it is full) and clears
   `batch`; `actiontracker_done_cleanup_system` despawns terminal trackers.

`decision_engine` and `maintain_decision_requests_buffer` are gated on
`events::has_pending_decision_work` — "something is queued", not `resource_changed`: a tick that
brings in no new requests can still have a backlog worth working through.

Scoring model, for the record: `ActionScore` is `f32`; Consideration scores live on `[0,1]`;
an Action's score is the product of its Consideration scores (clamped at 0 ⇒ eliminated),
then the compensation bonus, then ×`priority`. Priority therefore acts as a *ceiling*:
priority 1 can never score above 1.0, which is what makes the early-out in the loop sound.

---

## 5. Core data model

- **`Context`** — `{ map: ReflectMap }`. A `ReflectMap` is `HashMap<(type_marker, slot_key),
  Box<dyn Reflect>>`; the two-part key means one slot name can hold *union variants* under
  different markers. Access with turbofish: `ctx.map.get::<EntityMarker>("targ".into())`.
  New storable types need a `ReflectMapTypeMarker` impl (`type Value`, `const NAME`) and
  `app.register_map_marker::<M>()`.
- **`ActionTemplate`** — `{ name, context_fetcher_name, considerations: Vec<ConsiderationData>,
  priority, action_key, lod_min, lod_max }`. `Eq`/`Hash` are **only** `(name, action_key)`.
- **`ActionSet`/`ActionSetRaw`** — bundles of templates; the only serde-able form is `Raw`.
  Serde field renames matter for the asset format: `context_fetcher_name` ⇒ `context_fetcher`,
  `consideration_name` ⇒ `consideration`, `curve_name` ⇒ `curve`.
- **`ConsiderationData`** — `{ consideration_name, curve_name, min, max }`.
- **`SmartObjects`** (Component) holds `Arc`'d *keys* into **`ActionSetStore`** (Resource) —
  never the sets themselves, because sets are hot-reloadable assets.
- **`Pawn`** (Component) links an `AIController` entity to what it drives.

---

## 6. Extension points (the four things users register)

```rust
app.register_context_fetcher(fn, "mycode::cf");
app.register_consideration(fn, "mycode::cons");
app.register_action_handler(fn, "mycode::action_key");
app.register_utility_curve(curve, "mycode::curve");
app.register_map_marker::<MyMarker>();
```

- CFs/Considerations are **read-only Bevy systems** with a mandatory `In<…>` first param
  (`ContextFetcherInputs` = `(AiEntity, Option<PawnEntity>)`,
  `ConsiderationInputs` = `(AiEntity, Option<PawnEntity>, ActionContextRef)`).
- CFs return `ContextFetcherOutputs` (a list of `ThreadSafeRef<Context>`);
  Considerations return `Option<ActionScore>` where `None` = "nonfatal, treat as 0".
- ActionHandlers are plain `FnMut((ai, pawn, ctx), Commands)` wrapped in `ActionPickCallback`
  and stored in a `Resource` registry — *not* systems.  Reason (from the journal): Bevy events
  require `Sized`, so you cannot build a type-erased per-action trigger; boxed `FnMut`
  callbacks sidestep the whole problem.
- Namespacing keys (`"mycode::"`) is convention, not enforcement. Collisions warn and the
  **last registration wins** everywhere.

---

## 7. Conventions to match when editing

- 4-space indent, CRLF line endings, no tabs, file ends with a newline.
- **Every** file opens with the MPL-2.0 comment header, byte-exact — note the trailing space
  on each line, including the `/* ` opener. Copy it from any existing file rather than
  retyping it. Two placement rules are in use, and the split is consistent:
  - file opens with a `//!` module doc → header sits directly against the doc, no blank line;
  - file opens with code (`use …`, `pub mod …`) → one blank line after the header.
- All crates are `#![no_std]`; reach for `bevy::platform::prelude::*` / `bevy::platform::sync`
  and the `CraniumList`/`CraniumKvMap`/`CraniumRwLock` aliases rather than `std::`.
- Every log call is individually feature-gated:
  `#[cfg(feature = "logging")] bevy::log::debug!(...)`.
- **Redundant struct field init is deliberate house style**: `Self { name: name, min: min, … }`.
  Don't "modernise" it into shorthand in diffs.
- Doc comments carry the *why* (long rationale paragraphs, `NOTE:` / `SAFETY:` / `TODO:`
  markers, lowercase `todo:` inline). Comments explain design tradeoffs, not mechanics.
  When changing behaviour, update the doc comment in the same hunk.
- Unsafe is used sparingly and always with a `// SAFETY:` justification
  (e.g. `world.as_unsafe_world_cell()` in reinit, `CStr::from_ptr` in FFI ingress).
- Public API surface should stay Dyn-safe-friendly and `no_std`-compatible; the library
  reserves the right to swap backing types behind the aliases in `types.rs`.
- Semver: pre-1.0, so interfaces move. Comments explicitly flag which interface changes
  would be considered breaking.

---

## 8. Landmines & known sharp edges

Verified observations — treat as the "don't step here" list:

1. **No `Context` crosses the ABI — it is serialized instead.** `StagedApiOutMsg::ActionChosen`
   carries a `BlobHandle`, not a `Context`: the decision handler is the last place holding the
   marker registry, type registry and host-id registry together, so it encodes there
   (`cranium_api::context_payload`) and stores the bytes in `cranium-ffi`'s generational
   `BlobStore`. The host reads them with the blob accessors and must `cranium_blob_release`
   them. Consequence for maintainers: `Context` is a `ReflectMap` containing a `HashMap`, so
   nothing about it is FFI-shaped and no attribute can make it so.
2. **One server per process at a time, but servers are restartable.** The channel pair lives in
   a `Mutex<Option<Channels>>` (`cranium_api::channels`), published by `ApiChannelsPlugin` and
   released by `autorun` once `app.run()` returns. Building a second app while the first is still
   registered panics on purpose; building one after a shutdown is supported, and is why the channel
   state is resettable rather than a `OnceLock`. A host driving `_tick_world` itself never reaches
   `autorun`, so it never releases the channels - that path is one server per process.
3. **`CraniumPlugin` does NOT add `BasicReflectTypemarkersPlugin`.** The built-in markers
   (`Cranium*Marker` for ints/floats/bool/`()`/`String`/`Cow<str>`/`Entity`) plus
   `CraniumKvMapMarker<K,V>` opt-ins must be registered by the app itself, or `ReflectMap`
   persistence will fail to rehydrate. `e2e.rs` shows the pattern.
4. **`EntityMarker` is registered by default, and is a persistence footgun.** `ReflectMap`s
   can be serialized and deserialized, but an `Entity` handle stored in one will not mean the
   same thing after a reload (if it resolves at all). Prefer your own application-level ID
   type for any slot you intend to save.
5. **Dispatch backends are mutually exclusive.** `CraniumPluginBuilder::build()` returns
   `Err(MutuallyExclusiveConfigOptions)` if >1 is enabled, and only *warns* if 0 are enabled
   (fine if you have custom dispatch, otherwise Cranium burns CPU and never calls you).
6. **`NoDecisionMessage.comment` must be a NUL-terminated `&'static str`** (literally ends in
   `\0`); it's handed to FFI. Same for error strings queued toward `ApiOutMsg`. Missing NULs
   are a panic/soundness hazard, not a cosmetic bug.
7. **`decision_engine` takes `&World`**, so it cannot hold a `MessageReader` (readers need
   `&mut`). That's why requests are drained into `AiDecisionRequestsBuffer` in a separate
   system. And the whole engine is gated on
   `run_if(resource_changed::<LastAiDecisionRequested>)` — touch that resource or nothing runs.
8. **Query reinit is mandatory, and a refresh must leave the registries fresh.** Systems are
   stored as `Arc<RwLock<dyn …>>` and are unusable until `initialize()`d - running one that never
   was panics with "System's state was not found". Both registries (`context_fetchers.rs`,
   `considerations.rs`) delegate to `reinit::initialize_registered_systems()`, which stamps the
   archetype generation *before* the refresh (a refresh that panics halfway must not be re-entered
   on the next tick) and *again after* it. The second stamp is not decoration: initializing a System
   registers the components its queries name, which can create archetypes, so stamping only
   beforehand leaves the World looking stale the instant the refresh ends - and every app then pays
   a second full pass on its first fixed tick. `crates/core/tests/registry_reinit.rs` pins both
   halves.
9. **Feature forwarding from the umbrella is per-flag, not automatic.** A root feature names
   the sub-crate flag it wants; `cranium-bevy-plugin` gets `logging`, `std`, `nostd_support`,
   `ai_server`, `hysteresis`, `traces` and the format passthroughs that way, and `ai_server`
   does reach `cranium-bevy-plugin/ai_server`, so the `RemotePlugin` branch in `ai_plugin.rs`
   is reachable from the umbrella crate. What is still uneven:
   
   - `cranium-bevy-plugin` is depended on with **default features on**, so its `std` is always
     selected even when the umbrella asks for `nostd_support`; the `no_std` story leaks here.
   - The root **dev**-dependency forces `cranium-core/nostd_support`, and `types.rs` lets
     `nostd_support` win over `std` when both are on, so `cargo test --workspace` exercises the
     `no_std` aliases while single-crate runs exercise the `std` ones. The two lanes do not
     test the same code.
10. **`_localdocs/` is gitignored** — journal entries will not appear in PRs. Don't put
    anything load-bearing there; put it in `README`/`GLOSSARY`/this file instead.
11. `file_reference.txt` in `_localdocs` is stale (describes `arg_values.rs`,
    `utility_concepts.rs`, `type_registry.rs` — none of which still exist).
12. `examples/e2e` deliberately sleeps 10s before exiting so one-off terminal users can read
    the logs. That's not a hang.
13. `senses.rs` exists but is not in the module tree; `senses`/`brain` are planned. `memories`
    is in the tree as a data structure, with no systems or plugin wiring yet.
14. **`SmartObjects` cannot arrive in a spawn payload.** It wraps `ThreadSafeRef` (`Arc`), which has no
    `ReflectDeserialize`, so a host declaring "this is an agent" needs a plain component that
    server-side glue (`On<Add, T>` observer) turns into `SmartObjects`. Verified: reflect-only structs
    (`#[derive(Component, Reflect)]` + `#[reflect(Component)]`, all primitive fields) DO deserialize
    from a spawn payload — no serde derives required.
15. **`ActionChosen` is unreachable unless the host registers action ids.** `decision_output_handler`
    bails when `HostActionIdMap` has no entry for the picked key, and nothing populated that map until
    `ApiInMsg::RegisterHostActionId` is received. Rust hosts call
    `cranium_api::register_host_action_id`; C hosts call `cranium_register_host_action_{u64,u32,i64,i32}`.
16. **`request_spawn`, `register_host_action_id` and friends return `true` even when `IN_CHANNEL` is
    unset** (`.is_none()` on a flattened `Option`) — a pre-existing wart. `write_context_ffi_preferences`
    is the one that reports `false` honestly. Do not use these return values as a "server is up" signal.
17. **In-process hosts must poll for `ApiOutMsg::CraniumStarted` with a real deadline.** A server on
    another thread has no other way to announce that its channels exist, and
    `try_get_message_with_timeout` returns `None` *immediately* (not after the timeout) while
    `OUT_CHANNEL` is unset — a naive poll loop spins and exits in microseconds, killing the server
    thread mid-`create_app()`.
18. **Blob handles are `(claim << CLAIM_BITS) | slot_index`.** The index half is a slot number and
    is reused constantly; the claim half is a tag from one store-wide counter, so no two issuances
    share a tag. Slots are recycled through a free list, so the index space tracks *peak concurrent*
    payloads rather than total allocations. Because a tag names exactly one issuance, `resolve` is an
    identity check: a handle from any earlier occupant of a recycled slot fails it. `CLAIM_BITS` is 44
    (20 index bits, ~1.05e6 concurrent payloads; ~1.8e13 claims before the counter comes round again,
    i.e. decades at any plausible rate) and is a plain const - the counter is a `u64`, so nothing else
    assumes a width. **Nothing invalidates in bulk:** a handle dies only when it is released or when
    the backstop sweeps its payload, so a freshly minted handle can never be collateral damage of
    another claim. The slot table is a `Vec` grown on demand to peak concurrency; `BlobStore::reserve(n)`
    preallocates it for `n` concurrent payloads (56 B/slot) when steady-state reallocation is not wanted.
    The layout is internal: hosts still see an opaque `u64`.
19. **Outbound text is a payload too.** `NoActionChosen.comment`, `EntitySpawnError` and
    `EntityDespawnError` carry an `FfiBlob` with `format == BLOB_FORMAT_TEXT` (`0xFFFF`). Those bytes
    are NUL-terminated for `%s` convenience, but `len` excludes the terminator. There is exactly one
    lifetime rule for everything Cranium hands out - release the handle - and payloads are independent
    of each other, including across messages that share a `RequestKey`. `Display for ApiOutMsg` reads
    through the store and renders `<released>` for a dead payload.
20. **`serde(from/into)` belongs on the runtime type only.** `ActionSet` derives
    `Serialize`/`Deserialize` by converting to and from `ActionSetRaw`; the mirror itself derives
    plain `Serialize`/`Deserialize`. Putting the `serde(from = "ActionSetRaw", into = "ActionSetRaw")`
    attribute on `ActionSetRaw` as well - which the two identical `cfg_attr` blocks invite - makes each
    derive call itself, and a self-referential `Deserialize` is an infinite recursion rather than a
    compile error. It surfaces as `STATUS_STACK_OVERFLOW` on whatever thread ran the loader, which
    points at the loader rather than at the conversion.
21. **`ActionSetRaw` is `serde(rename = "ActionSet")`.** RON checks the struct name it reads against
    the one the deserializer asked for, so without the rename every `.ron` ActionSet would have to be
    written as `ActionSetRaw(...)` - the internal bridge type leaking into the file format.
22. **`BlobStore` is a process-wide singleton.** Tests that mutate it must hold
    `cranium_ffi::blob::test_store_guard()` (shared crate-wide, `#[cfg(test)]`) or they clear each
    other's fixtures under the parallel runner. `Entry::len` is *not* always `bytes.len()` (text keeps
    a NUL past the payload) - slice with `len` or the terminator leaks into the host's data.
23. **A Bevy requirement is a single minor, never a range.** `bevy = ">=0.19, <0.21"` does not
    mean "works with both": `0.19` and `0.20` are semver-incompatible, so the range describes two
    worlds Cargo cannot unify, and a downstream pin can push it into linking both at once (two
    `bevy_ecs`, two `Entity` types, plugins registered twice). Compatibility is expressed by
    Cranium's own version number - §11 has the release-line table, the bump checklist and the
    observed `0.19` → `0.20` deltas.

---

## 9. Open work / in-flight threads

From `_localdocs/_notes.txt`, `_todos.txt`, `strategic_checklist.txt` plus branch state:

- **Bevy version-matrix management** (long term, no decision yet). A Bevy bump currently means
  editing seven manifests and forking a maintenance branch. §11 lists the options that would
  collapse that to a single manifest, and the one that looks attractive but is not viable.
- **Content identity: `pack:action` ids** (implemented). `ActionTemplate` carries an `ActionId`;
  `name` stays prose and `action_key` keeps naming the Rust handler, unscoped on purpose because
  it names code rather than content. Authored ids are validated on parse, and content that
  predates them derives one from its name in the raw bridge, so existing ActionSets load
  unchanged and land in `Unscoped`. The picked payload carries the id; `AiActionDispatchToUserCode`
  and the tracker's stored `Action` do not yet.
- **Registration tiers, inferred from the key shape** (implemented). Every registration is
  adjudicated against a `KeyClaims` ledger before it inserts, so the loser is named in the log
  instead of silently ejecting the winner. `pack:thing` claims `Pack` at a defaulted priority and
  a bare key claims `Unscoped`; `Builtin` is only ever claimed explicitly. Priority decides
  between Packs, equal priorities break lexically by Pack id so the winner does not depend on
  registration order, and two `Unscoped` claims stay last-write-wins. Curves keep their
  reserved-builtin early return ahead of the ledger.
- **Authoring pipeline: validate, version, manifest, schema** (all four built; only the
  untyped-layer migration is left). Load is parse-only today - one error per file, first failure
  wins, a bad pack half-applies - and registration is last-write-wins across async loads, so two
  mods defining one key resolve nondeterministically. Built: the validator described below, which
  emits aggregated diagnostics with "did you mean" against the live registries;
  `ActionSetManifest`, which pins each committed set by content for save pinning; and a JSON
  Schema generated from the raw types (below). Still to build: asset migration at the untyped
  (`Value`) layer rather than after typed parse, which is the same additive-only trap this file
  records for saves.
- **Hysteresis and perseveration as stock considerations** (implemented; host-driven). The
  substrate is an `ActionHistory` component on the AI entity: a bounded ring of
  `{ ActionId, ContextFingerprint, tick, outcome }`. It is publicly push-able, so a host that
  owns dispatch stays the single writer: core attaches nothing, records nothing, and leaves
  clearing to the host, which calls `clear()` on tier promotion and after a load so a reloaded AI
  has no incumbent and earns no unearned boost. Two stock considerations read it:
  `incumbent_affinity` (1.0 on a context match, `1 - margin` otherwise) for thrash, and
  `recency_penalty` (0.0 on a recent failure, and on a completed Action unless it is
  `repeatable`) for perseveration. Both
  **attenuate inside the fold and never touch `priority`**: priority is a static field on an
  `Arc`-shared template, so a boost is per-template rather than per-AI and is applied after the
  intra-template context pruner (`decision_loop.rs:823` vs `:855`). Windows count Cranium ticks
  (speed-invariant: host speed changes ticks per second, not tick length), and both predicates
  key on the full Action identity - `ActionId` + context - never on the template.
  Implemented in `hysteresis.rs`: the `ActionHistory` component plus `incumbent_affinity` and
  `recency_penalty`, registered by `HysteresisPlugin` under `cranium:incumbent_affinity` and
  `cranium:recency_penalty` and windowed in Cranium ticks by `HysteresisClock`, which the plugin
  advances in `FixedUpdate`. `CraniumPlugin` installs it when the `hysteresis` feature is on,
  which it is by default; turn that off to keep the two stock considerations out of the
  registry. Installing the plugin does not fill the buffer - a host still pushes outcomes.
  The buffer keeps the Context itself rather than a digest, because a
  `ReflectMap` offers no guaranteed value hash and a key-only hash would conflate two targets
  of the same Action - which is exactly the case hysteresis exists to tell apart.

- **Score traces** (implemented, one gap left). `traces.rs` holds the vocabulary:
  `TraceSubject` and `TraceOutcome` as separate axes so granularity lives on the subject,
  the bounded `TraceSink` drawer (tier first, weight second, so a flood of ceiling skips can
  never evict a scored runner-up), `TraceFocus` (AI mandatory, inclusion sets, decision
  budget) and `DecisionTraces`, the stash. Recording covers the winner, displaced candidates,
  cuts and ceiling skips, plus per-decision counters; `Template` granularity collapses targets
  from real visit counts. The plugin's `traces` feature - reachable from the umbrella as
  `traces`, and implied by `debug` - decides whether the plugin creates the stash at
  all - no resource means the decision loop has nothing to write to and skips the whole path.
  
  
  Covered end to end: `crates/core/tests/decision_trace.rs` drives the real request pipeline
  (drain, select, engine, maintain) in a bare `App` and asserts that a focused AI records a
  winner while an unfocused one records nothing.

- **Time** (`clock.rs`). One clock for the whole library: `CraniumClock`, installed and
  advanced by `CraniumClockPlugin`, once per `FixedUpdate` in `CraniumSet::Preflights`.
  Everything that expires, remembers or forgets measures in ticks; hysteresis and memories
  both read this one resource, so there is no second counter to drift against it.
  
  Installation is `CraniumPlugin` business only. Subsystems call `init_resource::<CraniumClock>()`
  and otherwise assume the clock exists: a leaf plugin that installed the clock plugin itself
  would fight a host that supplies its own, and `CraniumClockPlugin` cannot dedupe on the host
  behalf because Bevy only tolerates a duplicate plugin - it builds it again. (So the plugin
  also keeps a private `ClockInstalled` marker and returns early; without it a second build
  adds a second advance system and the tick rate doubles.)
  
  Ticks are the storage unit because an integer deadline survives a save exactly and a
  decision has to be reproducible. Hosts usually think in seconds: `seconds()` and
  `tick_at_seconds()` convert, `snap_to_tick()` and `snap_to_seconds()` move Cranium time to a
  host reading. Snapping is *absolute* on purpose - deadlines are ticks, so a host that
  restores the clock from the same save as its memories gets deadlines that mean exactly what
  they meant when written. That is the save/load story: persist `tick()` with the memories,
  `snap_to_tick()` on load, and everything ages correctly from there.
  
  `seconds_per_tick` says what a tick is *worth*, and is safe to change at runtime: `seconds()`
  is derived rather than accumulated, so a new ratio re-reads elapsed time and moves no stored
  deadline. That gives two alignment tools: how often ticks elapse (driving the fixed schedule -
  `Time<Virtual>` relative speed - which is what game speed looks like in here), and the ratio
  or a snap for a one-off correction. A host whose own clock runs at a different rate sets the
  ratio once instead of snapping every frame; snaps stay for loads, time skips and debug.
  
  The counter is a `u64` that wraps, and every tick operation is wrapping or saturating, so no
  tick arithmetic can trap: `advance` returns to zero, `deadline_after` saturates, and the
  hysteresis window uses `saturating_sub`. At 60 ticks a second the wrap is around ten billion
  years, so nothing compensates for it - unlike `heartbeat.rs`, which bounds its clock to a wrap
  period because it is comparing wall-clock deltas, where a periodic reset costs nothing.
  A clock that wraps is visible in one place: deadlines written just before it read as
  unexpired just after, which is the same thing as time having been set back.
- **Memory** (implemented: data structure, plugin, sweep pass, persistence).
  plus expiry. Each belief carries an absolute `MemoryDeadline`; writers pass a `MemoryTtl`
  because ticks are the readable unit, so what is stored means the same thing after a reload.
  Every read takes the current `MemoryTick` and treats an expired belief as absent without
  mutating, which is what keeps reads shared and cheap; `sweep_slot` is what physically drops
  things, one marker type at a time because the map stores type-erased values. A `MemorySlot`
  is one belief or a list of them, each entry with its own deadline - a sighting sensor
  replaces the whole list, because it has just looked. `Belief::Sourced` records a
  `MemorySource` - sensor, inference, fabricated or host - and a `Credence` for AIs that want
  provenance, while `Belief::Plain` is what a simple one writes. `Fabricated` is the source
  gameplay verbs produce (slander, illusion), as distinct from `Host`, which is a system
  outside the simulation speaking through the API. Memories are beliefs, not facts: nothing
  verifies them, and an inferred enemy position may be wildly wrong. A `Memory` may hold a
  *weak* link to another it defers to (hivemind): a read that misses locally walks up the
  chain, bounded by `MEMORY_HIVE_DEPTH_LIMIT`, and writes never leave the memory they were
  made on. `MemoryList` is the single alias to change if a small-vector is ever wanted. 20
  unit tests pin the expiry boundaries, per-entry deadlines, hive precedence and fall-through,
  and sweeping.
  
  The ECS half is `MemoryPlugin`: the shared `clock.rs` tick, a sweep
  pass on `MemorySweepInterval` (default 30 ticks, 0 disables), and a `MemorySlotRegistry`
  holding one sweep closure per registered slot type - sweeping is per marker because the map
  stores type-erased values, so something has to name `M` to read a deadline out of it.
  `register_memory_slot::<M>()` is the single call that makes a slot type work end to end
  (marker, concrete type and sweeper); the plugin itself registers nothing, so an app that
  never calls it pays nothing. `CraniumPlugin` installs `MemoryPlugin` unconditionally.
  Persistence is `Memory::save`/`Memory::load` over the existing `capture_map`/`rehydrate_map`:
  deadlines travel inside the values, so a restored belief keeps its expiry, and the hivemind
  link is deliberately not saved - it is re-established by the host when a group is restored.
  `crates/core/tests/memory_plugin.rs` pins the clock rate, the sweep interval, the disabled
  case, and a JSON round trip that keeps per-entry deadlines and provenance.

- **Content validation** (implemented). `validation.rs`
  is asset-free and engine-free: `Severity`, stable `DiagnosticCode` strings, `Diagnostic`,
  `ValidationReport`, `did_you_mean` with a length-scaled edit distance, and
  `validate_action_set` over a `ValidationContext` trait, so a host that is not running Bevy
  can validate its own content through the same entry point.
  
  `validation_assets.rs` (core, behind `actionset_loader`) is the Bevy adapter: it lives in
  core because only core has `bevy` as a direct dependency, and only core has `ActionSet` as
  an `Asset`. `RegistrySnapshot` asks the curve question exactly as the engine does, so
  built-in curves do not false-positive; `ValidationReports` keeps reports, an `AssetId`
  index and a generation counter; `validate_loaded_action_sets` commits only ActionSets that
  pass, so a broken reload leaves the previously committed copy in place.
  
  Cross-asset checks are in. `ClaimLedger` (pure, in `validation.rs`) records which ActionSet
  owns which key, keyed by `ClaimKind`; `validate_claims` reports `E-CONTESTED-KEY` and names
  the current owner rather than letting load order pick the winner silently. The glue claims
  keys only when a set actually commits, and re-claims the committed copy after a rejected
  reload, so a broken file cannot free a key for someone else to take.
  
  `stored_reports_match_a_full_revalidation` pins incremental processing against a full pass:
  after a batch of arrivals, every stored report is compared against one recomputed from the
  asset and the live registries.
  
  `ActionSetManifest` (in `manifest.rs`) pins each committed ActionSet as
  `{ action_set, pack, version, content_hash, action_count }` - keyed by content rather than by
  name, because a name can be retuned between sessions and a pin that accepts that silently is
  worthless. The fingerprint is hand-rolled FNV-1a over a canonical form: `DefaultHasher` is not
  stable across Rust releases, and a pin has to mean the same thing in every shipped build.
  
  Two canonicalisation rules carry the weight. Action order is preserved, because the engine
  keeps the first candidate that beats the running best, so reordering is an authoring change
  with an observable effect. Parameter order is sorted, because the iteration order of a hash map
  is unspecified, and hashing it verbatim would fingerprint identical content differently between
  two runs of the same build. `-0.0` and `0.0` hash alike, every NaN normalises to one pattern,
  and each parameter variant is tagged, so `Int(3)` and `Float(3.0)` are different parameters.
  
  The pin follows the store, not the file: it is written when a set commits, so a rejected reload
  leaves the running content pinned, and removing the asset forgets it. `pack_of` reads the ids
  rather than `ActionSetOrigin`, since the origin is derived once per set from the first scoped id
  and cannot show a set that disagrees with itself. `pack_hash` and `fingerprint` fold entries in
  name order, so neither depends on load order.
  
  Nothing in the library writes the manifest anywhere: choosing a save format is not a concern
  of an AI library. What the library does is say when the manifest moved.
  `ActionSetManifestChanged` is a Bevy `Message` carrying the entry plus whether it was
  `Pinned` or `Forgotten`, so a save writer mirrors the manifest instead of polling it. Over
  FFI the same information is a pull, matching the other request-response channels:
  `ApiInMsg::RequestActionSetManifest` is answered with `ActionSetManifestListed` carrying the
  total, then one `ActionSetManifestEntry` per set - the same shape as the Action-ID
  enumeration, so a host can size its array before the entries arrive. A world without the
  ActionSet loader has no manifest and reports a count of zero.
  
  `ActionSet::version` is the one field the manifest needed from the untyped-layer migration; it
  defaults to 1 when absent, so content authored before it existed still loads and still pins.
  
  `schema` (feature `schema`, needs `schemars`) derives a JSON Schema from the raw types, so an
  editor can validate a pack before the loader ever sees it. The derive reads the same serde
  attributes the loader does, which is what makes the schema describe the file format rather than
  the Rust struct: `context_fetcher`, `consideration` and `curve` appear under their authored
  names, `version` is optional with a default of 1, and `params` is an object of free-form
  `ParamValue`s (untagged, so it reads `"weight": 2.5`). The `params` field needs an explicit
  `schemars(with = ...)` because it serializes through a custom module that schemars cannot
  infer through. The checked-in copy is `crates/core/schema/actionset.schema.json`, written by
  `cargo run -p cranium-core --features schema --example actionset_schema`, and `tests/schema.rs`
  is the regenerate-and-diff job: it fails when the file and the types disagree, and separately
  asserts the wire names, so a dropped serde attribute cannot silently rename a field.
  
  The output is canonicalised in `schema.rs` rather than taken straight from `schemars`, because
  the same types do not produce the same bytes in every build: `schemars` emits keys in
  declaration order when `preserve_order` is on and in sorted order when it is off, and that
  feature can be switched on by any other crate in the dependency graph through unification. A
  checked-in artifact that reorders itself depending on unrelated features is not worth having,
  so every object is written with sorted keys and the tests assert both the determinism and the
  sort. This is not hypothetical - it was caught by running the schema test under `--all-features`
  after it passed under `--features schema`.
  
  Still open: the untyped-layer asset migration.
- **Consideration parameters and action identity** (implemented). `ConsiderationData` carries
  `params`, a named `f32` map authored per Action/Consideration pair and handed to the system
  behind a refcounted pointer, so passing it costs a refcount bump rather than a map copy.
  `ConsiderationInputs` is now
  `(AiEntity, PawnEntityRef, ActionContextRef, ActionTemplateRef, ConsiderationParams)`, so a
  Consideration can tell which Action it is scoring and read what that Action told it to read.
  This breaks every existing Consideration signature - deliberate, and affordable only while
  the interface is still pre-1.0.- **No set-level `common_considerations`** (rejected on purpose, do not re-propose).
  Considerations are authored cheap-to-expensive because the gauntlet breaks on the first
  failing check, so position is a cost model; a set-level list can only prepend (every action
  pays the kit before its own gates) or append (the kit hides behind them), and some actions
  legitimately carry none of it. The real cost of an omitted kit is `consideration_adjustment`,
  which is count-dependent: that belongs to the validator as a diagnostic, not to the engine.
  The natural position for it is last - a ring scan is the cheapest check in the list.
- **C headers for the DLL surface.** `exports/` is empty and CI generates nothing, so a C host
  currently hand-declares the entry points (`examples/ai_server/ai_server.rs` shows the shape).
  cbindgen fits the plain `#[unsafe(no_mangle)] extern "C"` style better than safer-ffi's generator,
  and a regenerate-and-diff CI step would keep the header honest.
- **GOAP planners as a sidecar to IAUS.** This is the stated reason the library is framed as
  general "advanced AI" rather than "a utility-AI library". Not started; expect *new* modules
  wired into the existing registries/schedule, not a rewrite of `decision_loop.rs`.
- Rename `Actions` → `ActionIntents` to separate the concept (journal, Oct 2026).
- Clippy in CI: fails on `not_unsafe_ptr_arg_deref` for the FFI exports (a design question that
  belongs with the C headers) plus ~170 style lints, 52 of them the deliberate field-init style.
- Parallelism and allocation trimming: replace `.clone()`/`.to_owned()` with registry lookups;
  consider `Smallvec` and `triomphe::Arc`.
- OnceCell the non-const curves; a Godot integration crate; a "playable" demo.
- **Re-enable the Senses system(s)** - called out in the 0.3.0 release notes as the next big
  backend feature, and now committed work. Design constraint: perception feeds *facts and
  candidate sourcing* for the host's own advertisement policy (which SmartObjects an AI sees);
  it does not impose a fixed sensory model, and it does not decide which Actions are available.

---

### Known gaps (memory / identity round)

- **Memories have no reader.** `believed` is called only from tests; no ContextFetcher and no
  Consideration touches a `MemoryComponent`, so every registered slot is a write-only sink today.
  The memory-reading ContextFetcher battery is the missing consumer.
- **No C header.** `exports/` is empty: no cbindgen step, no `HOST_INTEGRATION.md`, no CI drift
  check (`_localdocs/plan-4.3-host-surface.md` §4).
- **No outbound `CraniumId` -> host id path.** A stored identity cannot be rendered back to a host.
- **`CraniumHostIdMap` is never populated.** The host-id <-> entity registries remain the live
  relation; the H/E/C loop is documented, not asserted.
- **`CraniumTracked` is not attached at FFI spawn.** The marker is the documented obligation of any
  spawn path that creates entities Cranium cannot recognise by type - it is not enforced.
- **`CraniumIdAllocator` state is not persisted.** `next_index` and the free list are exposed and
  documented, but nothing saves or restores them.
- **No multi-key batch memory writes.** One key naming many entities is supported; many keys is not.
- **No host-facing path to write `MemorySource::Fabricated` beliefs.**
- **Senses are not a component.** Gameplay systems that query the world and produce memories are the
  intended shape; the orphaned `senses.rs` draft has been deleted.
- **GOAP does not exist.** The only `Goal`/`GoalSlot` in the tree is a reflectmap persistence test
  fixture. Low priority, future addition.

### Backlog carried in `_localdocs`

Still open in `_todos.txt` / `strategic_checklist.txt`: gathering SmartObjects from the environment;
parallelising trivially-parallel AI work; replacing clones with resource lookups; tests for
Considerations/ContextFetchers doing world reads; a demo (ideally playable); decision payload as ID
rather than String; DLL integratability; a Godot crate; smallvec and triomphe experiments; namespace
registrations; multiple-AI decisions; `AiActionStateChanges` buffering races; passing SmartObjects
through `AiDecisionRequested`.

## 10. Where to look first

| I need to… | Go to |
|---|---|
| Understand scoring | `decision_loop.rs` (`run_decision_for_request`) + `GLOSSARY.md` |
| Add a built-in Curve | `curves.rs` (`SupportedUtilityCurve` variant → `resolve_curve_from_name` arm) |
| Change the asset format | `actions.rs` (`ActionTemplate` serde renames) + `considerations.rs` (`ConsiderationData`) |
| Debug "my Consideration never runs" | `reinit.rs` / `*_queries` reinit, then `CraniumSet` ordering |
| Debug "nothing got dispatched" | `bevy_plugin/src/ai_plugin.rs` backend selection, then `handle_dispatch_to_user_actions` |
| Touch the DLL surface | `cranium_api/src/api.rs` (exports) + `cranium_ffi/src/types.rs` (wire types) |
| Understand host↔AI entity identity | `cranium_ffi/src/host_id.rs` (`HostMapped`) + `cranium_api/src/channels.rs` (registries) |
| See a working example of everything | `examples/e2e/e2e.rs` |
| Bump the Bevy version | §11 - bevy req in 7 manifests, then `crates/core/src/curves.rs` and `On<...>` triggers |

---

## 11. Bevy compatibility & release lines

**One Bevy minor per Cranium minor, and the Bevy requirement in every manifest is a single minor
(`bevy = "0.20.1"`) - never a range.**

| Bevy | Cranium | Where it lives |
|------|---------|----------------|
| 0.20 | 0.4.x   | this line (current) |
| 0.19 | 0.3.x   | `bevy-0.19` maintenance branch, forked from `8e50ce3` |

Older rows (0.18 <-> 0.2, 0.17 <-> 0.1/0.2) are in `README.md`'s compatibility table, which is the
user-facing statement of the same policy.

### Why a range is the trap

`bevy = ">=0.19, <0.21"` reads like "supports both", but every `0.x` minor is a semver break, so
that requirement describes two worlds Cargo cannot unify. Cargo guarantees at most one version per
*compatible range*, not one version per crate name: when something else in the graph pins `0.19`,
the resolver is free to satisfy Cranium with `0.20` and the app with `0.19`. Both get linked. Then
`Entity`, `EntityRef`, marker bundles and the `Reflect` registry of the two copies are distinct
types, so the boundary error reads as "expected `Entity`, found `Entity`", observers and plugins
register twice, and the schedules run twice.

Reproduction, if it ever needs re-checking: a crate depending on `bevy = "=0.20.0"` and
`bevy_ecs = "=0.19.0"` yields `cargo tree -d` entries for `bevy_ecs`, `bevy_ptr`, `bevy_tasks`,
`bevy_utils`, `bevy_platform`, `bevy_ecs_macros` and `bevy_macro_utils`, each present in both
minors. `cargo tree -d` on this workspace resolves a single `0.20.x` of each.

This library re-exports Bevy (`crates/core/src/lib.rs`: `pub use bevy;`, so `cranium::bevy::...`)
and its public API is *made of* Bevy types. A crate in that position can only be compatible with
one Bevy version at a time - a property of Rust type identity, not a policy choice - so the
compatibility axis has to live in Cranium's version number.

### Cutting a new Bevy line

1. Fork the outgoing line before touching anything: `git branch bevy-0.19 8e50ce3`. The branch
   keeps the old Bevy requirement; patch releases (`v0.3.x`) are tagged from it, never from the
   new line.
2. On the new line, change the Bevy requirement in all seven manifests. Two shapes exist:
   `crates/core` takes the `bevy` umbrella crate (it needs features such as `bevy_animation`);
   everything else takes `bevy_ecs`/`bevy_reflect` directly.
3. `cargo check --workspace --all-targets`, then port what breaks. Expect the breakage to sit
   almost entirely in `crates/core/src/curves.rs` plus `On<...>` observer triggers in tests and
   examples.
4. Bump all seven package versions and every inter-crate requirement, then run both CI lanes:
   `cargo test --workspace` and `cargo test --workspace --all-features`.
5. Add the row to `README.md`'s table.

### Observed deltas, 0.19 -> 0.20

- **Curves moved to their own crate.** `bevy_math` no longer carries them: `bevy::math::curve::*`
  and `bevy::math::Curve` are `bevy::curve::*` and `bevy::curve::Curve` (the `bevy_curve` crate,
  re-exported as `bevy::curve`, behind the `bevy/bevy_curve` feature). This was 30 of 30
  `cranium-core` compile errors - one import line, one `pub use`, and the `impl` paths below it.
- **`Add` became generic.** `bevy_ecs::lifecycle::Add` is `Add<B: Bundle>` rather than a plain
  struct, so an observer trigger is `On<Add<T>>`, not `On<Add, T>`. Two sites here
  (`crates/cranium_api/tests/pipeline.rs`, `examples/ai_server_with_actions`).

Those two changes were the whole port; all 119 tests pass on `0.20`.

### Long-term management (open questions)

- **Centralize the version.** `[workspace.dependencies]` for `bevy`/`bevy_ecs`/`bevy_reflect` and
  `[workspace.package] version` for the crate versions, with members using `bevy.workspace = true`.
  A half-migrated workspace (core on one minor, `cranium-ffi` on another) then becomes structurally
  impossible rather than merely discouraged, and a release edits one manifest instead of seven.
  Caveat to check before adopting: `workspace = true` deps cannot be `optional` per member, which
  matters for `cranium-bevy-plugin`/`cranium-api` being optional in the umbrella crate.
- **Facade module.** `bevy::` is referenced ~190 times across 30 files, all in `crates/core/src`.
  Re-exporting every Bevy item Cranium uses from one internal module would shrink a future bump to
  that module and keep branch cherry-picks small. It is a refactor, not a fix for this release.
- **Not viable: one artefact supporting both minors.** Rename-deps (`bevy_019`, `bevy_020`) plus
  `cfg` would need `#[cfg]` on every public signature (the API *is* Bevy types), and Cargo features
  are additive and cannot be negated downstream, so "both enabled" is a state that can only be
  rejected with `compile_error!`.
