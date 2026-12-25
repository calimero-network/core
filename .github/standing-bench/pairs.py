"""Two builds of merod under the same load, in pairs on one machine.

    pairs.py run BIN_DIR WHAT CASE LEASE_MS PAIRS SECS OUT_DIR
    pairs.py judge RESULTS_DIR
    pairs.py pool LOAD LEASE_MS CLOCK RESULTS_DIR...
    pairs.py demo

Each run prints the machine's clock source and, before and after the load, how many organization and
session groups the nodes led and how many of those held the read lease (`show-leases.py`).
A pair counts only when that is as the clock calls for: on `tsc` every led group of the branch is
leased, on another clock none, and never one of the base. In the case `kill` only the state before
the load counts: a node that is gone reports no clock, so the groups it votes in take no lease.
In the cases `timers1` and `timersN` up to 1,000 groups are made after the first look, and a group takes
its setting a little after it is made: at the second look 95 % of the led ones must be leased.
WHAT is `change` (the base's merod against the branch's), `wait` (the branch's with a gate wait of 2 s
against that of 5 s) or `control` (the base's against itself).
A run is a new cluster of its own. The two runs of a pair follow each other, in turned order from
pair to pair. Both sides run the same load client and app.

The rule for the cases `calls` and `clients`, fixed before the first run: over the pairs, the median change is at
most 3 % worse for calls/s and for CPU per call, and at most 10 % worse for p99. Every worse figure
is printed, inside the rule or not. A machine whose CPU steal averages over 2 % is left out. The
control says how far two equal sides are apart; where it breaks the rule, there is no verdict. The other cases have no rule: their figures are shown.
The case `calls` holds every load of `clients`, and its verdict is given for each load on its own too.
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
ROUNDS = (("rounds", "asked of the system group"), ("orgRounds", "asked of the organization's group"),
          ("systemVoted", "run with the system group's voters"), ("orgVoted", "run with the organization's voters"),
          ("sessionVoted", "run with the session groups' voters"))
SHOWN = (("p50", "p50 ms"), *((key, f"rounds {name}, per call") for key, name in ROUNDS))
TIMERS = (("lateP50Ms", "late, p50 ms"), ("lateP99Ms", "late, p99 ms"), ("cores", "CPU cores, all nodes"),
          ("p50", "calls beside them, p50 ms"), ("p99", "calls beside them, p99 ms"),
          *((key, f"rounds {name}, per second") for key, name in ROUNDS))


def ticks():
    return [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]


def clock():
    return Path("/sys/devices/system/clocksource/clocksource0/current_clocksource").read_text().strip()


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
        pair = {"what": what}
        for side in ("base", "other") if i % 2 == 0 else ("other", "base"):
            pair[side] = once(bin_dir, base if side == "base" else other, case, lease, secs, 7640)
            print(what, case, lease, i, side, clock(), json.dumps(pair[side]), flush=True)
        kept.append(pair)
        spent = [b - a for a, b in zip(before, ticks())]
        report = {"clock": clock(), "what": what, "case": case, "lease": lease, "steal": 100 * spent[7] / sum(spent), "pairs": kept}
        (out / "report.json").write_text(json.dumps(report))


def middle(changes):
    rng = random.Random(1)
    boots = sorted(statistics.median(rng.choices(changes, k=len(changes))) for _ in range(2000))
    return statistics.median(changes), boots[50], boots[1949]


def counts(pair, source):
    """Whether the organizations' and session groups held the lease as `source` calls for."""
    def held(side, want):
        whens = ("before",) if pair[side]["case"] == "kill" else ("before", "after")
        seen = [pair[side]["readLease"][when] for when in whens]
        if want and pair[side]["case"].startswith("timers"):
            return all(s["led"] > 0 for s in seen) and seen[0]["leased"] == seen[0]["led"] and seen[1]["leased"] >= 0.95 * seen[1]["led"]
        return all(s["led"] > 0 and s["leased"] == (s["led"] if want else 0) for s in seen)
    return held("base", False) and held("other", source == "tsc" and pair["what"] == "change")


