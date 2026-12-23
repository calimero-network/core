"""Judges test/rc48-candidate against the release 1.0.0-rc.47: judge.py RESULTS_DIR

The rule, written before the run. `old-again` is rc.47 once more and goes through the same rule: what it
"finds" is noise. Every run that failed, or that a machine lacks, is named; none is repeated.

STORAGE. A cluster's copies are the bytes in its nodes' files, less what they held while the app was empty, over the
app's billed bytes (`calimero_app_state_bytes`). What the disk reserves past the files is given apart. The plan counts 10.5 copies before with the write-ahead log, and 4.6 at this
stage without it (its size is fixed per node, not per stored byte).
- 4.6 IS REACHED when the new side's settled copies are at most 4.6 on the median machine, in the `large` case at its
  `steady` point. Settled: the write-ahead log is left out, but what it holds is written into the tables first, so
  nothing hides in it. The other cases are given and judged by the same number, each by itself.
- The same is said of the plan's own count: rows as they are before RocksDB compresses them (state, history, log),
  and snapshot files as they are.
- A part is OVER when it is more than the plan's for this stage, for the cluster: state 3.0, history 0.3, log 0.15,
  snapshot files 1.1.
- A case is better or worse when copies with the write-ahead log differ by over 5 % on every machine, in one direction.

SPEED. A load's change on a machine is the median over the rounds of new against old in the same round. It is BETTER
or WORSE when on at least 3 of the 4 machines of a disk (a) the change is over the limit, (b) at least 4 of 5 rounds
agree with it, and (c) it is larger than old-again's change on that machine. It is SAME when the median machine's
change is within the limit, else UNCLEAR. Limits: 5 % for calls a second and CPU per call, 10 % for p50 and p99. A
figure whose old-again is itself better or worse by (a) and (b) on 3 machines is TOO NOISY. A load needs 4 counted
rounds on 3 machines, else NOT VALID; a round counts when both sides ran it with at most one failed call in 1,000.

MOVE. Better or worse when, over the machines, the median move's time differs by over 20 % and all machines agree;
p99 of the writes during moves the same way. Failed writes are given as they are: more of them on the new side is worse.
"""

import json
import statistics
import sys
from pathlib import Path

median = statistics.median
MACHINES, ROUNDS = 4, 5
FIGURES = {"callsPerSecond": (5, 1, "calls/s"), "p50Ms": (10, -1, "p50, ms"), "p99Ms": (10, -1, "p99, ms"), "cpuUsPerCall": (5, -1, "CPU us/call")}
PLAN = {"state": 3.0, "history": 0.3, "log": 0.15, "snapshot files": 1.1}


def percent(a, b):
    return 100 * (a / b - 1) if b else 0.0


def load(path):
    return json.loads(path.read_text()) if path.exists() else {"failed": "no result"}


def row(*cells):
    print("| " + " | ".join(map(str, cells)) + " |")


def table(*head):
    print()
    row(*head)
    row(*["---"] * len(head))


# ---- speed


def pairs(machine, name, figure, side, base="old"):
    out = []
    for turn in range(1, ROUNDS + 1):
        a, b = (load(machine / f"{s}-{turn}.json").get("loads", {}).get(name) for s in (side, base))
        if a and b and all(x["calls"] and x["errors"] <= x["calls"] / 1000 and x.get(figure) for x in (a, b)):
            out.append((a[figure], b[figure]))
    return out


def moved(ps, limit):
    """-1, 0 or 1: where the machine's change goes by (a) and (b), and the change."""
    each = [percent(a, b) for a, b in ps]
    c = median(each)
    agree = sum((x > 0) == (c > 0) for x in each)
    return (0 if abs(c) <= limit or agree < 4 else 1 if c > 0 else -1), c


