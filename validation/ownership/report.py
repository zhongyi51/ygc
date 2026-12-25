#!/usr/bin/env python3
"""Build a standalone, offline report from the verified CSV summaries."""
import argparse
import csv
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
DOCS = HERE.parents[1] / "docs"


def compact(path):
    def number(v):
        if v == "":
            return None
        try:
            n = float(v)
            return int(n) if n.is_integer() else round(n, 6)
        except ValueError:
            return v

    with path.open(encoding="utf-8") as file:
        keys, *rows = csv.reader(file)
    return [keys, *[[number(v) for v in row] for row in rows]]


def render(folder):
    info = json.loads((folder / "settings.json").read_text())
    contents = {n: compact(folder / f"{n}.csv")
                for n in ("summary", "paired", "sharing", "convoy", "ops", "cooperation",
                          "counters", "cpu-profile", "cpu-threads", "isolate", "isolate-paired", "misses",
                          "pacing", "pacing-paired", "packing", "packing-paired")}
    meta = {k: info[k] for k in ("reps", "per_rep", "host", "cpus", "quick")}
    build = info["build"]
    meta.update(rustc=build["rustc"].splitlines()[0],
                revisions={k: build["variants"][k]["revision"] for k in ("base", "parking", "core")},
                layout={k: build["variants"][k]["layout"] for k in ("core", "cell", "internal", "both")})
    text = json.dumps([meta, contents], ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    template = (HERE / "report.html").read_text()
    assert template.count("__YGC_DATA__") == 1
    return template.replace("__YGC_DATA__", text.replace("<", "\\u003c"))


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", type=Path, default=DOCS / "ownership-results")
    ap.add_argument("--html", type=Path, default=DOCS / "ownership.html")
    ap.add_argument("--check", action="store_true")
    opt = ap.parse_args()
    doc = render(opt.out)
    if opt.check:
        if opt.html.read_text() != doc:
            raise SystemExit("Regenerate ownership.html from current tables")
    else:
        opt.html.write_text(doc)
