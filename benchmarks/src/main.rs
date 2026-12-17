#![allow(non_local_definitions)] // upstream gc_derive 0.5.0
//! Exactly one of old or new. The default comparison uses identical code.
#[cfg(feature = "old")]
use gc as heap;
use heap::{Finalize, Gc, GcCell, Trace};
use std::hint::black_box;
use std::time::Instant;
#[cfg(feature = "new")]
use ygc as heap;

const N: usize = 16384;
const MASK: usize = N - 1;
const INITIAL: u32 = 0x243f6a88;

#[inline]
fn next(r: u32) -> u32 {
    r.wrapping_mul(1664525).wrapping_add(1013904223)
}

#[derive(Trace, Finalize)]
struct Frame {
    binding: u32,
    parent: Option<Gc<Frame>>,
    closure: GcCell<Option<Gc<Frame>>>,
}

// A stack bytecode interpreter. Borrow parameters and scratch stack for
// the call. Only frames retained by closures need shared ownership.
#[inline(never)]
fn execute(code: &[u8], local: &u32, parent: &u32, arg: u32) -> u32 {
    let mut stack = [0u32; 8];
    let mut top = 0;
    for &op in code {
        let value = match op {
            0 => *local,
            1 => *parent,
            2 => arg,
            3..=5 => {
                top -= 2;
                let (a, b) = (stack[top], stack[top + 1]);
                match op {
                    3 => a.wrapping_add(b),
                    4 => a.wrapping_mul(b),
                    _ => a ^ b,
                }
            }
            6 => return stack[top - 1],
            _ => unreachable!(),
        };
        stack[top] = value;
        top += 1;
    }
    unreachable!()
}

fn call(code: &[u8], env: &Frame, arg: u32) -> u32 {
    execute(
        code,
        &env.binding,
        &env.parent.as_ref().unwrap().binding,
        arg,
    )
}

fn vm(run: &mut Run, borrowed: bool) -> u32 {
    let code = black_box([0, 1, 3, 2, 4, 1, 2, 5, 3, 6]);
    let mut slots = vec![None::<Gc<Frame>>; 256];
    let (mut r, mut sum) = (0x12345678u32, INITIAL);
    run.batches(|i| {
        r = next(r);
        let arg = sum.wrapping_add(i);
        let result = if borrowed && i & 15 != 0 {
            execute(&code, &(r ^ i), &r, arg)
        } else {
            let parent = Gc::new(Frame {
                binding: r,
                parent: None,
                closure: GcCell::new(None),
            });
            let child = Gc::new(Frame {
                binding: r ^ i,
                parent: Some(parent.clone()),
                closure: GcCell::new(None),
            });
            *parent.closure.borrow_mut() = Some(child);
            let bound = parent.closure.borrow();
            let closure = bound.as_ref().unwrap();
            if i & 15 == 0 {
                slots[((r >> 8) & 255) as usize] = Some(closure.clone());
            }
            call(&code, closure, arg)
        };
        sum = sum.wrapping_add(result).rotate_left(7);
        if i & 31 == 0 {
            if let Some(env) = &slots[((r >> 16) & 255) as usize] {
                sum ^= call(&code, env, i);
            }
        }
    });
    for env in slots.iter().flatten() {
        sum ^= env.binding;
    }
    sum
}

// The array variant keeps fixed-degree edges inline. It changes the
// application layout only; never conflate its timing with the Vec baseline.
#[cfg(feature = "inline-edges")]
type Edges = Option<[Gc<Node>; 4]>;
#[cfg(not(any(feature = "inline-edges", feature = "optional-edges")))]
type Edges = Vec<Gc<Node>>;
#[cfg(feature = "optional-edges")]
type Edges = [Option<Gc<Node>>; 4];

fn edges(items: [Gc<Node>; 4]) -> Edges {
    #[cfg(feature = "optional-edges")]
    {
        items.map(Some)
    }
    #[cfg(not(feature = "optional-edges"))]
    {
        items.into()
    }
}

#[derive(Trace, Finalize)]
struct Node {
    id: u32,
    edges: GcCell<Edges>,
}