def verdict(machines, name, figure, side="new", base="old", control="old-again"):
    limit, good, _ = FIGURES[figure]
    new = [pairs(m, name, figure, side, base) for m in machines]
    again = [pairs(m, name, figure, control, base) for m in machines]
    counted = [i for i, (n, o) in enumerate(zip(new, again)) if len(n) >= 4 and len(o) >= 4]
    if len(counted) < 3:
        return "NOT VALID", [], []
    n, o = [moved(new[i], limit) for i in counted], [moved(again[i], limit) for i in counted]
    changes, noise = [c for _, c in n], [c for _, c in o]
    if any(sum(d == way for d, _ in o) >= 3 for way in (1, -1)):
        return "TOO NOISY", changes, noise
    for way in (1, -1):
        if sum(d == way and abs(c) > abs(x) for (d, c), x in zip(n, noise)) >= 3:
            return ("better" if way == good else "WORSE"), changes, noise
    return ("same" if abs(median(changes)) <= limit else "unclear"), changes, noise


def speed(root, disk):
    machines = sorted(root.glob(f"speed-{disk}-*"))
    if not machines:
        return
    print(f"\n### Speed, {disk} disk ({len(machines)} machines)")
    short = [f"{m.name} {s}-{t}" for m in machines for s in ("old", "new", "old-again") for t in range(1, ROUNDS + 1)
             if "failed" in load(m / f"{s}-{t}.json")]
    print(f"\nRuns that failed or are missing: {short or 'none'}")
    names = next((list(r["loads"]) for m in machines for f in sorted(m.glob("*.json")) if "loads" in (r := load(f))), [])
    table("load", "figure", "rc.47", "candidate", "change, each machine", "rc.47 against itself", "verdict", "rounds counted", "failed calls, old/new")
    for name in names:
        for figure, (_, _, label) in FIGURES.items():
            all_pairs = [p for m in machines for p in pairs(m, name, figure, "new")]
            if not all_pairs:
                continue
            v, changes, noise = verdict(machines, name, figure)
            failed = [sum(load(m / f"{s}-{t}.json").get("loads", {}).get(name, {}).get("errors", 0) for m in machines for t in range(1, ROUNDS + 1)) for s in ("old", "new")]
            show = [f"{median(x):.0f}" if median(x) >= 100 else f"{median(x):.2f}" for x in ([b for _, b in all_pairs], [a for a, _ in all_pairs])]
            row(name, label, *show, ", ".join(f"{c:+.1f} %" for c in changes), ", ".join(f"{c:+.1f} %" for c in noise), v,
                f"{len(all_pairs)} of {len(machines) * ROUNDS}", f"{failed[0]}/{failed[1]}")


# ---- storage


def copies(run, point):
    """Every part of the cluster's disk over the billed bytes."""
    billed, point = run["billed"], run["points"][point]
    files = {k: sum(n[k] for n in point["files"]) / billed for k in point["files"][0]}
    rows = {k: sum(n[k] for n in point["rows"]) / billed for k in ("state", "history", "log")}
    reserved = files.pop("reserved")
    total = sum(files.values())
    settled = sum(n["flushed"] for n in point["rows"]) / billed + files["snapshot files"] + files["other"]
    return {"disk": total, "settled": settled, "reserved": reserved, **files, **rows, "plan": sum(rows.values()) + files["snapshot files"]}


