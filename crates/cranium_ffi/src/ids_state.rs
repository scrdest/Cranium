/*
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
If a copy of the MPL was not distributed with this file,
You can obtain one at https://mozilla.org/MPL/2.0/.
*/
//! The allocator state as bytes, for the trip across the boundary.
//! 
//! Two `u32`s and a run of index/generation pairs need no self-describing format: the layout below is
//! fixed, little-endian, and small enough to read in the hand. What it does need is a version, because
//! a save written by one build has to be recognised - or rejected - by another rather than
//! reinterpreted.
//! 
//! ```text
//! u32 version        // IDS_STATE_VERSION; anything else is refused, not guessed at
//! u32 next_index     // the watermark
//! u32 count          // how many recycled indices follow
//! count x ( u32 index, u32 generation )
//! ```
//! 
//! The payload travels as a blob under [`BLOB_FORMAT_IDS_STATE`](crate::context::BLOB_FORMAT_IDS_STATE),
//! so it inherits the handle lifecycle every other payload has: the host releases it, and a stale
//! handle resolves to nothing rather than to somebody else's bytes.

use alloc::vec;
use alloc::vec::Vec;

use cranium_core::ids::CraniumIdAllocatorState;

use crate::blob::BlobStore;
use crate::context::{BlobHandle, BLOB_FORMAT_IDS_STATE};

/// The layout version this build writes and accepts.
/// 
/// Bumped when the layout changes shape. A decoder that sees anything else returns `None` rather
/// than reading the bytes as if they were this version - the difference between a savefile that is
/// refused and one that is silently misread.
pub const IDS_STATE_VERSION: u32 = 1;

/// Bytes before the first entry: version, watermark, count.
const HEADER_LEN: usize = 12;

/// Bytes per recycled index: the index and the generation it was freed at.
const ENTRY_LEN: usize = 8;

/// Encodes the state of a snapshot into its wire form.
/// 
/// `indices` and `generations` are the parallel buffers produced by
/// [`CraniumIdAllocatorState::write_free_list`]; the shorter of the two bounds the count.
pub fn encode(next_index: u32, indices: &[u32], generations: &[u32]) -> Vec<u8> {
    let count = indices.len().min(generations.len());
    let mut bytes = Vec::with_capacity(HEADER_LEN + count * ENTRY_LEN);

    bytes.extend_from_slice(&IDS_STATE_VERSION.to_le_bytes());
    bytes.extend_from_slice(&next_index.to_le_bytes());
    bytes.extend_from_slice(&(count as u32).to_le_bytes());

    for (index, generation) in indices.iter().zip(generations.iter()).take(count) {
        bytes.extend_from_slice(&index.to_le_bytes());
        bytes.extend_from_slice(&generation.to_le_bytes());
    }

    bytes
}

/// Decodes a payload produced by [`encode`].
/// 
/// Returns `None` for anything this build cannot read with confidence: a foreign version, a
/// truncated body, or a count that disagrees with the length of the payload. Trailing bytes are
/// refused too, since a longer payload than the count describes means the two disagree about what
/// was written.
pub fn decode(bytes: &[u8]) -> Option<CraniumIdAllocatorState> {
    if bytes.len() < HEADER_LEN {
        return None;
    }

    let version = u32::from_le_bytes(bytes[0..4].try_into().ok()?);

    if version != IDS_STATE_VERSION {
        return None;
    }

    let next_index = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let count = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;

    if bytes.len() != HEADER_LEN + count.checked_mul(ENTRY_LEN)? {
        return None;
    }

    let mut indices = Vec::with_capacity(count);
    let mut generations = Vec::with_capacity(count);

    for entry in bytes[HEADER_LEN..].chunks_exact(ENTRY_LEN) {
        indices.push(u32::from_le_bytes(entry[0..4].try_into().ok()?));
        generations.push(u32::from_le_bytes(entry[4..8].try_into().ok()?));
    }

    Some(CraniumIdAllocatorState::from_parts(next_index, &indices, &generations))
}

/// Stores an allocator state as a blob, returning the handle the host must release.
pub fn store(state: &CraniumIdAllocatorState) -> BlobHandle {
    let count = state.recycled_count();
    let mut indices = vec![0u32; count];
    let mut generations = vec![0u32; count];

    state.write_free_list(&mut indices, &mut generations);

    BlobStore::store_tagged(
        encode(state.next_index, &indices, &generations),
        BLOB_FORMAT_IDS_STATE,
    )
}

/// Reads an allocator state back out of a blob handle.
/// 
/// A stale or unknown handle resolves to `None`, which a caller should treat as "no state to restore"
/// rather than as an error: that is exactly the safe-resume case.
pub fn load(id: u64) -> Option<CraniumIdAllocatorState> {
    BlobStore::with_bytes(id, decode).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> CraniumIdAllocatorState {
        CraniumIdAllocatorState {
            next_index: 9,
            free_list: vec![(2, 1), (5, 0)],
        }
    }

    #[test]
    fn a_state_survives_the_round_trip() {
        let state = state();

        let mut indices = vec![0u32; state.recycled_count()];
        let mut generations = vec![0u32; state.recycled_count()];

        state.write_free_list(&mut indices, &mut generations);

        let decoded = decode(&encode(state.next_index, &indices, &generations))
            .expect("a payload this build wrote must decode");

        assert_eq!(decoded, state);
    }

    /// Safe resume is a real state, so an empty free list has to round-trip as an empty list rather
    /// than as a missing payload.
    #[test]
    fn a_watermark_alone_survives_the_round_trip() {
        let state = CraniumIdAllocatorState {
            next_index: 4,
            free_list: Vec::new(),
        };

        let decoded = decode(&encode(4, &[], &[])).expect("an empty free list is still a payload");

        assert_eq!(decoded, state);
    }

    #[test]
    fn a_foreign_version_is_refused() {
        let mut bytes = encode(4, &[], &[]);
        bytes[0] = 99;

        assert!(decode(&bytes).is_none());
    }

    /// A truncated body must be refused, not decoded as far as it goes: half a free list restored
    /// silently would inflate the index space while looking like success.
    #[test]
    fn a_truncated_payload_is_refused() {
        let bytes = encode(9, &[2, 5], &[1, 0]);

        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
    }

    /// A count that disagrees with the length is the same class of lie in the other direction.
    #[test]
    fn a_count_that_overshoots_the_body_is_refused() {
        let mut bytes = encode(9, &[2], &[1]);
        bytes[8] = bytes[8].wrapping_add(1);

        assert!(decode(&bytes).is_none());
    }

    #[test]
    fn a_payload_shorter_than_the_header_is_refused() {
        assert!(decode(&[0u8; 4]).is_none());
    }
}
