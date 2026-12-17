//! Same bytecode, graph operations, checksums and batch boundaries for
//! all three heaps. The synchronous cases match benchmarks/src/main.rs.
#[cfg(not(feature = "shared"))]
use super::heap::Finalize;
use super::heap::{Gc, GcCell, Trace};
use std::hint::black_box;

pub const INITIAL: u32 = 0x243f6a88;
pub const SEED: u32 = 0x12345678;
#[inline]
fn next(r: u32) -> u32 {
    r.wrapping_mul(1664525).wrapping_add(1013904223)
}

#[derive(Trace)]
#[cfg_attr(not(feature = "shared"), derive(Finalize))]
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

struct Vm {
    slots: Vec<Option<Gc<Frame>>>,
    code: [u8; 10],
    borrowed: bool,
    first: usize,
}

impl Vm {
    fn new(borrowed: bool, seed: u32) -> Self {
        Self {
            code: black_box([0, 1, 3, 2, 4, 1, 2, 5, 3, 6]),
            slots: vec![None; 256],
            borrowed,
            first: ((next(seed) >> 8) & 255) as usize,
        }
    }

    #[inline]
    fn step(&mut self, i: u32, r: u32, sum: u32) -> u32 {
        let arg = sum.wrapping_add(i);
        let result = if self.borrowed && i & 15 != 0 {
            execute(&self.code, &(r ^ i), &r, arg)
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
            let slot = parent.closure.borrow();
            let env = slot.as_ref().unwrap();
            if i & 15 == 0 {
                self.slots[((r >> 8) & 255) as usize] = Some(env.clone());
            }
            call(&self.code, env, arg)
        };
        let mut sum = sum.wrapping_add(result).rotate_left(7);
        if i & 31 == 0 {
            if let Some(env) = &self.slots[((r >> 16) & 255) as usize] {
                sum ^= call(&self.code, env, i);
            }
        }
        sum
    }
}

#[derive(Trace)]
#[cfg_attr(not(feature = "shared"), derive(Finalize))]
struct Node {
    id: u32,
    edges: GcCell<Vec<Gc<Node>>>,
}

fn node(id: u32, edges: Vec<Gc<Node>>) -> Gc<Node> {
    Gc::new(Node {
        id,
        edges: GcCell::new(edges),
    })
}

// Each lane owns its mutable graph. No other task writes these edges.
// The shared graph variant uses a separate layout for common hot objects.
fn walk(node: &Node, state: u32, hops: u32) -> u32 {
    let value = state.rotate_left(5).wrapping_add(node.id);
    if hops == 0 {
        return value;
    }
    let edges = node.edges.borrow();
    walk(&edges[(value >> 30) as usize], value, hops - 1)
}

struct Graph {
    table: Vec<Gc<Node>>,
    mask: usize,
    retain: u32,
}

impl Graph {
    fn new(n: usize, retain: u32) -> Self {
        assert!(n.is_power_of_two());
        let mask = n - 1;
        let table: Vec<_> = (0..n).map(|i| node(i as u32, vec![])).collect();
        for (i, v) in table.iter().enumerate() {
            *v.edges.borrow_mut() = vec![
                table[(i + 1) & mask].clone(),
                table[(i * 37 + 11) & mask].clone(),
                table[(i ^ 1234) & mask].clone(),
                table[(i + mask) & mask].clone(),
            ];
        }
        Self {
            table,
            mask,
            retain,
        }
    }
    #[inline]
    fn step(&self, i: u32, r: u32, sum: u32) -> u32 {
        let a = &self.table[((r >> 8) as usize) & self.mask];
        let b = &self.table[((r >> 17) as usize) & self.mask];
        let id = self.table.len() as u32 + i * 2;
        let left = node(id, vec![a.clone(), b.clone(), a.clone(), b.clone()]);
        let right = node(id + 1, vec![left.clone(), b.clone(), a.clone(), b.clone()]);
        left.edges.borrow_mut()[2] = right.clone();
        if i & self.retain == 0 {
            a.edges.borrow_mut()[3] = left.clone();
        }
        if i & 63 == 0 {
            b.edges.borrow_mut()[1] = a.clone();
        }
        sum.wrapping_add(walk(&right, r, 6)).rotate_left(3)
    }
}

#[derive(Trace)]
#[cfg_attr(not(feature = "shared"), derive(Finalize))]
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
fn ast_step(root: &Ast, i: u32, sum: u32) -> u32 {
    let r = next(i);
    let mut cursor = root;
    while let Some(children) = &cursor.children {
        cursor = &children[((r >> (cursor.id & 15)) & 1) as usize];
    }
    let parent = Gc::new(Frame {
        binding: cursor.id,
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
    sum.rotate_left(7)
        ^ child
            .binding
            .wrapping_add(child.parent.as_ref().unwrap().binding)
}

enum Work {
    Vm(Vm),
    Graph(Graph),
    Ast(Gc<Ast>),
}

pub struct Lane {
    work: Work,
    r: u32,
    sum: u32,
}

impl Lane {
    pub fn new(name: &str, idx: u32, n: usize) -> Self {
        let seed = SEED ^ idx.wrapping_mul(0x9e3779b9);
        let work = match name {
            "vm" | "vm-borrow" => Work::Vm(Vm::new(name == "vm-borrow", seed)),
            "graph" | "graph-hot" | "graph-cold" => Work::Graph(Graph::new(
                n,
                match name {
                    "graph-hot" => 0,
                    "graph-cold" => u32::MAX,
                    _ => 7,
                },
            )),
            "ast" => Work::Ast(tree(1)),
            _ => panic!("unknown workload {name}"),
        };
        Self {
            work,
            r: seed,
            sum: INITIAL ^ idx,
        }
    }
    #[inline(never)]
    pub fn run(&mut self, start: u32, end: u32) {
        let (mut r, mut sum) = (self.r, self.sum);
        match &mut self.work {
            Work::Vm(vm) => {
                for i in start..end {
                    r = next(r);
                    sum = vm.step(i, r, sum);
                }
            }
            Work::Graph(g) => {
                for i in start..end {
                    r = next(r);
                    sum = g.step(i, r, sum);
                }
            }
            Work::Ast(ast) => {
                for i in start..end {
                    sum = ast_step(ast, i, sum);
                }
            }
        }
        (self.r, self.sum) = (r, sum);
    }
    pub fn borrow_value(&self) -> &u32 {
        match &self.work {
            Work::Vm(vm) => &vm.slots[vm.first].as_ref().unwrap().binding,
            Work::Graph(g) => &g.table[(self.r as usize) & g.mask].id,
            Work::Ast(ast) => &ast.id,
        }
    }
    pub fn finish(self) -> u32 {
        let mut sum = self.sum;
        match &self.work {
            Work::Vm(vm) => {
                for env in vm.slots.iter().flatten() {
                    sum ^= env.binding;
                }
            }
            Work::Graph(g) => {
                for node in &g.table {
                    sum ^= node.edges.borrow()[3].id;
                }
            }
            Work::Ast(_) => (),
        }
        sum
    }
}
