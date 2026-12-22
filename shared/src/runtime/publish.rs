//! Per-thread writers for the global heap. Returning a Gc must make its
//! owner visible even if the allocating thread never reaches another
//! safepoint. Publish each initialized prefix once with a release store.
//! Pack whole blocks under a lock. Collectors may take partial blocks.
//!
//! Only the unique Writer for a shard writes slots. The staging lock
//! serializes all reads with one another and protects block rollover.
//! Never register TLS pointers with the collector. The producer cache
//! stays with its shard when threads terminate or IDs are reused.
use super::{Runtime, SHARDS};
use crate::pool::Cache;
use crate::raw::{Gc, Owner};
use crate::Trace;
use parking_lot::Mutex;
use std::cell::{RefCell, UnsafeCell};
use std::mem;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

const BLOCK: usize = 128;
static NEXT: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static LEASE: RefCell<Option<Lease>> = RefCell::new(Lease::acquire());
}

#[derive(Default)]
struct Writer {
    cache: Cache,
    pos: usize,
    bytes: usize,
    pressure: usize,
}

struct Lease {
    shard: &'static Shard,
    writer: Writer,
}

impl Lease {
    fn acquire() -> Option<Self> {
        let runtime = Runtime::global();
        let start = NEXT.fetch_add(1, Relaxed) % SHARDS;
        for offset in 0..SHARDS {
            let shard = &runtime.shards[(start + offset) % SHARDS];
            let mut idle = shard.idle.lock();
            if let Some(writer) = idle.take() {
                return Some(Lease { shard, writer });
            }
        }
        None
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut idle = self.shard.idle.lock();
        debug_assert!(idle.is_none());
        *idle = Some(mem::take(&mut self.writer));
    }
}

#[derive(Default)]
struct Buffer {
    entries: Vec<Owner>,
    bytes: usize,
    read: usize,
}

#[repr(align(128))]
#[derive(Default)]
struct Publication {
    end: AtomicUsize,
    bytes: AtomicUsize,
}

#[repr(align(128))]
pub(super) struct Shard {
    published: Publication,
    drained: AtomicUsize,
    idle: Mutex<Option<Writer>>,
    staging: Mutex<Buffer>,
    slots: Box<[UnsafeCell<Option<Owner>>]>,
}

// SAFETY: the shard never shares its one writer. Slot ownership moves
// from that writer to the reader via published.end, and back to the writer
// at rollover under the staging lock. See pack and push.
unsafe impl Sync for Shard {}

impl Default for Shard {
    fn default() -> Self {
        Self {
            published: Publication::default(),
            drained: AtomicUsize::new(0),
            idle: Mutex::new(Some(Writer::default())),
            staging: Mutex::default(),
            slots: (0..BLOCK).map(|_| UnsafeCell::new(None)).collect(),
        }
    }
}

impl Shard {
    #[inline]
    pub(super) fn pending(&self) -> usize {
        // A drained release follows the acquire of the prefix, so this
        // never subtracts a newer drain from an earlier publication.
        let consumed = self.drained.load(Acquire);
        self.published.bytes.load(Relaxed).wrapping_sub(consumed)
    }

    // All uses pass this shard's staging buffer with its lock held. The
    // consumer reads only the prefix initialized before the acquire, never
    // the suffix in which the writer might still be allocating.
    fn pack(&self, buffer: &mut Buffer) {
        let end = self.published.end.load(Acquire);
        debug_assert!(buffer.read <= end);
        buffer.entries.reserve(end - buffer.read);
        for slot in &self.slots[buffer.read..end] {
            // SAFETY: a single locked reader owns these slots until
            // rollover. The writer cannot reuse any slot before then.
            let entry = unsafe { (*slot.get()).take().unwrap() };
            buffer.bytes += entry.bytes();
            buffer.entries.push(entry);
        }
        buffer.read = end;
    }

    #[cold]
    fn rollover(&self) {
        let mut buffer = self.staging.lock();
        self.pack(&mut buffer);
        debug_assert_eq!(buffer.read, BLOCK);
        buffer.read = 0;
        self.published.end.store(0, Relaxed);
    }

    pub(super) fn drain(
        &self,
        spare: &mut Vec<Owner>,
        staged: &mut usize,
        in_flight: &AtomicUsize,
    ) -> bool {
        // A single serialized consumer advances drained. Undrained
        // records occupy distinct, nonempty allocations, so their total
        // cannot span a full usize wrap. A racing publication can fall
        // on either side of this check. Never use the byte count to read
        // slots: pack still acquires the published prefix under the lock.
        if self.pending() == 0 {
            return false;
        }
        let mut buffer = self.staging.lock();
        self.pack(&mut buffer);
        if buffer.entries.is_empty() {
            return false;
        }
        debug_assert!(spare.is_empty());
        mem::swap(&mut buffer.entries, spare);
        let bytes = mem::take(&mut buffer.bytes);
        *staged += bytes;
        in_flight.store(*staged, Relaxed);
        let old = self.drained.load(Relaxed);
        self.drained.store(old.wrapping_add(bytes), Release);
        true
    }

    #[inline(always)]
    fn push<T: Trace>(&self, w: &mut Writer, value: T, threshold: usize) -> (Gc<T>, bool) {
        if w.pos == BLOCK {
            self.rollover();
            w.pos = 0;
        }
        let (gc, owner) = Gc::allocate(value, &mut w.cache);
        let bytes = owner.bytes();
        // SAFETY: this thread has the unique lease, or holds the dedicated
        // fallback writer lock. pos is the first unpublished slot. Rollover
        // completed all reads on an earlier incarnation of the same slot.
        unsafe { *self.slots[w.pos].get() = Some(owner) };
        w.pos += 1;
        w.bytes = w.bytes.wrapping_add(bytes);
        self.published.bytes.store(w.bytes, Relaxed);
        self.published.end.store(w.pos, Release);
        // Approximate pressure is only a wake-up hint. Slot safety never
        // depends on byte-counter arithmetic or the frequency of wake-ups.
        w.pressure = w.pressure.saturating_add(bytes);
        let mut wake = false;
        if w.pressure >= threshold {
            let pending = w.bytes.wrapping_sub(self.drained.load(Acquire));
            wake = pending >= threshold;
            w.pressure = if wake { 0 } else { pending };
        }
        (gc, wake)
    }
}

#[cold]
fn fallback<T: Trace>(rt: &Runtime, value: T) -> (Gc<T>, bool) {
    let shard = &rt.shards[SHARDS];
    let mut idle = shard.idle.lock();
    shard.push(idle.as_mut().unwrap(), value, rt.config.nursery_bytes)
}

#[inline(always)]
pub(crate) fn publish<T: Trace>(value: T) -> Gc<T> {
    let rt = Runtime::global();
    let threshold = rt.config.nursery_bytes;
    let mut input = Some(value);
    let fast = LEASE
        .try_with(|slot| {
            let mut lease = slot.try_borrow_mut().ok()?;
            let lease = lease.as_mut()?;
            Some(
                lease
                    .shard
                    .push(&mut lease.writer, input.take().unwrap(), threshold),
            )
        })
        .ok()
        .flatten();
    // Excess threads and TLS teardown use a serialized writer.
    let (gc, wake) = match fast {
        Some(v) => v,
        None => fallback(rt, input.unwrap()),
    };
    #[cfg(feature = "tokio")]
    super::ACTIVITY.set(super::ACTIVITY.get().wrapping_add(1));
    // All writer and TLS borrows are released before collecting inline.
    if wake {
        rt.automatic();
    }
    gc
}
