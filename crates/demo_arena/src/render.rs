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

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use crate::agents::{Agent, Facing, Position, Team};
use crate::grid::{Arena, Dir};
use crate::vision;
use crate::IfAlive;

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
        if let Some(mut target) = commands.if_alive(entity) {
            target.insert((
                Sprite::from_color(team_colour(team.0), Vec2::splat(CELL * 0.7)),
                Transform::from_translation(cell_to_world(&arena, position.cell()) + Vec3::new(0.0, 0.0, 1.0)),
            ));
        }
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

/// The shadow an agent casts in front of itself.
/// 
/// Not a gizmo: a gizmo draws an outline, and what has to be legible here is the *area* an agent
/// can see - including when that area is empty. A blended mesh reads as a cone of light in the
/// dark, and because it is built from `vision::visible_polygon` - the same opening and the same
/// range `vision::sees` tests against - the picture cannot tell a different story from the AI.
/// A body the drawn cone clips counts as seen on the strength of the part inside it.
#[derive(Component, Debug)]
pub struct ViewCone {
    /// The agent this cone belongs to. A separate entity rather than a child, so a round reset
    /// can retire both through one query and neither has to outlive the other.
    pub owner: Entity,
    /// The cell and facing the mesh was last built for. Rebuilding costs a march per edge, so it
    /// happens once per step rather than once per frame.
    last: Option<((i32, i32), Dir)>,
}

/// Drawn above the floor and under the walls, so cover visibly cuts the light off instead of
/// being painted over by it.
const CONE_Z: f32 = -0.5;

/// How solid the shadow is. Low: it marks an area, it does not hide what is underneath it.
const CONE_ALPHA: f32 = 0.07;

/// One blended colour per team. The mesh is per cone, because no two agents see the same shape.
#[derive(Resource)]
pub struct ViewConeMaterials {
    materials: Vec<Handle<ColorMaterial>>,
}

impl FromWorld for ViewConeMaterials {
    fn from_world(world: &mut World) -> Self {
        let materials = TEAM_COLOURS
            .iter()
            .map(|colour| {
                let tint = colour.to_srgba();
                let shadow = Color::srgba(tint.red, tint.green, tint.blue, CONE_ALPHA);

                world
                    .resource_mut::<Assets<ColorMaterial>>()
                    .add(ColorMaterial::from_color(shadow))
            })
            .collect();

        Self { materials }
    }
}

/// One cone per agent, following it around.
/// 
/// Spawning and moving in one system on purpose: a cone that exists but is not following, or an
/// agent that is not lit at all, are both states nobody should be able to reach.
pub fn sync_view_cones(
    mut commands: Commands,
    arena: Res<Arena>,
    materials: Res<ViewConeMaterials>,
    mut meshes: ResMut<Assets<Mesh>>,
    agents: Query<(Entity, &Position, &Team, &Facing), With<Agent>>,
    mut cones: Query<(
        Entity,
        &mut ViewCone,
        &mut Transform,
        &Mesh2d,
        &mut MeshMaterial2d<ColorMaterial>,
    )>,
) {
    let mut drawn: Vec<Entity> = Vec::with_capacity(agents.iter().count());

    for (cone_entity, mut cone, mut transform, mesh, mut material) in cones.iter_mut() {
        let Ok((_, position, team, facing)) = agents.get(cone.owner) else {
            // The owner is gone, so the cone is the shadow of nothing.
            if let Some(mut target) = commands.if_alive(cone_entity) { target.despawn(); }
            continue;
        };

        drawn.push(cone.owner);

        let mut at = cell_to_world(&arena, position.cell());
        at.z = CONE_Z;

        transform.translation = at;

        // The mesh is built facing east and turned by the polygon itself, so the transform only
        // ever moves: a cone that is spun here would be a cone built twice.
        let here = (position.cell(), facing.0);

        if cone.last != Some(here) {
            let visible = vision::visible_polygon(&arena, position.cell(), facing.0);

            if let Some(mut target) = meshes.get_mut(&mesh.0) {
                fill_cone(&mut target, &visible);
            }

            cone.last = Some(here);
        }

        let tint = material_for(&materials, team.0);

        if material.0 != tint {
            material.0 = tint;
        }
    }

    for (agent, position, team, facing) in agents.iter() {
        if drawn.contains(&agent) {
            continue;
        }

        let mut at = cell_to_world(&arena, position.cell());
        at.z = CONE_Z;

        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        fill_cone(&mut mesh, &vision::visible_polygon(&arena, position.cell(), facing.0));

        commands.spawn((
            ViewCone {
                owner: agent,
                last: Some((position.cell(), facing.0)),
            },
            Mesh2d(meshes.add(mesh)),
            MeshMaterial2d(material_for(&materials, team.0)),
            Transform::from_translation(at),
        ));
    }
}

/// Replaces the geometry of a cone mesh with a fan over `polygon`.
/// 
/// In place rather than a new asset: a cone rebuilds every time its agent steps, and adding an
/// asset per step would grow the asset store all round long.
fn fill_cone(mesh: &mut Mesh, polygon: &[Vec2]) {
    let positions: Vec<[f32; 3]> = polygon
        .iter()
        .map(|point| [point.x * CELL, point.y * CELL, 0.])
        .collect();

    // A fan from the apex: the polygon is star-shaped around the eye, which is what a cone cut by
    // walls still is - every edge is a ray out of the apex.
    let mut indices: Vec<u32> = Vec::with_capacity(polygon.len().saturating_sub(2) * 3);

    for corner in 1..polygon.len() as u32 - 1 {
        indices.extend_from_slice(&[0, corner, corner + 1]);
    }

    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_indices(Indices::U32(indices));
}

/// The shadow colour of a team, wrapping if the roster ever outgrows the palette.
fn material_for(materials: &ViewConeMaterials, team: u8) -> Handle<ColorMaterial> {
    materials.materials[team as usize % materials.materials.len()].clone()
}
