//! Structural traversal for the thread-local heap. The same set of fields
//! must be visited by all three operations. No user callback is invoked.
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// A structurally traceable value. Use `#[derive(Trace)]` for managed data.
/// Use [`Leaf`] for an opaque resource. Mutation of traced edges takes place
/// through [`GcCell`](crate::GcCell), including on the local heap.
pub trait Trace: Layout {}
impl<T: Layout + ?Sized> Trace for T {}

/// Private ABI for the matching derive macro. Not an extension point.
///
/// # Safety
/// The three methods must visit the exact same owned edges once each.
/// Never trace an alias, invoke user code, mutate edges outside a GcCell,
/// or let a destructor access an unrooted edge.
#[doc(hidden)]
pub unsafe trait Layout {
    /// # Safety
    /// The collector must be tracing an initialized, protected object.
    unsafe fn trace(&self);
    /// # Safety
    /// The object must be protected, unrooted and outside the sweep phase.
    unsafe fn root(&self);
    /// # Safety
    /// The object's handles must be rooted, with an owning slot installed.
    unsafe fn unroot(&self);
}

/// An opaque Rust resource. Its destructor runs on the owning thread.
/// Any hidden Gc handles remain roots and can retain cycles.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(transparent)]
pub struct Leaf<T>(pub T);
impl<T> Deref for Leaf<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> DerefMut for Leaf<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

macro_rules! opaque {
    () => {
        #[inline]
        unsafe fn trace(&self) {}
        #[inline]
        unsafe fn root(&self) {}
        #[inline]
        unsafe fn unroot(&self) {}
    };
}

// SAFETY: no edges are reported for opaque data or borrowed aliases.
unsafe impl<T> Layout for Leaf<T> {
    opaque!();
}
unsafe impl<T: ?Sized> Layout for &'static T {
    opaque!();
}
unsafe impl<T: ?Sized> Layout for PhantomData<T> {
    opaque!();
}
unsafe impl<T> Layout for std::hash::BuildHasherDefault<T> {
    opaque!();
}
unsafe impl<T: Copy> Layout for Cell<T> {
    opaque!();
}

// Rc aliases must never be visited twice and RefCell may be borrowed during
// a scan. Accept them directly for data known to have no structural edges.
// This private proof cannot be implemented by client code. Applications can
// explicitly use Leaf for other opaque resources, including trait objects.
trait NoEdges {}
impl<T> NoEdges for Leaf<T> {}
impl<T: ?Sized> NoEdges for &'static T {}
impl<T: Copy> NoEdges for Cell<T> {}
impl<T: NoEdges + ?Sized> NoEdges for Rc<T> {}
impl<T: NoEdges + ?Sized> NoEdges for RefCell<T> {}
impl<T: NoEdges> NoEdges for [T] {}
impl<T: NoEdges, const N: usize> NoEdges for [T; N] {}
impl<T: NoEdges> NoEdges for Vec<T> {}
impl<T: NoEdges> NoEdges for Option<T> {}

// SAFETY: the private NoEdges bound rules out untracked graph mutation.
// Never inspect the referent or acquire a dynamic borrow during collection.
unsafe impl<T: NoEdges + ?Sized> Layout for Rc<T> {
    opaque!();
}
unsafe impl<T: NoEdges + ?Sized> Layout for RefCell<T> {
    opaque!();
}

macro_rules! leaves {
    ($($t:ty),* $(,)?) => {$(
        // SAFETY: none of these types owns a traced edge.
        impl NoEdges for $t {}
        unsafe impl Layout for $t { opaque!(); }
    )*};
}
use std::num::*;
use std::sync::atomic::*;
leaves!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    str,
    String,
    std::ffi::OsStr,
    std::ffi::OsString,
    std::path::Path,
    std::path::PathBuf,
    std::time::Duration,
    std::time::Instant,
    std::time::SystemTime,
    std::sync::Arc<str>,
    NonZeroIsize,
    NonZeroUsize,
    NonZeroI8,
    NonZeroU8,
    NonZeroI16,
    NonZeroU16,
    NonZeroI32,
    NonZeroU32,
    NonZeroI64,
    NonZeroU64,
    NonZeroI128,
    NonZeroU128,
    AtomicBool,
    AtomicIsize,
    AtomicUsize,
    AtomicI8,
    AtomicU8,
    AtomicI16,
    AtomicU16,
    AtomicI32,
    AtomicU32,
    std::hash::DefaultHasher,
    std::hash::RandomState
);
#[cfg(target_has_atomic = "64")]
leaves!(AtomicI64, AtomicU64);

