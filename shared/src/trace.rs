//! The collector subtracts *owned* edges only. It must never subtract a
//! borrowed alias or call arbitrary application code while taking a snapshot.
use crate::collector::Pass;
use crate::Gc;
use std::ops::{Deref, DerefMut};

mod private {
    pub trait Sealed {}
    impl<T: super::Layout + ?Sized> Sealed for T {}
}

/// A structurally traceable, thread-safe value. Use the `Trace` derive.
/// Unmanaged resources can be wrapped in [`Leaf`] or use `#[trace(leaf)]`.
pub trait Trace: private::Sealed + Layout + Send + Sync + 'static {}
impl<T: Layout + ?Sized> Trace for T {}

/// Internal ABI of the matching derive macro. Not an extension point.
///
/// # Safety
/// Only report each owned, immovable-for-the-duration-of-inspection handle
/// once. Never traverse aliases or mutate the graph. Interior mutation of
/// reported fields requires a GcCell watch. No user destructor may observe
/// a reported handle, even while unwinding. No callbacks or reentrancy.
///
/// `EDGE_DROP_ONLY` may be true only if dropping the value has no work
/// except dropping exactly the owned handles reported by `edges`. This
/// also requires that a change to those handles cannot go unobserved by
/// the scan (busy cell or invalidated source). Containers with their own
/// backing allocations and possibly uninitialized once cells opt out.
#[doc(hidden)]
pub unsafe trait Layout: Send + Sync + 'static {
    const HAS_EDGES: bool = true;
    const EDGE_DROP_ONLY: bool = !std::mem::needs_drop::<Self>();
    fn edges(&self, v: &mut Visitor<'_>);
}

/// An unforgeable (in safe code) inspection context.
#[doc(hidden)]
pub struct Visitor<'a> {
    pub(crate) pass: &'a mut Pass,
    pub(crate) ticket: u64,
}

/// An opaque resource. Its Rust destructor runs normally on the collecting
/// thread. Gc handles hidden in here stay external roots and can leak cycles.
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

// SAFETY: all handles in a leaf remain outside references.
unsafe impl<T: Send + Sync + 'static> Layout for Leaf<T> {
    const HAS_EDGES: bool = false;
    fn edges(&self, _: &mut Visitor<'_>) {}
}

macro_rules! leaf {
    ($($t:ty),* $(,)?) => {$(
        // SAFETY: no reported edges.
        unsafe impl Layout for $t {
            const HAS_EDGES: bool = false;
            #[inline] fn edges(&self,_:&mut Visitor<'_>) {}
        }
    )*}
}
use std::sync::atomic::*;
leaf!(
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
    String,
    std::path::PathBuf,
    std::ffi::OsString,
    std::time::Duration,
    std::time::Instant,
    std::time::SystemTime,
    AtomicUsize,
    AtomicBool,
    AtomicU32,
    AtomicU64,
    AtomicIsize,
    AtomicI32,
    AtomicI64,
    std::sync::Arc<str>
);

// SAFETY: shared aliases and phantom data never contribute owned edges.
unsafe impl<T: Sync + ?Sized> Layout for &'static T {
    const HAS_EDGES: bool = false;
    fn edges(&self, _: &mut Visitor<'_>) {}
}
unsafe impl<T: Send + Sync + 'static + ?Sized> Layout for std::marker::PhantomData<T> {
    const HAS_EDGES: bool = false;
    fn edges(&self, _: &mut Visitor<'_>) {}
}

// SAFETY: each Gc owns one count. Traversal stops at the handle.
unsafe impl<T: Send + Sync + 'static> Layout for Gc<T> {
    const EDGE_DROP_ONLY: bool = true;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        v.pass.link(self.index());
    }
}

// SAFETY: each implementation visits owned elements exactly once, without
// calling user-provided iteration, comparison, hash or indexing methods.
macro_rules! collection {
    ($ty:ty) => {
        unsafe impl<T: Trace> Layout for $ty {
            const HAS_EDGES: bool = T::HAS_EDGES;
            #[inline]
            fn edges(&self, v: &mut Visitor<'_>) {
                if T::HAS_EDGES {
                    for item in self {
                        item.edges(v);
                    }
                }
            }
        }
    };
}
collection!(Vec<T>);
collection!(std::collections::VecDeque<T>);
collection!(std::collections::LinkedList<T>);
collection!(std::collections::BTreeSet<T>);
collection!(std::collections::HashSet<T>);
unsafe impl<T: Trace, const N: usize> Layout for [T; N] {
    const EDGE_DROP_ONLY: bool = T::EDGE_DROP_ONLY;
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        if T::HAS_EDGES {
            for item in self {
                item.edges(v);
            }
        }
    }
}
unsafe impl<T: Trace> Layout for Option<T> {
    const EDGE_DROP_ONLY: bool = T::EDGE_DROP_ONLY;
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        if let Some(t) = self {
            t.edges(v)
        }
    }
}
unsafe impl<T: Trace, E: Trace> Layout for Result<T, E> {
    const EDGE_DROP_ONLY: bool = T::EDGE_DROP_ONLY && E::EDGE_DROP_ONLY;
    const HAS_EDGES: bool = T::HAS_EDGES || E::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        match self {
            Ok(t) => t.edges(v),
            Err(e) => e.edges(v),
        }
    }
}
unsafe impl<T: Trace> Layout for Box<T> {
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        (**self).edges(v)
    }
}
unsafe impl<T: Trace> Layout for Box<[T]> {
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        if T::HAS_EDGES {
            for item in self.iter() {
                item.edges(v)
            }
        }
    }
}
macro_rules! map {
    ($ty:ty) => {
        unsafe impl<K: Trace, V: Trace> Layout for $ty {
            const HAS_EDGES: bool = K::HAS_EDGES || V::HAS_EDGES;
            fn edges(&self, v: &mut Visitor<'_>) {
                for (key, item) in self {
                    key.edges(v);
                    item.edges(v);
                }
            }
        }
    };
}
map!(std::collections::HashMap<K,V>);
map!(std::collections::BTreeMap<K,V>);
macro_rules! tuple {
    ($($typ:ident:$i:tt),*) => {
        unsafe impl<$($typ:Trace),*> Layout for ($($typ,)*) {
            const HAS_EDGES: bool = false $(|| $typ::HAS_EDGES)*;
            const EDGE_DROP_ONLY: bool = true $(&& $typ::EDGE_DROP_ONLY)*;
            #[inline] fn edges(&self,v:&mut Visitor<'_>){$(self.$i.edges(v);)*}
        }
    }
}
tuple!(A:0);
tuple!(A:0,B:1);
tuple!(A:0,B:1,C:2);
tuple!(A:0,B:1,C:2,D:3);
tuple!(A:0,B:1,C:2,D:3,E:4);
tuple!(A:0,B:1,C:2,D:3,E:4,F:5);

// SAFETY: get never blocks, initializes or invokes a callback. If it
// returns None the omitted handles stay counted. Once observed, the
// stored value cannot be removed without exclusive access (and thus any
// enclosing GcCell's write barrier). Concurrent set can only add edges.
unsafe impl<T: Trace> Layout for crate::OnceLock<T> {
    const HAS_EDGES: bool = T::HAS_EDGES;
    #[inline]
    fn edges(&self, v: &mut Visitor<'_>) {
        if let Some(value) = self.get() {
            T::edges(value, v);
        }
    }
}
