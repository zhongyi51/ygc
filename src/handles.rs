//! Owner-thread handles and dynamically checked borrows.
use crate::gc::{self, GcBox, Slot};
use crate::trace::{Layout, Trace};
use crate::{BorrowError, BorrowMutError};

use std::cell::{Cell, UnsafeCell};
use std::cmp::Ordering;
use std::fmt::{self, Debug, Display};
use std::marker::PhantomData;
use std::mem::{self, ManuallyDrop};
use std::ops::{Deref, DerefMut};
use std::ptr::{self, NonNull};
use std::rc::Rc;

mod edges;

/// A thread-local handle to a managed value. Use `&T` for temporary access.
pub struct Gc<T: 'static> {
    ptr_root: Cell<NonNull<GcBox<T>>>,
    marker: PhantomData<Rc<T>>,
}

impl<T: Trace> Gc<T> {
    /// Constructs a new `Gc<T>` with the given value.
    ///
    /// # Collection
    ///
    /// This method could trigger a garbage collection.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::Gc;
    ///
    /// let five = Gc::new(5);
    /// assert_eq!(*five, 5);
    /// ```
    pub fn new(value: T) -> Self {
        unsafe { Gc::from_gcbox(GcBox::new(value)) }
    }

    /// Constructs a `Gc` that points to a new `GcBox`.
    ///
    /// # Safety
    ///
    /// `ptr` points to a newly initialized, externally rooted slot.
    #[inline]
    unsafe fn from_gcbox(ptr: NonNull<GcBox<T>>) -> Gc<T> {
        debug_assert_eq!(ptr.as_ptr().addr() & 1, 0);

        // When we create a Gc<T>, all pointers which have been moved to the
        // heap no longer need to be rooted, so we unroot them.
        // SAFETY: the caller transfers a newly allocated live slot.
        let owner = unsafe { Slot::of(ptr.as_ptr()) };
        // SAFETY: data just moved from the stack with rooted fields.
        gc::with_owner(Some(owner), || unsafe { ptr.as_ref().value().unroot() });
        Self::from_root(ptr)
    }
}

impl<T> Gc<T> {
    // The caller already owns the root count. The input may be tagged.
    #[inline]
    fn from_root(ptr: NonNull<GcBox<T>>) -> Self {
        Self {
            ptr_root: Cell::new(ptr.map_addr(|addr| addr | 1)),
            marker: PhantomData,
        }
    }

    /// Returns `true` if the two `Gc`s point to the same allocation.
    pub fn ptr_eq(this: &Gc<T>, other: &Gc<T>) -> bool {
        ptr::addr_eq(this.inner_ptr(), other.inner_ptr())
    }

    /// Provides a raw pointer to the data.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::Gc;
    ///
    /// let x = Gc::new("hello".to_owned());
    /// let y = x.clone();
    /// let x_ptr = Gc::as_ptr(&x);
    /// assert_eq!(x_ptr, Gc::as_ptr(&y));
    /// assert_eq!(unsafe { &*x_ptr }, "hello");
    /// ```
    pub fn as_ptr(this: &Gc<T>) -> *const T {
        let ptr = this.inner_ptr();
        GcBox::value_ptr(ptr)
    }

    // One low tag bit distinguishes roots from heap edges.
    #[inline]
    fn rooted(&self) -> bool {
        self.ptr_root.get().addr().get() & 1 != 0
    }

    #[inline]
    fn set_root(&self) {
        self.ptr_root
            .set(self.ptr_root.get().map_addr(|addr| addr | 1));
    }

    #[inline]
    fn clear_root(&self) {
        // SAFETY: the tag was added to a non-null aligned allocation.
        self.ptr_root
            .set(unsafe { NonNull::new_unchecked(self.inner_ptr()) });
    }

    #[inline]
    fn slot(&self) -> Slot {
        // SAFETY: a root or a traced path keeps this allocation live.
        unsafe { Slot::of(self.inner_ptr()) }
    }

