use std::borrow::{Cow, ToOwned};
use std::collections::hash_map::{DefaultHasher, RandomState};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::hash::BuildHasherDefault;
#[allow(deprecated)]
use std::hash::SipHasher;
use std::marker::PhantomData;
use std::num::{
    NonZeroI128, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI8, NonZeroIsize, NonZeroU128,
    NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU8, NonZeroUsize,
};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{
    AtomicBool, AtomicI16, AtomicI32, AtomicI64, AtomicI8, AtomicIsize, AtomicU16, AtomicU32,
    AtomicU64, AtomicU8, AtomicUsize,
};

/// The Finalize trait, which needs to be implemented on
/// garbage-collected objects to define finalization logic.
pub trait Finalize {
    fn finalize(&self) {}

    // The Finalize derive can certify its own empty callback. Handwritten
    // implementations keep the conservative default, including those with
    // a custom Trace::finalize_glue.
    #[doc(hidden)]
    fn __ygc_empty_callback(&self) -> bool {
        false
    }
}

/// Exact traversal of owned GC edges. Prefer `#[derive(Trace, Finalize)]`.
///
/// # Safety
///
/// Implementations must visit each owned edge and nested cell exactly once
/// and consistently in all traversals. Do not follow borrowed/shared aliases
/// as though they were owned fields. Store mutable edges in [`crate::GcCell`].
/// Never move unrooted edges, bypass the cell barrier or let unrooted handles
/// escape. Root and unroot must not panic. Trace, root and unroot must not
/// allocate GC objects, change the graph, run user callbacks or reenter GC.
/// Destructors must not follow collected edges or move them out. Put cleanup
/// needing access to the object graph in [`Finalize`] instead.
/// The collector can cache outgoing edges until the next cell write. The
/// hidden `__ygc_*` hooks are reserved for the library and its derives.
/// Handwritten implementations should leave them at their defaults.
pub unsafe trait Trace: Finalize {
    // Type-wide proofs used only to skip *finalization*, never Rust Drop.
    // Both answers must be conservative for ALL values of this type,
    // including after mutation. A page can cache the answer indefinitely.
    // Unknown/manual implementations need provide neither method.
    //
    // The receiver form works on unsized fields and through GcCell<T: ?Sized>.
    // The sized form lets containers query T even when currently empty.
    #[doc(hidden)]
    fn __ygc_skip_finalize(&self) -> bool {
        false
    }

    #[doc(hidden)]
    fn __ygc_skip_element() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Visit outgoing edges.
    ///
    /// # Safety
    /// Called by the collector during a marking traversal on initialized data.
    unsafe fn trace(&self);

    /// Convert owned edges into roots before exposing mutable contents.
    ///
    /// # Safety
    /// The data must currently be unrooted and protected from collection.
    /// The owning guard must exclude the destructive sweep phase before
    /// starting this traversal. Never call it from a Rust destructor.
    unsafe fn root(&self);

    /// Attach the owned edges of this value to its containing allocation.
    ///
    /// # Safety
    /// Data must be rooted, under the collector's ownership traversal,
    /// and no contained edge may subsequently escape without re-rooting.
    unsafe fn unroot(&self);

    /// Run `Finalize::finalize()` on this value and its owned subobjects.
    fn finalize_glue(&self);
}

/// This rule implements the trace methods with empty implementations.
///
/// Use this for marking types as not containing any `Trace` types.
#[macro_export]
macro_rules! unsafe_empty_trace {
    () => {
        #[inline]
        unsafe fn trace(&self) {}
        #[inline]
        unsafe fn root(&self) {}
        #[inline]
        unsafe fn unroot(&self) {}
        #[inline]
        fn finalize_glue(&self) {
            $crate::Finalize::finalize(self)
        }
    };
}

/// This rule implements the trace method.
///
/// You define a `this` parameter name and pass in a body, which should call `mark` on every
/// traceable element inside the body. The mark implementation will automatically delegate to the
/// correct method on the argument.
#[macro_export]
macro_rules! custom_trace {
    ($this:ident, $body:expr) => {
        #[inline]
        unsafe fn trace(&self) {
            #[inline]
            fn mark<T: $crate::Trace + ?Sized>(it: &T) {
                // SAFETY: callers of this macro supply the traversal
                // as part of their unsafe Trace implementation.
                unsafe { $crate::Trace::trace(it) };
            }
            let $this = self;
            $body
        }
        #[inline]
        unsafe fn root(&self) {
            #[inline]
            fn mark<T: $crate::Trace + ?Sized>(it: &T) {
                // SAFETY: callers of this macro supply the traversal
                // as part of their unsafe Trace implementation.
                unsafe { $crate::Trace::root(it) };
            }
            let $this = self;
            $body
        }
        #[inline]
        unsafe fn unroot(&self) {
            #[inline]
            fn mark<T: $crate::Trace + ?Sized>(it: &T) {
                // SAFETY: callers of this macro supply the traversal
                // as part of their unsafe Trace implementation.
                unsafe { $crate::Trace::unroot(it) };
            }
            let $this = self;
            $body
        }
        #[inline]
        fn finalize_glue(&self) {
            #[inline]
            fn mark<T: $crate::Trace + ?Sized>(it: &T) {
                $crate::Trace::finalize_glue(it);
            }
            $crate::Finalize::finalize(self);
            let $this = self;
            #[allow(unused_unsafe)]
            $body
        }
    };
}