fn node(id: u32, edges: Edges) -> Gc<Node> {
    Gc::new(Node {
        id,
        edges: GcCell::new(edges),
    })
}

#[inline]
fn link(src: &Node, index: usize, target: &Gc<Node>) {
    #[cfg(feature = "fast")]
    src.edges.replace_at(index, target.clone());
    #[cfg(feature = "inline-edges")]
    {
        src.edges.borrow_mut().as_mut().unwrap()[index] = target.clone();
    }
    #[cfg(all(feature = "by-ref", not(feature = "optional-edges")))]
    src.edges.set_edge(index, target);
    #[cfg(all(feature = "by-ref", feature = "optional-edges"))]
    src.edges.set_edge(index, Some(target));
    #[cfg(all(not(feature = "by-ref"), feature = "optional-edges"))]
    {
        src.edges.borrow_mut()[index] = Some(target.clone());
    }
    #[cfg(not(any(
        feature = "fast",
        feature = "inline-edges",
        feature = "optional-edges",
        feature = "by-ref"
    )))]
    {
        src.edges.borrow_mut()[index] = target.clone();
    }
}

// Short non-escaping graph walks should not clone an owning Gc per hop.
fn walk(node: &Node, state: u32, hops: u32) -> u32 {
    let value = state.rotate_left(5).wrapping_add(node.id);
    if hops == 0 {
        return value;
    }
    let edges = node.edges.borrow();
    #[cfg(feature = "inline-edges")]
    let edges = edges.as_ref().unwrap();
    #[cfg(not(feature = "optional-edges"))]
    let next = &edges[(value >> 30) as usize];
    #[cfg(feature = "optional-edges")]
    let next = edges[(value >> 30) as usize].as_ref().unwrap();
    walk(next, value, hops - 1)
}

fn graph<const SHIFT: bool>(run: &mut Run, write_mask: u32) -> u32 {
    let table: Vec<_> = (0..N).map(|i| node(i as u32, Edges::default())).collect();
    for (i, v) in table.iter().enumerate() {
        *v.edges.borrow_mut() = edges([
            table[(i + 1) & MASK].clone(),
            table[(i * 37 + 11) & MASK].clone(),
            table[i ^ 1234].clone(),
            table[(i + MASK) & MASK].clone(),
        ]);
    }
    let (mut r, mut sum) = (0x12345678u32, INITIAL);
    run.batches(|i| {
        r = next(r);
        let a = &table[((r >> 8) as usize) & MASK];
        let b = &table[((r >> 17) as usize) & MASK];
        let id = N as u32 + i * 2;
        let left = node(id, edges([a.clone(), b.clone(), a.clone(), b.clone()]));
        let right = node(
            id + 1,
            edges([left.clone(), b.clone(), a.clone(), b.clone()]),
        );
        link(&left, 2, &right);
        let retain = if SHIFT {
            i & 32768 == 0
        } else {
            i & write_mask == 0
        };
        if retain {
            link(a, 3, &left);
        }
        if i & 63 == 0 {
            link(b, 1, a);
        }
        sum = sum.wrapping_add(walk(&right, r, 6)).rotate_left(3);
    });
    for v in &table {
        let edges = v.edges.borrow();
        #[cfg(feature = "inline-edges")]
        let edges = edges.as_ref().unwrap();
        #[cfg(feature = "optional-edges")]
        {
            sum ^= edges[3].as_ref().unwrap().id;
        }
        #[cfg(not(feature = "optional-edges"))]
        {
            sum ^= edges[3].id;
        }
    }
    sum
}

// A long-lived, immutable syntax tree shared by closure evaluations.
// The interpreter walks it via &Ast; only the cyclic frames allocate.
#[derive(Trace, Finalize)]
struct Ast {
    id: u32,
    children: Option<[Gc<Ast>; 2]>,
}

fn tree(id: u32) -> Gc<Ast> {
    Gc::new(Ast {
        id,
        children: (id < 32768).then(|| [tree(2 * id), tree(2 * id + 1)]),
    })
}