    #[inline]
    fn inner_ptr(&self) -> *mut GcBox<T> {
        // A dead payload may contain edges to already freed slots.
        assert!(!gc::dropping() || self.rooted());
        self.ptr_root.get().as_ptr().map_addr(|a| a & !1)
    }

    /// Consumes the `Gc`, returning the wrapped pointer.
    ///
    /// To avoid a memory leak, the pointer must be converted back into a `Gc`
    /// using [`Gc::from_raw`][from_raw].
    ///
    /// [from_raw]: struct.Gc.html#method.from_raw
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::Gc;
    ///
    /// let x = Gc::new(22);
    /// let x_ptr = Gc::into_raw(x);
    /// assert_eq!(unsafe { *x_ptr }, 22);
    /// unsafe { Gc::from_raw(x_ptr) };
    /// ```
    pub fn into_raw(this: Self) -> *const T {
        GcBox::value_ptr(ManuallyDrop::new(this).inner_ptr())
    }

    /// Constructs a `Gc` from a raw pointer.
    ///
    /// The raw pointer must have been previously returned by a call to a
    /// [`Gc::into_raw`][into_raw].
    ///
    /// This function is unsafe because improper use may lead to memory
    /// problems. For example, a use-after-free will occur if the function is
    /// called twice on the same raw pointer.
    ///
    /// [into_raw]: struct.Gc.html#method.into_raw
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::Gc;
    ///
    /// let x = Gc::new(22);
    /// let x_ptr = Gc::into_raw(x);
    ///
    /// unsafe {
    ///     // Convert back to a `Gc` to prevent leak.
    ///     let x = Gc::from_raw(x_ptr);
    ///     assert_eq!(*x, 22);
    ///
    ///     // Further calls to `Gc::from_raw(x_ptr)` would be memory unsafe.
    /// }
    ///
    /// // The memory can be freed at any time after `x` went out of scope above
    /// // (when the collector is run), which would result in `x_ptr` dangling!
    /// ```
    /// # Safety
    /// Supply the unmodified result of `Gc::into_raw`, on the original
    /// thread, exactly once for each root transferred to a raw pointer.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: the pointer came from into_raw and still owns one root.
        Self::from_root(unsafe { GcBox::from_value_ptr(ptr) })
    }
}

// SAFETY: the concrete type and its trace vtable were checked at allocation.
// Following a handle needs only its slot. Requiring T: Trace again here would
// make generic recursive data structures ill-formed.
unsafe impl<T> Layout for Gc<T> {
    #[inline]
    unsafe fn trace(&self) {
        gc::mark(self.slot());
    }

    #[inline]
    unsafe fn root(&self) {
        assert!(!self.rooted(), "Can't double-root a Gc<T>");

        // SAFETY: this is an untagged, protected edge. The enclosing
        // mutation already rejected unrooted writes during sweep, before
        // entering the traversal. No callback may run inside Trace::root.
        debug_assert!(!gc::dropping());
        let slot = unsafe { Slot::of(self.ptr_root.get().as_ptr()) };
        slot.add_root(true);
        self.set_root();
    }

    #[inline]
    unsafe fn unroot(&self) {
        assert!(self.rooted(), "Can't double-unroot a Gc<T>");

        // Keep the tag until the exact count has been decremented.
        self.slot().remove_root();

        self.clear_root();
    }
}

impl<T> Clone for Gc<T> {
    #[inline]
    fn clone(&self) -> Self {
        self.slot().add_root(false);
        Self::from_root(self.ptr_root.get())
    }
}

impl<T> Deref for Gc<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: self is live and its borrow prevents the last root from moving.
        unsafe { &*Self::as_ptr(self) }
    }
}

impl<T> Drop for Gc<T> {
    #[inline]
    fn drop(&mut self) {
        // If this pointer was a root, we should unroot it.
        if self.rooted() {
            self.slot().remove_root();
        }
    }
}

impl<T: Trace> From<Box<T>> for Gc<T> {
    /// Move the boxed value into a managed allocation.
    fn from(v: Box<T>) -> Gc<T> {
        unsafe { Gc::from_gcbox(GcBox::from_box(v)) }
    }
}

