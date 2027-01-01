/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! An arena fight, on a 2D grid, driven by Cranium.
//!
//! The point of this binary is to be a worked example rather than a game: the smallest thing that
//! has teams, cover, agents that decide for themselves, and a fight that ends - and then starts a
//! new one. Everything that makes it a game is programmer-art; everything that makes it an
//! example is how the agents come to a decision, and that is what this demo exists to show.
//!
//! Run it with `cargo run -p cranium-demo-arena`, optionally passing arguments:
//!
//! ```text
//! arena [base seed] [round]
//! ```
//!
//! Round N of a run is a pure function of the base seed and N - the seed chain is an LCG, and the
//! dice are reseeded from each round's own seed - so `arena 1234 7` lands on exactly the arena and
//! the spawns that round 7 of `arena 1234` would have had. That is what makes a bug seen in the
//! seventh round reproducible without replaying the first six.
//!
//! What this does *not* pin is the tick-by-tick outcome: the simulation advances on ticks, but
//! several systems still run per frame, so two runs of the same round can diverge even though they
//! start identically. The arena, the spawns and the dice are reproducible; the fight is not.

mod agents;
mod annotate;
mod brain;
mod combat;
mod cover;
mod grid;
mod hive;
mod metrics;
mod movement;
mod render;
mod senses;
mod threat;
mod vision;
mod waypoints;

use bevy::prelude::*;
use cranium_bevy_plugin::CraniumPlugin;
use cranium_core::action_runtime::{ActionTrackerSpawnConfig, TickBasedActionTrackerPlugin, UserDefaultActionTrackerSpawnConfig};
use cranium_core::clock::CraniumClock;
use cranium_core::decision_loop::DecisionEngineConfig;
use cranium_core::events::{AiActionPickedMessage, NoDecisionMessage};
use cranium_core::schedule::CraniumAiUpdateStage;
use cranium_actionset_loader::LoadActionSetRequest;
use cranium_core::smart_object::ActionSetStore;

use agents::{Agent, Health, Position, Team, TeamSetup};


