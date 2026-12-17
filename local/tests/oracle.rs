//! A reachability oracle independent of collector mark bits, ownership tags,
//! allocation order and page state. IDs are never reused.
#![cfg(all(feature = "unstable-config", feature = "unstable-stats"))]

use std::cell::RefCell;
use ygc::{collect_young, configure, force_collect, metrics, Finalize, Gc, GcCell, Trace};

thread_local! {
    static FINALIZED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

#[derive(Trace)]
struct Node {
    id: usize,
    edges: GcCell<Vec<Gc<Node>>>,
}
impl Finalize for Node {
    fn finalize(&self) {
        FINALIZED.with(|f| f.borrow_mut().push(self.id));
    }
}

struct Random(u64);
impl Random {
    fn pick(&mut self, n: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x as usize % n
    }
}

#[derive(Default)]
struct World {
    graph: Vec<Option<Vec<usize>>>,
    roots: Vec<Gc<Node>>,
    promoted: usize,
}

impl World {
    fn mutate(&mut self, random: &mut Random) {
        let n = self.roots.len();
        if n < 2 || (n < 128 && random.pick(6) == 0) {
            let id = self.graph.len();
            let edges: Vec<_> = (0..random.pick(4).min(n))
                .map(|_| self.roots[random.pick(n)].clone())
                .collect();
            self.graph.push(Some(edges.iter().map(|v| v.id).collect()));
            self.roots.push(Gc::new(Node {
                id,
                edges: GcCell::new(edges),
            }));
            return;
        }
        let i = random.pick(n);
        let j = random.pick(n);
        let a = &self.roots[i];
        let b = &self.roots[j];
        let model = self.graph[a.id].as_mut().unwrap();
        let len = model.len();
        match random.pick(15) {
            0..=2 => {
                self.roots.swap_remove(i);
            }
            3 => {
                a.edges.push(b.clone());
                model.push(b.id);
            }
            4 => {
                a.edges.borrow_mut().push(b.clone());
                model.push(b.id);
            }
            5 if len > 0 => {
                let k = random.pick(len);
                let old = a.edges.replace_at(k, b.clone());
                assert_eq!(std::mem::replace(&mut model[k], b.id), old.id);
            }
            6 if len > 0 => {
                let k = random.pick(len);
                let child = a.edges.borrow()[k].clone();
                assert_eq!(child.id, model[k]);
                self.roots[i] = child;
            }
            7 if len > 0 => {
                let old = a.edges.pop().unwrap();
                assert_eq!(old.id, model.pop().unwrap());
                self.roots[j] = old;
            }
            8 => {
                model.clear();
                a.edges.borrow_mut().clear();
            }
            9 if len > 1 => {
                let k = random.pick(len);
                a.edges.swap_indices(0, k);
                model.swap(0, k);
            }
            10 => {
                // Move one handle out through a standard Rust Vec guard.
                let value = a.edges.borrow_mut().pop();
                assert_eq!(value.as_ref().map(|e| e.id), model.pop());
                if let Some(child) = value {
                    self.graph[b.id].as_mut().unwrap().push(child.id);
                    b.edges.borrow_mut().push(child);
                }
            }
            11 => {
                let ptr = Gc::into_raw(b.clone());
                self.roots[i] = unsafe { Gc::from_raw(ptr) };
            }
            12 => {
                a.edges.push_ref(b);
                model.push(b.id);
            }
            13 if len > 0 => {
                let k = random.pick(len);
                a.edges.set_edge(k, b);
                model[k] = b.id;
            }
            _ if n < 128 => self.roots.push(a.clone()),
            _ => {}
        }
    }

    fn collect(&mut self, full: bool, seed: u64, step: usize) {
        let mut stack: Vec<_> = self.roots.iter().map(|r| r.id).collect();
        if !full {
            stack.extend((0..self.promoted).filter(|&i| self.graph[i].is_some()));
        }
        let mut reachable = vec![false; self.graph.len()];
        while let Some(id) = stack.pop() {
            if !std::mem::replace(&mut reachable[id], true) {
                stack.extend(self.graph[id].as_ref().expect("oracle dangling edge"));
            }
        }
        let mut garbage = Vec::new();
        for (id, object) in self.graph.iter_mut().enumerate() {
            if !reachable[id] && object.take().is_some() {
                garbage.push(id);
            }
        }
        if full {
            force_collect()
        } else {
            collect_young()
        }
        let mut dead = FINALIZED.with(|f| f.take());
        dead.sort_unstable();
        assert_eq!(dead, garbage, "seed={seed} step={step} full={full}");
        assert_eq!(
            metrics().live_objects,
            reachable.iter().filter(|&&v| v).count()
        );
        for root in &self.roots {
            let expected = self.graph[root.id].as_ref().unwrap();
            assert!(root
                .edges
                .borrow()
                .iter()
                .map(|e| e.id)
                .eq(expected.iter().copied()));
        }
        self.promoted = self.graph.len();
    }
}

// The default matrix is small enough for every PR. The same checks
// support longer deterministic campaigns without rewriting test code.
fn seeds(default: u64) -> u64 {
    if cfg!(miri) {
        return 1;
    }
    match std::env::var("YGC_ORACLE_SEEDS") {
        Ok(s) => s
            .parse::<u64>()
            .ok()
            .filter(|&n| n > 0)
            .expect("YGC_ORACLE_SEEDS must be a positive integer"),
        Err(_) => default,
    }
}

#[test]
fn compare_each_collection_to_reachability() {
    configure(|c| c.threshold = usize::MAX);
    let seeds = seeds(24);
    let steps = if cfg!(miri) { 220 } else { 6000 };
    for seed in 1..=seeds {
        let mut random = Random(0x9e3779b97f4a7c15_u64.wrapping_mul(seed));
        let mut world = World::default();
        for i in 0..steps {
            world.mutate(&mut random);
            if random.pick(37) == 0 {
                world.collect(random.pick(4) == 0, seed, i);
            }
        }
        world.roots.clear();
        world.collect(true, seed, steps);
        assert_eq!(metrics().reserved_bytes, 0);
    }
}

// Floating garbage is permitted during incremental marking. Every retained
// object (including unreachable garbage) must still have valid outgoing
// edges, because a future finalizer may read them.
impl World {
    fn check_after_slice(&mut self, seed: u64, step: usize) {
        let dead = FINALIZED.with(|f| f.take());
        for id in dead {
            assert!(
                self.graph[id].take().is_some(),
                "double drop, seed={seed} step={step}"
            );
        }
        assert_eq!(metrics().live_objects, self.graph.iter().flatten().count());
        for root in &self.roots {
            assert!(
                self.graph[root.id].is_some(),
                "lost root seed={seed} step={step}"
            );
        }
        for edges in self.graph.iter().flatten() {
            for &id in edges {
                assert!(
                    self.graph[id].is_some(),
                    "dangling edge {id} seed={seed} step={step}"
                );
            }
        }
    }
}

#[test]
fn incremental_mutation_keeps_every_retained_subgraph_closed() {
    configure(|c| c.threshold = usize::MAX);
    let seeds = seeds(16);
    let steps = if cfg!(miri) { 150 } else { 4000 };
    for seed in 1..=seeds {
        let mut random = Random(0x2d358dccaa6c78a5_u64.wrapping_mul(seed));
        let mut world = World::default();
        for i in 0..steps {
            world.mutate(&mut random);
            if random.pick(19) != 0 {
                continue;
            }
            match random.pick(20) {
                0 => world.collect(true, seed, i),
                1..=4 => collect_young(),
                _ => {
                    ygc::collect_step(1 + random.pick(6));
                }
            }
            world.check_after_slice(seed, i);
        }
        world.roots.clear();
        world.collect(true, seed, steps);
    }
}

#[test]
#[cfg_attr(miri, ignore = "large automatic scheduling stress")]
fn automatic_collections_interleaved_with_random_edits() {
    configure(|c| c.threshold = 32 * 1024);
    let mut world = World::default();
    let seed = 0x4567fedc19b8;
    let mut random = Random(seed);
    // Keep a large strongly-connected old subgraph alive by one edge.
    // Most of it has no external roots when a snapshot starts.
    for i in 0..12000 {
        let prev = world.roots.last().cloned();
        world
            .graph
            .push(Some(prev.iter().map(|node| node.id).collect()));
        world.roots.push(Gc::new(Node {
            id: i,
            edges: GcCell::new(prev.into_iter().collect()),
        }));
    }
    let end = world.roots.pop().unwrap();
    world.roots[0].edges.push(end.clone());
    world.graph[0].as_mut().unwrap().push(end.id);
    world.roots.clear();
    world.roots.push(end.clone());
    force_collect();
    // A separate root in Rust protects the loop while random external
    // handles are replaced. Retained closure is checked after each batch.
    for i in 0..80000 {
        world.mutate(&mut random);
        if i % 137 == 0 {
            world.roots.push(end.clone());
            world.check_after_slice(seed, i);
        }
    }
    assert!(metrics().incremental_collections > 0);
    world.check_after_slice(seed, 80000);
    drop(end);
    world.roots.clear();
    world.collect(true, seed, 80001);
    assert_eq!(metrics().live_objects, 0);
}

// Reachability is checked on the owner after every partial snapshot,
// interleaved nursery, cancellation and sweep. The oracle has no access
// to the background integer graph or its cached page IDs.
#[cfg(feature = "concurrent")]
#[test]
fn concurrent_cached_graph_keeps_every_survivor_closed() {
    configure(|c| c.threshold = usize::MAX);
    ygc::set_concurrent_marking(true);
    let steps = if cfg!(miri) { 120 } else { 3200 };
    for seed in 1..=seeds(12) {
        let mut rng = Random(0x84335b5de1ca0375_u64.wrapping_mul(seed));
        let mut world = World::default();
        for i in 0..steps {
            world.mutate(&mut rng);
            if rng.pick(10) != 0 {
                continue;
            }
            match rng.pick(16) {
                0 => world.collect(true, seed, i),
                1 => {
                    ygc::set_concurrent_marking(false);
                    ygc::set_concurrent_marking(true);
                }
                2..=4 => collect_young(),
                _ => {
                    ygc::collect_step(1 + rng.pick(8));
                }
            }
            world.check_after_slice(seed, i);
        }
        world.roots.clear();
        world.collect(true, seed, steps);
        assert_eq!(metrics().reserved_bytes, 0);
    }
    ygc::set_concurrent_marking(false);
}
