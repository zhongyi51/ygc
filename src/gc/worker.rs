//! The worker has no GC pointers, user values, Trace implementations,
//! allocator capabilities or mutable heap metadata. It sees an immutable
//! integer graph. A stale/cancelled result cannot be delivered to a new job.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
#[path = "../../shared/src/mailbox.rs"]
pub(super) mod mailbox;
use mailbox::{Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

pub(super) struct Rows {
    pub occupied: u64,
    pub starts: [usize; 65],
    pub targets: Box<[usize]>,
}

pub(super) type Graph = Vec<Option<Arc<Rows>>>;

pub(super) struct ResultSet {
    pub live: Vec<u64>,
    pub visits: usize,
}

struct Job {
    graph: Graph,
    roots: Vec<u64>,
    cancel: Arc<AtomicBool>,
    result: Sender<ResultSet>,
}

pub(super) struct Ticket {
    pub result: Receiver<ResultSet>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Job {
    fn mark(&mut self) -> Option<ResultSet> {
        let mut live = std::mem::take(&mut self.roots);
        let mut stack = Vec::new();
        for (id, &bits) in live.iter().enumerate() {
            if id & 255 == 0 && self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut bits = bits;
            while bits != 0 {
                stack.push(id * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
            }
        }
        let mut visits = 0usize;
        while let Some(node) = stack.pop() {
            if visits & 255 == 0 && self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let page = self.graph.get(node / 64)?.as_ref()?;
            let i = node % 64;
            if page.occupied & (1 << i) == 0 {
                return None;
            }
            visits += 1;
            // One object may own a very large vector of edges. Do not
            // delay cancellation until that whole vector has been read.
            let edges = &page.targets[page.starts[i]..page.starts[i + 1]];
            for (part, chunk) in edges.chunks(1024).enumerate() {
                if part != 0 && self.cancel.load(Ordering::Relaxed) {
                    return None;
                }
                for &child in chunk {
                    let visited = live.get_mut(child / 64)?;
                    let bit = 1 << (child % 64);
                    if *visited & bit == 0 {
                        *visited |= bit;
                        stack.push(child);
                    }
                }
            }
        }
        Some(ResultSet { live, visits })
    }
}

pub(super) struct Worker {
    submit: Option<Sender<Job>>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start() -> Option<Self> {
        let (tx, rx) = mailbox::channel::<Job>();
        let handle = thread::Builder::new()
            .name("ygc-mark".to_owned())
            .spawn(move || {
                while let Ok(mut job) = rx.recv() {
                    if let Some(result) = job.mark() {
                        let _ = job.result.send(result);
                    }
                }
            })
            .ok()?;
        Some(Self {
            submit: Some(tx),
            handle: Some(handle),
        })
    }

    pub fn submit(&self, graph: &Graph, roots: &[u64]) -> Option<Ticket> {
        let (tx, result) = mailbox::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Job {
            graph: graph.clone(),
            roots: roots.to_vec(),
            cancel: Arc::clone(&cancel),
            result: tx,
        };
        self.submit.as_ref()?.send(job).ok()?;
        Some(Ticket { result, cancel })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Only disabling the feature or tearing down the thread joins.
        self.submit.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Three live slots on two pages, one unreachable self-cycle. Test
    // actual worker communication independently of owner-side pacing.
    #[test]
    fn worker_marks_only_reachable_integer_vertices() {
        let mut starts = [3; 65];
        starts[0] = 0;
        starts[1] = 1;
        starts[2] = 2;
        let a = Arc::new(Rows {
            occupied: 7,
            starts,
            targets: Box::new([128, 0, 2]),
        });
        starts = [1; 65];
        starts[0] = 0;
        let b = Arc::new(Rows {
            occupied: 1,
            starts,
            targets: Box::new([1]),
        });
        let graph = vec![Some(a), None, Some(b)];
        let worker = Worker::start().unwrap();
        let job = worker.submit(&graph, &[1, 0, 0]).unwrap();
        drop(graph);
        let result = job.result.recv().unwrap();
        assert_eq!(result.live, [3, 0, 1]);
        assert_eq!(result.visits, 3);
    }
}
