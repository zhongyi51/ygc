//! Thread-local shared ownership for cyclic Rust data.
//!
//! Keep local data in ordinary variables and pass `&T` between calls. Use
//! [`Gc<T>`] for edges that escape their lexical scope or participate in
//! cycles. [`GcCell<T>`] permits checked mutation of these edges. Owned
//! handles are tracked automatically. There is no root registration API
//! to call. Objects stay at fixed addresses, even during collection.
//!
//! With the `derive` feature enabled:
//!
//! ```
//! use ygc::{Finalize, Gc, GcCell, Trace};
//!
//! #[derive(Trace, Finalize)]
//! struct Node {
//!     count: u32,
//!     edges: GcCell<Vec<Gc<Node>>>,
//! }
//!
//! fn first_count(node: &Node) -> u32 {
//!     let edges = node.edges.borrow();
//!     let target: &Node = &edges[0];
//!     ygc::force_collect(); // optional, included to stress the borrow
//!     target.count
//! }
//!
//! let node = Gc::new(Node { count: 42, edges: GcCell::default() });
//! node.edges.push(node.clone()); // one persistent self-edge
//! assert_eq!(first_count(&node), 42);
//! drop(node);
//! ygc::force_collect(); // the cycle is now collectible
//! ```
//!
//! Allocations may run a nursery collection or a slice of old-generation
//! marking or sweeping. [`collect_step`] budgets object visits, with no wall-clock
//! guarantee. [`force_collect`] performs a synchronous full traversal.
//! Observing a destructor at a particular time is never guaranteed.
//! See [`Trace`] for the rules for handwritten implementations.
//!
//! # Boundaries
//!
//! A handle belongs to the allocating thread.
//!
//! ```compile_fail
//! let n = ygc::Gc::new(5);
//! std::thread::spawn(move || assert_eq!(*n, 5));
//! ```
//!
//! Managed objects cannot outlive borrowed stack data they contain.
//!
//! ```compile_fail
//! let text = String::from("short lived");
//! let _managed = ygc::Gc::new(text.as_str());
//! ```
//!
//! The derive reserves `Drop`. Implement [`Finalize`] for graph-aware cleanup.
//!
//! ```compile_fail
//! #[derive(ygc::Trace, ygc::Finalize)]
//! struct Managed;
//! impl Drop for Managed { fn drop(&mut self) {} }
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![cfg_attr(
    feature = "nightly",
    feature(coerce_unsized, dispatch_from_dyn, unsize, ptr_metadata)
)]

mod edges;
mod gc;
#[cfg(feature = "serde")]
mod serde;
#[path = "compat_trace.rs"]
mod trace;

#[cfg(feature = "derive")]
pub use ygc_derive::{Finalize, Trace};

// We re-export the Trace method, as well as some useful internal methods for
// managing collections or configuring the garbage collector.
#[cfg(feature = "local-mark")]
pub use crate::gc::set_concurrent_marking;
pub use crate::gc::{collect_step, collect_step_for, collect_young, finalizer_safe, force_collect};
pub use crate::trace::{Finalize, Trace};

#[cfg(feature = "unstable-config")]
pub use crate::gc::{
    configure, set_incremental, set_nursery_policy, set_slice_target, GcConfig, NurseryPolicy,
};
#[cfg(feature = "unstable-stats")]
pub use crate::gc::{metrics, stats, GcMetrics, GcStats};

use crate::trace::Trace as HandleLayout;
include!("handles.rs");
