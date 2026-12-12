/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! The store that keeps payloads alive across the FFI boundary.
//! 
//! A payload cannot be handed to the host as an owned pointer — the host has no idea how Cranium 
//! allocated it, and Cranium cannot know when the host is done with it. So the bytes stay here, 
//! keyed by an opaque handle, and [`FfiBlob`](crate::context::FfiBlob) is a borrowed view of an 
//! entry.
//! 
//! # One store for everything Cranium hands out
//! 
//! Serialized `Context`s and outbound text (error messages, `NoActionChosen` comments) both live 
//! here. A string is a payload like any other, so the host has exactly one obligation — release the 
//! handles it is given — and a stale handle degrades to "no payload" rather than to whatever occupies 
//! that memory now.
//! 
//! Two handle types, and the distinction matters:
//! 
//! * [`BlobHandle`](crate::context::BlobHandle) is `{ id, format }` — plain data, `Send + Sync`, so 
//!   it can travel along the internal channels and sit in a message until the host asks for it.
//! * [`FfiBlob`](crate::context::FfiBlob) adds `{ ptr, len }`, and is only produced at the moment the 
//!   message is handed to the host. Resolving earlier would be a use-after-free waiting to happen: 
//!   the backstop could reclaim the entry between queueing and delivery.
//! 
//! # Handles carry a claim tag
//! 
//! A handle is `(claim << CLAIM_BITS) | slot_index`. The index half is a slot number and is reused 
//! constantly; the claim half is a tag drawn from one store-wide counter, so no two issuances ever
//! share a tag. Slots are recycled through a free list, which is what keeps the index space bounded by
//! *peak concurrent* payloads rather than by total allocations.
//! 
//! Because a tag names exactly one issuance, the check in [`BlobStore::resolve`] is an identity check:
//! a handle from any earlier occupant of a recycled slot fails it and resolves to nothing. Nothing is
//! ever invalidated in bulk, so a handle the host is holding stays readable until the host releases it
//! or the backstop reclaims it, however much traffic flows past in the meantime — see [`CLAIM_BITS`]
//! for the lifecycle and for what the counter's wraparound does and does not affect.
//! 
//! [`CLAIM_BITS`] divides the 64-bit handle between the two halves and is the knob for the trade: at 
//! 44/20 that is ~1.05 million concurrent payloads and ~1.8e13 claims before the counter comes around
//! again. A claim is never 0, so a zeroed handle stays invalid.
//! 
//! # The host's two obligations
//! 
//! 1. **A GC backstop.** [`BlobStore::sweep`] drops entries older than a deadline, so a leaked 
//!    handle degrades into "held longer than intended" instead of unbounded growth.
//! 2. **Release.** One call per handle, and a stale handle resolves to nothing rather than to 
//!    somebody else's payload. That converts the nastiest possible bug — reading another agent's 
//!    context — into a null blob.

use alloc::vec::Vec;
use core::time::Duration;

use cranium_core::bevy::platform::sync::{Mutex, MutexGuard, OnceLock};
use cranium_core::bevy::platform::time::Instant;

use crate::context::{BlobHandle, ContextFormat, FfiBlob, BLOB_FORMAT_TEXT};

/// How long an unreleased payload is kept before the backstop reclaims it.
/// 
/// Generous on purpose: this is not part of the protocol, it is the answer to "the host forgot". A 
/// host that holds a payload for a frame or two is behaving fine; one that holds it for a minute has 
/// a bug, and the memory is worth reclaiming by then.
pub const BLOB_DEFAULT_DEADLINE: Duration = Duration::from_secs(60);