/// The decision engine's configuration, with the one knob the demo cares about taken from the
/// environment.
///
/// `ARENA_DECISION_TASKS`: unset means "whatever the pool decides" (the default), a number caps
/// the decision batch at that many threads, and `1` is the strictly serial evaluation. Separate
/// from the `parallelism` feature on purpose - the feature decides whether the batch *may* be
/// split at all, this decides how finely - and a build without the feature ignores it.
///
/// Nothing here affects the round: the picks are sorted by their message order key, so the same
/// seed plays the same fight whatever the thread count.
fn decision_engine_config() -> DecisionEngineConfig {
    let tasks = std::env::var("ARENA_DECISION_TASKS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok());

    let mut config = DecisionEngineConfig::default();

    config.set_max_decision_tasks(tasks);

    config
}

fn main() {
    // `arena [base seed] [round]`: the round argument exists so a specific arena can be reached
    // directly. Round N is a pure function of the base seed and N, so jumping there reproduces
    // the same arena and the same spawns as playing through to it would.
    let base = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse::<u64>().ok())
        .unwrap_or(0xC0FFEE);

    let round = std::env::args()
        .nth(2)
        .and_then(|argument| argument.parse::<u64>().ok())
        .unwrap_or(0);

    let seed = seed_for_round(base, round);

    // `arena [base] [round] [blue menu file]`: the third argument is the A/B switch. The file is
    // an ActionSet asset that names itself differently from the red team's - the store is keyed
    // by the name inside the file, not by the filename - and only the blues are given it.
    let blue_file = std::env::args().nth(3);

    let blue_menu = blue_file.as_ref().and_then(|file| {
        let path = std::path::Path::new(&asset_root()).join(file);

        actionset_name(&std::fs::read_to_string(&path).ok()?)
    });

    let team_actions = brain::TeamActions {
        teams: [
            brain::ACTIONSET.to_string(),
            blue_menu.unwrap_or_else(|| brain::ACTIONSET.to_string()),
        ],
    };

    let mut app = App::new();

    app.add_plugins(DefaultPlugins
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: window_title(base, round, seed),
                ..default()
            }),
            ..default()
        })
        // Bevy resolves asset paths against the executable directory, so a bare "assets"
        // would look in target/debug/assets. Anchoring to the manifest keeps the demo runnable
        // from `cargo run` and from the binary directly.
        .set(AssetPlugin {
            file_path: asset_root(),
            ..default()
        }))
    // Cranium runs its own schedule from its own plugin; the game systems below are ordinary Bevy
    // systems that happen to read what the AI decided.
    .add_plugins(CraniumPlugin::default())
    // `CraniumPlugin` already installs `HysteresisPlugin`, so the stock anti-thrash considerations
    // are registered and the clock is calibrated. What core cannot do is attach `ActionHistory` or
    // write to it: the host owns dispatch, so the host is the only thing that knows when an
    // Action starts and finishes. `brain::record_decisions` is that writer.
    .add_message::<AiActionPickedMessage>()
    // Cranium reports "nothing was worth doing" by writing this message, so the resource has to
    // exist before the first decision that comes up empty - which, on any arena where an agent
    // starts with no line of sight, is the very first tick.
    .add_message::<NoDecisionMessage>()
    .add_message::<RoundReset>()
    // Every sense reports through this one message, so storage does not grow a branch per sense.
    .add_message::<senses::Perceived>()
    // Picked Actions reach an ActionHandler only through an ActionTracker, and a tracker only
    // dispatches if it was spawned as a ticker. Neither the tracker plugin nor the "use a ticker"
    // default is added by `CraniumPlugin`, so both are wiring the host has to do - without the
    // plugin the AI picks Actions forever and no handler is ever called.
    .add_plugins(TickBasedActionTrackerPlugin)
    .insert_resource(UserDefaultActionTrackerSpawnConfig {
        config: Some(ActionTrackerSpawnConfig::builder().set_use_ticker(true).build()),
    })
    // Replaces the plugin's default config. The only knob here is how much of the decision batch
    // runs at once: `ARENA_DECISION_TASKS=n` caps it at n threads, `=1` makes it strictly serial,
    // unset leaves the pool to choose. It only has any effect in a build with the `parallelism`
    // feature on - without it core locks the loop to one task whatever this says. Ordering of the
    // picks does not depend on it either way: they are sorted by their message order key.
    .insert_resource(decision_engine_config())
    .insert_resource(Seed(seed))
    .insert_resource(RunSeed { base, round })
    .insert_resource(team_actions)
    .insert_resource(BlueMenuFile(blue_file))
    .init_resource::<RoundGuard>()
    .init_resource::<RoundEpoch>()
    .init_resource::<hive::TeamHive>()
    .init_resource::<combat::Tracers>()
    .init_resource::<brain::TurnIdentity>()
    .init_resource::<brain::SliceIdentity>()
    .init_resource::<brain::SearchIdentity>()
    .init_resource::<brain::AdvanceIdentity>()
    .init_resource::<brain::LastPicks>()
    .init_resource::<brain::FlankIntel>()
    .init_resource::<threat::Threat>()
    // Round telemetry. Nothing in the rules reads it; deleting the module loses measurements,
    // not behaviour.
    .init_resource::<metrics::RoundMetrics>()
    .init_resource::<render::ViewConeMaterials>()
    .insert_resource(brain::SearchChaos::seeded(seed))
    .insert_resource(ClearColor(Color::srgb(0.02, 0.02, 0.03)))
    .add_systems(Startup, (calibrate_clock, fix_the_timestep, spawn_first_round))
    // Presentation stays on the frame clock: the window redraws when it redraws, and a round
    // running at sixty-four ticks a second should still move at sixty-four ticks a second.
    .add_systems(Update, begin_first_round)
    .add_systems(Update, (
        render::sync_agent_transforms.run_if(resource_exists::<grid::Arena>),
        render::sync_view_cones.run_if(resource_exists::<grid::Arena>),
        combat::draw_tracers.run_if(resource_exists::<grid::Arena>),
        report_status,
    ))
    // Observation, before Cranium gets a say: what the agent knows has to be current before it
    // decides, or the decision is made on last tick's news.
    .add_systems(
        FixedUpdate,
        (
            // On the tick clock, not the frame clock, because this inserts components onto the
            // agents themselves - and an archetype transition changes the order a query iterates
            // in. Done from `Update` that order depends on which frame the insertion landed on,
            // so two runs of one seed asked the agents for decisions in a different order.
            render::attach_agent_sprites.run_if(resource_exists::<grid::Arena>),
            hive::attach_squad_memories.run_if(resource_exists::<grid::Arena>),
            // The senses propose, the recorder disposes: chained so this tick's perceptions are
            // all in before the memory they feed is read by a decision.
            (
                senses::vision_sense,
                senses::proprioception_sense,
                senses::remember_perceptions,
            )
                .chain()
                .run_if(resource_exists::<grid::Arena>),
            cover::scan_cover.run_if(resource_exists::<grid::Arena>),
            brain::request_support.run_if(resource_exists::<grid::Arena>),
            // Derived from the Memory before the decision is asked for, so a contact made this
            // tick can stop the agent on this tick rather than the next one.
            brain::track_known_enemies.run_if(resource_exists::<grid::Arena>),
            // Before the decisions, so a position spotted this tick can be walked to on this
            // tick's pick rather than the next one.
            brain::nominate_flanks.run_if(resource_exists::<grid::Arena>),
            // The prices the routers will read. Rebuilt on its own cadence, so it sits here with
            // the per-tick bookkeeping rather than inside the route planners.
            threat::price_the_ground.run_if(resource_exists::<grid::Arena>),
            brain::request_decisions,
        )
            .chain()
            .run_if(resource_exists::<grid::Arena>)
            .before(CraniumAiUpdateStage),
    )
    // Everything that acts on a decision, after Cranium has made and dispatched it. The whole
    // simulation runs on ticks: fixed timestep, fixed order, no frame-rate term anywhere in the
    // rules. That is what makes a seed mean something - the same seed and the same tick count now
    // produce the same fight, not just the same arena.
    .add_systems(
        FixedUpdate,
        (
            // The single writer of the hysteresis buffer: what Cranium picked, recorded as running.
            brain::record_decisions,
            // Gated on the arena existing: the round now waits for the ActionSet asset, so for the
            // first few ticks there is no arena and nothing to plan against.
            // Nested purely to stay inside the twenty-config tuple limit of `SystemConfigs`; the
            // set and the flush edge below still apply to everything inside.
            (
                movement::plan_routes.run_if(resource_exists::<grid::Arena>),
                movement::plan_cover_routes.run_if(resource_exists::<grid::Arena>),
                // Advancing is a walk to an assault position, not a walk into an enemy: same
                // router, separate intent, so arriving does not file the cell as cover.
                movement::plan_advance_routes.run_if(resource_exists::<grid::Arena>),
                // Claims are applied after the decision systems have run, so two agents picking
                // the same Action on the same tick resolve in slot order rather than in whatever
                // order the thread pool returned them.
                brain::resolve_point_claims.run_if(resource_exists::<grid::Arena>),
                // Telemetry: a fraction of *time*, so it samples every tick rather than on a
                // cadence. Six agents and thirty ordered pairs is cheap.
                metrics::sample_formation.run_if(resource_exists::<grid::Arena>),
                metrics::report_periodically.run_if(resource_exists::<grid::Arena>),
                movement::plan_patrol_routes.run_if(resource_exists::<grid::Arena>),
                movement::plan_regroup_routes.run_if(resource_exists::<grid::Arena>),
                movement::plan_wander_routes.run_if(resource_exists::<grid::Arena>),
                movement::plan_cruise_routes.run_if(resource_exists::<grid::Arena>),
            ),
            // An agent that can already shoot the target it picked stops walking first: a moving
            // shooter lands about one shot in six, and the walk was planned before the contact.
            combat::stop_to_shoot.run_if(resource_exists::<grid::Arena>),
            // Who stands where, then who may step: the snapshot has to be older than the step it
            // guards, or two agents entering the same cell would both find it free.
            movement::note_occupancy,
            movement::advance_routes,
            movement::assert_no_stacking,
            movement::report_facing,
            combat::settle_jitter,
            brain::face_targets,
            // Slicing the pie: an agent that picked Slice and has stopped at its corner gets a
            // LookAt down the side it cannot see, which `face_look_at` below turns into a turn.
            movement::slice_the_pie.run_if(resource_exists::<grid::Arena>),
            // After the resolution of the intent and after the step: this is what turns an agent
            // away from its walk and back onto the point it is watching.
            movement::face_look_at,
            // After the router: a walking agent faces its step, and only an idle one gets to
            // choose.
            movement::face_open_ground.run_if(resource_exists::<grid::Arena>),
            combat::tick_weapons,
            (combat::resolve_shots, combat::remove_dead, combat::check_round_end)
                .chain()
                .run_if(resource_exists::<grid::Arena>),
            // After the despawn: a dead enemy is not a contact to keep for fifteen seconds.
            hive::forget_the_dead,
        )
            .chain()
            // The gate belongs on the set, not only on the systems inside it. Half of these take
            // `Res<Arena>` and half do not, and the ungated ones - `report_facing`, `face_look_at`,
            // `advance_routes`, `resolve_shots`'s neighbours - panicked on the ticks before the
            // ActionSet asset had loaded and the arena was inserted. It is a race, so it hit some
            // seeds and not others: three of eight runs died at startup and reported no rounds at
            // all, which looked like "those seeds have very long rounds" for a while.
            .run_if(resource_exists::<grid::Arena>)
            .in_set(AgentSystems)
            .after(CraniumAiUpdateStage),
    )
    // Last, and on the far side of a flush: every intent queued above has been applied by now, so
    // the reset cannot despawn an agent out from under a command that was already on its way to it.
    .add_systems(FixedUpdate, restart_round.after(AgentSystems));

    app.init_resource::<movement::Occupancy>();

    brain::register(&mut app);
    combat::register(&mut app);
    annotate::register(&mut app);

    app.run();
}


