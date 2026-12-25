//! Run with cargo run --example tokio_slots --features tokio
//! One task can replace the active graph while a suspended reader keeps
//! its own view. Only the application-owned slot uses an asynchronous lock.
use std::sync::Arc;
use tokio::sync::{oneshot, RwLock};
use ygc::{collect_async, Gc, GcCell, Trace};

#[derive(Trace)]
struct Node {
    value: u32,
    next: GcCell<Option<Gc<Node>>>,
}

fn pair(value: u32) -> Gc<Node> {
    let first = Gc::new(Node {
        value,
        next: GcCell::default(),
    });
    let second = Gc::new(Node {
        value: value + 1,
        next: GcCell::new(Some(first.clone())),
    });
    first.next.replace(Some(second));
    first
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let slot = Arc::new(RwLock::new(pair(10)));
    let shared = slot.clone();
    let (ready, reading) = oneshot::channel();
    let (resume, replaced) = oneshot::channel();

    let reader = tokio::spawn(async move {
        // Only the snapshot escapes the lock. No guard spans suspension.
        let snapshot = Gc::clone(&*shared.read().await);
        let value: &u32 = &snapshot.value;
        ready.send(()).unwrap();
        replaced.await.unwrap();
        let next = snapshot.next.borrow().as_ref().unwrap().value;
        (*value, next)
    });

    reading.await.unwrap();
    let fresh = pair(20);
    *slot.write().await = fresh;
    // The slot now holds the second cycle. The task owns the first one.
    assert_eq!(collect_async().await.retained, 4);

    resume.send(()).unwrap();
    assert_eq!(reader.await.unwrap(), (10, 11));
    assert_eq!(collect_async().await.reclaimed, 2);
    assert_eq!(slot.read().await.value, 20);
    drop(slot);
    assert_eq!(collect_async().await.reclaimed, 2);
}
