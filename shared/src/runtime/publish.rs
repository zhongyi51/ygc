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

/// A finite snapshot of the producers' published prefixes. Keep each
/// shard's Vec intact until a pass actually needs those owners. In
/// particular, backlogged workers need not join a whole burst into one
/// huge Vec just to split it up again on the next line.
#[derive(Default)]
pub(super) struct Pending {
    parts: [Vec<Owner>; SHARDS + 1],
    len: usize,
    bytes: usize,
}

impl Pending {
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn gather(&mut self, rt: &Runtime) {
        let mut extra = Vec::new();
        for (part, shard) in self.parts.iter_mut().zip(&rt.shards) {
            if part.is_empty() {
                // The shard receives our spare capacity for its next burst.
                shard.drain(part, &mut self.bytes, &rt.in_flight);
                self.len += part.len();
            } else if shard.drain(&mut extra, &mut self.bytes, &rt.in_flight) {
                // Only explicit requests can extend a still-pending snapshot.
                // Never grow the destination while holding the staging lock.
                self.len += extra.len();
                part.append(&mut extra);
            }
        }
    }

    pub(super) fn take(&mut self, into: &mut Vec<Owner>, limit: usize) -> usize {
        let count = self.len.min(limit);
        take_tail(&mut self.parts, into, count);
        self.len -= count;
        if self.is_empty() {
            mem::take(&mut self.bytes)
        } else {
            let bytes = into.iter().map(Owner::bytes).sum();
            self.bytes -= bytes;
            bytes
        }
    }

    pub(super) fn trim(&mut self) {
        debug_assert!(self.is_empty());
        // Limit retained capacity across all shards, not per shard.
        if self.parts.iter().map(Vec::capacity).sum::<usize>() > 65536 {
            self.parts = std::array::from_fn(|_| Vec::new());
        }
    }
}

// Equivalent to draining the suffix of a concatenation. Preserve order
// across shard boundaries and move a whole single-part batch in O(1).
fn take_tail<T>(parts: &mut [Vec<T>], into: &mut Vec<T>, count: usize) {
    debug_assert!(into.is_empty());
    if count == 0 {
        return;
    }
    let mut first = parts.len();
    let mut need = count;
    loop {
        first -= 1;
        if parts[first].len() >= need {
            break;
        }
        need -= parts[first].len();
    }
    let (head, rest) = parts[first..].split_first_mut().unwrap();
    if need == count && head.len() == count {
        mem::swap(into, head);
        return;
    }
    into.reserve(count);
    into.extend(head.drain(head.len() - need..));
    for v in rest {
        into.append(v);
    }
    debug_assert_eq!(into.len(), count);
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

#[cfg(test)]
mod tests {
    use super::take_tail;

    #[test]
    fn all_suffixes_match_one_flat_snapshot() {
        let limit = if cfg!(miri) { 2 } else { 5 };
        for x in 0..=limit {
            for y in 0..=limit {
                for z in 0..=limit {
                    let n = x + y + z;
                    for count in 0..=n {
                        let mut parts =
                            [(0..x).collect(), (x..x + y).collect(), (x + y..n).collect()];
                        let mut dst = Vec::new();
                        take_tail(&mut parts, &mut dst, count);
                        assert!(dst.into_iter().eq(n - count..n));
                        assert!(parts.into_iter().flatten().eq(0..n - count));
                    }
                }
            }
        }
    }

    #[test]
    fn suffixes_preserve_owner_order_and_move_the_backing_allocation() {
        let mut parts = [vec![1, 2], vec![], vec![3, 4, 5], vec![], vec![6, 7]];
        let last = parts[4].as_ptr();
        let mut dst = Vec::new();
        take_tail(&mut parts, &mut dst, 2);
        assert_eq!(last, dst.as_ptr());
        assert_eq!(dst, [6, 7]);
        dst.clear();
        parts[4].push(8);
        take_tail(&mut parts, &mut dst, 5);
        assert_eq!(dst, [2, 3, 4, 5, 8]);
        dst.clear();
        take_tail(&mut parts, &mut dst, 0);
        assert!(dst.is_empty());
        take_tail(&mut parts, &mut dst, 1);
        assert_eq!(dst, [1]);
        assert!(parts.iter().all(Vec::is_empty));
    }
}
