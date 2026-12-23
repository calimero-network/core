"""What a node's limits on one append cost over loopback.

    pairs.py run BIN_DIR WHAT OUT_DIR    PAIRS pairs on this machine
    pairs.py judge RESULTS_DIR           the verdict over every machine

Three merod processes on one machine, a new cluster for each run, one app; both sides run the
same load client and app. WHAT is `change` (storage-perf's merod against the change's) or
`control` (storage-perf's against itself). The two runs of a pair follow each other, their order
turned round from pair to pair.

The rule, written before the first run and never changed after a figure was seen:
- judged: calls/s and p99 of each of the four loads, as the change of a pair in percent;
- a machine whose CPU steal averages over 2 % is dropped; at least 3 `change` machines and
  1 `control` machine must stay;
- PASS: over all pairs kept, the median change is at most 3 % worse for all eight figures, and the
  change has no more failed calls than the base;
- the 95 % interval of each median (bootstrap) is printed. A figure whose interval reaches past
  3 % worse is named UNSURE beside the verdict: the median passed, the pairs do not prove it;
- the control must pass the same rule, else the bench itself is too noisy and nothing is judged.
The size, set before this run: 160 pairs of each kind. With the spread of the earlier controls two
equal sides pass this rule in 47 of 100 runs with 20 pairs, 67 with 40 and 90 with 160. The run is
judged alone and its verdict stands; earlier runs are shown beside it.
Printed beside it and not judged: the appends the three nodes got an answer to
(`calimero_raft_append_seconds`) and their mean time.
"""

import json
import random
import re
import statistics
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PAIRS = 20
LIMIT = 3.0
LOADS = ("1 KB, 64 writers", "1 KB, 1 writer", "100 KB, 16 writers", "100 KB, 1 writer")
FIGURES = (("callsPerSecond", "calls/s", -1), ("p99Ms", "p99", 1))  # the sign of worse


def ticks():
    return [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]


def appends(c):
    """What the nodes say of the appends they got an answer to: how many and their mean time."""
    count = total = 0
    for i in c.ids:
        ask = urllib.request.Request(c.url(i) + "ops/metrics", headers={"authorization": f"Bearer {c.ops_token}"})
        text = urllib.request.urlopen(ask, timeout=10).read().decode()
        count += sum(float(x) for x in re.findall(r"^calimero_raft_append_seconds_count\S* (\S+)$", text, re.M))
        total += sum(float(x) for x in re.findall(r"^calimero_raft_append_seconds_sum\S* (\S+)$", text, re.M))
    return {"count": count, "meanMs": 1000 * total / count}


def once(bin_dir, merod, port):
    sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
    import rv2

    with tempfile.TemporaryDirectory() as d:
        c = rv2.Cluster(Path(d), base_port=port, cluster="append-limit", binary=str(bin_dir / merod))
        try:
            c.start()
            out = Path(d) / "report.json"
            subprocess.run([str(bin_dir / "append-limit"), "--url", c.url(1), "--kv", str(bin_dir / "kv.wasm"), "--out", str(out)], check=True, timeout=300)
            return json.loads(out.read_text()) | {"appends": appends(c)}
        finally:
            c.stop()


def run(bin_dir, what, out):
    other = {"change": "merod-change", "control": "merod-base"}[what]
    pairs, before = [], ticks()
    for i in range(PAIRS):
        pair = {}
        for side in ("base", "other") if i % 2 == 0 else ("other", "base"):
            pair[side] = once(bin_dir, "merod-base" if side == "base" else other, 7640)
            print(what, i, side, json.dumps(pair[side]), flush=True)
        pairs.append(pair)
    spent = [b - a for a, b in zip(before, ticks())]
    out.mkdir(parents=True, exist_ok=True)
    report = {"what": what, "stealPercent": 100 * spent[7] / sum(spent), "pairs": pairs}
    (out / "report.json").write_text(json.dumps(report))


def judged(reports):
    """`(lines, passes)` of the pairs of one kind."""
    pairs = [p for r in reports for p in r["pairs"]]
    rng = random.Random(1)
    lines, passes = [], True
    for load in LOADS:
        for key, name, worse in FIGURES:
            d = [100 * (p["other"][load][key] / p["base"][load][key] - 1) for p in pairs]
            mid = statistics.median(d)
            boots = sorted(statistics.median(rng.choices(d, k=len(d))) for _ in range(2000))
            lo, hi = boots[50], boots[1949]
            ok = mid * worse <= LIMIT
            unsure = ok and max(lo * worse, hi * worse) > LIMIT
            passes &= ok
            base = statistics.median(p["base"][load][key] for p in pairs)
            mark = "WORSE" if not ok else "UNSURE" if unsure else ""
            lines.append(f"| {load}: {name} | {base:.1f} | {mid:+.1f} % | {lo:+.1f} to {hi:+.1f} % | {mark} |")
    errors = {s: sum(p[s][x]["errors"] for p in pairs for x in LOADS) for s in ("base", "other")}
    passes &= errors["other"] <= errors["base"]
    for key, name in (("count", "Appends answered"), ("meanMs", "Mean append, ms")):
        was, now = (statistics.mean(p[s]["appends"][key] for p in pairs) for s in ("base", "other"))
        lines.append(f"\n{name}, mean of the runs: base {was:.2f}, other {now:.2f}.")
    lines.append(f"\nFailed calls: base {errors['base']}, other {errors['other']}. Pairs: {len(pairs)}.\n")
    return lines, passes


def verdict(reports):
    kept = [r for r in reports if r["stealPercent"] <= 2]
    print(f"{len(kept)} of {len(reports)} machines kept (CPU steal at most 2 %).\n")
    passed = {}
    for what, least in (("control", 1), ("change", 3)):
        mine = [r for r in kept if r["what"] == what]
        if len(mine) < least:
            print(f"### {what}: too few machines")
            passed[what] = None
            continue
        lines, passed[what] = judged(mine)
        print(f"### {what}\n\n| figure | base (median) | median change | 95 % interval | |\n|---|---|---|---|---|")
        print("\n".join(lines))
    if not passed["control"] or passed["change"] is None:
        return "NO VERDICT"
    return "PASS" if passed["change"] else "FAIL"


def demo():
    """The rule on made-up pairs: equal sides pass, 5 % slower fails, a noisy control judges nothing."""
    def report(what, factor):
        side = lambda f: {x: {"callsPerSecond": 100 * f, "p99Ms": 10 / f, "errors": 0} for x in LOADS} | {"appends": {"count": 1, "meanMs": 1}}
        return {"what": what, "stealPercent": 0, "pairs": [{"base": side(1), "other": side(factor)} for _ in range(10)]}
    for control, change, want in ((1, 1, "PASS"), (1, 0.98, "PASS"), (1, 0.95, "FAIL"), (0.9, 1, "NO VERDICT")):
        got = verdict([report("control", control)] + [report("change", change)] * 3)
        assert got == want, (control, change, got)


if __name__ == "__main__":
    if sys.argv[1] == "run":
        run(Path(sys.argv[2]).resolve(), sys.argv[3], Path(sys.argv[4]))
    elif sys.argv[1] == "judge":
        print("\n**" + verdict([json.loads(f.read_text()) for f in sorted(Path(sys.argv[2]).glob("*/report.json"))]) + "**")
    else:
        demo()
