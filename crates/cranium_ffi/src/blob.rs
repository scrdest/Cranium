/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! The store that keeps encoded payloads alive across the FFI boundary.
//! 
//! A payload cannot be handed to the host as an owned pointer — the host has no idea how Cranium 
//! allocated it, and Cranium cannot know when the host is done with it. So the bytes stay here, 
//! keyed by an opaque handle, and [`FfiBlob`](crate::context::FfiBlob) is a borrowed view of an 
//! entry.
//! 
//! Two handle types, and the distinction matters:
//! 
//! * [`BlobHandle`](crate::context::BlobHandle) is `{ id, format }` — plain data, `Send + Sync`, so 
//!   it can travel along the internal channels and sit in a message until the host asks for it.
//! * [`FfiBlob`](crate::context::FfiBlob) adds `{ ptr, len }`, and is only produced at the moment the 
//!   message is handed to the host. Resolving earlier would be a use-after-free waiting to happen: 
//!   the backstop could reclaim the entry between queueing and delivery.
//! 
//! The host's obligation is exactly one call: release the handle when done. Two things make 
//! forgetting it survivable rather than fatal:
//! 
//! 1. **A GC backstop.** [`BlobStore::sweep`] drops entries older than a deadline, so a leaked 
//!    handle degrades into "held longer than intended" instead of unbounded growth.
//! 2. **Handles are never reused.** Ids come from a monotonic counter, so a stale handle resolves to 
//!    nothing rather than to somebody else's payload. That converts the nastiest possible bug — 
//!    reading another agent's context — into a null blob.

use alloc::vec::Vec;
use core::time::Duration;

use cranium_core::bevy::platform::collections::HashMap;
use cranium_core::bevy::platform::sync::{Mutex, MutexGuard, OnceLock};
use cranium_core::bevy::platform::time::Instant;

use crate::context::{BlobHandle, ContextFormat, FfiBlob};

/// How long an unreleased payload is kept before the backstop reclaims it.
/// 
/// Generous on purpose: this is not part of the protocol, it is the answer to "the host forgot". A 
/// host that holds a payload for a frame or two is behaving fine; one that holds it for a minute has 
/// a bug, and the memory is worth reclaiming by then.
pub const BLOB_DEFAULT_DEADLINE: Duration = Duration::from_secs(60);

struct Entry {
    bytes: Vec<u8>,
    born: Instant,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<u64, Entry>,
    /// Monotonic, never reused. Starts at 1 so that a zero handle always means "no payload".
    next_id: u64,
}

impl Inner {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_id: 1,
        }
    }
}

/// The process-wide store behind every [`FfiBlob`].
pub struct BlobStore;

fn store() -> &'static Mutex<Inner> {
    static STORE: OnceLock<Mutex<Inner>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Inner::new()))
}

