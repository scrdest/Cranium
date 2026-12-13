/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Turning the grid into pixels.
//! 
//! Everything here is programmer art: flat quads in a handful of colours, no textures, no assets.
//! That is deliberate - the demo has to be runnable without shipping a single file, and a sprite of
//! the right colour is enough to read the arena at a glance.
//! 
//! The grid is the authority on position; this module only converts. An agent's `Position` is a
//! cell, its `Transform` is where that cell lands in world space, and `sync_agent_transforms` is the
//! one place the two meet - so nothing in the AI has to know what a pixel is.

use bevy::prelude::*;

use crate::agents::{Agent, Position, Team};
use crate::grid::Arena;

/// Pixels per cell. Chosen so a 40x20 arena fills a 1280x720 window with a little room to spare.
pub const CELL: f32 = 24.0;

/// Drawn under everything, so the arena has a floor rather than a void.
const FLOOR: Color = Color::srgb(0.07, 0.08, 0.10);

/// Cover. Light enough to read as solid against the floor.
const WALL: Color = Color::srgb(0.38, 0.40, 0.45);

/// One colour per team. Indexed by `Team.0`, wrapping if a roster ever gets colourful.
const TEAM_COLOURS: [Color; 4] = [
    Color::srgb(0.90, 0.30, 0.28),
    Color::srgb(0.30, 0.55, 0.95),
    Color::srgb(0.45, 0.80, 0.35),
    Color::srgb(0.85, 0.75, 0.25),
];

/// The colour an agent is drawn in, by team.
pub fn team_colour(team: u8) -> Color {
    TEAM_COLOURS[team as usize % TEAM_COLOURS.len()]
}

/// World-space position of a cell, from the arena's own dimensions.
/// 
/// The arena is centred on the origin and `y` grows downwards on the grid but upwards in world
/// space, which is the one conversion that has to be right or the arena is mirrored.
pub fn cell_to_world(arena: &Arena, cell: (i32, i32)) -> Vec3 {
    let x = (cell.0 as f32 - arena.width() as f32 / 2.0 + 0.5) * CELL;
    let y = (arena.height() as f32 / 2.0 - cell.1 as f32 - 0.5) * CELL;

    Vec3::new(x, y, 0.0)
}

/// Spawns the floor and every wall, once, at startup.
/// 
/// One sprite per wall cell rather than one per cover block: a block is a rectangle nobody has to
/// walk around, and drawing them individually means a destroyed wall (later, if there is one) is a
/// single despawn rather than a re-mesh.
pub fn spawn_arena(commands: &mut Commands, arena: &Arena, floor_z: f32) {
    commands.spawn((
        Sprite::from_color(FLOOR, Vec2::new(arena.width() as f32 * CELL, arena.height() as f32 * CELL)),
        Transform::from_xyz(0.0, 0.0, floor_z),
    ));

    for y in 0..arena.height() {
        for x in 0..arena.width() {
            if !arena.is_wall(x, y) {
                continue;
            }

            commands.spawn((
                Sprite::from_color(WALL, Vec2::splat(CELL)),
                Transform::from_translation(cell_to_world(arena, (x, y))),
            ));
        }
    }
}

/// Gives every agent that lacks one a sprite in its team's colour.
/// 
/// Runs every frame and only touches agents without a `Sprite`, so an agent spawned at any point
/// after startup is drawn without the spawner needing to know about rendering - which is what keeps
/// `agents.rs` free of Bevy's sprite types.
pub fn attach_agent_sprites(
    mut commands: Commands,
    arena: Res<Arena>,
    agents: Query<(Entity, &Position, &Team), (With<Agent>, Without<Sprite>)>,
) {
    for (entity, position, team) in agents.iter() {
        commands.entity(entity).insert((
            Sprite::from_color(team_colour(team.0), Vec2::splat(CELL * 0.7)),
            Transform::from_translation(cell_to_world(&arena, position.cell()) + Vec3::new(0.0, 0.0, 1.0)),
        ));
    }
}

/// Keeps sprites where their agents are.
/// 
/// Positions are cells and movement happens a cell at a time, so this is a snap rather than a tween.
/// A tween would look better and would also let an agent be drawn between two cells while the AI
/// believes it is on one of them; the snap keeps the picture honest.
pub fn sync_agent_transforms(
    arena: Res<Arena>,
    mut agents: Query<(&Position, &mut Transform), With<Agent>>,
) {
    for (position, mut transform) in agents.iter_mut() {
        let target = cell_to_world(&arena, position.cell()) + Vec3::new(0.0, 0.0, 1.0);

        if transform.translation != target {
            transform.translation = target;
        }
    }
}
