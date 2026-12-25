//! Allocation and handle invariants. Only the single Owner can destroy
//! storage. A handle never destroys the pointee, including during unwinding.
use crate::collector;
use crate::pool::{Cache, Recycle};
use crate::trace::{Trace, Visitor};
use std::cell::UnsafeCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::{self, ManuallyDrop};
use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};

pub(crate) const OUT: usize = u32::MAX as usize;
#[repr(C)]
struct Header {
    refs: AtomicUsize,
    // Only collectors access the cohort index.
    index: AtomicU32,
    // True while inactive, or if a copy may have escaped since arming.
    // Fits in header padding on both 32- and 64-bit platforms.
    copied: AtomicBool,
    slot: u8,
}

#[repr(C)]
struct Record<T> {
    head: Header,
    value: UnsafeCell<ManuallyDrop<T>>,
}

struct Ops {
    edge_drop_only: bool,
    bytes: usize,
    visit: Option<unsafe fn(NonNull<Header>, &mut Visitor<'_>)>,
    destroy: Option<unsafe fn(NonNull<Header>)>,
    release: unsafe fn(NonNull<Header>, &mut Recycle),
}

impl<T: Trace> Record<T> {
    const OPS: Ops = Ops {
        edge_drop_only: T::EDGE_DROP_ONLY,
        bytes: mem::size_of::<Self>(),
        visit: if T::HAS_EDGES {
            Some(Self::visit)
        } else {
            None
        },
        destroy: if mem::needs_drop::<T>() {
            Some(Self::destroy)
        } else {
            None
        },
        release: Self::release,
    };

    unsafe fn visit(p: NonNull<Header>, v: &mut Visitor<'_>) {
        // SAFETY: this owner is in the scan phase, the initialized payload
        // has shared access only. Layout forbids following non-owned edges.
        let value = unsafe { &*Self::payload(p.cast()) };
        value.edges(v);
    }

    unsafe fn destroy(p: NonNull<Header>) {
        // SAFETY: the proof in collector.rs gives exclusive payload access.
        // An edge drop only decrements the still-initialized target header.
        unsafe { ptr::drop_in_place(Self::payload(p.cast())) };
    }

    unsafe fn release(p: NonNull<Header>, pool: &mut Recycle) {
        // SAFETY: exact original record, with its still-initialized header.
        unsafe {
            pool.retire(p.cast::<Self>(), p.as_ref().slot);
        }
    }
}

impl<T> Record<T> {
    #[inline]
    unsafe fn payload(p: NonNull<Self>) -> *mut T {
        // SAFETY: caller owns the allocation or holds a live counted handle.
        let value = unsafe { ptr::addr_of!((*p.as_ptr()).value) };
        UnsafeCell::raw_get(value).cast()
    }
}

/// One owner per allocation, moved from a publication buffer to the heap.
/// No automatic destructor: losing an owner on an internal panic leaks it.
pub(crate) struct Owner {
    head: NonNull<Header>,
    ops: &'static Ops,
}

// SAFETY: the only constructor requires T: Trace (Send + Sync). The unique
// owner is transferred under a lock. All handle-side metadata is atomic.
unsafe impl Send for Owner {}

impl Owner {
    #[inline]
    fn header(&self) -> &Header {
        // SAFETY: Header is initialized until the owner is consumed.
        unsafe { self.head.as_ref() }
    }

    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        self.ops.bytes
    }

    #[inline]
    pub(crate) fn set_index(&self, index: usize) {
        self.header().index.store(index as u32, Relaxed);
        self.header().copied.store(index == OUT, Relaxed);
    }

    #[inline]
    pub(crate) fn sample(&self) -> usize {
        self.header().refs.load(SeqCst)
    }

    #[inline]
    pub(crate) fn added(&self) -> bool {
        self.header().copied.load(SeqCst)
    }

    #[inline]
    pub(crate) fn trace(&self, v: &mut Visitor<'_>) {
        if let Some(visit) = self.ops.visit {
            // SAFETY: ops is bound to the exact type at construction and
            // the collector never traces an owner in its destruction phase.
            unsafe { visit(self.head, v) };
        }
    }

    /// # Safety
    /// Exclusive to the sweep phase, exactly once per proven-dead payload.
    pub(crate) unsafe fn destroy(&self) {
        if let Some(destroy) = self.ops.destroy {
            unsafe { destroy(self.head) }
        }
    }

    #[inline]
    pub(crate) fn edge_drop_only(&self) -> bool {
        self.ops.edge_drop_only
    }

    /// # Safety
    /// The entire unreachable set has been logically forgotten together.
    /// All outgoing handles point back into the set and there are no
    /// other destructors to run. No payload in it may ever be read again.
    #[inline]
    pub(crate) unsafe fn release_closed(self, pool: &mut Recycle) {
        debug_assert!(self.edge_drop_only());
        // The only remaining counts belonged to those forgotten payloads.
        unsafe { (self.ops.release)(self.head, pool) };
    }

