/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/

//! Restoring an allocator state must not hand out an id that is already live.
//! 
//! The sequence this file exists for is the one a host actually performs on load: put the entities
//! back, then tell Cranium where the index space had got to. Both halves are necessary and neither
//! is sufficient - a watermark that arrives after entities rehydrate knows nothing about them, and a
//! free list written before they existed can name an index that has since gone live again.
//! 
//! These are World-level tests rather than message-level ones because the invariant is not about the
//! channel: it is about the order two passes inside one system run, which a message round trip would
//! only obscure with scheduling noise.

use cranium_core::bevy::prelude::*;
use cranium_core::ids::{
    CraniumEntityMap, CraniumId, CraniumIdAllocator, CraniumIdAllocatorState, CraniumIdPlugin,
    CraniumTracked,
};

/// The id a saved session had handed to some agent that is now being rehydrated.
fn rehydrated_id() -> CraniumId {
    CraniumId::from_index_and_generation(1, 0)
}

fn app_with_restored_state(state: CraniumIdAllocatorState) -> App {
    let mut app = App::new();

    app.add_plugins(CraniumIdPlugin);

    app.world_mut()
        .resource_mut::<CraniumIdAllocator>()
        .restore(state);

    app
}

/// The hybrid's failure mode, and the reason adoption runs before minting.
/// 
/// The free list is stale: index 1 was free when it was written, and a rehydrated entity holds it
/// now. Minting first would hand that index out again - with a later generation, so the two ids would
/// look distinct while both naming the same agent - and every memory keyed on it would quietly
/// belong to a stranger.
///
/// `(1, 0)` sits last in the free list because that is the entry the allocator reaches first: it pops
/// from the end. Anywhere else and this test would pass for the wrong reason.
#[test]
fn a_stale_free_list_does_not_reissue_a_rehydrated_id() {
    let mut app = app_with_restored_state(CraniumIdAllocatorState {
        next_index: 5,
        free_list: vec![(2, 0), (1, 0)],
    });

    let rehydrated = app
        .world_mut()
        .spawn((CraniumTracked, rehydrated_id()))
        .id();

    // Spawned after the restore, so it is a genuinely new agent: it must not take index 1.
    let fresh = app.world_mut().spawn(CraniumTracked).id();

    app.update();

    let minted = *app
        .world()
        .get::<CraniumId>(fresh)
        .expect("a tracked entity is given an id on the first pass");

    assert_ne!(
        minted.index(),
        rehydrated_id().index(),
        "index 1 is live on a rehydrated entity and must not be reissued"
    );

    assert_eq!(
        app.world().get::<CraniumId>(rehydrated),
        Some(&rehydrated_id()),
        "adoption must not rewrite the id it was given"
    );

    let map = app.world().resource::<CraniumEntityMap>();

    assert_eq!(map.id_of(rehydrated), Some(rehydrated_id()));
    assert_eq!(map.id_of(fresh), Some(minted));
}

/// The half a host may choose to persist on its own: the watermark, without the recycled indices.
/// 
/// Nothing is recycled, so nothing can collide - but the index space has to continue where the saved
/// session left off rather than starting over underneath ids that are already in use.
#[test]
fn a_restored_watermark_continues_the_index_space() {
    let mut app = app_with_restored_state(CraniumIdAllocatorState {
        next_index: 100,
        free_list: Vec::new(),
    });

    let fresh = app.world_mut().spawn(CraniumTracked).id();

    app.update();

    let minted = *app
        .world()
        .get::<CraniumId>(fresh)
        .expect("a tracked entity is given an id on the first pass");

    assert_eq!(minted.index(), 100);
    assert_eq!(minted.generation(), 0);
}

/// A free list that agrees with the entities is honoured: recycling survives a reload when the two
/// halves of the save agree, which is what makes the exact-resume path worth having.
#[test]
fn a_consistent_free_list_keeps_recycling() {
    let mut app = app_with_restored_state(CraniumIdAllocatorState {
        next_index: 3,
        free_list: vec![(2, 4)],
    });

    let fresh = app.world_mut().spawn(CraniumTracked).id();

    app.update();

    let minted = *app
        .world()
        .get::<CraniumId>(fresh)
        .expect("a tracked entity is given an id on the first pass");

    assert_eq!(minted.index(), 2, "the recycled index is reused");
    assert_eq!(minted.generation(), 5, "and at a later generation");
}