impl<T> std::borrow::Borrow<T> for Gc<T> {
    fn borrow(&self) -> &T {
        self
    }
}

// The low bit records rootedness. The remaining bits count readers,
// except for the all-ones sentinel reserved for an exclusive writer.
#[derive(Copy, Clone)]
struct BorrowFlag(usize);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum BorrowState {
    Reading,
    Writing,
    Unused,
}

const ROOT: usize = 1;
const WRITING: usize = !1;
const UNUSED: usize = 0;

impl BorrowFlag {
    fn borrowed(self) -> BorrowState {
        match self.0 & !ROOT {
            UNUSED => BorrowState::Unused,
            WRITING => BorrowState::Writing,
            _ => BorrowState::Reading,
        }
    }

    fn rooted(self) -> bool {
        self.0 & ROOT != 0
    }

    fn can_write(self) -> bool {
        self.borrowed() == BorrowState::Unused && (self.rooted() || !gc::dropping())
    }

    fn set_writing(self) -> Self {
        // Set every bit other than the root bit, which is preserved
        BorrowFlag(self.0 | WRITING)
    }

    fn set_unused(self) -> Self {
        // Clear every bit other than the root bit, which is preserved
        BorrowFlag(self.0 & ROOT)
    }

    fn add_reading(self) -> Self {
        assert!(self.borrowed() != BorrowState::Writing);
        // The writer sentinel is reserved, so this cannot overflow.
        let next = BorrowFlag(self.0 + 0b10);
        assert!(
            next.borrowed() == BorrowState::Reading,
            "GcCell borrow overflow"
        );
        next
    }

    fn sub_reading(self) -> Self {
        assert!(self.borrowed() == BorrowState::Reading);
        BorrowFlag(self.0 - 0b10)
    }

    fn set_rooted(self, rooted: bool) -> Self {
        // Preserve the non-root bits
        BorrowFlag((self.0 & !ROOT) | usize::from(rooted))
    }
}

/// A mutable memory location with dynamically checked borrow rules
/// that can be used inside of a garbage-collected pointer.
///
/// This object is a `RefCell` that can be used inside of a `Gc<T>`.
pub struct GcCell<T: ?Sized + 'static> {
    // Populated by Trace::unroot even for cells in a Vec/Box buffer.
    // Trace::root clears the back pointer before a cell can be moved out.
    owner: Cell<Option<Slot>>,
    flags: Cell<BorrowFlag>,
    cell: UnsafeCell<T>,
}

impl<T> GcCell<T> {
    /// Creates a new `GcCell` containing `value`.
    #[inline]
    pub const fn new(value: T) -> Self {
        GcCell {
            owner: Cell::new(None),
            flags: Cell::new(BorrowFlag(ROOT)),
            cell: UnsafeCell::new(value),
        }
    }

    /// Consumes the `GcCell`, returning the wrapped value.
    #[inline]
    pub fn into_inner(self) -> T {
        self.cell.into_inner()
    }
}

impl<T: ?Sized> GcCell<T> {
    /// Borrow through an exclusive Rust reference without a runtime borrow
    /// check. Moving a cell out of its parent first roots its contents.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        assert!(self.flags.get().rooted());
        self.cell.get_mut()
    }

    /// Immutably borrows the wrapped value.
    ///
    /// The borrow lasts until the returned `GcCellRef` exits scope.
    /// Multiple immutable borrows can be taken out at the same time.
    ///
    /// # Panics
    ///
    /// Panics if the value is currently mutably borrowed.
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> GcCellRef<'_, T> {
        match self.try_borrow() {
            Ok(value) => value,
            Err(e) => panic!("{}", e),
        }
    }
}

impl<T: Trace + ?Sized> GcCell<T> {
    /// Replace the contents, returning the previous value.
    /// Panics if there is an outstanding borrow.
    pub fn replace(&self, value: T) -> T
    where
        T: Sized,
    {
        mem::replace(&mut *self.borrow_mut(), value)
    }

