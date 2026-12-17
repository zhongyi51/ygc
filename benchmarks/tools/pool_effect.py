"""Evaluate the two specific pauses identified in the discovery study.

Entry indices start at zero, measured batch numbers at one. These fixed
positions were selected on cb5adf1 before rerunning the paired experiment.
The interval covers the previous batch through five batches afterwards.
"""
from statistics import median

WATCH = {"graph-hot": (955, 196), "graph-shift": (1009, 320)}


def summarize(groups, fields, phases):
    for case, (index, batch) in WATCH.items():
        labels = ("vector", "after")
        keys = [(case, label, probe) for label in labels for probe in (True, False)]
        if not all(key in groups for key in keys):
            continue
        reference = None
        for label in labels:
            clean = groups[case, label, False]
            probes = groups[case, label, True]
            if not all("sweep_phases" in r for r in probes):
                continue
            for r in probes:
                # Verify alignment across BOTH implementations for every
                # batch, phase and work counter, not just the watched entry.
                counts = [tuple(e[j] for j, k in enumerate(fields)
                                if k != "ns" and not k.endswith("_ns"))
                          for e in r["events"]]
                if reference is None:
                    reference = counts
                assert reference == counts
                chosen = r["events"][index]
                assert chosen[0] == batch and chosen[fields.index("sweeps")] == 1
                grow = r["sweep_phases"][index][phases.index("pool_growth")]
                assert grow == int(label == "vector")

            def us(rows, f):
                return median(f(r) for r in rows) / 1000

            yield dict(case=case, engine=label, apps=len(clean), probes=len(probes),
                       index=index, batch=batch,
                       batch_us=us(clean, lambda r: r["batch_ns"][batch-1]),
                       nearby_max_us=us(clean, lambda r: max(r["batch_ns"][batch-2:batch+5])),
                       entry_us=us(probes, lambda r: r["events"][index][1]),
                       cpu_us=us(probes, lambda r: r["event_cpu_ns"][index]),
                       **{k: median(r["sweep_phases"][index][i] for r in probes)
                          for i, k in enumerate(phases)})
