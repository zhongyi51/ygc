//! Uncontended handle operations, with no allocation or collection inside
//! the samples. Run via cargo bench --bench operations [--features concurrent].
use std::{hint::black_box, time::Instant};
use ygc::{collect_young, force_collect, Gc, GcCell};

const N: usize = 1 << 18;

fn time<T>(label: &str, mut op: impl FnMut(usize) -> T) {
    for i in 0..4096 {
        black_box(op(i));
    }
    let mut samples = [0_u128; 7];
    for ns in &mut samples {
        let start = Instant::now();
        for i in 0..N {
            black_box(op(i));
        }
        *ns = start.elapsed().as_nanos();
    }
    samples.sort_unstable();
    println!("{label} {N} {}", samples[samples.len() / 2]);
}

fn main() {
    let a = Gc::new(42_u64);
    let b = Gc::new(77_u64);
    let cell = Gc::new(GcCell::new(42_u64));
    let list = Gc::new(GcCell::new(vec![a.clone()]));
    collect_young();
    // Each read receives a black-box reference. The two reads use the
    // same value and differ only in where the Rust borrow was formed.
    let borrowed: &u64 = &a;
    time("borrowed", |_| *black_box(borrowed));
    time("deref", |_| **black_box(&a));
    time("clone_drop", |_| Gc::clone(black_box(&a)));
    time("cell_read", |_| *black_box(&cell).borrow());
    time("cell_write", |i| *black_box(&cell).borrow_mut() = i as u64);
    // Always change the target, including at the beginning of a new sample.
    time("set_edge", |i| {
        black_box(&list).set_edge(0, if i & 1 == 0 { &b } else { &a });
    });
    assert!(Gc::ptr_eq(&list.borrow()[0], &a));
    assert_eq!(*cell.borrow(), N as u64 - 1);
    drop((a, b, list, cell));
    force_collect();
}