def storage(root, case):
    machines = sorted(root.glob(f"{case}-*"))
    if not machines:
        return
    sides = [s for s in ("old", "new", "old-again", "new-one-copy") if any((m / f"{s}-1.json").exists() for m in machines)]
    runs = {s: [load(m / f"{s}-1.json") for m in machines] for s in sides}
    print(f"\n### Storage, {case} ({len(machines)} machines)")
    print(f"\nRuns that failed or are missing: {[f'{m.name} {s}: ' + r['failed'][:200] for s in sides for m, r in zip(machines, runs[s]) if 'failed' in r] or 'none'}")
    table("point", "side", "billed MB", "**copies on disk**", "**settled, without the WAL**", "on disk per replica", "settled per replica", "tables", "WAL", "snapshot files", "other", "(reserved)",
          "rows: state", "history", "log", "**plan's count**", "copies on disk, each machine")
    cells = {}
    for point in ("right after", "75 s later", "steady"):
        for s in sides:
            got = [copies(r, point) for r in runs[s] if "billed" in r]
            if not got:
                continue
            m = {k: median([g[k] for g in got]) for k in got[0]}
            cells[point, s] = m
            billed = median([r["billed"] for r in runs[s] if "billed" in r]) / 1e6
            nodes = 1 if s == "new-one-copy" else 3
            row(point, s, f"{billed:.1f}", f"**{m['disk']:.2f}**", f"**{m['settled']:.2f}**", f"{m['disk'] / nodes:.2f}", f"{m['settled'] / nodes:.2f}",
                *(f"{m[k]:.2f}" for k in ("tables", "write-ahead log", "snapshot files", "other", "reserved", "state", "history", "log")),
                f"**{m['plan']:.2f}**", ", ".join(f"{g['disk']:.2f}" for g in got))
    if ("steady", "new") not in cells or ("steady", "old") not in cells:
        print("\n**NOT VALID**: a side has no steady point")
        return
    new, old = cells["steady", "new"], cells["steady", "old"]
    both = [(a, b) for a, b in zip(runs["new"], runs["old"]) if "billed" in a and "billed" in b]
    each = [percent(copies(a, "steady")["disk"], copies(b, "steady")["disk"]) for a, b in both]
    way = "better" if each and all(c < -5 for c in each) else "WORSE" if each and all(c > 5 for c in each) else "no clear difference"
    print(f"\n- Steady, copies on disk against rc.47: {', '.join(f'{c:+.1f} %' for c in each)}: **{way}**")
    print(f"- 4.6 copies on disk, settled: **{'reached' if new['settled'] <= 4.6 else 'NOT reached'}** ({new['settled']:.2f}; rc.47 {old['settled']:.2f})")
    over = [f"{k} {new[k]:.2f} against {v}" for k, v in PLAN.items() if new[k] > v + 0.005]
    print(f"- 4.6 by the plan's count: **{'reached' if new['plan'] <= 4.6 else 'NOT reached'}** ({new['plan']:.2f}; rc.47 {old['plan']:.2f}); parts over the plan: {over or 'none'}")


# ---- moves


def moves(root):
    machines = sorted(root.glob("move-*"))
    if not machines:
        return
    print(f"\n### Moving a 1 GB app under 100 writes a second ({len(machines)} machines)")
    table("machine", "side", "moves that ended", "each, s", "refused and asked again", "failed writes: before, during, after", "p99 ms: before, during, after", "slowest ms during", "run")
    kept = {}
    for m in machines:
        for s in ("old", "new"):
            r = load(m / f"{s}-1.json")
            ms = r.get("moves", [])
            phase = lambda f, w: [x[w][f] for x in ms if w in x and x[w][f] is not None]  # noqa: E731
            mid = lambda v: f"{median(v):.0f}" if v else "-"  # noqa: E731
            row(m.name, s, f"{sum(x['done'] for x in ms)} of 4", ", ".join(f"{x['secs']:.0f}{'' if x['done'] else ' (not done)'}" for x in ms),
                sum(len(x["refused"]) for x in ms), ", ".join(str(sum(phase("errors", w))) for w in ("before", "during", "after")),
                ", ".join(mid(phase("p99Ms", w)) for w in ("before", "during", "after")), f"{max(phase('maxMs', 'during'), default=0):.0f}", r.get("failed", "ended")[:200])
            if ms and all(x["done"] for x in ms) and len(ms) == 4:
                kept[m.name, s] = median([x["secs"] for x in ms]), median(phase("p99Ms", "during"))
    for at, what in ((0, "time of a move"), (1, "p99 of the writes during moves")):
        each = [percent(kept[m.name, "new"][at], kept[m.name, "old"][at]) for m in machines if (m.name, "new") in kept and (m.name, "old") in kept]
        if len(each) < 2:
            print(f"\n- {what}: **NOT VALID**, both sides ended their moves on {len(each)} machines")
            continue
        way = "better" if all(c < 0 for c in each) and median(each) < -20 else "WORSE" if all(c > 0 for c in each) and median(each) > 20 else "no clear difference"
        print(f"\n- {what}: {', '.join(f'{c:+.0f} %' for c in each)}: **{way}**")


if __name__ == "__main__":
    results = Path(sys.argv[1])
    for case in ("large", "small", "burst", "idle"):
        storage(results, case)
    for disk in ("fast", "slow"):
        speed(results, disk)
    moves(results)
