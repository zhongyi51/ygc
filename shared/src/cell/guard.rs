//! Projected borrows own the original lock, not a new read acquisition.
//! In particular, re-locking with a writer queued can deadlock. The simple
//! borrow and map paths allocate nothing. Clone/split share a read token.
use parking_lot::{RwLockReadGuard, RwLockWriteGuard};
use std::cell::{Cell, OnceCell};
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::rc::Rc;

type Slot<'a> = Cell<Option<RwLockReadGuard<'a, ()>>>;

struct Read<'a> {
    direct: Slot<'a>,
    shared: OnceCell<Rc<Slot<'a>>>,
}

impl<'a> Read<'a> {
    fn duplicate(&self) -> Self {
        // Allocate before taking the original token. Even if allocation
        // unwinds, every existing view continues to own its lock.
        let owner = self.shared.get_or_init(|| Rc::new(Cell::new(None)));
        if let Some(guard) = self.direct.take() {
            owner.set(Some(guard));
        }
        Self {
            direct: Cell::new(None),
            shared: OnceCell::from(owner.clone()),
        }
    }
}

/// A shared view of a locked cell. Release all views before writing or
/// awaiting. Use the associated functions to select subfields.
pub struct GcCellRef<'a, T: ?Sized + 'a> {
    lock: Read<'a>,
    // Like Ref, avoid a long-lived reference that could remain protected
    // after the lock has been released in the course of dropping a guard.
    ptr: NonNull<T>,
    _borrow: PhantomData<&'a T>,
}

impl<'a, T: ?Sized> GcCellRef<'a, T> {
    /// # Safety
    /// ptr points to a valid T protected by exactly this read lock.
    #[inline]
    pub(super) unsafe fn new(ptr: NonNull<T>, lock: RwLockReadGuard<'a, ()>) -> Self {
        Self {
            lock: Read {
                direct: Cell::new(Some(lock)),
                shared: OnceCell::new(),
            },
            ptr,
            _borrow: PhantomData,
        }
    }
    /// Keep a second view. Deliberately an associated function so
    /// `guard.clone()` still clones the underlying value.
    #[allow(clippy::should_implement_trait)]
    pub fn clone(orig: &Self) -> Self {
        Self {
            lock: orig.lock.duplicate(),
            ptr: orig.ptr,
            _borrow: PhantomData,
        }
    }
    pub fn map<U: ?Sized>(orig: Self, f: impl FnOnce(&T) -> &U) -> GcCellRef<'a, U> {
        let ptr = NonNull::from(f(&orig));
        GcCellRef {
            lock: orig.lock,
            ptr,
            _borrow: PhantomData,
        }
    }
    pub fn filter_map<U: ?Sized>(
        orig: Self,
        f: impl FnOnce(&T) -> Option<&U>,
    ) -> Result<GcCellRef<'a, U>, Self> {
        let Some(ptr) = f(&orig).map(NonNull::from) else {
            return Err(orig);
        };
        Ok(GcCellRef {
            lock: orig.lock,
            ptr,
            _borrow: PhantomData,
        })
    }
    pub fn map_split<U: ?Sized, V: ?Sized>(
        orig: Self,
        f: impl FnOnce(&T) -> (&U, &V),
    ) -> (GcCellRef<'a, U>, GcCellRef<'a, V>) {
        let (a, b) = f(&orig);
        let (left, right) = (NonNull::from(a), NonNull::from(b));
        (
            GcCellRef {
                lock: orig.lock.duplicate(),
                ptr: left,
                _borrow: PhantomData,
            },
            GcCellRef {
                lock: orig.lock,
                ptr: right,
                _borrow: PhantomData,
            },
        )
    }
}
impl<T: ?Sized> Deref for GcCellRef<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: one live read lock for all views. Each projection was
        // obtained under that lock and cannot outlive its source.
        unsafe { self.ptr.as_ref() }
    }
}

/// An exclusive view. Subfield projections keep the same writer token,
/// so they cannot bypass the source row's write notification.
pub struct GcCellRefMut<'a, T: ?Sized + 'a, U: ?Sized + 'a = T> {
    lock: RwLockWriteGuard<'a, ()>,
    ptr: NonNull<U>,
    _borrow: PhantomData<(&'a mut T, &'a mut U)>,
}

impl<'a, T: ?Sized> GcCellRefMut<'a, T> {
    /// # Safety
    /// ptr is exclusively protected by this lock and any watch is invalidated.
    #[inline]
    pub(super) unsafe fn new(ptr: NonNull<T>, lock: RwLockWriteGuard<'a, ()>) -> Self {
        Self {
            lock,
            ptr,
            _borrow: PhantomData,
        }
    }
}
impl<'a, T: ?Sized, U: ?Sized> GcCellRefMut<'a, T, U> {
    pub fn map<V: ?Sized>(
        mut orig: Self,
        f: impl FnOnce(&mut U) -> &mut V,
    ) -> GcCellRefMut<'a, T, V> {
        let ptr = NonNull::from(f(&mut orig));
        GcCellRefMut {
            lock: orig.lock,
            ptr,
            _borrow: PhantomData,
        }
    }
    pub fn filter_map<V: ?Sized>(
        mut orig: Self,
        f: impl FnOnce(&mut U) -> Option<&mut V>,
    ) -> Result<GcCellRefMut<'a, T, V>, Self> {
        let Some(ptr) = f(&mut orig).map(NonNull::from) else {
            return Err(orig);
        };
        Ok(GcCellRefMut {
            lock: orig.lock,
            ptr,
            _borrow: PhantomData,
        })
    }
}
impl<T: ?Sized, U: ?Sized> Deref for GcCellRefMut<'_, T, U> {
    type Target = U;
    #[inline]
    fn deref(&self) -> &U {
        // SAFETY: a single view owns the exclusive token.
        unsafe { self.ptr.as_ref() }
    }
}
impl<T: ?Sized, U: ?Sized> DerefMut for GcCellRefMut<'_, T, U> {
    #[inline]
    fn deref_mut(&mut self) -> &mut U {
        // SAFETY: no other views can be created while the writer is held.
        unsafe { self.ptr.as_mut() }
    }
}
macro_rules! formatting {
    ($trait:ident) => {
        impl<T: ?Sized + fmt::$trait> fmt::$trait for GcCellRef<'_, T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::$trait::fmt(&**self, f)
            }
        }
        impl<T: ?Sized, U: ?Sized + fmt::$trait> fmt::$trait for GcCellRefMut<'_, T, U> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::$trait::fmt(&**self, f)
            }
        }
    };
}
formatting!(Display);
formatting!(Debug);