/// Commands for an entity, but only if it still exists.
///
/// Every system here is handed entities by a query, and any of them can be gone by the time its
/// commands are applied: an agent that dies is despawned in the same frame, and a round reset
/// despawns the whole field from under everyone. `Commands::entity` treats that as a bug and
/// panics - which it is, in a system that forgot - but the demo asks first, and a stale intent
/// becomes a no-op instead of the end of the run.
pub(crate) trait IfAlive {
    fn if_alive(&mut self, entity: Entity) -> Option<EntityCommands<'_>>;
}

impl IfAlive for Commands<'_, '_> {
    fn if_alive(&mut self, entity: Entity) -> Option<EntityCommands<'_>> {
        self.get_entity(entity).ok()
    }
}

/// Everything that reads or writes agents during a frame.
///
/// The round reset is ordered after this set, which makes Bevy flush the set's deferred commands
/// before the reset despawns anything. Without that edge a queued intent can be applied against an
/// entity the reset has already despawned - and worse, one whose index has been reused by the next
/// round roster, which is how a removal ends up aimed at generation 1 of somebody else.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
struct AgentSystems;

#[cfg(test)]
mod test {
    use super::*;

    #[derive(Component)]
    struct Touched;

    #[derive(Resource)]
    struct Stale(Entity);