// Define the traversal once. The helper stays private to each method,
// so the forwarding operation cannot be used on an arbitrary value.
macro_rules! walk {
    ($this:ident, $visit:ident, $body:block) => {
        walk!(trace, $this, $visit, $body);
        walk!(root, $this, $visit, $body);
        walk!(unroot, $this, $visit, $body);
    };
    ($method:ident, $this:ident, $visit:ident, $body:block) => {
        #[inline]
        unsafe fn $method(&$this) {
            #[inline]
            fn $visit<Field: Trace + ?Sized>(field: &Field) {
                // SAFETY: the enclosing operation applies to every owned field.
                unsafe { Layout::$method(field) }
            }
            $body
        }
    };
}

// SAFETY: visit only owned elements via standard, callback-free iterators.
macro_rules! collection {
    ($ty:ty) => {
        unsafe impl<T: Trace> Layout for $ty {
            walk!(self, visit, {
                for item in self {
                    visit(item);
                }
            });
        }
    };
}
collection!([T]);
collection!(Vec<T>);
collection!(VecDeque<T>);
collection!(BinaryHeap<T>);
collection!(LinkedList<T>);
collection!(BTreeSet<T>);
unsafe impl<T: Trace, S: Trace> Layout for HashSet<T, S> {
    walk!(self, visit, {
        visit(self.hasher());
        for item in self {
            visit(item);
        }
    });
}
unsafe impl<T: Trace, const N: usize> Layout for [T; N] {
    walk!(self, visit, {
        visit(self.as_slice());
    });
}
unsafe impl<T: Trace + ?Sized> Layout for Box<T> {
    walk!(self, visit, {
        visit(&**self);
    });
}
unsafe impl<T: Trace> Layout for Option<T> {
    walk!(self, visit, {
        if let Some(t) = self {
            visit(t);
        }
    });
}
unsafe impl<T: Trace, E: Trace> Layout for Result<T, E> {
    walk!(self, visit, {
        match self {
            Ok(t) => visit(t),
            Err(e) => visit(e),
        }
    });
}
unsafe impl<K: Trace, V: Trace> Layout for BTreeMap<K, V> {
    walk!(self, visit, {
        for (k, v) in self {
            visit(k);
            visit(v);
        }
    });
}
// The owned builder may itself hold a handle, even in an empty map.
unsafe impl<K: Trace, V: Trace, S: Trace> Layout for HashMap<K, V, S> {
    walk!(self, visit, {
        visit(self.hasher());
        for (k, v) in self {
            visit(k);
            visit(v);
        }
    });
}
unsafe impl<T: ToOwned + ?Sized> Layout for Cow<'_, T>
where
    T::Owned: Trace,
{
    walk!(self, visit, {
        if let Cow::Owned(v) = self {
            visit(v);
        }
    });
}

macro_rules! tuple {
    ($($t:ident:$i:tt),+) => {
        unsafe impl<$($t:Trace),+> Layout for ($($t,)+) {
            walk!(self, visit, { $(visit(&self.$i);)+ });
        }
    };
}
tuple!(A:0);
tuple!(A:0,B:1);
tuple!(A:0,B:1,C:2);
tuple!(A:0,B:1,C:2,D:3);
tuple!(A:0,B:1,C:2,D:3,E:4);
tuple!(A:0,B:1,C:2,D:3,E:4,F:5);
