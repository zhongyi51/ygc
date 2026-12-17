//! Two optional representations of a lane with a fixed number of anchors.
//! The task owns the table. Neither an anchor ID nor an owned pair may
//! outlive it. This restriction would not work for arbitrary shared graphs.
use super::work::{Lane, Shared, INITIAL, SEED};
use std::sync::OnceLock;
use ys::{Gc, Trace};

const PEER: u32 = u32::MAX;

#[derive(Trace)]
struct Node {
    id: u32,
    links: [u32; 4],
}

// Only the two transient nodes participate in this cycle. A fixed ID is
// resolved relative to the owning table, never through a static reference.
#[derive(Trace)]
struct Part {
    node: Node,
    other: OnceLock<Gc<Part>>,
}

trait Pair {
    fn make(left: Node, right: Node) -> Self;
    fn at(&self, side: usize) -> &Node;
}
impl Pair for Gc<Part> {
    fn make(left: Node, right: Node) -> Self {
        let x = Gc::new(Part {
            node: left,
            other: OnceLock::new(),
        });
        let y = Gc::new(Part {
            node: right,
            other: OnceLock::from(x.clone()),
        });
        assert!(x.other.set(y).is_ok());
        x
    }
    fn at(&self, side: usize) -> &Node {
        if side == 0 {
            &self.node
        } else {
            &self.other.get().unwrap().node
        }
    }
}
impl Pair for [Node; 2] {
    fn make(left: Node, right: Node) -> Self {
        [left, right]
    }
    fn at(&self, side: usize) -> &Node {
        &self[side]
    }
}

struct Anchor<P> {
    node: Node,
    fourth: Option<P>,
}
struct Table<P> {
    slots: Vec<Anchor<P>>,
    state: u32,
    sum: u32,
}

enum Cursor<'a, P> {
    Anchor(&'a Anchor<P>),
    Transient(&'a P, usize),
}

impl<P: Pair> Cursor<'_, P> {
    fn value(&self) -> &Node {
        match self {
            Self::Anchor(row) => &row.node,
            Self::Transient(pair, side) => pair.at(*side),
        }
    }
}

impl<P: Pair> Table<P> {
    fn new(lane: u32, n: u32) -> Self {
        assert!(n.is_power_of_two());
        let mask = n - 1;
        let slots = (0..n)
            .map(|i| Anchor {
                node: Node {
                    id: i,
                    links: [
                        (i + 1) & mask,
                        (i.wrapping_mul(37).wrapping_add(11)) & mask,
                        (i ^ 1234) & mask,
                        i.wrapping_sub(1) & mask,
                    ],
                },
                fourth: None,
            })
            .collect();
        Self {
            slots,
            state: SEED ^ lane.wrapping_mul(0x9e3779b9),
            sum: INITIAL ^ lane,
        }
    }
    fn run(&mut self, start: u32, end: u32) {
        let n = self.slots.len() as u32;
        let mut state = self.state;
        let mut sum = self.sum;
        for i in start..end {
            state = 1664525u32.wrapping_mul(state).wrapping_add(1013904223);
            let a = (state >> 8) & (n - 1);
            let b = (state >> 17) & (n - 1);
            let id = n + 2 * i;
            let left = Node {
                id,
                links: [a, b, PEER, b],
            };
            let right = Node {
                id: id + 1,
                links: [PEER, b, a, b],
            };
            self.slots[a as usize].fourth = Some(P::make(left, right));
            if i & 63 == 0 {
                self.slots[b as usize].node.links[1] = a;
            }
            let pair = self.slots[a as usize].fourth.as_ref().unwrap();
            let mut cursor = Cursor::Transient(pair, 1);
            let mut value = state;
            for _ in 0..6 {
                let node = cursor.value();
                value = value.rotate_left(5).wrapping_add(node.id);
                let edge = (value >> 30) as usize;
                let target = node.links[edge];
                cursor = match cursor {
                    Cursor::Anchor(row) if edge == 3 && row.fourth.is_some() => {
                        Cursor::Transient(row.fourth.as_ref().unwrap(), 0)
                    }
                    Cursor::Transient(pair, side) if target == PEER => {
                        Cursor::Transient(pair, side ^ 1)
                    }
                    _ => Cursor::Anchor(&self.slots[target as usize]),
                };
            }
            sum = sum
                .wrapping_add(value.rotate_left(5).wrapping_add(cursor.value().id))
                .rotate_left(3);
        }
        self.sum = sum;
        self.state = state;
    }
    fn borrow_value(&self) -> &u32 {
        &self.slots[(self.state as usize) & (self.slots.len() - 1)]
            .node
            .id
    }
    fn finish(self) -> u32 {
        let mut sum = self.sum;
        for row in &self.slots {
            sum ^= row
                .fourth
                .as_ref()
                .map_or(row.node.links[3], |p| p.at(0).id);
        }
        sum
    }
}

pub(super) struct Graph(Representation);
enum Representation {
    Managed(Lane),
    Indexed(Table<Gc<Part>>),
    Owned(Table<[Node; 2]>),
}

impl Graph {
    pub(super) fn new(layout: &str, lane: u32, n: u32) -> Self {
        assert!(n <= 1 << 24);
        Self(match layout {
            "managed" => Representation::Managed(Lane::new(
                "graph-hot-inline",
                lane,
                n as usize,
                Shared::None,
            )),
            "indexed" => Representation::Indexed(Table::new(lane, n)),
            "owned" => Representation::Owned(Table::new(lane, n)),
            _ => panic!("invalid graph layout"),
        })
    }
    pub(super) fn run(&mut self, start: u32, end: u32) {
        match &mut self.0 {
            Representation::Managed(g) => g.run(start, end),
            Representation::Indexed(g) => g.run(start, end),
            Representation::Owned(g) => g.run(start, end),
        }
    }
    pub(super) fn borrow_value(&self) -> &u32 {
        match &self.0 {
            Representation::Managed(g) => g.borrow_value(),
            Representation::Indexed(g) => g.borrow_value(),
            Representation::Owned(g) => g.borrow_value(),
        }
    }
    pub(super) fn finish(self) -> u32 {
        match self.0 {
            Representation::Managed(g) => g.finish(),
            Representation::Indexed(g) => g.finish(),
            Representation::Owned(g) => g.finish(),
        }
    }
}

#[cfg(test)]
#[test]
fn identical_walks_and_final_fourth_edges() {
    for n in [1, 2, 16, 1024] {
        for lane in [0, 1, 9, 15] {
            let mut graphs = ["managed", "indexed", "owned"].map(|s| Graph::new(s, lane, n));
            for i in 0..4096 {
                for g in &mut graphs {
                    g.run(i, i + 1);
                }
                assert_eq!(graphs[0].borrow_value(), graphs[1].borrow_value());
                assert_eq!(graphs[0].borrow_value(), graphs[2].borrow_value());
                if i % 127 == 0 {
                    ys::force_collect();
                }
            }
            let [a, b, c] = graphs.map(Graph::finish);
            assert_eq!((a, a), (b, c));
            ys::force_collect();
            assert_eq!(ys::stats().live, 0);
        }
    }
}