    /// A system holding an entity that died before its commands landed must drop the intent.
    ///
    /// This is the shape of the panic that ended a run: a planner queued a component removal for
    /// an agent that death (or a round reset) had already despawned. `Commands::entity` panics on
    /// that; `if_alive` reports it and the intent goes nowhere.
    #[test]
    fn a_stale_intent_is_dropped_instead_of_panicking() {
        let mut app = App::new();

        app.add_systems(Update, |mut commands: Commands, stale: Res<Stale>| {
            if let Some(mut target) = commands.if_alive(stale.0) {
                target.insert(Touched);
            }
        });

        let entity = app.world_mut().spawn_empty().id();
        app.world_mut().despawn(entity);
        app.insert_resource(Stale(entity));

        app.update();

        assert!(app.world().get_entity(entity).is_err());
    }

    /// The same guard must still do its job while the entity is alive.
    #[test]
    fn a_live_intent_still_lands() {
        let mut app = App::new();

        app.add_systems(Update, |mut commands: Commands, stale: Res<Stale>| {
            if let Some(mut target) = commands.if_alive(stale.0) {
                target.insert(Touched);
            }
        });

        let entity = app.world_mut().spawn_empty().id();
        app.insert_resource(Stale(entity));

        app.update();

        assert!(app.world().get::<Touched>(entity).is_some());
    }
}