// For known empty leaves and containers of statically empty elements.
macro_rules! empty_finalization {
    ($proof:expr) => {
        #[inline]
        fn __ygc_skip_finalize(&self) -> bool {
            $proof
        }
        #[inline]
        fn __ygc_skip_element() -> bool {
            $proof
        }
    };
}

impl<T: ?Sized> Finalize for &'static T {}
unsafe impl<T: ?Sized> Trace for &'static T {
    unsafe_empty_trace!();
    empty_finalization!(true);
}

macro_rules! simple_empty_finalize_trace {
    (@unsized $($T:ty),*) => {
        $(
            impl Finalize for $T {}
            unsafe impl Trace for $T { unsafe_empty_trace!(); }
        )*
    };
    ($($T:ty),*) => {
        $(
            #[allow(deprecated)]
            impl Finalize for $T {}
            #[allow(deprecated)]
            unsafe impl Trace for $T { unsafe_empty_trace!(); empty_finalization!(true); }
        )*
    }
}

simple_empty_finalize_trace!(@unsized str, std::ffi::OsStr, Path);
simple_empty_finalize_trace![
    (),
    bool,
    isize,
    usize,
    i8,
    u8,
    i16,
    u16,
    i32,
    u32,
    i64,
    u64,
    i128,
    u128,
    f32,
    f64,
    char,
    String,
    Rc<str>,
    std::sync::Arc<str>,
    std::ffi::OsString,
    std::time::Duration,
    std::time::Instant,
    std::time::SystemTime,
    std::cell::Cell<bool>,
    std::cell::Cell<u8>,
    std::cell::Cell<u16>,
    std::cell::Cell<u32>,
    std::cell::Cell<u64>,
    std::cell::Cell<usize>,
    std::cell::Cell<i8>,
    std::cell::Cell<i16>,
    std::cell::Cell<i32>,
    std::cell::Cell<i64>,
    std::cell::Cell<isize>,
    PathBuf,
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
    AtomicI64,
    AtomicU64,
    DefaultHasher,
    SipHasher,
    RandomState
];

impl<T, const N: usize> Finalize for [T; N] {}
unsafe impl<T: Trace, const N: usize> Trace for [T; N] {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for v in this {
            mark(v);
        }
    });
}

macro_rules! fn_finalize_trace_one {
    ($ty:ty $(,$args:ident)*) => {
        impl<Ret $(,$args)*> Finalize for $ty {}
        unsafe impl<Ret $(,$args)*> Trace for $ty { unsafe_empty_trace!(); empty_finalization!(true); }
    }
}
macro_rules! fn_finalize_trace_group {
    () => {
        fn_finalize_trace_one!(extern "Rust" fn () -> Ret);
        fn_finalize_trace_one!(extern "C" fn () -> Ret);
        fn_finalize_trace_one!(unsafe extern "Rust" fn () -> Ret);
        fn_finalize_trace_one!(unsafe extern "C" fn () -> Ret);
    };
    ($($args:ident),*) => {
        fn_finalize_trace_one!(extern "Rust" fn ($($args),*) -> Ret, $($args),*);
        fn_finalize_trace_one!(extern "C" fn ($($args),*) -> Ret, $($args),*);
        fn_finalize_trace_one!(extern "C" fn ($($args),*, ...) -> Ret, $($args),*);
        fn_finalize_trace_one!(unsafe extern "Rust" fn ($($args),*) -> Ret, $($args),*);
        fn_finalize_trace_one!(unsafe extern "C" fn ($($args),*) -> Ret, $($args),*);
        fn_finalize_trace_one!(unsafe extern "C" fn ($($args),*, ...) -> Ret, $($args),*);
    }
}

