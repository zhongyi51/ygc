//! Same mutations, pointer operations and checksums as Graph, with a
//! fixed four-element adjacency list stored in the node itself.
#[cfg(not(any(feature = "shared", feature = "facade")))]
use super::Finalize;
use super::{Gc, GcCell, Trace};

#[derive(Trace)]
#[cfg_attr(not(any(feature = "shared", feature = "facade")), derive(Finalize))]
struct Row {
    id: u32,
    edges: GcCell<Option<[Gc<Row>; 4]>>,
}
fn make(id: u32, edges: Option<[Gc<Row>; 4]>) -> Gc<Row> {
    Gc::new(Row {
        id,
        edges: GcCell::new(edges),
    })
}

fn walk(row: &Row, state: u32, hops: u32) -> u32 {
    let value = state.rotate_left(5).wrapping_add(row.id);
    if hops == 0 {
        return value;
    }
    let guard = row.edges.borrow();
    let edges = guard.as_ref().unwrap();
    walk(&edges[(value >> 30) as usize], value, hops - 1)
}
pub(super) struct Compact {
    table: Vec<Gc<Row>>,
    mask: usize,
    retain: u32,
}
impl Compact {
    pub(super) fn new(n: usize, retain: u32) -> Self {
        let mask = n - 1;
        let table: Vec<_> = (0..n).map(|i| make(i as u32, None)).collect();
        for (i, row) in table.iter().enumerate() {
            *row.edges.borrow_mut() = Some([
                table[(i + 1) & mask].clone(),
                table[(i * 37 + 11) & mask].clone(),
                table[(i ^ 1234) & mask].clone(),
                table[(i + mask) & mask].clone(),
            ]);
        }
        Self {
            table,
            mask,
            retain,
        }
    }
    #[inline]
    pub(super) fn step(&self, i: u32, r: u32, sum: u32) -> u32 {
        let a = &self.table[((r >> 8) as usize) & self.mask];
        let b = &self.table[((r >> 17) as usize) & self.mask];
        let id = self.table.len() as u32 + i * 2;
        let left = make(id, Some([a.clone(), b.clone(), a.clone(), b.clone()]));
        let right = make(
            id + 1,
            Some([left.clone(), b.clone(), a.clone(), b.clone()]),
        );
        left.edges.borrow_mut().as_mut().unwrap()[2] = right.clone();
        if i & self.retain == 0 {
            a.edges.borrow_mut().as_mut().unwrap()[3] = left.clone();
        }
        if i & 63 == 0 {
            b.edges.borrow_mut().as_mut().unwrap()[1] = a.clone();
        }
        sum.wrapping_add(walk(&right, r, 6)).rotate_left(3)
    }
    pub(super) fn borrow_value(&self, r: u32) -> &u32 {
        &self.table[(r as usize) & self.mask].id
    }
    pub(super) fn finish(&self, mut sum: u32) -> u32 {
        for row in &self.table {
            sum ^= row.edges.borrow().as_ref().unwrap()[3].id;
        }
        sum
    }
}