/// Arena shape, in cells. Wide enough that cover matters, small enough that agents meet quickly.
///
/// Fifty-four wide is `vision::RANGE` times three and a bit: with the spawn grid's three columns
/// that leaves ~18 cells per column, so opposing squads two sectors apart start ~19 cells from each
/// other and a 16-cell cone cannot see across the gap on tick one. The map grew with the cone - the
/// alternative was a long cone over the old 40x20, which put the squads back in contact at spawn.
pub(crate) const ARENA_WIDTH: i32 = 54;
pub(crate) const ARENA_HEIGHT: i32 = 26;
const COVER_BLOCKS: usize = 38;

/// The ActionSet, as an asset: loaded through the plugin loader rather than built in code.
const ASSET_PATH: &str = "arena.actionset";

/// The waypoint menu, loaded as its own asset: a SmartObject advertises an ActionSet, and the
/// store is keyed by that set's name.
const PATROL_ASSET_PATH: &str = "patrol.actionset";

/// Two teams, three agents each.
const ROSTER: [TeamSetup; 2] = [
    TeamSetup { team: 0, agents: 3 },
    TeamSetup { team: 1, agents: 3 },
];

/// Whether the current round has already asked to be replaced.
/// 
/// A resource rather than a `Local<bool>`: the flag has to be cleared when the next round
/// starts, and a system local cannot be reached from the restart path.
#[derive(Resource, Default)]
pub struct RoundGuard {
    pub ended: bool,
}

/// The seed the current arena was generated from.
#[derive(Resource, Clone, Copy)]
pub struct Seed(pub u64);

/// Where the run started, and how far along it is.
///
/// Kept separately from [`Seed`] so a round is addressable: round N of a run is a pure function
/// of the base seed and N, which is what makes `arena 1234 7` able to jump straight to the round
/// where something went wrong instead of replaying six rounds to get there.
#[derive(Resource, Clone, Copy)]
pub struct RunSeed {
    pub base: u64,
    pub round: u64,
}

/// One step of the seed chain.
///
/// A plain LCG: the point is not cryptographic quality but that the same base always produces the
/// same sequence, and that step N can be reached without simulating rounds 0..N.
pub fn next_round_seed(seed: u64) -> u64 {
    seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)
}

/// The seed round `index` of a run started at `base` uses.
pub fn seed_for_round(base: u64, index: u64) -> u64 {
    let mut seed = base;

    for _ in 0..index {
        seed = next_round_seed(seed);
    }

    seed
}

/// The tick the current round started on.
///
/// Cadences are measured from here rather than from the tick the application started. The first
/// round cannot be built until the ActionSet asset has loaded, and that lands on whatever tick the
/// frame loop happened to be on - so an absolute tick count would give two runs of the same seed a
/// different decision schedule, and the fight would diverge before the first shot.
#[derive(Resource, Default, Clone, Copy)]
pub struct RoundEpoch(pub u64);

