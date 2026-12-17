#![cfg(all(feature = "tokio", not(miri)))]
use ygc_shared::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn burst_spans_multiple_slices_and_forced_scan_rejoins_everything() {
    configure(Config {
        nursery_bytes: 64 * 1024 * 1024,
        batch_objects: 128,
        pace_bytes: 4096,
        history: 256,
        ..Config::default()
    })
    .unwrap();
    for i in 0..4096 {
        drop(Gc::new(i as u64));
    }
    assert!(pace().await);
    assert!(stats().pending_bytes < 8192);
    let reports = history();
    assert!(reports.len() > 1);
    assert!(reports.iter().all(|p| p.new_objects <= 128));
    collect_async().await;
    assert_eq!(stats().reclaimed, 4096);
    let mut jobs = Vec::new();
    for t in 0..128 {
        jobs.push(tokio::spawn(budgeted(async move {
            for block in 0..32 {
                let slots: Vec<_> = (0..64).map(|x| Gc::new(t + block + x)).collect();
                tokio::task::yield_now().await;
                assert_eq!(*slots[23], t + block + 23);
            }
        })));
    }
    for job in jobs {
        job.await.unwrap();
    }
    collect_async().await;
    let s = stats();
    assert_eq!(s.reclaimed, 4096 + 128 * 32 * 64);
    assert_eq!((s.live, s.pending_bytes), (0, 0));
    assert!(s.paced > 16);
}
