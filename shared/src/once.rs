//! One-time, move-only publication. The scanner must never wait for an
//! initializer (it can allocate, hold a root, or itself request collection).
use parking_lot::Once;
use std::cell::OnceCell;

/// A write-once edge backed by [`parking_lot::Once`].
///
/// `get` does not wait for an initializer. After a panic another caller
/// may retry. Do not recursively initialize the same cell.
pub struct OnceLock<T> {
    once: Once,
    value: OnceCell<T>,
}

// SAFETY: only the winning initializer accesses the non-Sync OnceCell
// before publication. Once::state observes Done with Acquire, paired with
// the Release at completion. After that, shared methods only read the cell.
// A panic before insertion leaves it empty. No accessor exposes &OnceCell.
unsafe impl<T: Send + Sync> Sync for OnceLock<T> {}

impl<T> OnceLock<T> {
    pub const fn new() -> Self {
        Self {
            once: Once::new(),
            value: OnceCell::new(),
        }
    }

    #[inline]
    pub fn get(&self) -> Option<&T> {
        if self.once.state().done() {
            self.value.get()
        } else {
            None
        }
    }

    #[inline]
    pub fn get_or_init(&self, init: impl FnOnce() -> T) -> &T {
        self.once.call_once_force(|_| {
            self.value.get_or_init(init);
        });
        self.value.get().expect("once initialization completed")
    }

    pub fn set(&self, value: T) -> Result<(), T> {
        let mut input = Some(value);
        self.get_or_init(|| input.take().unwrap());
        match input {
            Some(unused) => Err(unused),
            None => Ok(()),
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }

    pub fn into_inner(self) -> Option<T> {
        self.value.into_inner()
    }
}

impl<T> Default for OnceLock<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> From<T> for OnceLock<T> {
    fn from(value: T) -> Self {
        let cell = Self::new();
        let _ = cell.set(value);
        cell
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for OnceLock<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OnceLock").field(&self.get()).finish()
    }
}
