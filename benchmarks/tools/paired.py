"""Matched, process-level uncertainty estimates for evolution.py.

Rounds are resampled within each run-order seed. All pauses and batches in
one process stay together. For the pooled P99, walk the sorted upper tail
with process multiplicities, avoiding repeated sorting of the full sample.
"""
from collections import defaultdict
from random import Random
from statistics import median


def samples(group):
    bijection = {(r["seed"], r["sample"]): r for r in group}
    assert len(bijection) == len(group)
    return bijection


def resample(keys, rng, iterations):
    blocks = defaultdict(list)
    for i, (seed, _) in enumerate(keys):
        blocks[seed].append(i)
    for _ in range(iterations):
        yield [i for ids in blocks.values() for i in rng.choices(ids, k=len(ids))]


def pooled(values):
    sizes = [len(a) for a in values]
    ranked = sorted(((t, i) for i, a in enumerate(values) for t in a), reverse=True)

    def p99(index):
        counts = [0] * len(values)
        total = 0
        for i in index:
            counts[i] += 1
            total += sizes[i]
        # ceil(0.99*N) from the bottom is floor(N/100)+1 from the top.
        skipped = total // 100
        for t, i in ranked:
            skipped -= counts[i]
            if skipped < 0:
                return t
        raise ValueError("No GC samples in this resample")

    return p99


def gc_batches(row):
    batch = [0] * len(row["batch_ns"])
    for e in row["events"]:
        if e[0]:
            batch[e[0] - 1] += e[1]
    return batch


def interval(values, quantile):
    return [round(quantile(values, p), 2) for p in (.025, .975)]


def compare(groups, pair, iterations, quantile):
    a, b = pair
    rng = Random(0x326250)
    for (case, engine, probe), control in sorted(groups.items()):
        if engine != a:
            continue
        x, y = samples(control), samples(groups[case, b, probe])
        assert set(x) == set(y)
        keys = sorted(x)
        assert len({(r["cpu"], r["count"], r["warm"]) for r in control + list(y.values())}) == 1
        indices = list(resample(keys, rng, iterations))
        if probe:
            metrics = {
                "gc_p99_us": (lambda r: [e[1] for e in r["events"]], 1e3),
                "gc_batch_p99_us": (lambda r: quantile(gc_batches(r)), 1e3),
                "gc_ms": (lambda r: sum(e[1] for e in r["events"]), 1e6),
            }
        else:
            metrics = {
                "ms": (lambda r: r["ns"], 1e6),
                "ms_with_drain": (lambda r: r["ns"] + r["drain_ns"], 1e6),
                "batch_p99_us": (lambda r: quantile(r["batch_ns"]), 1e3),
                "peak_rss_mib": (lambda r: r["rss_kib"], 1024),
                "process_cpu_ms": (lambda r: r["cpu_user_us"] + r["cpu_sys_us"], 1e3),
            }
        for name, (extract, units) in metrics.items():
            xs, ys = [[extract(rows[k]) for k in keys] for rows in (x, y)]
            if name == "gc_p99_us":
                if not all(xs + ys):
                    continue
                left, right = pooled(xs), pooled(ys)
            else:
                def left(ids):
                    return median(xs[i] for i in ids)

                def right(ids):
                    return median(ys[i] for i in ids)

            before = left(range(len(keys)))
            after = right(range(len(keys)))
            changes = []
            for ids in indices:
                base = left(ids)
                if base:
                    changes.append(100 * (1 - right(ids) / base))
            valid = len(changes) == iterations and before != 0
            low, high = interval(changes, quantile) if valid else (None, None)
            yield dict(case=case, reference=a, candidate=b, metric=name,
                       runs=len(keys), base=round(before/units, 3), trial=round(after/units, 3),
                       reduction_pct=round(100 * (1-after/before), 2) if before else None,
                       lo95_pct=low, hi95_pct=high, bootstrap=iterations)