macro_rules! tuple_finalize_trace {
    () => {}; // This case is handled above, by simple_finalize_empty_trace!().
    ($($args:ident),*) => {
        impl<$($args),*> Finalize for ($($args,)*) {}
        unsafe impl<$($args: $crate::Trace),*> Trace for ($($args,)*) {
            empty_finalization!($( $args::__ygc_skip_element() )&&*);
            custom_trace!(this, {
                #[allow(non_snake_case)]
                let &($(ref $args,)*) = this;
                $(mark($args);)*
            });
        }
    }
}

macro_rules! type_arg_tuple_based_finalize_trace_impls {
    ($(($($args:ident),*);)*) => {
        $(
            fn_finalize_trace_group!($($args),*);
            tuple_finalize_trace!($($args),*);
        )*
    }
}

type_arg_tuple_based_finalize_trace_impls![
    ();
    (A);
    (A, B);
    (A, B, C);
    (A, B, C, D);
    (A, B, C, D, E);
    (A, B, C, D, E, F);
    (A, B, C, D, E, F, G);
    (A, B, C, D, E, F, G, H);
    (A, B, C, D, E, F, G, H, I);
    (A, B, C, D, E, F, G, H, I, J);
    (A, B, C, D, E, F, G, H, I, J, K);
    (A, B, C, D, E, F, G, H, I, J, K, L);
];

impl<T: ?Sized> Finalize for Box<T> {}
unsafe impl<T: Trace + ?Sized> Trace for Box<T> {
    custom_trace!(this, {
        mark(&**this);
    });
}

impl<T> Finalize for [T] {}
unsafe impl<T: Trace> Trace for [T] {
    custom_trace!(this, {
        for e in this {
            mark(e);
        }
    });
}

impl<T> Finalize for Vec<T> {}
unsafe impl<T: Trace> Trace for Vec<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for e in this {
            mark(e);
        }
    });
}

impl<T> Finalize for Option<T> {}
unsafe impl<T: Trace> Trace for Option<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        if let Some(v) = this {
            mark(v);
        }
    });
}

impl<T, E> Finalize for Result<T, E> {}
unsafe impl<T: Trace, E: Trace> Trace for Result<T, E> {
    empty_finalization!(T::__ygc_skip_element() && E::__ygc_skip_element());
    custom_trace!(this, {
        match this {
            Ok(v) => mark(v),
            Err(v) => mark(v),
        }
    });
}

impl<T> Finalize for BinaryHeap<T> {}
unsafe impl<T: Trace> Trace for BinaryHeap<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for v in this {
            mark(v);
        }
    });
}

impl<K, V> Finalize for BTreeMap<K, V> {}
unsafe impl<K: Trace, V: Trace> Trace for BTreeMap<K, V> {
    empty_finalization!(K::__ygc_skip_element() && V::__ygc_skip_element());
    custom_trace!(this, {
        for (k, v) in this {
            mark(k);
            mark(v);
        }
    });
}

impl<T> Finalize for BTreeSet<T> {}
unsafe impl<T: Trace> Trace for BTreeSet<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for v in this {
            mark(v);
        }
    });
}

impl<K, V, S> Finalize for HashMap<K, V, S> {}
unsafe impl<K: Trace, V: Trace, S: Trace> Trace for HashMap<K, V, S> {
    custom_trace!(this, {
        mark(this.hasher());
        for (k, v) in this {
            mark(k);
            mark(v);
        }
    });
}

impl<T, S> Finalize for HashSet<T, S> {}
unsafe impl<T: Trace, S: Trace> Trace for HashSet<T, S> {
    custom_trace!(this, {
        mark(this.hasher());
        for v in this {
            mark(v);
        }
    });
}

impl<T> Finalize for LinkedList<T> {}
unsafe impl<T: Trace> Trace for LinkedList<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for v in this.iter() {
            mark(v);
        }
    });
}

impl<T: ?Sized> Finalize for PhantomData<T> {}
unsafe impl<T: ?Sized> Trace for PhantomData<T> {
    unsafe_empty_trace!();
    empty_finalization!(true);
}

impl<T> Finalize for VecDeque<T> {}
unsafe impl<T: Trace> Trace for VecDeque<T> {
    empty_finalization!(T::__ygc_skip_element());
    custom_trace!(this, {
        for v in this {
            mark(v);
        }
    });
}

impl<'a, T: ToOwned + ?Sized> Finalize for Cow<'a, T> {}
unsafe impl<'a, T: ToOwned + ?Sized> Trace for Cow<'a, T>
where
    T::Owned: Trace,
{
    custom_trace!(this, {
        if let Cow::Owned(ref v) = this {
            mark(v);
        }
    });
}

impl<T> Finalize for BuildHasherDefault<T> {}
unsafe impl<T> Trace for BuildHasherDefault<T> {
    unsafe_empty_trace!();
    empty_finalization!(true);
}
