use crate::collector;
use crate::trace::{Layout, Trace, Visitor};
use crate::Gc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LockResult, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};
use std::{cell::UnsafeCell, fmt, ptr::NonNull};

mod guard;
pub use guard::{GcCellRef, GcCellRefMut};
pub type BorrowError = WouldBlock;
pub type BorrowMutError = WouldBlock;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct WouldBlock;
impl fmt::Display for WouldBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GcCell is already borrowed incompatibly")
    }
}
impl std::error::Error for WouldBlock {}

fn recover<T>(result: LockResult<T>) -> T {
    result.unwrap_or_else(PoisonError::into_inner)
}

/// A synchronous readers/writer lock for graph edges. A guard is !Send.
/// Keep critical sections short and release guards before suspending a task.
/// Acquisition recovers the inner guard after a panic, like RefCell access.
/// The collector only tries to read and never waits for a user's guard.
#[derive(Default)]
pub struct GcCell<T: ?Sized> {
    gate: RwLock<()>,
    watch: AtomicU64,
    value: UnsafeCell<T>,
}

// SAFETY: every access through &GcCell holds the matching read or write
// lock for its entire duration. Only &mut GcCell and consuming operations
// can access T directly. The guard constructors are private to this module.
unsafe impl<T: ?Sized + Send + Sync> Sync for GcCell<T> {}

impl<T> GcCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            gate: RwLock::new(()),
            watch: AtomicU64::new(0),
        }
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> GcCell<T> {
    pub fn get_mut(&mut self) -> &mut T {
        self.invalidate();
        self.value.get_mut()
    }

    #[inline]
    pub fn borrow(&self) -> GcCellRef<'_, T> {
        self.read_guard(recover(self.gate.read()))
    }

    #[inline]
    fn read_guard<'a>(&'a self, guard: RwLockReadGuard<'a, ()>) -> GcCellRef<'a, T> {
        // SAFETY: all callers acquired self.gate, covering this UnsafeCell.
        unsafe { GcCellRef::new(NonNull::new_unchecked(self.value.get()), guard) }
    }

    #[inline]
    pub fn try_borrow(&self) -> Result<GcCellRef<'_, T>, WouldBlock> {
        let guard = match self.gate.try_read() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(WouldBlock),
        };
        Ok(self.read_guard(guard))
    }

    #[inline]
    pub fn borrow_mut(&self) -> GcCellRefMut<'_, T> {
        self.write_guard(recover(self.gate.write()))
    }

    #[inline]
    fn write_guard<'a>(&'a self, guard: RwLockWriteGuard<'a, ()>) -> GcCellRefMut<'a, T> {
        self.invalidate();
        // SAFETY: all callers exclusively locked self.gate. The watch
        // was consumed before exposing any mutable access.
        unsafe { GcCellRefMut::new(NonNull::new_unchecked(self.value.get()), guard) }
    }

    #[inline]
    pub fn try_borrow_mut(&self) -> Result<GcCellRefMut<'_, T>, WouldBlock> {
        let guard = match self.gate.try_write() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(WouldBlock),
        };
        Ok(self.write_guard(guard))
    }

    #[inline]
    fn invalidate(&self) {
        // Exclusive access. The lock pairs this load with the scanner's
        // store, and excludes a new scan until the writer lets go.
        let ticket = self.watch.load(Relaxed);
        if ticket != 0 {
            self.watch.store(0, Relaxed);
            collector::invalidate(ticket);
        }
    }
}

impl<T> GcCell<T> {
    pub fn replace(&self, value: T) -> T {
        std::mem::replace(&mut *self.borrow_mut(), value)
    }
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.replace(T::default())
    }
}

impl<T> From<T> for GcCell<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}
impl<T: Clone> Clone for GcCell<T> {
    fn clone(&self) -> Self {
        Self::new(self.borrow().clone())
    }
}
impl<T: fmt::Debug> fmt::Debug for GcCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.try_borrow() {
            Ok(val) => f.debug_tuple("GcCell").field(&*val).finish(),
            Err(_) => f.write_str("GcCell(<writing>)"),
        }
    }
}

impl<T> GcCell<Vec<T>> {
    #[inline]
    pub fn swap_indices(&self, a: usize, b: usize) {
        self.borrow_mut().swap(a, b);
    }
    #[inline]
    pub fn push(&self, item: T) {
        self.borrow_mut().push(item);
    }
    #[inline]
    pub fn pop(&self) -> Option<T> {
        self.borrow_mut().pop()
    }
    #[inline]
    pub fn replace_at(&self, index: usize, item: T) -> T {
        std::mem::replace(&mut self.borrow_mut()[index], item)
    }
}
impl<T> GcCell<Vec<Gc<T>>> {
    #[inline]
    pub fn set_edge(&self, index: usize, item: &Gc<T>) {
        let mut write = self.borrow_mut();
        let dst = &mut write[index];
        if !Gc::ptr_eq(dst, item) {
            *dst = item.clone();
        }
    }
    #[inline]
    pub fn push_ref(&self, item: &Gc<T>) {
        self.push(item.clone());
    }
}
fn set<T>(slot: &mut Option<Gc<T>>, item: Option<&Gc<T>>) {
    if !matches!((slot.as_ref(),item), (Some(a),Some(b)) if Gc::ptr_eq(a,b)) {
        *slot = item.cloned();
    }
}
impl<T, const N: usize> GcCell<[Option<Gc<T>>; N]> {
    #[inline]
    pub fn set_edge(&self, index: usize, item: Option<&Gc<T>>) {
        set(&mut self.borrow_mut()[index], item);
    }
}
impl<T> GcCell<Option<Gc<T>>> {
    #[inline]
    pub fn set_edge(&self, item: Option<&Gc<T>>) {
        set(&mut self.borrow_mut(), item);
    }
}

// SAFETY: a shared read guard protects every reported edge. Writers cannot
// obtain a mutable reference until the source row has been invalidated.
// A busy cell contributes no subtractions, leaving its targets as roots.
unsafe impl<T: Trace> Layout for GcCell<T> {
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        if T::HAS_EDGES {
            match self.try_borrow() {
                Ok(read) => {
                    self.watch.store(v.ticket, Relaxed);
                    T::edges(&read, v);
                }
                Err(_) => v.pass.busy += 1,
            }
        }
    }
}
