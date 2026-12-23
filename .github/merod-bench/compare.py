"""The table and the verdict over `drive.py`'s reports: compare.py DIR ARM[,ARM...]

DIR holds one directory per machine, with ARM-N.json and ARM-N.vmstat of the repetitions 1 to 5
of `base` and of every ARM. The rule, written before the first run, is the shared bench's
(`.github/inline-writes-bench/compare.py`), with CPU per write added:

- A machine is discarded when CPU steal averages over 2 % across its runs, or over 5 % in two or
  more of them. Fewer than two machines left: inconclusive.
- Judged: writes/s, p99 and node CPU per write. A figure is worse on a machine when its median
  over the 5 runs is more than 3 % lower (writes/s), more than 3 % higher (CPU) or at least 10 %
  higher (p99), with at least 4 of the 5 pairs that way.
- WORSE: worse on at least two machines, or more failed writes than the base. OPEN: on one.

Arms: `head-3` is this change with three replicas an app, as the base has: it must not be WORSE.
`head-1` is one replica an app, set by the operator.
"""

import json
import statistics as st
import sys
from pathlib import Path

REPS = range(1, 6)
JUDGED = {"writes/s": -3, "node CPU per write, ms": 3, "p99 ms": 10}  # the change, in %, past which it is worse
FAILED, WAL = "failed writes", "of it the log (WAL), mean MB"


def steal(path):
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()][1:]
    return st.mean(float(r[names.index("st")]) for r in rows)


def worse(name, base, head):
    bound = JUDGED[name]
    sign = 1 if bound > 0 else -1
    moved = 100 * (st.median(head) / st.median(base) - 1)
    past = moved >= bound if name == "p99 ms" else moved * sign > bound * sign
    return past and sum((h - b) * sign > 0 for b, h in zip(base, head)) >= 4


def main(root, heads):
    arms, kept = ["base", *heads], {}
    for d in sorted(p for p in root.iterdir() if p.is_dir()):
        s = [steal(d / f"{a}-{i}.vmstat") for a in arms for i in REPS]
        good = st.mean(s) <= 2 and sum(x > 5 for x in s) < 2
        print(f"{d.name}: {'kept' if good else 'DISCARDED'}, CPU steal {st.mean(s):.2f} % on average, "
              f"{max(s):.2f} % in the worst run")
        if good:
            kept[d.name] = {a: [json.loads((d / f"{a}-{i}.json").read_text())["figures"] for i in REPS] for a in arms}
    if len(kept) < 2:
        return print("INCONCLUSIVE: fewer than two machines without heavy steal.")

    def every(a, f):
        return [x[f] for m in kept.values() for x in m[a]]

    figures = list(next(iter(kept.values()))["base"][0])
    print(f"\n| median of {len(kept) * 5} runs (the median pair's change; the middle half of the pairs) | "
          + " | ".join(arms) + " |\n|" + "---|" * (len(arms) + 1))
    for f in figures:
        cells = []
        for a in arms:
            if f == FAILED:
                cells.append(str(sum(every(a, f))))
                continue
            cell = f"{st.median(every(a, f)):.2f}"
            if a != "base":
                q = st.quantiles([100 * (h / b - 1) for b, h in zip(every("base", f), every(a, f))], n=4)
                cell += f" ({q[1]:+.1f} %; {q[0]:+.1f} to {q[2]:+.1f})"
            cells.append(cell)
        print(f"| {f} | " + " | ".join(cells) + " |")

    print("\n| judged, each machine's 5 pairs, base to arm | " + " | ".join(kept) + " |\n|" + "---|" * (len(kept) + 1))
    bad = {}
    for a in heads:
        bad[a] = sum(every(a, FAILED)) > sum(every("base", FAILED))
        for f in JUDGED:
            row = {m: ([x[f] for x in r["base"]], [x[f] for x in r[a]]) for m, r in kept.items()}
            on = [m for m, (b, h) in row.items() if worse(f, b, h)]
            word = "WORSE" if len(on) >= 2 else "OPEN" if on else "no worse"
            bad[a] |= len(on) >= 2
            print(f"| {a}, {f}: {word} | " + " | ".join(
                ", ".join(f"{b:.4g} to {h:.4g}" for b, h in zip(*pairs)) + (" (worse)" if m in on else "")
                for m, pairs in row.items()) + " |")
    print()
    for a in heads:
        print(f"{a}: {'WORSE' if bad[a] else 'not worse'}")
    whens = ("before", "during", "after")
    print("\n| moved while written to | billed MB | took, s | writes held, ms | answers | "
          + " | ".join(f"{w}: writes/s, p99, slowest ms, failed" for w in whens) + " |\n|" + "---|" * 8)
    for p in sorted([*root.glob("*/raise-*.json"), *root.glob("*/lower-*.json")]):
        r = json.loads(p.read_text())
        answers = [f"{r['answers'].count(a)} x {a}" for a in dict.fromkeys(r["answers"])]
        print(f"| {p.parent.name}, {p.stem} | {r['billed MB']:.0f} | {r['raise, s']:.1f} | {r['writes held, ms']} | "
              + "; ".join(answers).replace("\n", " ").replace("|", "/") + " | " + " | ".join(
                  f"{r[w]['writesPerSecond']:.0f}, {r[w]['p99Ms']:.0f}, {r[w]['maxMs']:.0f}, {r[w]['errors']}"
                  for w in whens) + " |")


main(Path(sys.argv[1]), sys.argv[2].split(","))
