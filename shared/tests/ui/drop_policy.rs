// Compile-only regression fixture. No object is ever created or destroyed.
#![forbid(unsafe_code)]
#![allow(dead_code)]

extern crate ygc_shared as runtime;

#[cfg(shadow_core)]
extern crate self as core;
#[cfg(shadow_core)]
pub mod ops {
    pub trait Drop {}
}
#[cfg(shadow_core)]
pub mod marker {
    pub use std::marker::{Send, Sized, Sync};
}

// Ensure that moving out is checked by rustc independently of the
// coherence diagnostic, even if a facade renames a trait.
#[cfg(facade)]
extern crate self as ygc_shared;
#[cfg(facade)]
pub mod __private {
    pub use crate::runtime::__private::{Layout, Send, Sized, Sync, Visitor};
    pub trait RustDrop {}
}

#[derive(runtime::Trace)]
#[cfg_attr(leaf, trace(leaf))]
struct Record(Option<runtime::Gc<u32>>);
#[cfg(with_drop)]
impl std::ops::Drop for Record {
    fn drop(&mut self) {}
}

#[derive(runtime::Trace)]
#[cfg_attr(leaf, trace(leaf))]
enum Choice {
    Empty,
    Some { next: runtime::Gc<u32> },
}
#[cfg(with_drop)]
impl std::ops::Drop for Choice {
    fn drop(&mut self) {}
}
fn require_trace<T: runtime::Trace>() {}
fn main() {
    require_trace::<Record>();
    require_trace::<Choice>();
}
