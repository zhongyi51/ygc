"""Apply one experimental variant to a fresh *export*, never the checkout.

Context checks are deliberate. Changes in the collector or the workloads
should fail a reproduction instead of silently running the wrong comparison.
"""
from pathlib import Path
from shutil import copyfile

HERE = Path(__file__).resolve().parent
BOUNDARY = ("outer", "outer-await")
TOKIO = ("cell", "internal", "both", "await", "both-await", "fast-await", "block", "handoff", "padded", *BOUNDARY)
AWAIT = ("await", "both-await", "fast-await")


def edit(path, before, after, n=1):
    text = path.read_text()
    if text.count(before) != n:
        raise ValueError(f"{path.name} no longer matches {before!r} ({n} expected)")
    path.write_text(text.replace(before, after))


def cell(src):
    edit(src / "cell/guard.rs", "use parking_lot::{RwLockReadGuard", "use tokio::sync::{RwLockReadGuard")
    p = src / "cell.rs"
    edit(p, "use parking_lot::{RwLock", "use tokio::sync::{RwLock")
    edit(p, "RwLock::new(())", "RwLock::const_new(())")
    for op in ("read", "write"):
        edit(p, f"self.{op}_guard(self.gate.{op}())",
             f"self.{op}_guard(self.gate.try_{op}().unwrap_or_else(|_| crate::bridge::wait(self.gate.{op}())))")
    edit(p, ".ok_or(WouldBlock)?", ".map_err(|_| WouldBlock)?", 2)
    edit(p, "A synchronous `parking_lot::RwLock`", "An experimental `tokio::sync::RwLock`")


def internal(src):
    for path in ("pool.rs", "collector.rs", "runtime/publish.rs"):
        edit(src / path, "use parking_lot::Mutex;", "use crate::bridge::Mutex;")
    p = src / "runtime.rs"
    edit(p, "use parking_lot::{Condvar, Mutex, Once};",
         "use crate::bridge::{Mutex, wait};\nuse tokio::sync::Notify;")
    edit(p, "worker: Once,", "worker: OnceLock<()>,")
    edit(p, "worker: Once::new(),", "worker: OnceLock::new(),")
    edit(p, "wake: Condvar", "wake: Notify", 2)
    edit(p, "self.worker.call_once_force(|_|", "self.worker.get_or_init(||")
    edit(p, """                        // Test the same predicate under the mutex used by
                        // publishers. A notify before wait cannot be lost.
                        self.wake.wait(&mut pending);""", """                        // One worker. Notify retains one permit.
                        drop(pending);
                        wait(self.wake.notified());""")
    copyfile(src / "once.rs", src.parent / "lab/src/probe_once.rs")
    copyfile(HERE / "once_tokio.rs", src / "once.rs")
    # Keep the out-of-band heartbeat on the very same parking_lot::Once
    # in all variants (the benchmark normally includes the library module).
    edit(src.parent / "lab/src/main.rs", '../../src/once.rs', 'probe_once.rs')


def asynchronous(src, lab, boundary=False):
    if not boundary:
        edit(src / "cell.rs", "    pub fn get_mut(&mut self)", """
    pub async fn read_async(&self) -> GcCellRef<'_, T> {
        self.read_guard(self.gate.read().await)
    }
    pub async fn write_async(&self) -> GcCellRefMut<'_, T> {
        self.write_guard(self.gate.write().await)
    }
    pub fn get_mut(&mut self)""")
    edit(lab / "main.rs", "lane.run(i, i + p.batch);", "lane.run_async(i, i + p.batch).await;")
    edit(lab / "service.rs", "lane.run(0, split);", "lane.run_async(0, split).await;")
    edit(lab / "service.rs", "lane.run(split, params.batch);", "lane.run_async(split, params.batch).await;")
    # Duplicate exactly the synchronous path and change only the indicated
    # acquisitions. Leave the synchronous entry points available for warmup,
    # the other backends, setup, final checksum and nested graph walks.
    p = lab / "work.rs"
    s = p.read_text()
    if not boundary:
        for sig in ("fn step(&mut self, i:", "fn step(&self, i:"):
            start = s.index("    #[inline]\n    " + sig)
            end = s.index("\n}\n\n#[derive(Trace)]", start)
            new = s[start:end].replace("fn step(", "async fn step_async(")
            new = new.replace("borrow_mut()", "write_async().await")
            new = new.replace("closure.borrow()", "closure.read_async().await")
            s = s[:end] + "\n" + new + s[end:]
    start = s.index("    #[inline(never)]\n    pub fn run(&mut self, start:")
    end = s.index("\n    pub fn borrow_value", start)
    new = s[start:end].replace("pub fn run(", "pub async fn run_async(")
    new = new.replace("$bank.step(self.id, i, r, sum, &mut self.transfers);",
                      "$bank.step_async(self.id, i, r, sum, &mut self.transfers).await;")
    if not boundary:
        for group, var in (("Vm", "vm"), ("Graph", "g")):
            a = new.index(f"Work::{group}({var}) =>")
            b = new.index(f"sum = {var}.step(i, r, sum);", a)
            new = new[:b] + new[b:].replace(".step(i, r, sum);", ".step_async(i, r, sum).await;", 1)
        assert new.count("step_async(") == 3 and s.count("write_async().await") == 4
    else:
        assert new.count("step_async(") == 1
    p.write_text(s[:end] + new + s[end:])
    p = lab / "work/hub.rs"
    s = p.read_text()
    start = s.index("    #[inline]\n    pub(super) fn step(")
    end = s.index("    fn finish(", start)
    new = s[start:end].replace("fn step(", "async fn step_async(")
    assert new.count("self.hot[key].borrow_mut()") == 1
    acquire = "write().await" if boundary else "write_async().await"
    new = new.replace("self.hot[key].borrow_mut()", "self.hot[key]." + acquire)
    p.write_text(s[:end] + new + s[end:])


