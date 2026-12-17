//! Isolate the cost of changing one edge without allocating or collecting.
//! The main suite covers GC interactions and full program behavior.
#[cfg(feature = "old")]
use gc as heap;
use heap::{Gc, GcCell};
use std::hint::black_box;
use std::time::Instant;
#[cfg(feature = "new")]
use ygc as heap;

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let method = &args[1];
    let degree: usize = args[2].parse().unwrap();
    let count: usize = args[3].parse().unwrap();
    assert!(degree.is_power_of_two() && count % 32 == 0);
    let list = Gc::new(GcCell::new(
        (0..degree as u32).map(Gc::new).collect::<Vec<_>>(),
    ));
    let targets = (0..256u32).map(|i| Gc::new(65536 + i)).collect::<Vec<_>>();
    heap::force_collect();
    let before = heap::stats().collections_performed;
    let mut state = black_box(0x12345678u32);
    let mut work = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (
            (state as usize) & (degree - 1),
            &targets[(state >> 24) as usize],
        )
    };
    let start = Instant::now();
    match method.as_str() {
        "single" => {
            for _ in 0..count {
                let (index, target) = work();
                list.borrow_mut()[index] = target.clone();
            }
        }
        "batch32" | "once" => {
            let batch = if method == "batch32" { 32 } else { count };
            for _ in 0..count / batch {
                let mut guard = list.borrow_mut();
                for _ in 0..batch {
                    let (index, target) = work();
                    guard[index] = target.clone();
                }
            }
        }
        #[cfg(feature = "new")]
        "replace" => {
            for _ in 0..count {
                let (index, target) = work();
                list.replace_at(index, target.clone());
            }
        }
        #[cfg(feature = "new")]
        "borrowed" => {
            for _ in 0..count {
                let (index, target) = work();
                list.set_edge(index, target);
            }
        }
        _ => panic!("unsupported operation"),
    }
    let nanos = start.elapsed().as_nanos();
    assert_eq!(before, heap::stats().collections_performed);
    drop(targets);
    heap::force_collect();
    let hash = list
        .borrow()
        .iter()
        .fold(0u32, |h, x| h.rotate_left(5) ^ **x);
    println!("{hash} {nanos}");
    drop(list);
    heap::force_collect();
    assert_eq!(heap::stats().bytes_allocated, 0);
}