/// Ticks since this round began, in a form a cadence can compare with its own last fire time.
///
/// The `last` correction matters across a reset: a round puts the clock back to zero, and a
/// remembered fire time from the previous round would otherwise sit in the future and stall the
/// cadence until the new round had run past it.
pub(crate) fn round_ticks(tick: u64, epoch: u64, last: &mut u64) -> u64 {
    let now = tick.saturating_sub(epoch);

    if now < *last {
        *last = 0;
    }

    now
}

/// A request to tear down the current round and build the next one.
/// 
/// A round never ends the process: the demo is meant to keep running, so the next arena appears
/// where the last one stood, from a new seed.
#[derive(Message)]
pub struct RoundReset {
    pub winner: Option<u8>,
    pub seed: u64,
}

/// Tells Cranium what a tick is worth.
///
/// Cranium default is one nominal second per tick, while a tick here is one `FixedUpdate` step at
/// sixty-four to the second. Without this every TTL and every belief age reads sixty-four times
/// shorter than the number says, and a freshness window measured in seconds collapses to a few
/// frames - which is exactly how a request stayed perpetually fresh.
fn calibrate_clock(mut clock: ResMut<CraniumClock>) {
    clock.set_seconds_per_tick(1.0 / hive::TICKS_PER_SECOND as f64);
}

/// The same rate, told to Bevy.
///
/// Two places decide how long a tick is - Cranium's clock and the fixed timestep that actually
/// drives the simulation - and if they disagree every TTL and every tick-counted cadence is
/// measured in a unit the schedules do not use. Set from one constant so they cannot drift.
fn fix_the_timestep(mut fixed: ResMut<Time<Fixed>>) {
    fixed.set_timestep_hz(hive::TICKS_PER_SECOND as f64);
}

/// Where the demo keeps its assets, as an absolute path.
/// 
/// Relative paths in Bevy are resolved against the executable, which makes the repository
/// layout invisible to a running binary. Anchoring to the crate manifest removes the guesswork.
fn asset_root() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets")
        .display()
        .to_string()
}
#[cfg(test)]
mod seed_test {
    use super::*;

    #[test]
    fn the_actionset_name_is_the_first_name_after_the_set_opens() {
        // The comment names a menu before the set does, and the set names its Actions after
        // itself: the A/B switch has to pick the set's own name out of both.
        let text = "// name: \"not this one\"\nActionSet(\n    name: \"arena::ArenaActionsB\",\n    actions: [ ActionTemplate(\n        name: \"Shoot\",\n" ;

        assert_eq!(actionset_name(text).as_deref(), Some("arena::ArenaActionsB"));
    }

    #[test]
    fn the_same_base_and_round_always_give_the_same_seed() {
        assert_eq!(seed_for_round(1234, 0), seed_for_round(1234, 0));
        assert_eq!(seed_for_round(1234, 7), seed_for_round(1234, 7));

        // Different runs differ, or the seed would not be doing anything.
        assert_ne!(seed_for_round(1234, 7), seed_for_round(1235, 7));
    }

    #[test]
    fn jumping_to_a_round_agrees_with_playing_through_to_it() {
        // Round 0 is the base seed itself, so a run with no round argument starts where it says.
        assert_eq!(seed_for_round(0xC0FFEE, 0), 0xC0FFEE);

        let mut walked = 0xC0FFEE;

        for round in 1..=5 {
            walked = next_round_seed(walked);

            assert_eq!(
                seed_for_round(0xC0FFEE, round),
                walked,
                "round {round} should be reachable in one step or in {round}"
            );
        }
    }
}

/// The window title carries the run and the round, so two runs side by side are distinguishable
/// and a screenshot is enough to say which arena it was.
fn window_title(base: u64, round: u64, seed: u64) -> String {
    format!("Cranium - Arena (seed {base}, round {round} / {seed})")
}

