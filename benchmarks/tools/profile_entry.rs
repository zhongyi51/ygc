// Only appended to temporary profiling builds by evolution.py.
// Keep columns in sync with FIELDS in the analysis script.
thread_local! {
    static ENTRIES: RefCell<Vec<[u64; 14]>> = const { RefCell::new(Vec::new()) };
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

pub fn take_entries() -> Vec<[u64; 14]> {
    ENTRIES.take()
}

impl Heap {
    #[cold]
    fn auto_collect(&mut self) {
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
            m.pending_drops as u64,
        ];
        ENTRIES.with_borrow_mut(|v| v.push(entry));
    }
}
