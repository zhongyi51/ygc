// Only appended to temporary profiling builds by evolution.py.
// Keep columns in sync with FIELDS in the analysis script.
thread_local! {
    static ENTRIES: RefCell<Vec<[u64; 19]>> = const { RefCell::new(Vec::new()) };
    static OLD_NS: Cell<u64> = const { Cell::new(0) };
    static SNAPSHOT_NS: Cell<u64> = const { Cell::new(0) };
    static DIRTY_NS: Cell<u64> = const { Cell::new(0) };
    static GRAY_PAGES: Cell<u64> = const { Cell::new(0) };
    static GRAY_SLOTS: Cell<u64> = const { Cell::new(0) };
    static BATCH: Cell<u64> = const { Cell::new(0) };
}

pub fn select_batch(index: u64) {
    BATCH.set(index);
}

pub fn reset_entries() {
    select_batch(0);
    ENTRIES.with_borrow_mut(|v| {
        v.clear();
        v.reserve(4096);
    });
}

pub fn take_entries() -> Vec<[u64; 19]> {
    ENTRIES.take()
}

impl Heap {
    #[cold]
    fn auto_collect(&mut self) {
        OLD_NS.set(0);
        SNAPSHOT_NS.set(0);
        DIRTY_NS.set(0);
        GRAY_PAGES.set(0);
        GRAY_SLOTS.set(0);
        let prior = self.metrics.clone();
        let start = Instant::now();
        self.run_auto_collect();
        let ns = start.elapsed().as_nanos() as u64;
        let m = &self.metrics;
        let entry = [
            BATCH.get(),
            ns,
            (m.mark_time - prior.mark_time).as_nanos() as u64,
            (m.finalize_time - prior.finalize_time).as_nanos() as u64,
            (m.sweep_time - prior.sweep_time).as_nanos() as u64,
            (m.minor_collections - prior.minor_collections) as u64,
            (m.major_collections - prior.major_collections) as u64,
            (m.mark_slices - prior.mark_slices) as u64,
            (m.reclaimed_objects - prior.reclaimed_objects) as u64,
            (m.traced_objects - prior.traced_objects) as u64,
            (m.remembered_objects - prior.remembered_objects) as u64,
            (m.sweep_slices - prior.sweep_slices) as u64,
            (m.bulk_promotions - prior.bulk_promotions) as u64,
            OLD_NS.get(),
            SNAPSHOT_NS.get(),
            DIRTY_NS.get(),
            GRAY_PAGES.get(),
            GRAY_SLOTS.get(),
            m.pending_drops as u64,
        ];
        ENTRIES.with_borrow_mut(|v| v.push(entry));
    }
}
