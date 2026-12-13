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
mod grid;
mod movement;
mod render;

use bevy::prelude::*;
use cranium_bevy_plugin::CraniumPlugin;
use cranium_core::action_runtime::{ActionTrackerSpawnConfig, TickBasedActionTrackerPlugin, UserDefaultActionTrackerSpawnConfig};
use cranium_core::events::NoDecisionMessage;
use cranium_actionset_loader::LoadActionSetRequest;
use cranium_core::smart_object::ActionSetStore;

use agents::{Agent, Health, Position, Team, TeamSetup};

/// Arena shape, in cells. Wide enough that cover matters, small enough that agents meet quickly.
const ARENA_WIDTH: i32 = 40;
const ARENA_HEIGHT: i32 = 20;
const COVER_BLOCKS: usize = 22;

/// The ActionSet, as an asset: loaded through the plugin loader rather than built in code.
const ASSET_PATH: &str = "arena.actionset";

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
    .init_resource::<brain::SightMemory>()
    .init_resource::<combat::Tracers>()
    .insert_resource(brain::SearchChaos::seeded(seed))
    .insert_resource(ClearColor(Color::srgb(0.02, 0.02, 0.03)))
    .add_systems(Startup, spawn_first_round)
    .add_systems(Update, begin_first_round)
    .add_systems(Update, (
        render::attach_agent_sprites.run_if(resource_exists::<grid::Arena>),
        render::sync_agent_transforms.run_if(resource_exists::<grid::Arena>),
        brain::record_sightings.run_if(resource_exists::<grid::Arena>),
        brain::request_decisions,
        // Gated on the arena existing: the round now waits for the ActionSet asset, so for the
        // first few frames there is no arena and nothing to plan against.
        movement::plan_routes.run_if(resource_exists::<grid::Arena>),
        movement::plan_cover_routes.run_if(resource_exists::<grid::Arena>),
        movement::plan_patrol_routes.run_if(resource_exists::<grid::Arena>),
        movement::plan_wander_routes.run_if(resource_exists::<grid::Arena>),
        movement::advance_routes,
        combat::draw_tracers.run_if(resource_exists::<grid::Arena>),
        combat::tick_weapons,
        (combat::resolve_shots, combat::remove_dead, combat::check_round_end)
            .chain()
            .run_if(resource_exists::<grid::Arena>),
        restart_round,
        report_status,
    ));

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
    if *started || !actionsets.map_by_name.contains_key(brain::ACTIONSET) {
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

    let placed = agents::spawn_teams(commands, &ROSTER, &arena, &mut rng);

    info!(
        "Arena {ARENA_WIDTH}x{ARENA_HEIGHT} with {COVER_BLOCKS} cover blocks; teams {:?} fielded {} agents at {:?}.",
        ROSTER.iter().map(|entry| entry.agents).collect::<Vec<_>>(),
        placed.len(),
        placed,
    );

    arena
}

/// Consumes a finished round: clears everything round-scoped and builds the next arena.
fn restart_round(
    mut commands: Commands,
    mut resets: MessageReader<RoundReset>,
    mut seed: ResMut<Seed>,
    mut guard: ResMut<RoundGuard>,
    round: Query<(Entity, Option<&Health>), Or<(With<Agent>, With<Sprite>)>>,
    mut windows: Query<&mut Window>,
) {
    for request in resets.read() {
        for (entity, health) in round.iter() {
            // Agents killed this frame are already queued for despawn; despawning a second time
            // is the panic that used to end the run.
            if matches!(health, Some(health) if !health.is_alive()) {
                continue;
            }

            commands.entity(entity).despawn();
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