    /// Take the contents and leave the default value in place.
    /// Panics if there is an outstanding borrow.
    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.replace(T::default())
    }

    /// Mutably borrows the wrapped value.
    ///
    /// Edges owned by a managed cell are temporarily rooted. For a
    /// collection this can be linear in its length. Prefer one borrow
    /// across multiple edits or use the targeted vector operations.
    ///
    /// The borrow lasts until the returned `GcCellRefMut` exits scope.
    /// The value cannot be borrowed while this borrow is active.
    ///
    /// # Panics
    ///
    /// Panics if the value is currently borrowed.
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> GcCellRefMut<'_, T> {
        match self.try_borrow_mut() {
            Ok(value) => value,
            Err(e) => panic!("{}", e),
        }
    }
}

impl<T: ?Sized> GcCell<T> {
    /// Immutably borrows the wrapped value, returning an error if the value is currently mutably
    /// borrowed.
    ///
    /// The borrow lasts until the returned `GcCellRef` exits scope. Multiple immutable borrows can be
    /// taken out at the same time.
    ///
    /// This is the non-panicking variant of [`borrow`](#method.borrow).
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::GcCell;
    ///
    /// let c = GcCell::new(5);
    ///
    /// {
    ///     let m = c.borrow_mut();
    ///     assert!(c.try_borrow().is_err());
    /// }
    ///
    /// {
    ///     let m = c.borrow();
    ///     assert!(c.try_borrow().is_ok());
    /// }
    /// ```
    pub fn try_borrow(&self) -> Result<GcCellRef<'_, T>, BorrowError> {
        if self.flags.get().borrowed() == BorrowState::Writing {
            return Err(BorrowError);
        }
        self.flags.set(self.flags.get().add_reading());

        unsafe {
            Ok(GcCellRef {
                flags: &self.flags,
                value: &*self.cell.get(),
            })
        }
    }
}

impl<T: Trace + ?Sized> GcCell<T> {
    /// Mutably borrows the wrapped value, returning an error if the value is currently borrowed.
    ///
    /// The borrow lasts until the returned `GcCellRefMut` exits scope.
    /// The value cannot be borrowed while this borrow is active.
    ///
    /// This is the non-panicking variant of [`borrow_mut`](#method.borrow_mut).
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::GcCell;
    ///
    /// let c = GcCell::new(5);
    ///
    /// {
    ///     let m = c.borrow();
    ///     assert!(c.try_borrow_mut().is_err());
    /// }
    ///
    /// assert!(c.try_borrow_mut().is_ok());
    /// ```
    pub fn try_borrow_mut(&self) -> Result<GcCellRefMut<'_, T>, BorrowMutError> {
        let flags = self.flags.get();
        if !flags.can_write() {
            return Err(BorrowMutError);
        }
        self.flags.set(flags.set_writing());

        unsafe {
            // A mutable borrow roots the contents until the last projection drops.
            if !flags.rooted() {
                (*self.cell.get()).root();
            }

            Ok(GcCellRefMut {
                gc_cell: self,
                value: NonNull::new_unchecked(self.cell.get()),
                marker: PhantomData,
            })
        }
    }
}

// SAFETY: a writer roots every field until its guard drops. Other
// traversals visit the entire payload while no writer may access it.
unsafe impl<T: Trace + ?Sized> Layout for GcCell<T> {
    #[inline]
    unsafe fn trace(&self) {
        if self.flags.get().borrowed() != BorrowState::Writing {
            // SAFETY: no writer holds a mutable reference to these fields.
            unsafe { (*self.cell.get()).trace() }
        }
    }

    #[inline]
    unsafe fn root(&self) {
        assert!(!self.flags.get().rooted(), "Can't root a GcCell twice!");
        self.owner.set(None);
        self.flags.set(self.flags.get().set_rooted(true));

        if self.flags.get().borrowed() != BorrowState::Writing {
            // SAFETY: no writer holds a mutable reference to these fields.
            unsafe { (*self.cell.get()).root() }
        }
    }

