//! A single producer and a single consumer, with at most one job in flight.
//! No blocking send: on cancellation or a full queue the caller may fall
//! back to local work. Closing either endpoint wakes the peer on unwind.
#![forbid(unsafe_code)]

use parking_lot::{Condvar, Mutex};
use std::sync::Arc;

struct Slot<T> {
    state: Mutex<(Option<T>, bool)>,
    ready: Condvar,
}

pub(crate) struct Sender<T>(Arc<Slot<T>>);
pub(crate) struct Receiver<T>(Arc<Slot<T>>);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TryRecvError {
    Empty,
    Disconnected,
}

pub(crate) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Arc::new(Slot {
        state: Mutex::new((None, false)),
        ready: Condvar::new(),
    });
    (Sender(slot.clone()), Receiver(slot))
}

impl<T> Sender<T> {
    pub(crate) fn send(&self, value: T) -> Result<(), ()> {
        let mut state = self.0.state.lock();
        if state.1 || state.0.is_some() {
            return Err(());
        }
        state.0 = Some(value);
        drop(state);
        self.0.ready.notify_one();
        Ok(())
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.0.state.lock().1 = true;
        self.0.ready.notify_one();
    }
}

impl<T> Receiver<T> {
    pub(crate) fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut state = self.0.state.lock();
        state.0.take().ok_or(if state.1 {
            TryRecvError::Disconnected
        } else {
            TryRecvError::Empty
        })
    }

    pub(crate) fn recv(&self) -> Result<T, TryRecvError> {
        let mut state = self.0.state.lock();
        self.0
            .ready
            .wait_while(&mut state, |s| s.0.is_none() && !s.1);
        state.0.take().ok_or(TryRecvError::Disconnected)
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.1 = true;
        // Drop an abandoned job (possibly another endpoint) outside the lock.
        let pending = state.0.take();
        drop(state);
        drop(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_the_pending_job_and_wakes_on_disconnect() {
        let (tx, rx) = channel();
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        tx.send(1).unwrap();
        assert!(tx.send(2).is_err());
        drop(tx);
        assert_eq!(rx.recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));

        let (tx, rx) = channel::<u8>();
        let reader = std::thread::spawn(move || rx.recv());
        drop(tx);
        assert_eq!(reader.join().unwrap(), Err(TryRecvError::Disconnected));

        let (tx, rx) = channel();
        drop(rx);
        assert!(tx.send(3).is_err());
    }
}
