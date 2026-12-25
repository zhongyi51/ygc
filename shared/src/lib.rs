//! Shared, concurrent, non-moving garbage collection.
//!
//! `Gc<T>` moves freely between tasks. Prefer ordinary Rust references
//! inside an evaluation, and store handles only where ownership must escape.
//!
//! ```
//! # #[cfg(feature="derive")] {
//! use ygc_shared::{Gc, GcCell, Trace, force_collect};
//! #[derive(Trace)]
//! struct Node { links: GcCell<Vec<Gc<Node>>> }
//! let a = Gc::new(Node {links: GcCell::default()});
//! a.links.push_ref(&a);
//! std::thread::spawn(move || assert_eq!(a.links.borrow().len(), 1)).join().unwrap();
//! force_collect();
//! # }
//! ```
//!
//! # Static restrictions
//!
//! Safe code cannot provide its own tracing procedure.
//!
//! ```compile_fail
//! use ygc_shared::Trace;
//! struct Forged;
//! impl Trace for Forged {}
//! ```
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Leaf};
//! let _ = Gc::new(Leaf(std::rc::Rc::new(1)));
//! ```
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Leaf};
//! let _ = Gc::new(Leaf(std::cell::Cell::new(1)));
//! ```
//!
//! The hidden macro ABI also requires an unsafe implementation.
//!
//! ```compile_fail
//! use ygc_shared::__private::{Layout, Trace, Visitor};
//! struct Forged;
//! impl Layout for Forged {
//!     fn edges(&self, _: &mut Visitor<'_>) {}
//! }
//! ```
//!
//! A destructor that sees traced edges could resurrect a swept payload.
//! Put resource management in a separate leaf.
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Trace};
//! #[derive(Trace)]
//! struct Escape(Option<Gc<u32>>);
//! impl Drop for Escape {
//!     fn drop(&mut self) { std::mem::forget(self.0.take()) }
//! }
//! ```
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Trace};
//! #[derive(Trace)]
//! struct Skip(#[trace(skip)] Gc<u32>);
//! ```
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Trace};
//! #[derive(Trace)]
//! enum Skip { #[trace(leaf)] Ignored(Gc<u32>) }
//! ```
//!
//! Uncoordinated mutation cannot contribute subtractable edges.
//!
//! ```compile_fail
//! use ygc_shared::{Gc, Trace};
//! #[derive(Trace)]
//! struct Wrong(parking_lot::Mutex<Gc<u32>>);
//! ```
//!
//! A projected guard cannot outlive its source.
//!
//! ```compile_fail
//! use ygc_shared::{GcCell, GcCellRef};
//! let c = GcCell::new([1,2]);
//! let x = GcCellRef::map(c.borrow(), |a| &a[0]);
//! drop(c);
//! println!("{}", *x);
//! ```
//!
//! ```compile_fail
//! use ygc_shared::{Gc, GcCell};
//! let cell = Gc::new(GcCell::new(0u32));
//! tokio::spawn(async move {
//!     let mut guard = cell.borrow_mut();
//!     tokio::task::yield_now().await;
//!     *guard += 1;
//! });
//! ```
#![deny(unsafe_op_in_unsafe_fn)]
extern crate self as ygc_shared;

mod cell;
mod collector;
#[cfg(test)]
mod hooks;
mod mailbox;
mod once;
mod pool;
mod raw;
mod runtime;
#[cfg(feature = "serde")]
mod serde;
mod trace;

pub use cell::{BorrowError, BorrowMutError, GcCell, GcCellRef, GcCellRefMut, WouldBlock};
#[cfg(feature = "tokio")]
pub use collector::{collect_async, pace};
pub use collector::{
    collect_young, configure, force_collect, stats, Config, Report, Schedule, Stats,
};
pub use once::OnceLock;
pub use raw::Gc;
#[cfg(feature = "tokio")]
pub use runtime::budgeted;
pub use runtime::history;
pub use trace::{Leaf, Trace};

#[cfg(feature = "derive")]
pub use ygc_shared_derive::Trace;

#[doc(hidden)]
pub mod __private {
    pub use super::trace::{Layout, Trace, Visitor};
    pub use std::marker::{Send, Sized, Sync};
    pub use std::ops::Drop as RustDrop;
}
