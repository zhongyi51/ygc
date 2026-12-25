"""Ablations of internal locks. All variants retain the production GcCell."""
from shutil import copyfile

from overlay import HERE, add_events, edit, internal

VARIANTS = ("pool", "except-pool", "internal-try", "core-try", "internal-spin", "events")
SITES = ("refill", "flush", "trim", "publish", "runtime", "dirty")


def experiment(src, lab, name):
    assert name in VARIANTS
    pool = src / "pool.rs"
    bridge = src / "bridge.rs"
    if name != "core-try":
        copyfile(HERE / "bridge.rs", bridge)
        edit(src / "lib.rs", "mod cell;", "mod bridge;\nmod cell;")
        if name == "pool":
            edit(pool, "use parking_lot::Mutex;", "use crate::bridge::Mutex;")
        else:
            internal(src)
        if name == "except-pool":
            edit(pool, "use crate::bridge::Mutex;", "use parking_lot::Mutex;")

    if name in ("core-try", "internal-try"):
        # Never unlink a partial page without the bin lock. A busy bin
        # leaves all bitmaps and lists untouched, at the cost of a fresh page.
        if name == "internal-try":
            edit(bridge, "    pub(crate) const fn new(t: T)", """
    pub(crate) fn try_lock(&self) -> Option<tokio::sync::MutexGuard<'_, T>> {
        self.0.try_lock().ok()
    }
    pub(crate) const fn new(t: T)""")
        edit(pool, "        let mut bin = BINS[class].lock();\n        if let Some(page)", """
        let Some(mut bin) = BINS[class].try_lock() else {
            self.page = Page::create(class);
            self.mask = u64::MAX;
            return;
        };
        if let Some(page)""")

    if name == "internal-spin":
        edit(bridge, "        self.0.try_lock().unwrap_or_else(|_| wait(self.0.lock()))", """
        for _ in 0..16 {
            if let Ok(guard) = self.0.try_lock() {
                return guard;
            }
            std::hint::spin_loop();
        }
        self.0.try_lock().unwrap_or_else(|_| wait(self.0.lock()))""")

    if name == "events":
        # On a miss, count the first Pending separately. A wake before
        # parking is possible even after Pending, so this is no syscall count.
        add_events(src, lab, len(SITES)*2)
        edit(bridge, "        self.0.try_lock().unwrap_or_else(|_| wait(self.0.lock()))", """
        self.at(4)
    }
    pub(crate) fn at(&self, site: usize) -> tokio::sync::MutexGuard<'_, T> {
        self.0.try_lock().unwrap_or_else(|_| {
            crate::record_event(site, 1);
            wait_at(self.0.lock(), Some(site))
        })""")
        edit(bridge, "pub(crate) fn wait<F: Future>(f: F) -> F::Output {", """
pub(crate) fn wait<F: Future>(f: F) -> F::Output {
    wait_at(f, None)
}

#[cold]
fn wait_at<F: Future>(f: F, mut site: Option<usize>) -> F::Output {""")
        edit(bridge, "        let mut ready = event.ready.lock();", """
        if let Some(i) = site.take() {
            crate::record_event(6 + i, 1);
        }
        let mut ready = event.ready.lock();""")
        edit(pool, "let mut bin = lock.lock();", "let mut bin = lock.at(2);")
        edit(pool, "let mut bin = BINS[class].lock();\n        if let Some(page)",
             "let mut bin = BINS[class].at(0);\n        if let Some(page)")
        edit(pool, "let mut bin = BINS[class].lock();", "let mut bin = BINS[class].at(1);")
        edit(src / "runtime/publish.rs", ".lock()", ".at(3)", 5)
        edit(src / "collector.rs", ".lock()", ".at(5)", 2)
