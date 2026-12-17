#!/usr/bin/env python3
import tempfile
import unittest
from dataclasses import asdict
from itertools import product
from pathlib import Path

import arrivals
import large
import replicate
import sample
from analyze import (
    aggregate,
    comparisons,
    grouped,
    interval,
    quantiles,
    ranks,
    summarize,
)
from measure import PROFILES, Job, jobs, verify
from oracle import allocations, expected, family


class Study(unittest.TestCase):
    def test_independent_checks(self):
        self.assertEqual([len(replicate.schedule(s)) for s in replicate.CASES], [30, 23, 16])
        fixed = replicate.schedule("fixed")
        self.assertEqual(len({(j.count, j.warm, j.batch_size, j.tasks) for j in fixed}), 1)
        self.assertEqual({family(j.case) for j in fixed}, {"vm"})
        self.assertEqual(len(arrivals.schedule()), 21)
        for rate in arrivals.RATES:
            self.assertEqual(arrivals.BURST * 1_000_000 % rate, 0)
        self.assertEqual(len(set(large.schedule(False))), 14)
        self.assertEqual(large.oracle(16384, 32768), expected("graph-hot", 32768, 16, False))

    def test_profile_classification(self):
        module = "pc_shared"
        symbols = {
            (module, 55): [("<ygc_shared::raw::Gc<T> as core::clone::Clone>::clone", "src/raw.rs:1")],
            (module, 89): [
                ("ygc_shared::raw::Gc<T>::as_ptr", "src/raw.rs:2"),
                ("<SomethingElse as core::ops::drop::Drop>::drop", "other.rs:0"),
            ],
            (module, 99): [("ygc_shared::cell::GcCell<T>::borrow", "src/cell.rs:1")],
        }
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "symbols.jsonl.gz"
            sample.write_symbols(path, symbols)
            restored = sample.read_symbols(path)
        self.assertEqual(sample.bucket(module, restored[module, 55]), "handle clone/drop")
        self.assertEqual(sample.bucket(module, restored[module, 89]), "handle read")
        self.assertEqual(sample.bucket(module, restored[module, 99]), "cell and lock")
        self.assertEqual(sample.bucket("libc.so.6", [("malloc", "malloc.c:0")]), "libc allocator")

    def test_schedules(self):
        groups = {s: list(jobs(s)) for s in PROFILES}
        self.assertEqual(
            {s: len(g) for s, g in groups.items()},
            dict(sync=56, one=27, tokio=78, share=72, scale=36, pressure=28, isolation=60, service=36),
        )
        for group in groups.values():
            self.assertEqual(len(set(group)), len(group))
            for j in group:
                self.assertEqual(j.count % (j.tasks * j.batch_size), 0)
                self.assertEqual(
                    j.warm % (j.batch_size if j.suite == "service" else j.batch_size * j.tasks), 0
                )
                if j.engine in ("gc", "tls"):
                    self.assertNotEqual(j.mode, "multi")

    def test_reference(self):
        for case, n, tasks, sync, checksum in (
            ("vm", 1048576, 1, True, 1353701952),
            ("graph", 262144, 1, True, 70402273),
            ("graph-hot-inline", 262144, 1, True, 555508268),
            ("vm-borrow", 1048576, 16, False, 1765316040),
            ("hub-frozen", 262144, 16, False, 3714985774),
        ):
            self.assertEqual(expected(family(case), n, tasks, sync), checksum)
        self.assertEqual(allocations("vm-borrow", 256, 2, False), 32)

    def test_percentiles(self):
        seq = [i * 1000 for i in reversed(range(1, 1001))]
        self.assertEqual(quantiles(seq), dict(p50=500, p95=950, p99=990, p999=999, max=1000))
        self.assertEqual(quantiles([1700])["p99"], 1.7)
        self.assertEqual(ranks(11), (2, 8))
        self.assertEqual(ranks(15), (3, 11))
        for n in (1, 3, 5):
            medians = sorted(sorted(x)[n // 2] for x in product(range(n), repeat=n))
            lo, hi = ranks(n)
            self.assertEqual(
                (lo, hi), (medians[(len(medians) - 1) // 40], medians[(39 * len(medians) - 1) // 40])
            )
        self.assertEqual(interval([2] * 15), (2, 2))

    def test_paired_processes_not_pooled_samples(self):
        rows = []
        for engine, totals in (("bg", [2, 10, 100]), ("budget", [2, 5, 25])):
            j = Job("tokio", "vm", engine, "multi", 3, 16, 4096, 128, 2048)
            for rep, t in enumerate(totals):
                rows.append(
                    dict(
                        **asdict(j),
                        rep=rep,
                        cpus="1-4",
                        checksum=19,
                        total_ms=t,
                        rss_mib=32,
                        throttled_us=0,
                        batch_n=rep + 1,
                    )
                )
        g = grouped(rows)
        self.assertEqual(next(aggregate(g))["batch_n"], 6)
        paired = next(r for r in comparisons(g) if "/budget/" in r["test"] and "/bg/" in r["reference"])
        self.assertEqual(paired["total_ms_ratio"], 0.5)
        self.assertEqual((paired["total_ms_lo"], paired["total_ms_hi"]), (0.25, 1))

    def test_service_accounting(self):
        j = Job("service", "timer", "clock", "multi", 3, 2, 2, 1, 0)
        r = dict(
            **asdict(j),
            checksum=expected("timer", 2, 2, False),
            moves=0,
            sent=0,
            remote=0,
            rss_kib=1024,
            wall_ns=30000000,
            drain_ns=100,
            active_ns=30000000,
            cpu_ns=20000,
            samples=dict(
                batch=[2, 9],
                resume=[1000000, 11000000],
                round=[1000002, 11000009],
                driver=[1, 10],
                queue=[2, 20],
                deadline=[1000005, 11000039],
            ),
        )
        verify(r)
        self.assertEqual(summarize(r)["deadline_gt10ms_pct"], 50)
        r["samples"]["deadline"][1] -= 1
        with self.assertRaises(AssertionError):
            verify(r)


if __name__ == "__main__":
    unittest.main()
