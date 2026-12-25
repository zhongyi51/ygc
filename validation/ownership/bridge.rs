//! Experiment only. Tokio's blocking_* methods panic inside async tasks.
//! Fast path: try_* once. If the existing *synchronous* API must wait,
//! park this OS thread on a private event while polling the real Tokio
//! acquisition. Only valid here: no guard spans an await, and the GC's
//! try_read never parks. Do not use this as a general async-to-sync bridge.
use parking_lot::{Condvar, Mutex as Gate};
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

#[derive(Default)]
struct Event {
    ready: Gate<bool>,
    wake: Condvar,
}

impl Wake for Event {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        *self.ready.lock() = true;
        self.wake.notify_one();
    }
}

#[cold]
pub(crate) fn wait<F: Future>(f: F) -> F::Output {
    // A synchronous poll cannot yield to the outer task for a new budget.
    let mut future = pin!(tokio::task::unconstrained(f));
    let event = Arc::new(Event::default());
    let waker = Waker::from(event.clone());
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            return result;
        }
        let mut ready = event.ready.lock();
        event.wake.wait_while(&mut ready, |r| !*r);
        *ready = false;
    }
}

#[derive(Default)]
pub(crate) struct Mutex<T>(tokio::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub(crate) const fn new(t: T) -> Self {
        Self(tokio::sync::Mutex::const_new(t))
    }

    #[inline]
    pub(crate) fn lock(&self) -> tokio::sync::MutexGuard<'_, T> {
        self.0.try_lock().unwrap_or_else(|_| wait(self.0.lock()))
    }
}