fn stable_ast(run: &mut Run) -> u32 {
    let root = tree(1);
    let mut sum = INITIAL;
    run.batches(|i| {
        let r = next(i);
        let mut node: &Ast = &root;
        while let Some(children) = &node.children {
            node = &children[((r >> (node.id & 15)) & 1) as usize];
        }
        let parent = Gc::new(Frame {
            binding: node.id,
            parent: None,
            closure: GcCell::default(),
        });
        let child = Gc::new(Frame {
            binding: r,
            parent: Some(parent.clone()),
            closure: GcCell::default(),
        });
        *parent.closure.borrow_mut() = Some(child);
        let guard = parent.closure.borrow();
        let child = guard.as_ref().unwrap();
        sum = sum.rotate_left(7)
            ^ child
                .binding
                .wrapping_add(child.parent.as_ref().unwrap().binding);
    });
    sum
}

// Retain the latest 512 escaping values. Every survivor of a full
// allocation window will be displaced before the next such window.
fn cache(run: &mut Run) -> u32 {
    let mut slots = vec![None::<Gc<u64>>; 512];
    let mut sum = INITIAL;
    run.batches(|i| {
        let item = Gc::new(u64::from(next(i)));
        if let Some(old) = slots[i as usize & 511].replace(item) {
            sum = sum.rotate_left(7) ^ *old as u32;
        }
    });
    for v in slots.into_iter().flatten() {
        sum = sum.wrapping_add(*v as u32);
    }
    sum
}

// Many writes into long adjacency lists, but all inserted targets are
// drawn from a fixed pool. Transient allocations keep the nursery active.
#[cfg(feature = "new")]
fn old_edges(run: &mut Run) -> u32 {
    let targets: Vec<_> = (0..256u64).map(Gc::new).collect();
    let lists: Vec<_> = (0..64)
        .map(|i| Gc::new(GcCell::new(vec![targets[i].clone(); 2048])))
        .collect();
    let mut sum = INITIAL;
    run.batches(|i| {
        let value = black_box(Gc::new(u64::from(next(i))));
        let target = &targets[(*value >> 16) as usize & 255];
        let list = &lists[i as usize & 63];
        let index = (i >> 6) as usize & 2047;
        sum = sum.rotate_left(3) ^ *list.borrow()[index] as u32;
        list.set_edge(index, target);
    });
    for list in &lists {
        sum = sum.wrapping_add(*list.borrow()[199] as u32);
    }
    sum
}

fn micro(run: &mut Run, name: &str) -> u32 {
    let mut sum = 0u32;
    match name {
        "leaf" => run.batches(|i| {
            let x = black_box(Gc::new(i as u64));
            sum ^= *x as u32;
        }),
        "retain" => {
            let mut roots = Vec::with_capacity(run.count as usize);
            run.batches(|i| roots.push(Gc::new(i as u64)));
            for x in &roots {
                sum = sum.wrapping_add(**x as u32);
            }
        }
        "swap" => {
            let data = Gc::new(GcCell::new((0..4096u32).map(Gc::new).collect::<Vec<_>>()));
            run.batches(|i| {
                #[cfg(feature = "fast")]
                data.swap_indices(0, i as usize & 4095);
                #[cfg(not(feature = "fast"))]
                data.borrow_mut().swap(0, i as usize & 4095);
            });
            for item in data.borrow().iter() {
                sum = sum.rotate_left(5) ^ **item;
            }
        }
        _ => panic!("unknown workload: {name}"),
    }
    sum
}

struct Run {
    count: u32,
    batch: u32,
    mode: String,
    latencies: Vec<u128>,
    pauses: Vec<u128>,
}

impl Run {
    fn new(count: u32, batch: u32, mode: &str) -> Self {
        assert_eq!(count % batch, 0);
        let capacity = (count / batch) as usize;
        Self {
            count,
            batch,
            mode: mode.to_owned(),
            latencies: Vec::with_capacity(capacity),
            pauses: Vec::with_capacity(capacity),
        }
    }

