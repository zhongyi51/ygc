//! Non-moving garbage collection for cyclic Rust data.
//!
//! The default heap is local to each thread. Enable `concurrent` for a
//! process-wide heap and thread-safe handles. The `tokio` feature also
//! enables `concurrent`. Choose at build time, with no runtime mode check.
//!
//! Keep temporary references as Rust borrows. Clone a [`Gc`] to store an
//! edge or retain a root. No root registration or finalizer is required.
//!
#![cfg_attr(
    feature = "derive",
    doc = r#"
```
use ygc::{Gc, GcCell, Trace};

#[derive(Trace)]
struct Node {
    id: u32,
    edges: GcCell<Vec<Gc<Node>>>,
}

fn first(node: &Node) -> u32 {
    let edges = node.edges.borrow();
    let next: &Node = &edges[0];
    ygc::force_collect();
    next.id
}

let node = Gc::new(Node { id: 42, edges: GcCell::default() });
node.edges.push_ref(&node);
assert_eq!(first(&node), 42);
drop(node);
ygc::force_collect();
```

Use [`Leaf`] or `#[trace(leaf)]` for an opaque Rust resource with its own
`Drop`. Handles hidden in a leaf stay roots and can retain cycles. Types
with structural edges cannot implement their own destructor.

```compile_fail
#[derive(ygc::Trace)]
struct Node(ygc::Gc<u32>);
impl Drop for Node { fn drop(&mut self) {} }
```

```compile_fail
#[derive(ygc::Trace)]
struct Skip(#[trace(skip)] ygc::Gc<u32>);
```
"#
)]
//! The safe trait is implemented by the library, via the structural derive.
//!
//! ```compile_fail
//! struct Forged;
//! impl ygc::Trace for Forged {}
//! ```
//!
//! ```compile_fail
//! let short = String::from("stack");
//! let _owned = ygc::Gc::new(short.as_str());
//! ```
#![cfg_attr(
    not(feature = "concurrent"),
    doc = r#"
A thread-local handle cannot cross threads.

```compile_fail
let n = ygc::Gc::new(5);
std::thread::spawn(move || assert_eq!(*n, 5));
```
"#
)]
#![cfg_attr(
    feature = "concurrent",
    doc = r#"
Even opaque payloads on the shared heap must be `Send + Sync`.

```compile_fail
let _ = ygc::Gc::new(ygc::Leaf(std::rc::Rc::new(5)));
```

```compile_fail
let _ = ygc::Gc::new(ygc::Leaf(std::cell::Cell::new(5)));
```
"#
)]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate self as ygc;

/// Whether this build uses the shared, thread-safe heap.
pub const CONCURRENT: bool = cfg!(feature = "concurrent");

// Import the trait separately so a direct dependency on ygc-shared with
// its default derive feature cannot override the facade's derive macro.
#[cfg(feature = "concurrent")]
pub use ygc_shared::__private::Trace;
#[cfg(feature = "concurrent")]
pub use ygc_shared::{
    __private, configure, history, stats, BorrowError, BorrowMutError, Config, Gc, GcCell,
    GcCellRef, GcCellRefMut, Leaf, OnceLock, Report, Schedule, Stats, WouldBlock,
};
/// Synchronously collect the current shared cohort. Concurrent writes can
/// retain garbage until a later pass. Never call from a GC destructor.
/// Use [`stats`] to inspect the latest report, or `collect_async` with Tokio.
#[cfg(feature = "concurrent")]
pub fn force_collect() {
    ygc_shared::force_collect();
}

/// Synchronously visit newly published shared allocations. A reference
/// from the old generation can keep a young object alive conservatively.
#[cfg(feature = "concurrent")]
pub fn collect_young() {
    ygc_shared::collect_young();
}

#[cfg(feature = "tokio")]
pub use ygc_shared::{budgeted, collect_async, pace};
#[cfg(all(feature = "derive", feature = "concurrent"))]
pub use ygc_shared_derive::TraceConcurrent as Trace;

#[cfg(not(feature = "concurrent"))]
mod edges;
#[cfg(not(feature = "concurrent"))]
mod gc;
#[cfg(all(feature = "serde", not(feature = "concurrent")))]
mod serde;
#[cfg(not(feature = "concurrent"))]
mod trace;

#[cfg(not(feature = "concurrent"))]
use gc::finalizer_safe;
#[cfg(all(feature = "local-mark", not(feature = "concurrent")))]
pub use gc::set_concurrent_marking;
#[cfg(not(feature = "concurrent"))]
pub use gc::{collect_step, collect_step_for, collect_young, force_collect};
#[cfg(all(feature = "unstable-config", not(feature = "concurrent")))]
pub use gc::{
    configure, set_incremental, set_nursery_policy, set_slice_target, GcConfig, NurseryPolicy,
};
#[cfg(all(feature = "unstable-stats", not(feature = "concurrent")))]
pub use gc::{metrics, stats, GcMetrics, GcStats};
#[cfg(not(feature = "concurrent"))]
use trace::Layout as HandleLayout;
#[cfg(not(feature = "concurrent"))]
pub use trace::{Leaf, Trace};
#[cfg(all(feature = "derive", not(feature = "concurrent")))]
pub use ygc_shared_derive::TraceLocal as Trace;

#[cfg(not(feature = "concurrent"))]
#[doc(hidden)]
pub mod __private {
    pub use super::trace::Layout;
    pub use std::marker::Sized;
    pub use std::ops::Drop as RustDrop;
}

#[cfg(not(feature = "concurrent"))]
include!("handles.rs");