/// Spawns the camera and asks the asset loader for the ActionSet.
/// 
/// The camera outlives rounds. The ActionSet cannot be ready on the first frame, though:
/// loading is an asset operation, so the agents wait for `begin_first_round` rather than
/// appearing beside a store that is still empty.
fn spawn_first_round(mut commands: Commands, blue: Res<BlueMenuFile>) {
    commands.spawn(Camera2d);

    commands.trigger(LoadActionSetRequest::new(ASSET_PATH));
    commands.trigger(LoadActionSetRequest::new(PATROL_ASSET_PATH));

    if let Some(file) = &blue.0 {
        commands.trigger(LoadActionSetRequest::new(file.clone()));
    }
}

/// The extra ActionSet asset named on the command line, if any: the blue team's menu.
#[derive(Resource, Default)]
struct BlueMenuFile(Option<String>);

/// The `name` of the ActionSet in an asset file, read straight from the text.
///
/// The asset store is keyed by this name rather than by the file, and the A/B switch is given a
/// *file* on the command line, so the name has to be known before the asset has finished
/// loading. It is the first `name:` after `ActionSet(` - a scan, not a parser, because the file
/// is data the host is allowed to read.
fn actionset_name(contents: &str) -> Option<String> {
    let after = &contents[contents.find("ActionSet(")?..];
    let after = &after[after.find("name:")? + "name:".len()..];
    let after = &after[after.find('"')? + 1..];

    Some(after[..after.find('"')?].to_string())
}

/// Starts the first round once the loader has committed the ActionSet.
/// 
/// Checks the store rather than assuming the load worked: a missing or rejected asset would
/// otherwise leave a field of agents with nothing to decide with.
fn begin_first_round(
    mut commands: Commands,
    mut started: Local<bool>,
    seed: Res<Seed>,
    run: Res<RunSeed>,
    clock: Res<CraniumClock>,
    mut epoch: ResMut<RoundEpoch>,
    actionsets: Res<ActionSetStore>,
    actions: Res<brain::TeamActions>,
) {
    // Every menu in play has to be in the store before the first decision: an agent that starts
    // without the waypoint menu never patrols, nobody would notice until a round failed to end,
    // and an agent whose pawn names a menu that has not loaded has nothing to decide with.
    if *started
        || !actionsets.map_by_name.contains_key(brain::ACTIONSET)
        || !actionsets.map_by_name.contains_key(waypoints::PATROL_ACTIONSET)
        || !actionsets.map_by_name.contains_key(&actions.teams[0])
        || !actionsets.map_by_name.contains_key(&actions.teams[1])
    {
        return;
    }

    *started = true;

    // The round's clock starts here, whatever tick that is.
    epoch.0 = clock.tick();

    info!(
        "ActionSet loaded from {ASSET_PATH}; starting round {} of run {} (seed {}); menus red {}, blue {}",
        run.round, run.base, seed.0, actions.teams[0], actions.teams[1]
    );

    let arena = spawn_round(&mut commands, seed.0, &actions);

    commands.insert_resource(arena);
}

/// Builds one arena and its agents.
/// 
/// Split out of the startup system so a reset can call the same code - the alternative is two
/// copies of the spawn rules that drift apart.
fn spawn_round(commands: &mut Commands, seed: u64, menus: &brain::TeamActions) -> grid::Arena {
    let mut rng = grid::Rng::new(seed);

    let arena = grid::generate(ARENA_WIDTH, ARENA_HEIGHT, COVER_BLOCKS, &mut rng);

    render::spawn_arena(commands, &arena, -10.0);

    let mut placed = agents::spawn_teams(commands, &ROSTER, &arena, &mut rng, menus);

    let agent_cells = placed.clone();

    // Shared scenery: the waypoints are spawned after the roster so no agent stands on one, and
    // they are the same waypoints for both teams - which is the whole point of them.
    let waypoints = waypoints::spawn_waypoints(commands, &arena, &mut rng, &mut placed);

    info!(
        "Arena {ARENA_WIDTH}x{ARENA_HEIGHT} with {COVER_BLOCKS} cover blocks; teams {:?} fielded {} agents at {:?}; waypoints {:?}.",
        ROSTER.iter().map(|entry| entry.agents).collect::<Vec<_>>(),
        agent_cells.len(),
        agent_cells,
        waypoints,
    );

    arena
}