/// How many bits of a handle encode the claim tag; the rest encode the slot index.
/// 
/// A handle is an opaque `u64` either way, so this is a purely internal trade and changing it does 
/// not touch the ABI:
/// 
/// * **More claim bits** mean the counter takes longer to come round to a value it has already 
///   used. The default 44 gives ~1.8e13 claims: about 56 years of continuous traffic at 10,000 claims
///   a second, 557 years at 1,000.
/// * **More index bits** mean more payloads can be live at once. At 20 bits that is ~1.05 million 
///   concurrent blobs, which is well past anything a game will hold - concurrency tracks payloads 
///   held by the host at one moment, not the number ever minted.
/// 
/// The counter itself is a `u64`, so this goes up to 63 bits and changing the const is the whole 
/// change: no other code assumes a width. The trade is steep in both directions - 40/24 gives ~16.7 
/// million concurrent payloads but wraps in ~3.5 years at 10,000 claims a second, 48/16 gives ~890 
/// years against 65,536 concurrent - so pick it for the deployment rather than inheriting the default.
/// 
/// # Lifecycle of a handle
/// 
/// A handle dies in exactly three ways, and "another claim arrived" is not one of them:
/// 
/// * it is released;
/// * its payload is reclaimed by the backstop after [`BLOB_DEFAULT_DEADLINE`];
/// * its slot is reused after that, which stamps the slot with a newer claim.
/// 
/// Drawing tags from one store-wide counter is what makes that hold: each value the counter hands out
/// is used once, so the compare in [`BlobStore::resolve`] is an identity check rather than an age 
/// test, and issuing a handle can never displace one somebody else is holding.
/// 
/// The counter is finite, so after ~1.8e13 claims it comes back around to values it has already used,
/// and a handle held across that wrap could in principle match a fresh claim on the same slot. The
/// backstop is what keeps that unreachable: no entry - and therefore no resolvable handle - survives
/// longer than [`BLOB_DEFAULT_DEADLINE`], which is a minuscule fraction of the cycle at any plausible
/// claim rate.
pub const CLAIM_BITS: u32 = 44;

const INDEX_BITS: u32 = 64 - CLAIM_BITS;
const INDEX_MASK: u64 = (1u64 << INDEX_BITS) - 1;
const CLAIM_SHIFT: u32 = INDEX_BITS;

/// Highest claim the counter can issue before it wraps back to 1.
/// 
/// A `u64` on purpose: [`CLAIM_BITS`] is a knob, so the counter has to be able to express the maximum
/// of a field wider than the default — a counter sized to the default would silently cap the knob at
/// its own default.
const MAX_CLAIM: u64 = (1u64 << CLAIM_BITS) - 1;

const _: () = {
    // A zero-length index field would make every handle identical; a zero-length claim field would
    // make the staleness check meaningless.
    assert!(CLAIM_BITS >= 1, "CLAIM_BITS must leave room for at least one index bit");
    assert!(CLAIM_BITS <= 63, "CLAIM_BITS must leave room for at least one index bit");
};

/// Packs the two halves into the opaque handle the host sees.
/// 
/// Claim 0 means "never issued", so the all-zero handle — the "no payload" value — can never collide
/// with a real one.
const fn pack(index: u32, claim: u64) -> u64 {
    (claim << CLAIM_SHIFT) | (index as u64 & INDEX_MASK)
}

/// Splits a handle back into `(slot_index, claim)`.
const fn unpack(id: u64) -> (u32, u64) {
    ((id & INDEX_MASK) as u32, id >> CLAIM_SHIFT)
}

/// The next claim to issue, cycling through `1..=MAX_CLAIM` and never landing on 0.
const fn next_claim(current: u64) -> u64 {
    if current >= MAX_CLAIM {
        1
    } else {
        current + 1
    }
}

struct Entry {
    bytes: Vec<u8>,
    /// Length of the payload inside `bytes`.
    /// 
    /// Not always `bytes.len()`: text blobs keep a convenience NUL terminator past the payload, so a 
    /// C consumer can treat the pointer as an ordinary string. Everything that hands bytes to a 
    /// reader slices to this length, which is what keeps that NUL out of the payload a host sees.
    len: usize,
    born: Instant,
}

struct Slot {
    /// 0 means "never issued". Set to the store's frontier claim every time the slot is handed out.
    claim: u64,
    entry: Option<Entry>,
}

#[derive(Default)]
struct Inner {
    slots: Vec<Slot>,
    /// Indices of released slots, ready to be handed out again.
    free: Vec<u32>,
    live: usize,
    /// The last claim issued. One counter for the whole store, so a tag names exactly one issuance.
    frontier: u64,
}