    #[inline]
    unsafe fn unroot(&self) {
        assert!(self.flags.get().rooted(), "Can't unroot a GcCell twice!");
        self.owner.set(gc::owner());
        self.flags.set(self.flags.get().set_rooted(false));

        if self.flags.get().borrowed() != BorrowState::Writing {
            // SAFETY: no writer holds a mutable reference to these fields.
            unsafe { (*self.cell.get()).unroot() }
        }
    }
}

/// A wrapper type for an immutably borrowed value from a `GcCell<T>`.
pub struct GcCellRef<'a, T: ?Sized + 'static> {
    flags: &'a Cell<BorrowFlag>,
    value: &'a T,
}

impl<'a, T: ?Sized> GcCellRef<'a, T> {
    /// Copies a `GcCellRef`.
    ///
    /// The `GcCell` is already immutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as
    /// `GcCellRef::clone(...)`. A `Clone` implementation or a method
    /// would interfere with the use of `c.borrow().clone()` to clone
    /// the contents of a `GcCell`.
    #[allow(clippy::should_implement_trait)]
    #[inline]
    #[must_use]
    pub fn clone(orig: &GcCellRef<'a, T>) -> GcCellRef<'a, T> {
        orig.flags.set(orig.flags.get().add_reading());
        GcCellRef {
            flags: orig.flags,
            value: orig.value,
        }
    }

    /// Makes a new `GcCellRef` for a component of the borrowed data.
    ///
    /// The `GcCell` is already immutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as `GcCellRef::map(...)`.
    /// A method would interfere with methods of the same name on the contents
    /// of a `GcCellRef` used through `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::{GcCell, GcCellRef};
    ///
    /// let c = GcCell::new((5, 'b'));
    /// let b1: GcCellRef<(u32, char)> = c.borrow();
    /// let b2: GcCellRef<u32> = GcCellRef::map(b1, |t| &t.0);
    /// assert_eq!(*b2, 5);
    /// ```
    #[inline]
    pub fn map<U, F>(orig: Self, f: F) -> GcCellRef<'a, U>
    where
        U: ?Sized,
        F: FnOnce(&T) -> &U,
    {
        let value = f(orig.value);

        // We have to tell the compiler not to call the destructor of GcCellRef,
        // because it will update the borrow flags.
        let orig = ManuallyDrop::new(orig);

        GcCellRef {
            flags: orig.flags,
            value,
        }
    }

    /// Makes a new `GcCellRef` for an optional component of the borrowed data.
    /// The original guard is returned as an `Err(..)` if the closure returns
    /// `None`.
    ///
    /// The `GcCell` is already immutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as
    /// `GcCellRef::filter_map(...)`. A method would interfere with methods of
    /// the same name on the contents of a `GcCellRef` used through `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::{GcCell, GcCellRef};
    ///
    /// let c = GcCell::new(vec![1, 2, 3]);
    /// let b1: GcCellRef<Vec<u32>> = c.borrow();
    /// let b2: Result<GcCellRef<u32>, _> = GcCellRef::filter_map(b1, |v| v.get(1));
    /// assert_eq!(*b2.unwrap(), 2);
    /// ```
    #[inline]
    pub fn filter_map<U, F>(orig: Self, f: F) -> Result<GcCellRef<'a, U>, Self>
    where
        U: ?Sized,
        F: FnOnce(&T) -> Option<&U>,
    {
        match f(orig.value) {
            None => Err(orig),
            Some(value) => {
                // We have to tell the compiler not to call the destructor of GcCellRef,
                // because it will update the borrow flags.
                let orig = ManuallyDrop::new(orig);

                Ok(GcCellRef {
                    flags: orig.flags,
                    value,
                })
            }
        }
    }

    /// Splits a `GcCellRef` into multiple `GcCellRef`s for different components of the borrowed data.
    ///
    /// The `GcCell` is already immutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as `GcCellRef::map_split(...)`.
    /// A method would interfere with methods of the same name on the contents of a `GcCellRef` used through `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::{GcCell, GcCellRef};
    ///
    /// let cell = GcCell::new((1, 'c'));
    /// let borrow = cell.borrow();
    /// let (first, second) = GcCellRef::map_split(borrow, |x| (&x.0, &x.1));
    /// assert_eq!(*first, 1);
    /// assert_eq!(*second, 'c');
    /// ```
    #[inline]
    pub fn map_split<U, V, F>(orig: Self, f: F) -> (GcCellRef<'a, U>, GcCellRef<'a, V>)
    where
        U: ?Sized,
        V: ?Sized,
        F: FnOnce(&T) -> (&U, &V),
    {
        let (a, b) = f(orig.value);

        orig.flags.set(orig.flags.get().add_reading());

        // We have to tell the compiler not to call the destructor of GcCellRef,
        // because it will update the borrow flags.
        let orig = ManuallyDrop::new(orig);

        (
            GcCellRef {
                flags: orig.flags,
                value: a,
            },
            GcCellRef {
                flags: orig.flags,
                value: b,
            },
        )
    }
}

impl<'a, T: ?Sized> Deref for GcCellRef<'a, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.value
    }
}