/// Consumes a finished round: clears everything round-scoped and builds the next arena.
fn restart_round(
    mut commands: Commands,
    mut resets: MessageReader<RoundReset>,
    mut seed: ResMut<Seed>,
    mut run: ResMut<RunSeed>,
    mut chaos: ResMut<brain::SearchChaos>,
    mut hive: ResMut<hive::TeamHive>,
    mut flanks: ResMut<brain::FlankIntel>,
    mut threat: ResMut<threat::Threat>,
    actions: Res<brain::TeamActions>,
    clock: Res<CraniumClock>,
    mut epoch: ResMut<RoundEpoch>,
    mut guard: ResMut<RoundGuard>,
    // View cones are their own entities rather than children of the agent, so they have to be
    // listed here or a reset leaves six shadows pointing at nothing.
    round: Query<(Entity, Option<&Health>), Or<(With<Agent>, With<Sprite>, With<render::ViewCone>)>>,
    mut windows: Query<&mut Window>,
) {
    for request in resets.read() {
        for (entity, health) in round.iter() {
            // Agents killed this frame are already queued for despawn; despawning a second time
            // is the panic that used to end the run.
            if matches!(health, Some(health) if !health.is_alive()) {
                continue;
            }

            if let Some(mut target) = commands.if_alive(entity) { target.despawn(); }
        }

        seed.0 = request.seed;

        // The round counter follows the seed chain, so the two never disagree: `RunSeed.round` is
        // the number `seed_for_round` would need to produce `seed.0` again.
        run.round += 1;

        // The dice are reseeded per round rather than left running. Carrying the state over would
        // make this round's randomness depend on how many shots the last one happened to take -
        // which is exactly the coupling that stops round N being a function of seed N.
        *chaos = brain::SearchChaos::seeded(seed.0);

        // And the squad forgets. Dice are only half of it: the seed decides the map and the
        // randomness, but the *state* a round starts from decides everything else, and a squad
        // memory that outlives its round carries contacts into a fight that has not happened yet.
        hive.reset();

        // Called-out positions belong to the fight that called them out.
        flanks.reset();

        // And so do the prices on the ground.
        threat.reset();

        // The new round starts fresh: whatever ended the last one does not get to end this one.
        guard.ended = false;

        // Cadences are measured from the round's own start, so a round plays out the same way
        // whether it began on tick 2000 or tick 2011.
        epoch.0 = clock.tick();

        info!(
            "new round: winner {:?}, round {} of run {}, seed {}",
            request.winner, run.round, run.base, request.seed
        );

        if let Ok(mut window) = windows.single_mut() {
            window.title = window_title(run.base, run.round, request.seed);
        }

        let arena = spawn_round(&mut commands, request.seed, &actions);

        commands.insert_resource(arena);
    }
}

/// Logs the state of the fight every couple of seconds.
/// 
/// A window is not a log: this is what makes a run diagnosable in CI, or over someone's shoulder
/// when the arena is behind another window. It is also the line a victory message will use.
fn report_status(
    time: Res<Time>,
    mut elapsed: Local<f32>,
    agents: Query<(&Position, &Team, &Health), With<Agent>>,
) {
    const PERIOD: f32 = 2.0;

    *elapsed += time.delta_secs();

    if *elapsed < PERIOD {
        return;
    }

    *elapsed = 0.;

    let mut alive = [0usize; 4];
    let mut standing = Vec::new();

    for (position, team, health) in agents.iter() {
        if !health.is_alive() {
            continue;
        }

        alive[team.0 as usize % alive.len()] += 1;
        standing.push(format!(
            "t{} ({},{}) {}hp",
            team.0, position.x, position.y, health.current
        ));
    }

    info!(
        "standing: team0 {} vs team1 {} | {}",
        alive[0],
        alive[1],
        standing.join(", ")
    );
}
