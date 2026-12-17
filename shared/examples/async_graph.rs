use ygc_shared::{collect_async, pace, Gc, GcCell, Trace};

#[derive(Trace)]
struct Node {
    name: String,
    children: GcCell<Vec<Gc<Node>>>,
}

#[tokio::main(worker_threads = 2)]
async fn main() {
    let root = Gc::new(Node {
        name: "hello".into(),
        children: GcCell::new(Vec::new()),
    });
    root.children.push_ref(&root);
    let task = tokio::spawn(async move {
        // Copy the handle and release the synchronous guard before sleeping.
        let child = { root.children.borrow()[0].clone() };
        let name: &str = &child.name;
        tokio::task::yield_now().await;
        pace().await;
        println!("{name} from a shared graph");
    });
    task.await.unwrap();
    let report = collect_async().await;
    assert_eq!(report.reclaimed, 1);
}