def boundary_bank(src, lab, asynchronous_wait):
    # Just the 64 exchange slots are owned by the application. Gc values
    # inside the Arc are ordinary outside handles, independent of the graph.
    # No collector change or hidden untraced edge inside a managed object.
    if asynchronous_wait:
        asynchronous(src, lab, boundary=True)
    lock = "tokio::sync::RwLock" if asynchronous_wait else "parking_lot::RwLock"
    p = lab / "work/hub.rs"
    edit(p, "type Bank<T> = Gc<Vec<GcCell<Option<(u32, Gc<T>)>>>>;",
         f"use {lock} as Slot;\ntype Bank<T> = std::sync::Arc<Vec<Slot<Option<(u32, Gc<T>)>>>>;")
    edit(p, "hot: Gc::new((0..SLOTS).map(|_| GcCell::new(None)).collect()),",
         "hot: std::sync::Arc::new((0..SLOTS).map(|_| Slot::new(None)).collect()),")
    # The Tokio version calls step_async at run time. Finish is exclusive
    # after joining all lanes. Assert that a synchronous site never waits.
    sync = 'try_write().expect("exclusive access")' if asynchronous_wait else "write()"
    edit(p, "self.hot[key].borrow_mut()", "self.hot[key]." + sync)
    edit(p, "slot.borrow_mut().take()", "slot." + sync + ".take()")


def boundary_probe(example, asynchronous_wait):
    lock = "tokio::sync::RwLock" if asynchronous_wait else "parking_lot::RwLock"
    edit(example, "let cell = Gc::new(GcCell::new(Gc::new(0usize)));",
         f"let cell = Arc::new({lock}::new(Gc::new(0usize)));")
    writer = "try_write().unwrap()" if asynchronous_wait else "write()"
    reader = "read().await" if asynchronous_wait else "read()"
    edit(example, "let mut write = cell.borrow_mut();", f"let mut write = cell.{writer};")
    edit(example, "let guard = c.borrow();", f"let guard = c.{reader};")
    edit(example, "count + WARM + 2", "count + WARM + 1")


def escape(lab):
    p = lab / "work.rs"
    edit(p, "struct Graph {", (HERE / "pair.rs").read_text() + "\nstruct Graph {")
    s = p.read_text()
    a = s.index("        let left = node(id,")
    b = s.index("        if i & 63 == 0", a)
    p.write_text(s[:a] + """        // Retain on every eighth step or every step, depending on the case.
        // Keep both table writes, including the extra one every 64 steps.
        if i & self.retain != 0 && i & 63 != 0 {
            return sum.wrapping_add(temporary_pair(a, b, id, r)).rotate_left(3);
        }
        let mut edges = Vec::with_capacity(4);
        edges.extend([a.clone(), b.clone()]);
        let left = node(id, edges);
        let right = node(id + 1, vec![left.clone(), b.clone(), a.clone(), b.clone()]);
        left.edges.borrow_mut().extend([right.clone(), b.clone()]);
        if i & self.retain == 0 {
            a.edges.borrow_mut()[3] = left;
        }
""" + s[b:])


def add_events(src, lab, count):
    # A separate binary only. These increments change contention; timing
    # values from this executable must never enter the performance tables.
    p = src / "lib.rs"
    with p.open("a") as file:
        file.write("""
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
static EVENTS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

pub(crate) fn record_event(i: usize, n: usize) {
    EVENTS[i].fetch_add(n, Relaxed);
}

pub fn events() -> [usize; 4] {
    std::array::from_fn(|i| EVENTS[i].load(Relaxed))
}
""".replace("; 4]", f"; {count}]"))
    edit(lab / "main.rs", "let initial = heap::stats();",
         "let initial = heap::stats(); let start_events = ys::events();")
    edit(lab / "main.rs", "assert_eq!(s.allocated, s.reclaimed);", """
        assert_eq!(s.allocated, s.reclaimed);
        let end_events = ys::events();
        let deltas: [u64; 4] = std::array::from_fn(|i| (end_events[i] - start_events[i]) as u64);
        line("EVENTS", &deltas);""".replace("; 4]", f"; {count}]"))