impl<'a, T: ?Sized> Drop for GcCellRef<'a, T> {
    fn drop(&mut self) {
        self.flags.set(self.flags.get().sub_reading());
    }
}

impl<'a, T: ?Sized + Debug> Debug for GcCellRef<'a, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl<'a, T: ?Sized + Display> Display for GcCellRef<'a, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&**self, f)
    }
}

/// A wrapper type for a mutably borrowed value from a `GcCell<T>`.
pub struct GcCellRefMut<'a, T: Trace + ?Sized + 'static, U: ?Sized = T> {
    gc_cell: &'a GcCell<T>,
    value: NonNull<U>,
    marker: PhantomData<&'a mut U>,
}

impl<'a, T: Trace + ?Sized, U: ?Sized> GcCellRefMut<'a, T, U> {
    /// Makes a new `GcCellRefMut` for a component of the borrowed data, e.g., an enum
    /// variant.
    ///
    /// The `GcCell` is already mutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as
    /// `GcCellRefMut::map(...)`. A method would interfere with methods of the same
    /// name on the contents of a `GcCell` used through `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::{GcCell, GcCellRefMut};
    ///
    /// let c = GcCell::new((5, 'b'));
    /// {
    ///     let b1: GcCellRefMut<(u32, char)> = c.borrow_mut();
    ///     let mut b2: GcCellRefMut<(u32, char), u32> = GcCellRefMut::map(b1, |t| &mut t.0);
    ///     assert_eq!(*b2, 5);
    ///     *b2 = 42;
    /// }
    /// assert_eq!(*c.borrow(), (42, 'b'));
    /// ```
    #[inline]
    pub fn map<V, F>(mut orig: Self, f: F) -> GcCellRefMut<'a, T, V>
    where
        V: ?Sized,
        F: FnOnce(&mut U) -> &mut V,
    {
        // Keep the original guard alive until f returns, even on unwind.
        let value = NonNull::from(f(&mut orig));
        let gc_cell = orig.gc_cell;
        mem::forget(orig);
        GcCellRefMut {
            gc_cell,
            value,
            marker: PhantomData,
        }
    }

