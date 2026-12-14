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
//! Run it with `cargo run -p cranium-demo-arena`, optionally passing a seed as the first argument
//! (the same seed always builds the same first arena).

mod agents;
mod brain;
mod combat;
mod cover;
mod grid;
mod hive;
mod movement;
mod render;
mod senses;
mod vision;
mod waypoints;

use bevy::prelude::*;
use cranium_bevy_plugin::CraniumPlugin;
use cranium_core::action_runtime::{ActionTrackerSpawnConfig, TickBasedActionTrackerPlugin, UserDefaultActionTrackerSpawnConfig};
use cranium_core::clock::CraniumClock;
use cranium_core::events::NoDecisionMessage;
use cranium_actionset_loader::LoadActionSetRequest;
use cranium_core::smart_object::ActionSetStore;

use agents::{Agent, Health, Position, Team, TeamSetup};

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
const ARENA_WIDTH: i32 = 40;
const ARENA_HEIGHT: i32 = 20;
const COVER_BLOCKS: usize = 22;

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

fn main() {
    let seed = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse::<u64>().ok())
        .unwrap_or(0xC0FFEE);

    let mut app = App::new();

    app.add_plugins(DefaultPlugins
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: window_title(seed),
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
    .insert_resource(Seed(seed))
    .init_resource::<RoundGuard>()
    .init_resource::<hive::TeamHive>()
    .init_resource::<combat::Tracers>()
    .init_resource::<render::ViewConeMaterials>()
    .insert_resource(brain::SearchChaos::seeded(seed))
    .insert_resource(ClearColor(Color::srgb(0.02, 0.02, 0.03)))
    .add_systems(Startup, (calibrate_clock, spawn_first_round))
    .add_systems(Update, begin_first_round)
    .add_systems(Update, (
        render::attach_agent_sprites.run_if(resource_exists::<grid::Arena>),
        render::sync_agent_transforms.run_if(resource_exists::<grid::Arena>),
        render::sync_view_cones.run_if(resource_exists::<grid::Arena>),
        hive::attach_squad_memories.run_if(resource_exists::<grid::Arena>),
        // The senses propose, the recorder disposes: chained so this frame's perceptions are all
        // in before the memory they feed is read by a decision.
        (
            senses::vision_sense,
            senses::proprioception_sense,
            senses::remember_perceptions,
        )
            .chain()
            .run_if(resource_exists::<grid::Arena>),
        cover::scan_cover.run_if(resource_exists::<grid::Arena>),
        brain::request_support.run_if(resource_exists::<grid::Arena>),
        brain::request_decisions,
        // Gated on the arena existing: the round now waits for the ActionSet asset, so for the
        // first few frames there is no arena and nothing to plan against.
        // Nested purely to stay inside the twenty-config tuple limit of `SystemConfigs`; the set
        // and the flush edge below still apply to everything inside.
        (
            movement::plan_routes.run_if(resource_exists::<grid::Arena>),
            movement::plan_cover_routes.run_if(resource_exists::<grid::Arena>),
            movement::plan_patrol_routes.run_if(resource_exists::<grid::Arena>),
            movement::plan_regroup_routes.run_if(resource_exists::<grid::Arena>),
            movement::plan_wander_routes.run_if(resource_exists::<grid::Arena>),
            movement::plan_cruise_routes.run_if(resource_exists::<grid::Arena>),
        ),
        // Who stands where, then who may step: the snapshot has to be older than the step it
        // guards, or two agents entering the same cell would both find it free.
        movement::note_occupancy,
        movement::advance_routes,
        combat::settle_jitter,
        brain::face_targets,
        // After the router: a walking agent faces its step, and only an idle one gets to choose.
        movement::face_open_ground.run_if(resource_exists::<grid::Arena>),
        combat::draw_tracers.run_if(resource_exists::<grid::Arena>),
        combat::tick_weapons,
        (combat::resolve_shots, combat::remove_dead, combat::check_round_end)
            .chain()
            .run_if(resource_exists::<grid::Arena>),
        report_status,
    )
        .in_set(AgentSystems))
    // Last, and on the far side of a flush: every intent queued above has been applied by now, so
    // the reset cannot despawn an agent out from under a command that was already on its way to it.
    .add_systems(Update, restart_round.after(AgentSystems));

    app.init_resource::<movement::Occupancy>();

    brain::register(&mut app);
    combat::register(&mut app);

    app.run();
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
/// The window title carries the seed, so two runs side by side are distinguishable.
fn window_title(seed: u64) -> String {
    format!("Cranium - Arena (seed {seed})")
}

/// Spawns the camera and asks the asset loader for the ActionSet.
/// 
/// The camera outlives rounds. The ActionSet cannot be ready on the first frame, though:
/// loading is an asset operation, so the agents wait for `begin_first_round` rather than
/// appearing beside a store that is still empty.
fn spawn_first_round(mut commands: Commands) {
    commands.spawn(Camera2d);

    commands.trigger(LoadActionSetRequest::new(ASSET_PATH));
    commands.trigger(LoadActionSetRequest::new(PATROL_ASSET_PATH));
}

/// Starts the first round once the loader has committed the ActionSet.
/// 
/// Checks the store rather than assuming the load worked: a missing or rejected asset would
/// otherwise leave a field of agents with nothing to decide with.
fn begin_first_round(
    mut commands: Commands,
    mut started: Local<bool>,
    seed: Res<Seed>,
    actionsets: Res<ActionSetStore>,
) {
    // Both menus have to be in the store before the first decision: an agent that starts without
    // the waypoint menu never patrols, and nobody would notice until a round failed to end.
    if *started
        || !actionsets.map_by_name.contains_key(brain::ACTIONSET)
        || !actionsets.map_by_name.contains_key(waypoints::PATROL_ACTIONSET)
    {
        return;
    }

    *started = true;

    info!("ActionSet loaded from {ASSET_PATH}; starting the first round");

    let arena = spawn_round(&mut commands, seed.0);

    commands.insert_resource(arena);
}

/// Builds one arena and its agents.
/// 
/// Split out of the startup system so a reset can call the same code - the alternative is two
/// copies of the spawn rules that drift apart.
fn spawn_round(commands: &mut Commands, seed: u64) -> grid::Arena {
    let mut rng = grid::Rng::new(seed);

    let arena = grid::generate(ARENA_WIDTH, ARENA_HEIGHT, COVER_BLOCKS, &mut rng);

    render::spawn_arena(commands, &arena, -10.0);

    let mut placed = agents::spawn_teams(commands, &ROSTER, &arena, &mut rng);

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

        // The new round starts fresh: whatever ended the last one does not get to end this one.
        guard.ended = false;

        info!("new round: winner {:?}, seed {}", request.winner, request.seed);

        if let Ok(mut window) = windows.single_mut() {
            window.title = window_title(request.seed);
        }

        let arena = spawn_round(&mut commands, request.seed);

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
