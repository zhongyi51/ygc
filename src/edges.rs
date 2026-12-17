//! Small edits to an adjacency list need not expose a whole &mut Vec.
//! Never give user code an unrooted handle, even transiently.

use crate::{gc, BorrowFlag, BorrowState, Gc, GcCell, Trace};
use std::cell::Cell;

struct Restore<'a>(&'a Cell<BorrowFlag>, BorrowFlag);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

impl<T> GcCell<Vec<T>> {
    // Only for operations internal to this module. No callback or borrow
    // may escape, and all moved-out edges must first become roots.
    #[inline]
    fn edit<R>(&self, op: impl FnOnce(&mut Vec<T>, bool) -> R) -> R {
        let flags = self.flags.get();
        assert!(
            flags.borrowed() == BorrowState::Unused && (flags.rooted() || gc::finalizer_safe()),
            "cannot edit a borrowed or dropping GcCell"
        );
        let _restore = Restore(&self.flags, flags);
        self.flags.set(flags.set_writing());
        gc::edit_edges(|| {
            // SAFETY: exclusive dynamic borrow. Collection is excluded
            // until all edges have been reattached and flags restored.
            op(unsafe { &mut *self.cell.get() }, flags.rooted())
        })
    }

    /// Exchange two elements in place without rooting the rest of the vector.
    /// Panics for an active borrow or an out-of-range index.
    #[inline]
    pub fn swap_indices(&self, a: usize, b: usize) {
        self.edit(|v, _| v.swap(a, b))
    }
}

impl<T: Trace + ?Sized> GcCell<Vec<Gc<T>>> {
    /// Append one edge in amortized O(1) time. Panics for an active borrow.
    #[inline]
    pub fn push(&self, value: Gc<T>) {
        self.edit(|v, rooted| {
            v.reserve(1);
            if !rooted {
                gc::remember(self.owner.get());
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
                gc::remember(self.owner.get());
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