    fn batches(&mut self, mut f: impl FnMut(u32)) {
        if self.mode != "auto" {
            heap::force_collect();
        }
        for base in (0..self.count).step_by(self.batch as usize) {
            let start = Instant::now();
            for i in base..base + self.batch {
                f(i);
            }
            if self.mode != "auto" {
                let now = Instant::now();
                match self.mode.as_str() {
                    "full" => heap::force_collect(),
                    #[cfg(feature = "new")]
                    "young" => heap::collect_young(),
                    _ => panic!("unsupported cycle"),
                }
                self.pauses.push(now.elapsed().as_nanos());
            }
            self.latencies.push(start.elapsed().as_nanos());
        }
    }

    fn execute(&mut self, name: &str) -> u32 {
        match name {
            "vm" => vm(self, false),
            "vm-borrow" => vm(self, true),
            "graph" => graph::<false>(self, 7),
            "graph-hot" => graph::<false>(self, 0),
            "graph-cold" => graph::<false>(self, u32::MAX),
            "graph-shift" => graph::<true>(self, 0),
            "ast" => stable_ast(self),
            "cache" => cache(self),
            #[cfg(feature = "new")]
            "old-edges" => old_edges(self),
            name => micro(self, name),
        }
    }
}

fn report(label: &str, values: &[u128]) {
    print!("{label}");
    for v in values {
        print!(" {v}");
    }
    println!();
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let name = &args[1];
    let count = args[2].parse().unwrap();
    let batch = args[3].parse().unwrap();
    let warm: u32 = args[4].parse().unwrap();
    let mode = &args[5];
    #[cfg(feature = "new")]
    if std::env::var_os("BENCH_SYNC").is_some() {
        heap::set_incremental(false);
    }
    if mode != "auto" {
        heap::configure(|c| c.threshold = usize::MAX);
    }
    if let Ok(bytes) = std::env::var("BENCH_THRESHOLD") {
        heap::configure(|c| c.threshold = bytes.parse().unwrap());
    }
    for _ in 0..if warm > 0 { 3 } else { 0 } {
        black_box(Run::new(warm, batch, mode).execute(name));
        heap::force_collect();
    }
    let mut run = Run::new(count, batch, mode);
    let initial = heap::stats().collections_performed;
    #[cfg(feature = "instrumented")]
    heap::take_samples();
    #[cfg(feature = "profile")]
    let before = heap::metrics();
    let start = Instant::now();
    let sum = black_box(run.execute(name));
    let time = start.elapsed().as_nanos();
    let stats = heap::stats();
    #[cfg(feature = "profile")]
    let after = heap::metrics();
    #[cfg(feature = "instrumented")]
    let samples = heap::take_samples();
    let start = Instant::now();
    heap::force_collect();
    let drain = start.elapsed().as_nanos();
    assert_eq!(heap::stats().bytes_allocated, 0);
    println!(
        "RESULT {sum} {time} {drain} {} {}",
        stats.collections_performed - initial,
        stats.bytes_allocated
    );
    report("BATCH", &run.latencies);
    report("PAUSE", &run.pauses);
    #[cfg(feature = "instrumented")]
    report("PROBE", &samples.iter().map(|x| x.1).collect::<Vec<_>>());
    #[cfg(feature = "instrumented")]
    report(
        "FULL",
        &samples.iter().map(|x| x.0 as u128).collect::<Vec<_>>(),
    );
    #[cfg(feature = "profile")]
    println!(
        "METRICS {} {} {} {} {} {} {} {} {} {} {} {}",
        after.minor_collections - before.minor_collections,
        after.major_collections - before.major_collections,
        after.traced_objects - before.traced_objects,
        after.remembered_objects - before.remembered_objects,
        after.page_allocations - before.page_allocations,
        after.remarks - before.remarks,
        (after.mark_time - before.mark_time).as_nanos(),
        (after.finalize_time - before.finalize_time).as_nanos(),
        (after.sweep_time - before.sweep_time).as_nanos(),
        after.reserved_bytes,
        after.mark_slices - before.mark_slices,
        after.incremental_collections - before.incremental_collections
    );
}