def timers(pairs):
    lines = []
    for key, figure in TIMERS:
        both = [(p["base"]["rows"][key], p["other"]["rows"][key]) for p in pairs]
        was, now = (statistics.median(side) for side in zip(*both))
        change = "| |"
        if key in ("lateP50Ms", "lateP99Ms", "cores", "p50", "p99"):
            mid, lo, hi = middle([100 * (o / b - 1) for b, o in both])
            change = f"{mid:+.1f} % | {lo:+.1f} to {hi:+.1f} % |"
        lines.append(f"| {figure} | {was:.2f} | {now:.2f} | {change}")
    return lines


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
    kind_of = lambda r: (r["case"], str(r["lease"]), r["what"], r.get("clock", ""))
    kinds = sorted({kind_of(r) for r in reports})
    results = {}
    for kind in kinds:
        mine = [r for r in reports if kind_of(r) == kind]
        kept = [r for r in mine if r["steal"] <= 2]
        pairs = [p for r in kept for p in r["pairs"]]
        case, lease, what, source = kind
        if case != "stuck":
            for p in pairs:
                told = [[p[side]["readLease"][w] for w in ("before", "after")] for side in ("base", "other")]
                print(f"- leases of the base, of the branch: `{json.dumps(told)}`{'' if counts(p, source) else ' NOT COUNTED'}")
            pairs = [p for p in pairs if counts(p, source)]
        print(f"\n### {case}, lease {lease} ms, {what}, clock {source}: {len(pairs)} pairs, {len(kept)} of {len(mine)} machines kept\n")
        if not pairs:
            continue
        if case.startswith("timers"):
            print("| figure | base | branch | median change | 95 % interval |\n|---|---|---|---|---|")
            print("\n".join(timers(pairs)))
            continue
        if case not in ("calls", "clients"):
            for side in ("base", "other"):
                for p in pairs:
                    print(f"- {side}: `{json.dumps(p[side]['rows'])}`")
            continue
        lines, results[kind] = judged(pairs)
        for name in [r["name"] for r in pairs[0]["base"]["rows"]]:
            only = [{side: {"rows": [x for x in p[side]["rows"] if x["name"] == name]} for side in ("base", "other")} for p in pairs]
            print(f"- {name}: {'inside' if judged(only)[1] else 'breaks'} the rule")
        print()
        print("| load | figure | base | branch | median change | 95 % interval | |\n|---|---|---|---|---|---|---|")
        print("\n".join(lines))
        print(f"\n{'inside' if results[kind] else 'breaks'} the rule")
    for (case, lease, what, source), passes in results.items():
        if what != "control":
            sane = results.get((case, lease, "control", source))
            told = "no verdict: no control" if sane is None else "no verdict: the control breaks the rule" if not sane else "PASS" if passes else "FAIL"
            print(f"\n**{case}, {what}, clock {source}: {told}**")
    return results


def pool(name, lease, source, dirs):
    """The counted pairs of every run of one load together, by the figures of the rule."""
    reports = [json.loads(f.read_text()) for d in dirs for f in sorted(Path(d).glob("*/report.json"))]
    print(f"\n### {name}, access {lease} ms, clock {source}, the runs pooled\n")
    print("| load | figure | base | branch | median change | 95 % interval | |\n|---|---|---|---|---|---|---|")
    for what in ("change", "control"):
        mine = [r for r in reports if (r["case"], str(r["lease"]), r["what"], r["clock"]) == ("clients", lease, what, source) and r["steal"] <= 2]
        pairs = [p for r in mine for p in r["pairs"] if counts(p, source)]
        only = [{side: {"rows": [x for x in p[side]["rows"] if x["name"] == name]} for side in ("base", "other")} for p in pairs]
        lines, passes = judged(only)
        print("\n".join(f"| {what}, {len(only)} pairs {line}" for line in lines if any(f[1] in line for f in FIGURES)))
        print(f"| {what}: {'inside' if passes else 'breaks'} the rule | | | | | | |")


def demo():
    """The rule on made-up pairs: equal sides pass, 5 % fewer calls fail."""
    side = lambda f: {"rows": [{"name": "w", "rate": 100 * f, "cpuMs": 1, "p99": 5, "p50": 2, "errors": 0, **{key: 1 for key, _ in ROUNDS}}]}
    held = lambda n, case="clients", after=None: {"case": case, "readLease": {
        "before": {"led": 5, "leased": n}, "after": {"led": 5, "leased": n if after is None else after}}}
    killed = {"what": "change", "base": held(0, "kill"), "other": held(5, "kill", 0)}
    assert counts(killed, "tsc") and not counts({**killed, "other": held(5, "clients", 0)}, "tsc")
    pair = lambda base, other, what="change": {"what": what, "base": held(base), "other": held(other)}
    assert counts(pair(0, 5), "tsc") and not counts(pair(0, 4), "tsc") and not counts(pair(5, 5), "tsc")
    assert counts(pair(0, 0), "other") and not counts(pair(0, 5), "other") and counts(pair(0, 0, "control"), "tsc")
    late = {"what": "change", "base": held(0, "timersN"), "other": held(5, "timersN")}
    late["other"]["readLease"]["after"] = {"led": 1000, "leased": 960}
    assert counts(late, "tsc")
    late["other"]["readLease"]["after"]["leased"] = 940
    assert not counts(late, "tsc")
    for factor, want in ((1, True), (0.98, True), (0.95, False)):
        leased = {"base": {**held(0, "calls"), **side(1)}, "other": {**held(5, "calls"), **side(factor)}}
        report = {"what": "change", "case": "calls", "lease": 50, "clock": "tsc", "steal": 0, "pairs": [{"what": "change", **leased}] * 5}
        assert verdict([report]) == {("calls", "50", "change", "tsc"): want}, factor


if __name__ == "__main__":
    if sys.argv[1] == "run":
        b, what, case, lease, pairs, secs, out = sys.argv[2:]
        run(Path(b).resolve(), what, case, lease, int(pairs), float(secs), Path(out))
    elif sys.argv[1] == "judge":
        verdict([json.loads(f.read_text()) for f in sorted(Path(sys.argv[2]).glob("*/report.json"))])
    elif sys.argv[1] == "pool":
        pool(*sys.argv[2:5], sys.argv[5:])
    else:
        demo()
