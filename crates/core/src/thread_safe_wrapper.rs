/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! An abstraction over whatever thread-safe shared pointer type (i.e. Arc<T>-like) 
//! the library has decided to use. 
//! 
//! This is used by Cranium for any possibly-parallel scenario where we need 
//! cheap clone()s or dynamic dispatch, e.g. for registering user `Systems`.
//! 
//! The backing library's datatype should be treated as a hidden implementation detail 
//! for the overwhelming majority of possible purposes.
use bevy::platform::sync::Arc;
use bevy::platform::sync::Weak;

/// The underlying 'backend' type for ThreadSafeRef
type ThreadSafeRefValue<T> = Arc<T>;

/// The underlying 'backend' type for [`ThreadSafeWeak`].
type ThreadSafeWeakValue<T> = Weak<T>;

/// An abstraction over whatever thread-safe shared pointer type (i.e. [`Arc<T>`]-like) 
/// the library has decided to use.
/// 
/// This is used by Cranium for any possibly-parallel scenario where we need 
/// cheap clone()s or dynamic dispatch, e.g. for registering user `Systems`.
/// 
/// The backing library's datatype should be treated as a hidden implementation detail 
/// for the overwhelming majority of possible purposes.
/// 
/// Note that this type does NOT provide weakrefs (e.g. [`alloc::sync::Weak`])! 
/// 
/// Any abstracted weakrefs used by the library will be provided separately, if at all.
#[derive(Debug, Default, bevy::reflect::Reflect)]
pub struct ThreadSafeRef<T: ?Sized> {
    pub(crate) wrapped: ThreadSafeRefValue<T>
}

impl<T> ThreadSafeRef<T> {
    #[inline]
    pub fn new(val: T) -> Self {
        Self { wrapped: Arc::new(val) }
    }
}

impl<T: ?Sized> ThreadSafeRef<T> {
    #[inline]
    pub fn new_from_ref(val: ThreadSafeRefValue<T>) -> Self {
        Self { wrapped: val }
    }
}

impl<T: ?Sized> Clone for ThreadSafeRef<T> {
    fn clone(&self) -> Self {
        Self::new_from_ref(self.wrapped.clone())
    }
}

impl<T: ?Sized> From<Arc<T>> for ThreadSafeRef<T> {
    fn from(value: Arc<T>) -> Self {
        Self::new_from_ref(value)
    }
}

// Safety: these are thin wrappers over Sync + Send types, so they are Sync + Send too.
unsafe impl<T: ?Sized + Sync + Send> Send for ThreadSafeRef<T> {}
unsafe impl<T: ?Sized + Sync + Send> Sync for ThreadSafeRef<T> {}

impl<T: ?Sized> core::ops::Deref for ThreadSafeRef<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.wrapped.deref()
    }
}

impl<T: ?Sized> AsRef<Arc<T>> for ThreadSafeRef<T> {
    fn as_ref(&self) -> &Arc<T> {
        &self.wrapped
    }
}

// Hand-written to match the hand-written `PartialEq`: both delegate to the wrapped value, so
// equality and hashing agree. Deriving one and hand-writing the other leaves that agreement
// unverified, which is why clippy refuses it.
impl<T: core::hash::Hash + ?Sized> core::hash::Hash for ThreadSafeRef<T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.wrapped.hash(state);
    }
}

impl<T: PartialEq + ?Sized> PartialEq for ThreadSafeRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.wrapped == other.wrapped
    }
}

impl<T: Eq + ?Sized> Eq for ThreadSafeRef<T> {}

impl<T: PartialOrd + ?Sized> PartialOrd for ThreadSafeRef<T> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        self.wrapped.partial_cmp(&other.wrapped)
    }
}

impl<T: Ord + ?Sized> Ord for ThreadSafeRef<T> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.wrapped.cmp(&other.wrapped)
    }
}

/// An abstraction over whatever weak sibling of [`ThreadSafeRef`]'s backend the
/// library has decided to use.
///
/// A weak handle does not keep the value alive: [`ThreadSafeWeak::upgrade()`] returns `None`
/// once every [`ThreadSafeRef`] to it is gone. This is what lets one thing refer to another
/// without owning it - a hivemind link must not keep a shared memory alive, and must not be
/// the reason it is still allocated after the group disbands.
#[derive(Debug, Clone)]
pub struct ThreadSafeWeak<T: ?Sized> {
    pub(crate) wrapped: ThreadSafeWeakValue<T>,
}

impl<T: ?Sized> ThreadSafeWeak<T> {
    /// Wraps an existing backend weak pointer.
    #[inline]
    pub fn new_from_ref(val: ThreadSafeWeakValue<T>) -> Self {
        Self { wrapped: val }
    }

    /// Resolves to a strong handle, or `None` if the target has been dropped.
    #[inline]
    pub fn upgrade(&self) -> Option<ThreadSafeRef<T>> {
        self.wrapped.upgrade().map(ThreadSafeRef::new_from_ref)
    }
}

impl<T: ?Sized> ThreadSafeRef<T> {
    /// Creates a weak handle to this value.
    #[inline]
    pub fn downgrade(&self) -> ThreadSafeWeak<T> {
        ThreadSafeWeak::new_from_ref(Arc::downgrade(&self.wrapped))
    }
}
