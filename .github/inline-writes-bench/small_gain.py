"""Judges a gain of a few percent from the `applied` suite: small_gain.py DIR [DIR ...], a machine each.

Fixed before the first run, never changed after a result was seen:

- A round runs the base, the change and the base again ("same") on one machine. A figure's change
  in a round is ln(change / mean of the two bases); its noise is ln(same / base).
- A run with over 5 % CPU steal drops its round; a machine with under 12 of 18 rounds left is dropped,
  and with under 4 machines there is no verdict.
- A figure's change is the mean over machines of each machine's median round. Its 95 % range comes
  from 10,000 resamples of the machines, then of the rounds within each.
- GAIN (CPU per write or p50/p99 down, writes/s up): the range leaves out 0 on the good side, at least
  two thirds of the machines moved that way, and the same build run again shows no such change: its
  own range holds 0, or its middle is under half the change.
- WORSE: the same on the bad side, or more request errors or crashes than the base.
- NOT TOLD FROM NOISE: anything else, whatever the middle figure says.
- The verdict on the change is that of CPU per write at 64 B with 16 and with 64 clients, a gain in
  at least one and worse in neither. Every other figure is reported, and a WORSE one named.
"""

import json
import math
import random
import statistics
import sys
from pathlib import Path

FIGURES = {"cpuMsPerCall": ("CPU ms per write", -1), "callsPerSecond": ("writes/s", 1), "p50Ms": ("p50 ms", -1), "p99Ms": ("p99 ms", -1)}
SIDES = ("base", "pr", "same")
RESAMPLES = 10_000


def steal(path):
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()][1:]
    return statistics.mean(float(r[names.index("st")]) for r in rows)


def rounds(d):
    out, errors, i = [], dict.fromkeys(SIDES, 0), 1
    while (d / f"base-{i}-applied.json").exists():
        got = {}
        for side in SIDES:
            loads = json.loads((d / f"{side}-{i}-applied.json").read_text())["loads"]
            errors[side] += sum(w["errors"] for w in loads)
            got[side] = {(w["name"], f): w[f] for w in loads for f in FIGURES}
        if all(steal(d / f"{side}-{i}-applied.vmstat") <= 5 for side in SIDES):
            out.append(got)
        i += 1
    return out, errors


def estimate(machines, rng):
    """The mean of the machines' medians, and its 95 % range."""
    middle = statistics.mean(statistics.median(m) for m in machines)
    draws = sorted(
        statistics.mean(statistics.median(rng.choices(m, k=len(m))) for m in rng.choices(machines, k=len(machines)))
        for _ in range(RESAMPLES)
    )
    return middle, draws[int(RESAMPLES * 0.025)], draws[int(RESAMPLES * 0.975)]


def judge(change, noise, good, machines):
    """`change` and `noise` as (middle, low, high); `good` is 1 when up is good."""
    middle, low, high = change
    agree = sum((statistics.median(m) > 0) == (middle > 0) for m in machines) * 3 >= 2 * len(machines)
    beyond = noise[1] <= 0 <= noise[2] or abs(noise[0]) < abs(middle) / 2
    if (low > 0 or high < 0) and agree and beyond:
        return "GAIN" if (middle > 0) == (good > 0) else "WORSE"
    return "not told from noise"


def main(dirs):
    rng, kept, errors, crashes = random.Random(1), {}, dict.fromkeys(SIDES, 0), dict.fromkeys(SIDES, 0)
    for d in dirs:
        got, failed = rounds(d)
        cpu = next(line for line in (d / "machine.txt").read_text().splitlines() if "Model name" in line)
        print(f"- {d.name}: {cpu.split(':')[1].strip()}, {len(got)} rounds kept")
        for s in SIDES:
            errors[s] += failed[s]
        for line in (d / "exits.txt").read_text().splitlines():
            crashes[line.split()[1].split("-")[0]] += 1
        if len(got) >= 12:
            kept[d.name] = got
    print(f"\nErrors {errors}, failed runs {crashes}\n")
    if len(kept) < 4:
        return print("NO VERDICT: fewer than 4 machines")
    print("| figure | base | change | difference (95 % range) | same build again (95 % range) | per machine | |")
    print("|---|---|---|---|---|---|---|")
    verdicts = {}
    pct = lambda x: f"{100 * math.expm1(x):+.1f}"  # noqa: E731
    for name, field in next(iter(kept.values()))[0]["base"]:
        label, good = FIGURES[field]
        key = (name, field)
        pr, noise = [], []
        for got in kept.values():
            pr.append([math.log(r["pr"][key] / statistics.mean((r["base"][key], r["same"][key]))) for r in got])
            noise.append([math.log(r["same"][key] / r["base"][key]) for r in got])
        c, n = estimate(pr, rng), estimate(noise, rng)
        verdicts[key] = judge(c, n, good, pr)
        at = {s: statistics.median(r[s][key] for got in kept.values() for r in got) for s in SIDES}
        print(f"| {name}: {label} | {at['base']:.2f} | {at['pr']:.2f} | {pct(c[0])} % ({pct(c[1])} to {pct(c[2])}) "
              f"| {pct(n[0])} % ({pct(n[1])} to {pct(n[2])}) | {', '.join(pct(statistics.median(m)) for m in pr)} | {verdicts[key]} |")
    main_ = [verdicts[(f"write 64 B, {n} client(s)", "cpuMsPerCall")] for n in (16, 64)]
    failed = any(e["pr"] > max(e["base"], e["same"]) for e in (errors, crashes))
    worse = [f"{n}, {f}" for (n, f), v in verdicts.items() if v == "WORSE"]
    print(f"\nVERDICT: {'WORSE' if failed or 'WORSE' in main_ else 'GAIN' if 'GAIN' in main_ else 'NOT TOLD FROM NOISE'}")
    print(f"Worse figures: {'; '.join(worse) or 'none'}")


if __name__ == "__main__":
    main([Path(a) for a in sys.argv[1:]])