def counters(src, lab):
    add_events(src, lab, 4)
    edit(src / "collector.rs", "if self.pass.closed(&self.dead, report) {",
         "if self.pass.closed(&self.dead, report) { crate::record_event(0, self.dead.len());")
    edit(src / "runtime/publish.rs", "mem::swap(into, head);",
         "crate::record_event(1, count); mem::swap(into, head);")
    edit(src / "pool.rs", "self.mask = meta.available.load(Relaxed);",
         "self.mask = meta.available.load(Relaxed); crate::record_event(if self.mask == u64::MAX { 2 } else { 3 }, 1);")


def apply(path, variant):
    src = path / "shared/src"
    lab = path / "shared/lab/src"
    if variant.startswith("pack-"):
        from packing_edits import experiment
        experiment(src, variant.removeprefix("pack-"))
        return
    if variant == "arrivals":
        # Activate the existing optional service ingress semaphore in
        # every admission control, including the zero-limit baseline.
        edit(lab.parent / "Cargo.toml", 'facade = ["dep:api"]', 'facade = ["dep:api", "arrivals"]')
        return
    if variant.startswith("isolate-"):
        from isolate_edits import experiment
        experiment(src, lab, variant.removeprefix("isolate-"))
        return
    if variant == "counters":
        counters(src, lab)
        return
    if variant == "escape":
        escape(lab)
    if variant in BOUNDARY:
        boundary_bank(src, lab, variant == "outer-await")
    elif variant == "padded":
        # Same lock implementation as core. Match the size of a Tokio gate
        # to estimate how much of the difference comes from layout alone.
        p = src / "cell.rs"
        edit(p, "mod guard;", """mod guard;
const EXTRA: usize = (std::mem::size_of::<tokio::sync::RwLock<()>>()
    - std::mem::size_of::<RwLock<()>>()) / std::mem::size_of::<usize>();""")
        edit(p, "    gate: RwLock<()>,", "    gate: RwLock<()>,\n    _pad: [usize; EXTRA],")
        edit(p, "            gate: RwLock::new(()),",
             "            gate: RwLock::new(()),\n            _pad: [0; EXTRA],")
    elif variant == "handoff":
        edit(src / "lib.rs", "mod cell;", "mod bridge;\nmod cell;")
        (src / "bridge.rs").write_text("""
pub(crate) fn wait<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    if let Ok(handle) = Handle::try_current() {
        if matches!(handle.runtime_flavor(), RuntimeFlavor::MultiThread) {
            return tokio::task::block_in_place(f);
        }
    }
    f()
}
""")
        for op in ("read", "write"):
            edit(src / "cell.rs", f"self.{op}_guard(self.gate.{op}())",
                 f"self.{op}_guard(self.gate.try_{op}().unwrap_or_else(|| "
                 f"crate::bridge::wait(|| self.gate.{op}())))")
    elif variant in TOKIO:
        bridge = src / "bridge.rs"
        copyfile(HERE / "bridge.rs", bridge)
        edit(src / "lib.rs", "mod cell;", "mod bridge;\nmod cell;")
        if variant != "internal":
            cell(src)
        if variant in ("both", "internal", "both-await"):
            internal(src)
        else:
            text = bridge.read_text()
            bridge.write_text(text[:text.index("#[derive(Default)]\npub(crate) struct Mutex")])
        if variant == "block":
            edit(bridge, "pub(crate) fn wait<F: Future>(f: F) -> F::Output {", """
pub(crate) fn wait<F: Future>(f: F) -> F::Output {
    use tokio::runtime::{Handle, RuntimeFlavor};
    if let Ok(handle) = Handle::try_current() {
        if matches!(handle.runtime_flavor(), RuntimeFlavor::MultiThread) {
            return tokio::task::block_in_place(|| handle.block_on(f));
        }
    }
""")
        if variant in AWAIT:
            asynchronous(src, lab)
        if variant == "fast-await":
            for op in ("read", "write"):
                edit(src / "cell.rs", f"self.{op}_guard(self.gate.{op}().await)",
                     f"self.{op}_guard(match self.gate.try_{op}() {{"
                     f" Ok(guard) => guard, Err(_) => self.gate.{op}().await }})")
    if variant in TOKIO or variant == "core":
        example = lab.parent / "examples/convoy.rs"
        example.parent.mkdir(exist_ok=True)
        copyfile(HERE / "convoy.rs", example)
        if variant in BOUNDARY:
            boundary_probe(example, variant == "outer-await")
        elif variant in AWAIT:
            edit(example, "let guard = c.borrow();", "let guard = c.read_async().await;")