impl Inner {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            live: 0,
            frontier: 0,
        }
    }

    /// Claims a slot and returns `(index, claim)`, or `None` if the index space is exhausted.
    /// 
    /// The claim comes from the store-wide frontier rather than from the slot's own history, so it is 
    /// unique to this issuance.
    fn claim(&mut self) -> Option<(u32, u64)> {
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                // Every index has been handed out at least once; grow if there is room left.
                let index = u32::try_from(self.slots.len()).ok()?;
                if index as u64 > INDEX_MASK {
                    return None;
                }

                self.slots.push(Slot {
                    claim: 0,
                    entry: None,
                });

                index
            }
        };

        self.frontier = next_claim(self.frontier);
        self.slots[index as usize].claim = self.frontier;

        Some((index, self.frontier))
    }

    /// Resolves a handle against the slot table, enforcing the claim.
    /// 
    /// Claims are unique per issuance, so this is an identity check: the only way to match is to be the
    /// issuance that produced the slot's current occupant.
    fn entry_for(&self, id: u64) -> Option<&Entry> {
        let (index, claim) = unpack(id);

        let slot = self.slots.get(index as usize)?;

        // The whole point of the claim: a handle from a previous occupant of this slot is dead, even 
        // though its index is perfectly valid.
        if slot.claim != claim {
            return None;
        }

        slot.entry.as_ref()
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
/// A panic while holding this lock leaves the map itself intact (every mutation here is a single 
/// insert or remove), so refusing to serve payloads afterwards would turn one thread's panic into a 
/// permanently broken library. Recovering is the lesser evil.
fn lock() -> MutexGuard<'static, Inner> {
    store().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl BlobStore {
    /// Hands ownership of `bytes` to Cranium and returns a handle to it.
    pub fn store(bytes: Vec<u8>, format: ContextFormat) -> BlobHandle {
        if bytes.is_empty() {
            return BlobHandle::NONE;
        }

        let len = bytes.len();

        Self::store_with_format(bytes, len, format.tag())
    }

    /// Stores an opaque Cranium payload under a Cranium-defined format tag.
    /// 
    /// For payloads that are not `Context`s and not text, so they have no [`ContextFormat`] of their
    /// own - see [`BLOB_FORMAT_TEXT`](crate::context::BLOB_FORMAT_TEXT) for the same reasoning. The
    /// tag is what lets a host tell the kinds apart without guessing from the bytes.
    pub fn store_tagged(bytes: Vec<u8>, format: u16) -> BlobHandle {
        if bytes.is_empty() {
            return BlobHandle::NONE;
        }

        let len = bytes.len();

        Self::store_with_format(bytes, len, format)
    }

    /// Stores a string as a text blob, for error messages and the like.
    /// 
    /// The bytes are NUL-terminated even though the length is explicit, so a C host can use it as a 
    /// plain `char *` (or with `%.*s`, which is the safer idiom). The trailing NUL is *not* counted 
    /// in the length, and trailing NULs in the input are stripped first: a caller may well have 
    /// terminated its string already, and a second terminator does not belong in a log line. An 
    /// interior NUL would truncate a `%s` consumer, so it is replaced rather than preserved.
    pub fn store_text(text: &str) -> BlobHandle {
        let trimmed = text.trim_end_matches('\0');

        if trimmed.is_empty() {
            return BlobHandle::NONE;
        }

        let mut bytes = Vec::with_capacity(trimmed.len() + 1);
        for byte in trimmed.as_bytes() {
            bytes.push(if *byte == 0 { b'?' } else { *byte });
        }
        bytes.push(0);

        Self::store_with_format(bytes, trimmed.len(), BLOB_FORMAT_TEXT)
    }

    /// Shared tail of every store path: `len` is the payload length, which may be shorter than 
    /// `bytes` when a terminator was appended for C consumers.
    fn store_with_format(bytes: Vec<u8>, len: usize, format: u16) -> BlobHandle {
        let mut inner = lock();

        let Some((index, claim)) = inner.claim() else {
            #[cfg(feature = "logging")]
            cranium_core::bevy::log::error!(
                "Blob store is out of slots ({} bits of index space); dropping a {} byte payload.",
                INDEX_BITS, bytes.len()
            );
            return BlobHandle::NONE;
        };

        inner.slots[index as usize].entry = Some(Entry {
            bytes,
            len,
            born: Instant::now(),
        });
        inner.live += 1;

        BlobHandle {
            id: pack(index, claim),
            format,
        }
    }

    /// Materializes a handle into a pointer view, for handing to the host.
    /// 
    /// Returns [`FfiBlob::NONE`] if the payload is gone — released already, reclaimed by the backstop, 
    /// or addressed by a handle whose claim predates the slot's current occupant. The host gets 
    /// "no payload" rather than a dangling pointer, which is the whole point of resolving late.
    pub fn resolve(handle: BlobHandle) -> FfiBlob {
        if handle.id == 0 {
            return FfiBlob::NONE;
        }

        let inner = lock();

        match inner.entry_for(handle.id) {
            Some(entry) => {
                FfiBlob {
                    id: handle.id,
                    ptr: entry.bytes.as_ptr(),
                    len: u32::try_from(entry.len).unwrap_or(u32::MAX),
                    format: handle.format,
                }
            }
            None => FfiBlob::NONE,
        }
    }

    /// Reads a payload by handle without handing out a pointer.
    /// 
    /// Useful for text (logging, `Display`) and for anything that would rather copy than borrow. The 
    /// closure runs under the store's lock, so it must not call back into the store.
    pub fn with_bytes<R>(id: u64, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
        if id == 0 {
            return None;
        }

        let inner = lock();
        inner
            .entry_for(id)
            .map(|entry| read(&entry.bytes[..entry.len]))
    }

    /// Releases a handle. Returns `true` if it was live.
    /// 
    /// `false` means the handle was already released, already swept, or predates the current 
    /// occupant of its slot. That is not an error the caller has to handle — it just means there is 
    /// nothing left to free.
    pub fn release(id: u64) -> bool {
        if id == 0 {
            return false;
        }

        let mut inner = lock();
        let (index, claim) = unpack(id);

        let Some(slot) = inner.slots.get_mut(index as usize) else {
            return false;
        };

        if slot.claim != claim || slot.entry.take().is_none() {
            return false;
        }

        inner.live -= 1;
        inner.free.push(index);
        true
    }

    /// Drops every held payload, returning how many were reclaimed.
    /// 
    /// Called when the server stops. A library's process outlives the server - it may even start
    /// another one later - so payloads from a dead instance must not linger. Slot *claims* are 
    /// deliberately left alone: handles minted before a clear must not resolve to whatever occupies 
    /// the store afterwards, and keeping the claims advancing is what guarantees that.
    pub fn clear() -> usize {
        let mut inner = lock();

        let mut freed: Vec<u32> = Vec::new();

        for (index, slot) in inner.slots.iter_mut().enumerate() {
            if slot.entry.take().is_some() {
                freed.push(index as u32);
            }
        }

        let reclaimed = freed.len();

        inner.live = 0;
        inner.free.extend(freed);
        reclaimed
    }

    /// Drops every entry older than `deadline`. Returns how many were reclaimed.
    pub fn sweep(deadline: Duration) -> usize {
        let mut inner = lock();
        let now = Instant::now();

        let mut stale: Vec<u32> = Vec::new();

        for (index, slot) in inner.slots.iter().enumerate() {
            // `>=`, not `>`: a zero deadline must mean "reclaim everything", including an entry
            // stored in this very clock tick. With `>` that promise silently does not hold.
            let is_stale = match &slot.entry {
                Some(entry) => now.duration_since(entry.born) >= deadline,
                None => false,
            };

            if is_stale {
                stale.push(index as u32);
            }
        }

        for index in &stale {
            inner.slots[*index as usize].entry = None;
            inner.free.push(*index);
        }

        inner.live -= stale.len();
        stale.len()
    }

    /// How many payloads are currently held. Diagnostics and tests only.
    pub fn live_count() -> usize {
        lock().live
    }

    /// Total bytes currently held. Diagnostics only.
    pub fn live_bytes() -> usize {
        lock()
            .slots
            .iter()
            .filter_map(|slot| slot.entry.as_ref())
            .map(|entry| entry.bytes.len())
            .sum()
    }

    /// How many slots the store has ever had to allocate. Diagnostics only.
    /// 
    /// This is the number recycling is supposed to keep down: it should track peak concurrent 
    /// payloads, not total payloads ever stored.
    pub fn slot_count() -> usize {
        lock().slots.len()
    }

    /// How many slots the table can hold without reallocating. Diagnostics and tests only.
    pub fn slot_capacity() -> usize {
        lock().slots.capacity()
    }

    /// Preallocates the slot table for `slots` concurrent payloads, so steady-state minting never 
    /// reallocates.
    /// 
    /// The table otherwise grows on demand — doubling, so a process sees a handful of reallocations in
    /// its lifetime rather than one per payload. This trades that for a resident floor: a slot costs
    /// 56 bytes, so room for a thousand payloads is ~55 KB and room for the full index space is ~59 MB.
    /// 
    /// `slots` is clamped to the index space, since room for payloads that could never be minted is
    /// just memory. Capacity never shrinks and a smaller value does nothing, so calling this once at 
    /// startup with the host's concurrency ceiling is enough.
    pub fn reserve(slots: usize) {
        // On a 32-bit target the index space itself is past what a `Vec` can hold, so this saturates
        // rather than wrapping.
        let addressable = usize::try_from(INDEX_MASK).unwrap_or(usize::MAX).saturating_add(1);
        let wanted = slots.min(addressable);

        let mut inner = lock();

        let slots_missing = wanted.saturating_sub(inner.slots.len());
        if slots_missing > 0 {
            inner.slots.reserve(slots_missing);
        }

        let free_missing = wanted.saturating_sub(inner.free.len());
        if free_missing > 0 {
            inner.free.reserve(free_missing);
        }
    }
}

/// Serialises the tests that mutate the process-wide store. Shared by every test module in the 
/// crate, because the store is a singleton: without this, a test in one module can pull the floor 
/// out from under a test in another.
#[cfg(test)]
pub(crate) fn test_store_guard() -> MutexGuard<'static, ()> {
    static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
    GUARD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod test {
    use super::*;
    use alloc::string::String;

    /// See [`test_store_guard`].
    fn test_guard() -> MutexGuard<'static, ()> {
        test_store_guard()
    }

    fn payload(text: &str) -> Vec<u8> {
        text.as_bytes().to_vec()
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

        assert_ne!(
            before.id, after.id,
            "the claim must differ even when the slot index is recycled"
        );
        assert!(
            BlobStore::resolve(before).is_none(),
            "a handle from the previous instance must not read the new instance's data"
        );

        BlobStore::release(after.id);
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

    #[test]
    fn a_released_slot_is_reused_with_a_new_claim() {
        let _guard = test_guard();
        BlobStore::clear();

        let first = BlobStore::store(payload("first"), ContextFormat::Json);
        assert!(BlobStore::release(first.id));

        let second = BlobStore::store(payload("second"), ContextFormat::Json);

        let (first_index, first_claim) = unpack(first.id);
        let (second_index, second_claim) = unpack(second.id);

        assert_eq!(first_index, second_index, "the slot should have been recycled");
        assert_ne!(first_claim, second_claim, "but not with the same claim");
        assert_ne!(first.id, second.id);

        assert!(
            BlobStore::resolve(first).is_none(),
            "the stale handle must not read the new occupant's bytes"
        );
        assert!(!BlobStore::release(first.id), "and must not free them either");
        assert!(!BlobStore::resolve(second).is_none(), "the live handle is unaffected");

        BlobStore::release(second.id);
    }

    #[test]
    fn recycling_bounds_the_slot_count() {
        let _guard = test_guard();
        BlobStore::clear();

        // The store is process-wide and earlier tests may have grown it, so the assertion is that
        // recycling adds nothing, not that the table is small in absolute terms.
        let slots_before = BlobStore::slot_count();

        for _ in 0..1_000 {
            let handle = BlobStore::store(payload("transient"), ContextFormat::Json);
            assert!(BlobStore::release(handle.id));
        }

        assert_eq!(BlobStore::live_count(), 0);
        assert_eq!(
            BlobStore::slot_count(),
            slots_before,
            "a thousand store/release cycles should reuse slots, not allocate new ones"
        );
    }

    #[test]
    fn reserving_capacity_takes_growth_off_the_minting_path() {
        let _guard = test_guard();
        BlobStore::clear();

        let wanted = BlobStore::slot_count() + 256;
        BlobStore::reserve(wanted);

        let capacity = BlobStore::slot_capacity();
        assert!(capacity >= wanted, "asked for {} slots, got {}", wanted, capacity);

        // Churn well past the reservation: neither the table nor the free list may reallocate.
        for _ in 0..2_000 {
            let handle = BlobStore::store(payload("churn"), ContextFormat::Json);
            assert!(BlobStore::release(handle.id));
        }

        assert_eq!(BlobStore::slot_capacity(), capacity, "reserved capacity should be stable");
        assert!(BlobStore::slot_count() <= wanted, "and the table should stay inside it");
    }

    #[test]
    fn slot_metadata_stays_within_a_cache_line() {
        // The table holds one of these per *concurrently live* payload; the payload bytes are a 
        // separate allocation. Keeping a slot inside a cache line is what makes the table's footprint 
        // a rounding error next to the payloads it tracks.
        assert!(
            core::mem::size_of::<Slot>() <= 64,
            "slot metadata is {} bytes, so the table would dominate the store's footprint",
            core::mem::size_of::<Slot>()
        );

        // `Vec` carries a null-pointer niche, so wrapping an entry in `Option` costs nothing.
        assert_eq!(
            core::mem::size_of::<Option<Entry>>(),
            core::mem::size_of::<Entry>(),
            "Option<Entry> should be free rather than padded"
        );
    }

    #[test]
    fn the_layout_round_trips_at_both_extremes() {
        // `CLAIM_BITS` is a knob, so exercise the corners of the packing rather than trusting the
        // masks to keep their meanings when the split moves.
        let corners = [
            (0u32, 1u64),
            (INDEX_MASK as u32, 1),
            (0, MAX_CLAIM),
            (INDEX_MASK as u32, MAX_CLAIM),
        ];

        for (index, claim) in corners {
            let id = pack(index, claim);
            assert_eq!(unpack(id), (index, claim), "round trip failed for id {:#x}", id);
        }

        assert_eq!(pack(0, 0), 0, "the null handle is exactly zero");
        assert_ne!(pack(1, 0), 0, "any real index packs to something non-zero");
    }

    #[test]
    fn the_null_handle_can_never_be_minted() {
        let _guard = test_guard();
        BlobStore::clear();

        // Slot 0 with claim 0 is the "no payload" value, so the first issuance must start at claim 1
        // even when the claim field wraps.
        for _ in 0..4 {
            let handle = BlobStore::store(payload("x"), ContextFormat::Json);
            assert_ne!(handle.id, 0, "a real handle must never collide with NONE");
            BlobStore::release(handle.id);
        }
    }

    #[test]
    fn the_counter_wraps_without_retiring_any_slot() {
        let _guard = test_guard();
        BlobStore::clear();

        let first = BlobStore::store(payload("a"), ContextFormat::Json);
        let (index, _) = unpack(first.id);
        assert!(BlobStore::release(first.id));

        // Park the counter at the edge, so the next claim is the one that wraps.
        lock().frontier = MAX_CLAIM;

        let wrapped = BlobStore::store(payload("b"), ContextFormat::Json);

        assert_eq!(unpack(wrapped.id).0, index, "the slot is still in service");
        assert_eq!(unpack(wrapped.id).1, 1, "the counter restarts at 1, never at 0");
        assert!(!BlobStore::resolve(wrapped).is_none());

        BlobStore::release(wrapped.id);
    }

    #[test]
    fn claims_are_unique_across_the_whole_store() {
        let _guard = test_guard();
        BlobStore::clear();

        // One counter for every slot, so no two issuances can share a tag. That is what makes the
        // compare an identity check rather than an age test.
        let mut claims = Vec::new();
        let mut handles = Vec::new();

        for _ in 0..64 {
            let handle = BlobStore::store(payload("x"), ContextFormat::Json);
            claims.push(unpack(handle.id).1);
            handles.push(handle);
        }

        claims.sort_unstable();
        claims.dedup();
        assert_eq!(claims.len(), 64, "every issuance gets a distinct tag");

        for handle in handles {
            assert!(BlobStore::release(handle.id));
        }
    }

    #[test]
    fn minting_across_the_wrap_leaves_outstanding_handles_alone() {
        let _guard = test_guard();
        BlobStore::clear();

        // The case that motivates all of this: two claims microseconds apart, one on each side of the
        // wraparound. The first handle must not be collateral damage of the second claim.
        let before = BlobStore::store(payload("before"), ContextFormat::Json);

        lock().frontier = MAX_CLAIM - 1;

        let at_the_edge = BlobStore::store(payload("at the edge"), ContextFormat::Json);
        assert_eq!(unpack(at_the_edge.id).1, MAX_CLAIM, "the last claim before the wrap");

        let after_the_wrap = BlobStore::store(payload("after"), ContextFormat::Json);
        assert_eq!(unpack(after_the_wrap.id).1, 1, "the counter restarts at 1, never at 0");

        // Nothing invalidates in bulk, so both earlier handles are still live and still releasable.
        for handle in [before, at_the_edge] {
            assert!(!BlobStore::resolve(handle).is_none(), "still readable across the wrap");
        }

        assert!(BlobStore::release(at_the_edge.id), "still releasable across the wrap");
        assert!(BlobStore::release(before.id));
        assert!(BlobStore::release(after_the_wrap.id));
    }

    #[test]
    fn text_blobs_are_terminated_readable_and_released_like_any_other() {
        let _guard = test_guard();
        BlobStore::clear();

        let handle = BlobStore::store_text("something went wrong");
        let blob = BlobStore::resolve(handle);

        assert_eq!(blob.format, BLOB_FORMAT_TEXT);
        assert!(blob.is_text());
        assert_eq!(blob.len as usize, "something went wrong".len(), "the NUL is not counted");

        // A C consumer may treat it as an ordinary string, so the terminator has to be there.
        let bytes = unsafe { core::slice::from_raw_parts(blob.ptr, blob.len as usize + 1) };
        assert_eq!(bytes[blob.len as usize], 0);
        assert_eq!(core::ffi::CStr::from_bytes_with_nul(bytes).unwrap().to_str().unwrap(), "something went wrong");

        assert!(BlobStore::release(blob.id));
    }

    #[test]
    fn store_text_strips_a_terminator_the_caller_already_added() {
        let _guard = test_guard();
        BlobStore::clear();

        let handle = BlobStore::store_text("Bad payload\0");
        let text = BlobStore::with_bytes(handle.id, |bytes| String::from_utf8_lossy(bytes).into_owned());

        assert_eq!(text.as_deref(), Some("Bad payload"), "no stray NUL in the rendered message");

        BlobStore::release(handle.id);
    }

    #[test]
    fn reading_a_released_text_blob_yields_nothing_instead_of_memory() {
        let _guard = test_guard();
        BlobStore::clear();

        let handle = BlobStore::store_text("transient");
        BlobStore::release(handle.id);

        assert!(BlobStore::with_bytes(handle.id, |bytes| bytes.len()).is_none());
    }

    #[test]
    fn every_slot_reuse_advances_the_claim() {
        let _guard = test_guard();
        BlobStore::clear();

        let mut claims = Vec::new();

        for _ in 0..8 {
            let handle = BlobStore::store(payload("again"), ContextFormat::Json);
            claims.push(unpack(handle.id));
            BlobStore::release(handle.id);
        }

        let first_index = claims[0].0;
        assert!(claims.iter().all(|(index, _)| *index == first_index), "one slot, reused");

        for pair in claims.windows(2) {
            assert_ne!(pair[0].1, pair[1].1, "each reuse needs a fresh claim");
        }
    }
}
