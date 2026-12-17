//! All lanes exchange live two-node cycles through the SAME 64 heap
//! slots. Walks only use the immutable topology. The exchange order cannot
//! influence the answer. Verify both reachability and a conservation sum.
#[cfg(not(any(feature = "shared", feature = "facade")))]
use super::Finalize;
use super::{Gc, GcCell, Trace};

const SIZE: usize = 16384;
const MASK: usize = SIZE - 1;
pub const SLOTS: usize = 64;

type Edges<V> = [Gc<V>; 4];

pub(crate) trait Vertex: Sized + Trace + 'static {
    fn blank(id: u32) -> Gc<Self>;
    fn connect(&self, items: Edges<Self>);
    fn id(&self) -> &u32;
    fn walk(&self, value: u32, hops: u32) -> u32;
    fn back(&self) -> u32;
}

macro_rules! vertex {
    ($node:ident, $field:ty, $pack:expr, $read:expr) => {
        #[derive(Trace)]
        #[cfg_attr(not(any(feature = "shared", feature = "facade")), derive(Finalize))]
        pub(crate) struct $node {
            id: u32,
            edges: $field,
        }
        impl Vertex for $node {
            fn blank(id: u32) -> Gc<Self> {
                Gc::new(Self {
                    id,
                    edges: Default::default(),
                })
            }
            fn id(&self) -> &u32 {
                &self.id
            }
            fn connect(&self, items: Edges<Self>) {
                ($pack)(&self.edges, items)
            }
            fn walk(&self, value: u32, hops: u32) -> u32 {
                let value = value.rotate_left(5).wrapping_add(self.id);
                if hops == 0 {
                    return value;
                }
                ($read)(&self.edges, |edges: &[Gc<Self>]| {
                    edges[(value >> 30) as usize].walk(value, hops - 1)
                })
            }
            fn back(&self) -> u32 {
                ($read)(&self.edges, |left: &[Gc<Self>]| {
                    ($read)(&left[2].edges, |right: &[Gc<Self>]| right[0].id)
                })
            }
        }
    };
}

fn vec_set<T: Trace + 'static>(slot: &GcCell<Vec<Gc<T>>>, items: Edges<T>) {
    *slot.borrow_mut() = items.into();
}
fn vec_read<T>(slot: &GcCell<Vec<Gc<T>>>, f: impl FnOnce(&[Gc<T>]) -> u32) -> u32 {
    f(&slot.borrow())
}
vertex!(List, GcCell<Vec<Gc<List>>>, vec_set, vec_read);

fn array_set<T: Trace + 'static>(slot: &GcCell<Option<Edges<T>>>, items: Edges<T>) {
    *slot.borrow_mut() = Some(items);
}
fn array_read<T>(slot: &GcCell<Option<Edges<T>>>, f: impl FnOnce(&[Gc<T>]) -> u32) -> u32 {
    f(slot.borrow().as_ref().unwrap())
}
vertex!(Inline, GcCell<Option<Edges<Inline>>>, array_set, array_read);

#[cfg(feature = "shared")]
use std::sync::OnceLock;
#[cfg(feature = "shared")]
fn frozen_set<T>(slot: &OnceLock<Edges<T>>, items: Edges<T>) {
    assert!(slot.set(items).is_ok());
}
#[cfg(feature = "shared")]
fn frozen_read<T>(slot: &OnceLock<Edges<T>>, f: impl FnOnce(&[Gc<T>]) -> u32) -> u32 {
    f(slot.get().unwrap())
}
#[cfg(feature = "shared")]
vertex!(Frozen, OnceLock<Edges<Frozen>>, frozen_set, frozen_read);

type Bank<T> = Gc<Vec<GcCell<Option<(u32, Gc<T>)>>>>;
pub(crate) struct Hub<V: Trace + 'static> {
    table: Gc<Vec<Gc<V>>>,
    hot: Bank<V>,
}
impl<V: Trace + 'static> Clone for Hub<V> {
    fn clone(&self) -> Self {
        Self {
            table: self.table.clone(),
            hot: self.hot.clone(),
        }
    }
}

#[derive(Default)]
pub struct Transfers {
    pub pairs: u64,
    pub cross: u64,
    pub sum: u64,
}
impl Transfers {
    pub fn add(&mut self, other: Self) {
        self.pairs += other.pairs;
        self.cross += other.cross;
        self.sum += other.sum;
    }
    fn observe<V: Vertex>(&mut self, lane: u32, item: &V, cross: bool) {
        let id = *item.id();
        assert_eq!(item.back(), id);
        self.pairs += 1;
        self.cross += u64::from(cross);
        self.sum += u64::from(id) + u64::from(lane) * 1_000_003;
    }
}

impl<V: Vertex> Hub<V> {
    fn new() -> Self {
        let table: Vec<_> = (0..SIZE).map(|i| V::blank(i as u32)).collect();
        for (i, row) in table.iter().enumerate() {
            row.connect([
                table[(i + 1) & MASK].clone(),
                table[(i * 37 + 11) & MASK].clone(),
                table[i ^ 1234].clone(),
                table[(i + MASK) & MASK].clone(),
            ]);
        }
        Self {
            table: Gc::new(table),
            hot: Gc::new((0..SLOTS).map(|_| GcCell::new(None)).collect()),
        }
    }
    pub(super) fn borrow_value(&self, i: u32) -> &u32 {
        self.table[(i as usize) & MASK].id()
    }
    #[inline]
    pub(super) fn step(&self, lane: u32, i: u32, r: u32, sum: u32, stats: &mut Transfers) -> u32 {
        let a = &self.table[((r >> 8) as usize) & MASK];
        let b = &self.table[((r >> 17) as usize) & MASK];
        let id = SIZE as u32 + 2 * i;
        let left = V::blank(id);
        let right = V::blank(id + 1);
        left.connect([a.clone(), b.clone(), right.clone(), b.clone()]);
        right.connect([left.clone(), b.clone(), a.clone(), b.clone()]);
        let key = ((r >> 10) as usize) & (SLOTS - 1);
        // The guard is released by replace BEFORE walking the previous
        // cycle. There is no nested lock order across mutable cache slots.
        let old = self.hot[key].borrow_mut().replace((lane, left));
        if let Some((other, prior)) = old {
            stats.observe(other, &*prior, other != lane);
        }
        sum.wrapping_add(right.walk(r, 6)).rotate_left(3)
    }
    fn finish(&self) -> Transfers {
        let mut result = Transfers::default();
        for slot in self.hot.iter() {
            if let Some((lane, prior)) = slot.borrow_mut().take() {
                result.observe(lane, &*prior, false);
            }
        }
        result
    }
}

#[derive(Clone)]
pub enum Shared {
    None,
    List(Hub<List>),
    Inline(Hub<Inline>),
    #[cfg(feature = "shared")]
    Frozen(Hub<Frozen>),
}
impl Shared {
    pub fn new(name: &str) -> Self {
        match name {
            "hub" => Self::List(Hub::new()),
            "hub-inline" => Self::Inline(Hub::new()),
            #[cfg(feature = "shared")]
            "hub-frozen" => Self::Frozen(Hub::new()),
            _ => Self::None,
        }
    }
    pub fn finish(&self) -> Transfers {
        match self {
            Self::None => Transfers::default(),
            Self::List(hub) => hub.finish(),
            Self::Inline(hub) => hub.finish(),
            #[cfg(feature = "shared")]
            Self::Frozen(hub) => hub.finish(),
        }
    }
}