    /// Makes a new `GcCellRefMut` for an optional component of the borrowed
    /// data. The original guard is returned as an `Err(..)` if the closure
    /// returns `None`.
    ///
    /// The `GcCell` is already mutably borrowed, so this cannot fail.
    ///
    /// This is an associated function that needs to be used as
    /// `GcCellRefMut::filter_map(...)`. A method would interfere with methods
    /// of the same name on the contents of a `GcCell` used through `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ygc::{GcCell, GcCellRefMut};
    ///
    /// let c = GcCell::new(vec![1, 2, 3]);
    ///
    /// {
    ///     let b1: GcCellRefMut<Vec<u32>> = c.borrow_mut();
    ///     let mut b2: Result<GcCellRefMut<Vec<u32>, u32>, _> = GcCellRefMut::filter_map(b1, |v| v.get_mut(1));
    ///
    ///     if let Ok(mut b2) = b2 {
    ///         *b2 += 2;
    ///     }
    /// }
    ///
    /// assert_eq!(*c.borrow(), vec![1, 4, 3]);
    /// ```
    #[inline]
    pub fn filter_map<V, F>(mut orig: Self, f: F) -> Result<GcCellRefMut<'a, T, V>, Self>
    where
        V: ?Sized,
        F: FnOnce(&mut U) -> Option<&mut V>,
    {
        let Some(value) = f(&mut orig).map(NonNull::from) else {
            return Err(orig);
        };
        let gc_cell = orig.gc_cell;
        mem::forget(orig);
        Ok(GcCellRefMut {
            gc_cell,
            value,
            marker: PhantomData,
        })
    }
}

impl<'a, T: Trace + ?Sized, U: ?Sized> Deref for GcCellRefMut<'a, T, U> {
    type Target = U;

    #[inline]
    fn deref(&self) -> &U {
        // SAFETY: this guard holds the exclusive dynamic borrow.
        unsafe { self.value.as_ref() }
    }
}

impl<'a, T: Trace + ?Sized, U: ?Sized> DerefMut for GcCellRefMut<'a, T, U> {
    #[inline]
    fn deref_mut(&mut self) -> &mut U {
        // SAFETY: only this unique guard exposes the projected value.
        unsafe { self.value.as_mut() }
    }
}

impl<'a, T: Trace + ?Sized, U: ?Sized> Drop for GcCellRefMut<'a, T, U> {
    #[inline]
    fn drop(&mut self) {
        debug_assert!(self.gc_cell.flags.get().borrowed() == BorrowState::Writing);
        // Restore the rooted state of the GcCell's contents to the state of the GcCell.
        // During the lifetime of the GcCellRefMut, the GcCell's contents are rooted.
        if !self.gc_cell.flags.get().rooted() {
            let parent = self.gc_cell.owner.get();
            gc::remember(parent);
            // SAFETY: the projected reference has expired and this guard
            // still holds the exclusive dynamic borrow of the entire cell.
            gc::with_owner(parent, || unsafe { (*self.gc_cell.cell.get()).unroot() });
        }
        self.gc_cell
            .flags
            .set(self.gc_cell.flags.get().set_unused());
    }
}

impl<'a, T: Trace + ?Sized, U: Debug + ?Sized> Debug for GcCellRefMut<'a, T, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl<'a, T: Trace + ?Sized, U: Display + ?Sized> Display for GcCellRefMut<'a, T, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&**self, f)
    }
}

// SAFETY: moving out of the GC first clears owner via Trace::root.
// A standalone cell contains no accessible thread-local back pointer.
unsafe impl<T: ?Sized + Send> Send for GcCell<T> {}

impl<T: ?Sized + PartialEq> PartialEq for GcCell<T> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        *self.borrow() == *other.borrow()
    }
}

impl<T: ?Sized + Eq> Eq for GcCell<T> {}

impl<T: ?Sized + PartialOrd> PartialOrd for GcCell<T> {
    #[inline(always)]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (*self.borrow()).partial_cmp(&*other.borrow())
    }

    #[inline(always)]
    fn lt(&self, other: &Self) -> bool {
        *self.borrow() < *other.borrow()
    }

    #[inline(always)]
    fn le(&self, other: &Self) -> bool {
        *self.borrow() <= *other.borrow()
    }

    #[inline(always)]
    fn gt(&self, other: &Self) -> bool {
        *self.borrow() > *other.borrow()
    }

    #[inline(always)]
    fn ge(&self, other: &Self) -> bool {
        *self.borrow() >= *other.borrow()
    }
}

impl<T: ?Sized + Ord> Ord for GcCell<T> {
    #[inline]
    fn cmp(&self, other: &GcCell<T>) -> Ordering {
        (*self.borrow()).cmp(&*other.borrow())
    }
}
