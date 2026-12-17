"""Small independent checks for analysis code. No benchmark binaries needed."""
import random
import unittest

import batch_positions
from evolution import (FIELDS, SWEEP_FIELDS, check_probe, clock_summary, probe_summary,
                       quantile, shares, stage_summary)
from pool_effect import WATCH, summarize
from paired import compare, pooled, resample


def event(batch, ns, **counters):
    return [batch, ns] + [counters.get(k, 0) for k in FIELDS[2:]]


class Analysis(unittest.TestCase):
    def test_pooled_bootstrap_matches_expanding_whole_processes(self):
        rng = random.Random(2026)
        for size in (1, 2, 4, 13):
            for n in (1, 19, 99, 100, 200, 212):
                values = [[rng.randint(0, 90) for _ in range(n+i)] for i in range(size)]
                summary = pooled(values)
                for _ in range(25):
                    ids = rng.choices(range(size), k=size)
                    flat = [t for i in ids for t in values[i]]
                    self.assertEqual(summary(ids), quantile(flat))

    def test_rounds_remain_paired_within_a_seed(self):
        keys = [(300, 0), (300, 1), (600, 0)]
        for ids in resample(keys, random.Random(7), 30):
            self.assertEqual(ids.count(2), 1)
            self.assertEqual(len(ids), len(keys))
        groups = {}
        for engine, factor in [("a", 2), ("b", 1)]:
            groups["graph", engine, False] = [
                dict(seed=seed, sample=i, count=512, warm=0, cpu="0",
                     ns=(j+1)*factor, batch_ns=[(j+1)*factor], drain_ns=0, rss_kib=10,
                     cpu_user_us=10*factor, cpu_sys_us=2*factor)
                for j, (seed, i) in enumerate(keys)]
        groups["graph", "b", False].reverse()
        rows = list(compare(groups, ["a", "b"], 50, quantile))
        for r in rows:
            expected = 0 if r["metric"] == "peak_rss_mib" else 50
            self.assertEqual([r[k] for k in ("reduction_pct", "lo95_pct", "hi95_pct")],
                             [expected] * 3)

    def test_one_entry_per_trigger_and_sum_within_batch(self):
        entries = [event(0, 5000, minor=1), event(1, 1000, marks=1, pending=8),
                   event(1, 2000, sweeps=1, major=1)]
        m = {"METRICS": [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1],
             "EXTRA": [1, 0, 0, 0, 0, 0, 0, 0]}
        row = dict(cycles=2, batch_ns=[8000, 4000])
        check_probe(m, entries, row)
        summary = probe_summary({}, [row])
        self.assertEqual(summary["gc_p99_us"], 5)
        self.assertEqual(summary["gc_batch_p99_us"], 3)
        self.assertEqual(summary["gc_ms"], .008)
        self.assertEqual(summary["pending_peak"], 8)
        self.assertEqual({s["stage"]: s["tail_count"] for s in stage_summary({}, [row])},
                         {"minor": 1, "sweep": 0, "commit": 0})

    def test_dual_clock_keeps_the_cpu_time_of_the_actual_maximum(self):
        runs = [dict(events=[event(1, 6000, marks=1), event(2, 9000, sweeps=1)],
                     event_cpu_ns=[5900, 3000], sweep_phases=[[0]*6]*2),
                dict(events=[event(1, 6200, marks=1), event(2, 2000, sweeps=1)],
                     event_cpu_ns=[6100, 2000], sweep_phases=[[0]*6]*2)]
        summary, top = clock_summary({}, runs)
        self.assertEqual(summary["cpu_at_max_us"], 3)
        self.assertEqual(summary["cpu_p99_us"], 6.1)
        self.assertEqual(summary["tail_cpu_below_half"], 1)
        self.assertEqual(summary["max_index"], 1)
        self.assertEqual(summary["slowest_median_us"], 6.1)
        self.assertEqual([r["stage"] for r in top], ["mark", "sweep"])
        runs[1]["events"][1] = event(2, 2000, marks=1)
        with self.assertRaises(AssertionError):
            clock_summary({}, runs)

    def test_pool_events_match_and_use_uninstrumented_batches(self):
        case = "graph-hot"
        i, batch = WATCH[case]
        groups = {}
        for engine in ("vector", "after"):
            latency = [0] * (batch + 10)
            latency[batch-1] = 5000
            latency[batch+4] = 6000
            latency[batch+5] = 8000
            groups[case, engine, False] = [dict(batch_ns=latency)]
            phases = [[0] * 6 for _ in range(i+1)]
            phases[i][-1] = int(engine == "vector")
            events = [event(0, 2)]*i + [event(batch, 1000, sweeps=1)]
            groups[case, engine, True] = [dict(events=events, event_cpu_ns=[900]*(i+1),
                                               sweep_phases=phases)]
        output = list(summarize(groups, FIELDS, SWEEP_FIELDS))
        self.assertEqual([r["pool_growth"] for r in output], [1, 0])
        self.assertEqual([output[0][k] for k in ("batch_us", "nearby_max_us", "entry_us", "cpu_us")],
                         [5, 6, 1, .9])
        events[1] = event(0, 2, minor=1)
        with self.assertRaises(AssertionError):
            list(summarize(groups, FIELDS, SWEEP_FIELDS))

    def test_ratios_use_the_median_of_each_process_share(self):
        runs = [dict(ns=100, events=[event(1, 50, mark_ns=40)]),
                dict(ns=2000, events=[event(1, 200, mark_ns=40)])]
        result = shares({}, runs)
        self.assertEqual(result["auto_pct"], 30)
        self.assertEqual(result["mark_pct"], 50)

    def test_no_autocollection_has_no_pause_quantile(self):
        row = dict(cycles=0, batch_ns=[5000])
        check_probe({"METRICS": [0]*12}, [], row)
        summary = probe_summary({}, [row])
        self.assertIsNone(summary["gc_p99_us"])
        self.assertEqual(summary["gc_batch_p99_us"], 0)
        self.assertEqual(list(stage_summary({}, [row])), [])

    def test_rank_by_application_position_then_match_separate_probes(self):
        def app(seed, batches):
            return dict(seed=seed, cycles=2, live=1, batch_ns=batches + [1]*98)
        # 101 batches select two positions, with just one repeated across the seeds.
        apps = [app(1, [500, 3000, 1000]), app(2, [4200, 4000, 100])]
        probe = dict(app(1, [10, 20, 30]), events=[
            event(0, 9000), event(2, 1000, mark_ns=600, marks=1),
            event(2, 2000, mark_ns=900, minor=1), event(3, 5000, minor=1)])
        summary, rows = batch_positions.inspect({}, apps, [probe])
        self.assertEqual([r["batch"] for r in rows], [2, 1])
        self.assertEqual([r["gc_us"] for r in rows], [3, 0])
        self.assertEqual([r["entries"] for r in rows], [2, 0])
        self.assertEqual(summary["mark_pct"], 50)
        self.assertEqual((summary["repeat"], summary["overlap"]), (1, 1))
        # A changed work counter even outside the selected batches invalidates alignment.
        corrupt = dict(probe, events=probe["events"][:-1] + [event(3, 5000, major=1)])
        with self.assertRaises(AssertionError):
            batch_positions.inspect({}, apps, [probe, corrupt])

    def test_unrelated_batch_peak_does_not_acquire_a_gc_cost(self):
        apps = [dict(seed=i, cycles=1, live=0, batch_ns=[10, 20]) for i in (1, 2)]
        probe = dict(apps[0], events=[event(1, 4, mark_ns=3, minor=1)])
        summary, rows = batch_positions.inspect({}, apps, [probe])
        self.assertEqual((summary["with_gc"], summary["overlap"]), (0, 0))
        self.assertIsNone(summary["mark_pct"])
        self.assertEqual(rows[0]["gc_us"], 0)


if __name__ == "__main__":
    unittest.main()