    /// # Safety
    /// All payloads of the dead set must have been destroyed.
    #[inline]
    pub(crate) unsafe fn try_release(self, pool: &mut Recycle) -> Result<(), Self> {
        if self.header().refs.load(SeqCst) != 0 {
            // Some containers stop dropping elements after one unwinds.
            // Never recycle a slot with a nonzero count.
            return Err(self);
        }
        unsafe { (self.ops.release)(self.head, pool) };
        Ok(())
    }
}

/// One non-moving, automatically rooted strong handle. Cheap shared borrows
/// of the payload need no lock or reference-count operation.
#[repr(transparent)]
pub struct Gc<T: 'static>(NonNull<Record<T>>);

// SAFETY: Gc only gives shared access to T. Creation requires Trace; the last
// handle can disappear and destruction can take place on a different thread.
unsafe impl<T: Send + Sync> Send for Gc<T> {}
unsafe impl<T: Send + Sync> Sync for Gc<T> {}

impl<T: Trace> Gc<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        collector::publish(value)
    }

    #[inline]
    pub(crate) fn allocate(value: T, cache: &mut Cache) -> (Self, Owner) {
        // SAFETY: a Record has a nonzero-sized header at offset 0. The slot
        // will be returned only by the matching Record::<T>::release.
        let (ptr, slot) = unsafe { cache.allocate::<Record<T>>() };
        let data = Record {
            head: Header {
                refs: AtomicUsize::new(1),
                index: AtomicU32::new(OUT as u32),
                copied: AtomicBool::new(true),
                slot,
            },
            value: UnsafeCell::new(ManuallyDrop::new(value)),
        };
        unsafe {
            ptr.as_ptr().write(data);
        }
        (
            Self(ptr),
            Owner {
                head: ptr.cast(),
                ops: &Record::<T>::OPS,
            },
        )
    }
}

impl<T> Gc<T> {
    #[inline]
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        this.0 == other.0
    }

    #[inline]
    pub fn as_ptr(this: &Self) -> *const T {
        // SAFETY: an accessible handle keeps its payload alive.
        unsafe { Record::payload(this.0) }
    }

    /// Transfer this one root into a raw pointer. It remains counted until
    /// the matching call to [Gc::from_raw].
    pub fn into_raw(this: Self) -> *const T {
        Self::as_ptr(&ManuallyDrop::new(this))
    }

    /// Recover a handle transferred with [Gc::into_raw].
    ///
    /// # Safety
    /// The pointer must be an outstanding result of `Gc::<T>::into_raw` with
    /// the exact same type and provenance. Recover each such handle once.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: the caller transferred this root, not just a borrow.
        let record = unsafe { ptr.byte_sub(mem::offset_of!(Record<T>, value)) };
        Self(unsafe { NonNull::new_unchecked(record.cast_mut().cast()) })
    }

    #[inline]
    pub(crate) fn index(&self) -> usize {
        // SAFETY: the handle is live throughout inspection.
        unsafe { (*self.0.as_ptr()).head.index.load(Relaxed) as usize }
    }
}

impl<T> Deref for Gc<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the lifetime is tied to a live handle.
        unsafe { &*Self::as_ptr(self) }
    }
}

impl<T> Clone for Gc<T> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: the borrowed source keeps a strong handle accessible
        // until this call returns. The new handle cannot be published,
        // moved into a cell, or dropped until after the copy notification.
        let header = unsafe { &(*self.0.as_ptr()).head };
        if header.refs.fetch_add(1, SeqCst) >= isize::MAX as usize {
            std::process::abort();
        }
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Incremented);
        // See Pass::sample for the ordering. The first copy in a sampling
        // window sets a sticky flag. Later copies need only read it.
        if !header.copied.load(SeqCst) {
            header.copied.store(true, SeqCst);
        }
        Self(self.0)
    }
}

impl<T> Drop for Gc<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the header outlives the decrement, even when dropping a
        // cycle. Do not touch it after this instruction.
        let before = unsafe { (*self.0.as_ptr()).head.refs.fetch_sub(1, SeqCst) };
        debug_assert_ne!(before, 0);
    }
}

impl<T: Trace> From<T> for Gc<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}
impl<T: Trace + Default> Default for Gc<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}
impl<T> AsRef<T> for Gc<T> {
    fn as_ref(&self) -> &T {
        self
    }
}
impl<T: fmt::Debug> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}
impl<T: fmt::Display> fmt::Display for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}
impl<T> fmt::Pointer for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Pointer::fmt(&Self::as_ptr(self), f)
    }
}
impl<T: PartialEq> PartialEq for Gc<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl<T: Eq> Eq for Gc<T> {}
impl<T: PartialOrd> PartialOrd for Gc<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        (**self).partial_cmp(other)
    }
}
impl<T: Ord> Ord for Gc<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (**self).cmp(other)
    }
}
impl<T: Hash> Hash for Gc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}
