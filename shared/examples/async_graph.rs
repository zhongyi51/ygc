//! Run with cargo run --example async_graph --features tokio
use tokio::sync::mpsc;
use ygc_shared::OnceLock;
use ygc_shared::{budgeted, collect_async, configure, stats, Config, Gc, GcCell, Schedule, Trace};

#[derive(Trace)]
struct Node {
    name: String,
    parent: OnceLock<Gc<Node>>,
    children: GcCell<Vec<Gc<Node>>>,
}

fn node(name: &str) -> Gc<Node> {
    Gc::new(Node {
        name: name.into(),
        parent: OnceLock::new(),
        children: GcCell::default(),
    })
}

#[tokio::main(worker_threads = 2)]
async fn main() {
    configure(Config {
        schedule: Schedule::Sliced,
        ..Config::default()
    })
    .unwrap();
    let (tx, mut rx) = mpsc::channel::<Gc<Node>>(8);
    let creator = tokio::spawn(budgeted(async move {
        for i in 0..128 {
            let root = node("root");
            let child = node(&i.to_string());
            root.children.push_ref(&child);
            assert!(child.parent.set(root).is_ok());
            // Move the handle through a bounded channel. No root registration.
            tx.send(child).await.unwrap();
        }
    }));
    let reader = tokio::spawn(async move {
        let mut seen = 0;
        while let Some(child) = rx.recv().await {
            // Reading a write-once edge needs no lock. Keep ordinary borrows
            // across suspension and hold synchronous guards only briefly.
            let parent: &Node = child.parent.get().unwrap();
            let name: &str = &child.name;
            let same_child = { Gc::ptr_eq(&parent.children.borrow()[0], &child) };
            tokio::task::yield_now().await;
            assert!(same_child);
            assert_eq!(parent.name, "root");
            assert_eq!(name.parse::<usize>().unwrap(), seen);
            seen += 1;
        }
        seen
    });
    creator.await.unwrap();
    assert_eq!(reader.await.unwrap(), 128);
    collect_async().await;
    let stats = stats();
    assert_eq!((stats.live, stats.reclaimed), (0, 256));
    println!("128 messages, {} reclaimed nodes", stats.reclaimed);
}
