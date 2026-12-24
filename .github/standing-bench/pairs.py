"""Two builds of merod under the same load, in pairs on one machine.

    pairs.py run BIN_DIR WHAT CASE LEASE_MS PAIRS SECS OUT_DIR
    pairs.py judge RESULTS_DIR
    pairs.py demo

WHAT is `change` (the base's merod against the branch's), `wait` (the branch's with a gate wait of 2 s
against that of 5 s) or `control` (the base's against itself).
A run is a new cluster of its own. The two runs of a pair follow each other, in turned order from
pair to pair. Both sides run the same load client and app.

The rule for the case `calls`, fixed before the first run: over the pairs, the median change is at
most 3 % worse for calls/s and for CPU per call, and at most 10 % worse for p99. Every worse figure
is printed, inside the rule or not. A machine whose CPU steal averages over 2 % is left out. The
control says how far two equal sides are apart. The other cases have no rule: their figures are shown.
"""

import json
import random
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

# Key, name, the sign of worse, the most percent worse that passes.
FIGURES = (("rate", "calls/s", -1, 3), ("cpuMs", "CPU ms per call", 1, 3), ("p99", "p99 ms", 1, 10))
SHOWN = (("p50", "p50 ms"), ("rounds", "system group rounds per call"))


def ticks():
    return [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]


def once(bin_dir, merod, case, lease, secs, port):
    wasm = "kv10.wasm" if case.startswith("timers") else "kv.wasm"
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "out.json"
        args = [bin_dir / "standing-bench", bin_dir / merod, bin_dir / wasm, d, port, secs, out, lease, case]
        done = subprocess.run([str(a) for a in args], timeout=1500)
        if done.returncode:
            for log in sorted(Path(d).glob("node*.log")):
                print(log.name, log.read_text(errors="replace")[-3000:], flush=True)
            raise SystemExit(f"{merod} {case}: exit {done.returncode}")
        return json.loads(out.read_text())


def run(bin_dir, what, case, lease, pairs, secs, out):
    base, other = {"change": ("merod-base", "merod-change"), "wait": ("merod-short", "merod-change"),
                   "control": ("merod-base", "merod-base")}[what]
    out.mkdir(parents=True, exist_ok=True)
    kept, before = [], ticks()
    for i in range(pairs):
        pair = {}
        for side in ("base", "other") if i % 2 == 0 else ("other", "base"):
            pair[side] = once(bin_dir, base if side == "base" else other, case, lease, secs, 7640)
            print(what, case, lease, i, side, json.dumps(pair[side]), flush=True)
        kept.append(pair)
        spent = [b - a for a, b in zip(before, ticks())]
        report = {"what": what, "case": case, "lease": lease, "steal": 100 * spent[7] / sum(spent), "pairs": kept}
        (out / "report.json").write_text(json.dumps(report))


def middle(changes):
    rng = random.Random(1)
    boots = sorted(statistics.median(rng.choices(changes, k=len(changes))) for _ in range(2000))
    return statistics.median(changes), boots[50], boots[1949]


def judged(pairs):
    lines, passes = [], True
    names = [r["name"] for r in pairs[0]["base"]["rows"]]
    row = lambda run, name: next(r for r in run["rows"] if r["name"] == name)
    for name in names:
        both = [(row(p["base"], name), row(p["other"], name)) for p in pairs]
        for key, figure, worse, limit in FIGURES:
            mid, lo, hi = middle([100 * (o[key] / b[key] - 1) for b, o in both])
            ok = mid * worse <= limit
            passes &= ok
            mark = "FAIL" if not ok else "worse" if mid * worse > 0 else ""
            was, now = (statistics.median(x[key] for x in side) for side in zip(*both))
            lines.append(f"| {name} | {figure} | {was:.2f} | {now:.2f} | {mid:+.1f} % | {lo:+.1f} to {hi:+.1f} % | {mark} |")
        for key, figure in SHOWN:
            was, now = (statistics.median(x[key] for x in side) for side in zip(*both))
            lines.append(f"| {name} | {figure} | {was:.2f} | {now:.2f} | | | |")
        errors = [sum(x["errors"] for x in side) for side in zip(*both)]
        if any(errors):
            lines.append(f"| {name} | failed calls | {errors[0]} | {errors[1]} | | | |")
    return lines, passes


def verdict(reports):
    kinds = sorted({(r["case"], str(r["lease"]), r["what"]) for r in reports})
    results = {}
    for kind in kinds:
        mine = [r for r in reports if (r["case"], str(r["lease"]), r["what"]) == kind]
        kept = [r for r in mine if r["steal"] <= 2]
        pairs = [p for r in kept for p in r["pairs"]]
        case, lease, what = kind
        print(f"\n### {case}, lease {lease} ms, {what}: {len(pairs)} pairs, {len(kept)} of {len(mine)} machines kept\n")
        if not pairs:
            continue
        if case != "calls":
            for side in ("base", "other"):
                for p in pairs:
                    print(f"- {side}: `{json.dumps(p[side]['rows'])}`")
            continue
        lines, results[kind] = judged(pairs)
        print("| load | figure | base | branch | median change | 95 % interval | |\n|---|---|---|---|---|---|---|")
        print("\n".join(lines))
        print(f"\n**{'PASS' if results[kind] else 'FAIL'}**")
    return results


def demo():
    """The rule on made-up pairs: equal sides pass, 5 % fewer calls fail."""
    side = lambda f: {"rows": [{"name": "w", "rate": 100 * f, "cpuMs": 1, "p99": 5, "p50": 2, "rounds": 1, "errors": 0}]}
    for factor, want in ((1, True), (0.98, True), (0.95, False)):
        report = {"what": "change", "case": "calls", "lease": 50, "steal": 0, "pairs": [{"base": side(1), "other": side(factor)}] * 5}
        assert verdict([report]) == {("calls", "50", "change"): want}, factor


if __name__ == "__main__":
    if sys.argv[1] == "run":
        b, what, case, lease, pairs, secs, out = sys.argv[2:]
        run(Path(b).resolve(), what, case, lease, int(pairs), float(secs), Path(out))
    elif sys.argv[1] == "judge":
        verdict([json.loads(f.read_text()) for f in sorted(Path(sys.argv[2]).glob("*/report.json"))])
    else:
        demo()