/// Takes the lock, recovering from a poisoned mutex.
/// 
/// A panic while holding this lock leaves the map itself intact (it is a plain `HashMap`, and every 
/// mutation here is a single insert or remove), so refusing to serve payloads afterwards would turn 
/// one thread's panic into a permanently broken library. Recovering is the lesser evil.
fn lock() -> MutexGuard<'static, Inner> {
    store().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl BlobStore {
    /// Hands ownership of `bytes` to Cranium and returns a handle to it.
    pub fn store(bytes: Vec<u8>, format: ContextFormat) -> BlobHandle {
        if bytes.is_empty() {
            return BlobHandle::NONE;
        }

        let mut inner = lock();
        let id = inner.next_id;
        inner.next_id += 1;

        inner.entries.insert(
            id,
            Entry {
                bytes,
                born: Instant::now(),
            },
        );

        BlobHandle {
            id,
            format: format.tag(),
        }
    }

    /// Materializes a handle into a pointer view, for handing to the host.
    /// 
    /// Returns [`FfiBlob::NONE`] if the payload is gone — released already, or reclaimed by the 
    /// backstop. The host gets "no payload" rather than a dangling pointer, which is the whole point 
    /// of resolving late.
    pub fn resolve(handle: BlobHandle) -> FfiBlob {
        if handle.id == 0 {
            return FfiBlob::NONE;
        }

        let inner = lock();

        match inner.entries.get(&handle.id) {
            Some(entry) => {
                let len = entry.bytes.len();

                FfiBlob {
                    id: handle.id,
                    ptr: entry.bytes.as_ptr(),
                    len: u32::try_from(len).unwrap_or(u32::MAX),
                    format: handle.format,
                }
            }
            None => FfiBlob::NONE,
        }
    }

    /// Releases a handle. Returns `true` if it was live.
    /// 
    /// `false` means the handle was already released, already swept, or never existed. That is not an 
    /// error the caller has to handle — it just means there is nothing left to free.
    pub fn release(id: u64) -> bool {
        if id == 0 {
            return false;
        }

        lock().entries.remove(&id).is_some()
    }

    /// Drops every held payload, returning how many were reclaimed.
    /// 
    /// Called when the server stops. A library's process outlives the server - it may even start
    /// another one later - so payloads from a dead instance must not linger. Handles minted before a
    /// clear resolve to nothing rather than to whatever occupies the store afterwards, because ids
    /// keep advancing and are never reset.
    pub fn clear() -> usize {
        let mut inner = lock();
        let reclaimed = inner.entries.len();
        inner.entries.clear();
        reclaimed
    }

    /// Drops every entry older than `deadline`. Returns how many were reclaimed.
    pub fn sweep(deadline: Duration) -> usize {
        let mut inner = lock();
        let now = Instant::now();

        let stale: Vec<u64> = inner
            .entries
            .iter()
            // `>=`, not `>`: a zero deadline must mean "reclaim everything", including an entry
            // stored in this very clock tick. With `>` that promise silently does not hold.
            .filter(|(_, entry)| now.duration_since(entry.born) >= deadline)
            .map(|(id, _)| *id)
            .collect();

        for id in &stale {
            inner.entries.remove(id);
        }

        stale.len()
    }

    /// How many payloads are currently held. Diagnostics and tests only.
    pub fn live_count() -> usize {
        lock().entries.len()
    }

    /// Total bytes currently held. Diagnostics only.
    pub fn live_bytes() -> usize {
        lock().entries.values().map(|entry| entry.bytes.len()).sum()
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// The store is a process-wide singleton and several of these tests clear or sweep it wholesale,
    /// so under the default parallel runner one test can pull the floor out from under another.
    /// Serialising them is the only way for the assertions to mean anything.
    fn test_guard() -> MutexGuard<'static, ()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn clearing_empties_the_store_and_kills_live_handles() {
        let _guard = test_guard();

        let first = BlobStore::store(payload("a"), ContextFormat::Json);
        let second = BlobStore::store(payload("b"), ContextFormat::Json);

        assert!(BlobStore::clear() >= 2);

        assert!(BlobStore::resolve(first).is_none());
        assert!(BlobStore::resolve(second).is_none());
        assert!(!BlobStore::release(first.id), "nothing left to release");
    }

    #[test]
    fn a_handle_from_before_a_clear_cannot_read_after_it() {
        let _guard = test_guard();

        let before = BlobStore::store(payload("old"), ContextFormat::Json);
        BlobStore::clear();

        let after = BlobStore::store(payload("new"), ContextFormat::Json);

        assert_ne!(before.id, after.id, "ids must not be recycled across a restart");
        assert!(
            BlobStore::resolve(before).is_none(),
            "a handle from the previous instance must not read the new instance's data"
        );

        BlobStore::release(after.id);
    }

    fn payload(text: &str) -> Vec<u8> {
        text.as_bytes().to_vec()
    }

    #[test]
    fn a_stored_payload_is_readable_through_its_handle() {
        let _guard = test_guard();
        let handle = BlobStore::store(payload("hello"), ContextFormat::Json);
        let blob = BlobStore::resolve(handle);

        assert_ne!(blob.id, 0);
        assert!(!blob.is_none());
        assert_eq!(blob.len, 5);
        assert_eq!(blob.format, ContextFormat::Json.tag());

        let bytes = unsafe { core::slice::from_raw_parts(blob.ptr, blob.len as usize) };
        assert_eq!(bytes, b"hello");

        assert!(BlobStore::release(blob.id));
    }

    #[test]
    fn the_host_contract_is_store_resolve_read_release() {
        let _guard = test_guard();
        // Exactly the sequence a C host performs, in order: it receives a handle, reads the bytes it
        // points at, and releases. Anything that breaks this breaks every consumer.
        let handle = BlobStore::store(payload("read me"), ContextFormat::Cbor);

        let blob = BlobStore::resolve(handle);
        let bytes = unsafe { core::slice::from_raw_parts(blob.ptr, blob.len as usize) };
        assert_eq!(bytes, b"read me");

        assert!(BlobStore::release(blob.id));
        assert!(BlobStore::resolve(handle).is_none(), "a released handle is dead");
    }

    #[test]
    fn a_handle_is_send_so_it_can_travel_along_the_channels() {
        let _guard = test_guard();
        // The reason `BlobHandle` exists separately from `FfiBlob`: the raw pointer is not `Send`, 
        // and must not be computed until the moment of hand-off.
        fn assert_send<T: Send + Sync>() {}
        assert_send::<BlobHandle>();
    }

    #[test]
    fn resolving_a_swept_payload_yields_nothing_rather_than_a_dangling_pointer() {
        let _guard = test_guard();
        let handle = BlobStore::store(payload("gone"), ContextFormat::Json);
        BlobStore::sweep(Duration::ZERO);

        let blob = BlobStore::resolve(handle);

        assert!(blob.is_none());
        assert!(blob.ptr.is_null());
    }

    #[test]
    fn releasing_twice_is_not_an_error() {
        let _guard = test_guard();
        let handle = BlobStore::store(payload("once"), ContextFormat::Json);

        assert!(BlobStore::release(handle.id));
        assert!(!BlobStore::release(handle.id), "already released");
        assert!(!BlobStore::release(0), "the null handle releases nothing");
    }

    #[test]
    fn handles_are_never_reused() {
        let _guard = test_guard();
        let first = BlobStore::store(payload("a"), ContextFormat::Json);
        let first_id = first.id;
        BlobStore::release(first_id);

        let second = BlobStore::store(payload("b"), ContextFormat::Json);

        assert_ne!(second.id, first_id, "a stale handle must not resolve to new data");
        BlobStore::release(second.id);
    }

    #[test]
    fn an_empty_payload_gets_the_null_handle() {
        let _guard = test_guard();
        let handle = BlobStore::store(Vec::new(), ContextFormat::Json);

        assert!(handle.is_none());
        assert!(BlobStore::resolve(handle).is_none());
    }

    #[test]
    fn the_backstop_reclaims_forgotten_payloads() {
        let _guard = test_guard();
        let handle = BlobStore::store(payload("forgotten"), ContextFormat::Json);

        // Zero deadline: everything already born is stale by the time the sweep runs.
        let reclaimed = BlobStore::sweep(Duration::ZERO);

        assert!(reclaimed >= 1);
        assert!(!BlobStore::release(handle.id), "swept, so nothing left to release");
    }

    #[test]
    fn the_backstop_leaves_fresh_payloads_alone() {
        let _guard = test_guard();
        let handle = BlobStore::store(payload("fresh"), ContextFormat::Json);

        BlobStore::sweep(BLOB_DEFAULT_DEADLINE);

        assert!(BlobStore::release(handle.id), "still live after a sweep with a real deadline");
    }
}
