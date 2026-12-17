//! Small edits to an adjacency list need not expose a whole &mut Vec.
//! Never give user code an unrooted handle, even transiently.

use crate::{gc, BorrowFlag, BorrowState, Gc, GcCell, HandleLayout};
use std::cell::Cell;

struct Restore<'a>(&'a Cell<BorrowFlag>, BorrowFlag);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

impl<T> GcCell<T> {
    // Only for operations internal to this module. No callback or borrow
    // may escape, and all moved-out edges must first become roots.
    #[inline]
    fn edit<R>(&self, op: impl FnOnce(&mut T, bool) -> R) -> R {
        let flags = self.flags.get();
        assert!(
            flags.borrowed() == BorrowState::Unused && (flags.rooted() || gc::finalizer_safe()),
            "cannot edit a borrowed or dropping GcCell"
        );
        // Even removal-only edits invalidate cached outgoing rows.
        #[cfg(feature = "local-mark")]
        gc::changed(self.owner.get());
        let _restore = Restore(&self.flags, flags);
        self.flags.set(flags.set_writing());
        gc::edit_edges(|| {
            // SAFETY: exclusive dynamic borrow. Collection is excluded
            // until all edges have been reattached and flags restored.
            op(unsafe { &mut *self.cell.get() }, flags.rooted())
        })
    }
}

impl<T> GcCell<Vec<T>> {
    /// Exchange two elements in place without rooting the rest of the vector.
    /// Panics for an active borrow or an out-of-range index.
    #[inline]
    pub fn swap_indices(&self, a: usize, b: usize) {
        self.edit(|v, _| v.swap(a, b))
    }
}

impl<T: ?Sized> GcCell<Vec<Gc<T>>> {
    /// Append one edge in amortized O(1) time. Panics for an active borrow.
    #[inline]
    pub fn push(&self, value: Gc<T>) {
        self.edit(|v, rooted| {
            v.reserve(1);
            if !rooted {
                gc::remember_edge(self.owner.get(), value.slot());
                // SAFETY: only the incoming edge changes ownership.
                unsafe { value.unroot() };
            }
            v.push(value);
        })
    }

    /// Remove and return the last edge in O(1) time as an ordinary rooted
    /// handle. Panics for an active borrow.
    #[inline]
    pub fn pop(&self) -> Option<Gc<T>> {
        self.edit(|v, rooted| {
            if !rooted {
                // SAFETY: reroot before removal. No other edge escapes.
                unsafe { v.last()?.root() };
            }
            v.pop()
        })
    }

    /// Replace one edge and return the old edge as an ordinary rooted
    /// handle. Panics for an active borrow or an out-of-range index.
    #[inline]
    pub fn replace_at(&self, index: usize, value: Gc<T>) -> Gc<T> {
        self.edit(|v, rooted| {
            let old = &mut v[index];
            if !rooted {
                gc::remember_edge(self.owner.get(), value.slot());
                // SAFETY: transfer just the two affected handles. No
                // allocation or caller code intervenes before the swap.
                unsafe {
                    old.root();
                    value.unroot();
                }
            }
            std::mem::replace(old, value)
        })
    }
}

// SAFETY: only place the return value in a cell with these exact flags
// and owner. An internal edge is never a valid value to hand to a caller.
// The exclusive edit must last until the edge is installed.
#[inline]
unsafe fn copy_edge<T: ?Sized, U>(cell: &GcCell<U>, rooted: bool, target: &Gc<T>) -> Gc<T> {
    if rooted {
        return target.clone();
    }
    let ptr = target.inner_ptr();
    // SAFETY: target is borrowed through a live path or in finalization.
    gc::insert_edge(cell.owner.get(), unsafe { gc::Slot::of(ptr) });
    Gc {
        // SAFETY: inner_ptr only removes a tag on an aligned allocation.
        ptr_root: Cell::new(unsafe { std::ptr::NonNull::new_unchecked(ptr) }),
        marker: std::marker::PhantomData,
    }
}

impl<T: ?Sized> GcCell<Vec<Gc<T>>> {
    /// Overwrite a single edge using a shared borrow. The target remains
    /// owned by its caller. No other edges are visited. Unlike
    /// [`replace_at`](Self::replace_at), this discards the previous edge.
    /// Panics for an active borrow or an out-of-range index.
    ///
    /// ```
    /// use ygc::{Gc, GcCell};
    /// let list = Gc::new(GcCell::new(vec![Gc::new(1)]));
    /// let value = Gc::new(2);
    /// list.set_edge(0, &value);
    /// assert!(Gc::ptr_eq(&value, &list.borrow()[0]));
    /// ```
    #[inline]
    pub fn set_edge(&self, index: usize, target: &Gc<T>) {
        self.edit(|v, rooted| {
            let dst = &mut v[index];
            // SAFETY: the new edge goes directly into this cell. A
            // displaced Gc never calls a user destructor on the target.
            *dst = unsafe { copy_edge(self, rooted, target) };
        })
    }

    /// Append a shared edge, staying inside the heap for a managed cell.
    /// Panics for an active borrow.
    #[inline]
    pub fn push_ref(&self, target: &Gc<T>) {
        self.edit(|v, rooted| {
            v.reserve(1);
            // SAFETY: capacity is available and the edge cannot escape.
            v.push(unsafe { copy_edge(self, rooted, target) });
        })
    }
}

impl<T: ?Sized, const N: usize> GcCell<[Option<Gc<T>>; N]> {
    /// Write or clear an inline edge in a fixed-degree graph. Takes
    /// constant time independent of the number of edges. Panics for an
    /// active borrow or an out-of-range index.
    #[inline]
    pub fn set_edge(&self, index: usize, target: Option<&Gc<T>>) {
        self.edit(|v, rooted| {
            let dst = &mut v[index];
            // SAFETY: only this cell receives the new handle. Removing
            // an edge alone cannot make an object newly reachable.
            *dst = target.map(|t| unsafe { copy_edge(self, rooted, t) });
        });
    }
}

impl<T: ?Sized> GcCell<Option<Gc<T>>> {
    /// Write or clear a single optional edge without transferring ownership.
    /// Panics for an active borrow.
    #[inline]
    pub fn set_edge(&self, target: Option<&Gc<T>>) {
        self.edit(|dst, rooted| {
            // SAFETY: the result is stored in this exact cell.
            *dst = target.map(|t| unsafe { copy_edge(self, rooted, t) });
        });
    }
}
