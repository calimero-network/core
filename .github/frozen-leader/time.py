"""Time from freezing an app's leader to the first served call, for several builds in turn on one machine.

python3 time.py BIN ROUNDS OUT: BIN holds merod-NAME, meroctl-NAME and kv.wasm.
Then, in clusters of their own, how many requests sent in the 10 s after the freeze are refused: every
100 ms a call and two reads outside an app (the account's apps, the account itself), each sent once.
"""

import json
import os
import shutil
import statistics
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rv2  # noqa: E402
import suite  # noqa: E402

BUILDS = ["perf", "head", "fix", "fix-no-lease"]
GIVE_UP_S = 40
STREAM_S = 10


def once(bins, build, wd, after=None):
    source = build.removesuffix("-no-lease")
    merod = bins / f"merod-{build}"
    if build != source:
        merod.write_text(f'#!/bin/sh\nexec "{bins}/merod-{source}" "$@" --app-read-lease off\n')
        merod.chmod(0o755)
    rv2.MEROD, rv2.CLI = str(merod), str(bins / f"meroctl-{source}")
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    cl = rv2.Cluster(wd, base_port=7620, cluster="frozen", binary=rv2.MEROD)
    try:
        cl.start()
        alice = suite.Account(cl, "alice", 0).sign_up()
        app = alice.deploy(bins / "kv.wasm")
        alice.call(app, "set", {"key": "a", "value": "1"})
        leader, follower = suite.find_leader(cl, app)
        system = cl.health(follower).get("systemLeader")
        cl.pause(leader)
        if after:
            return {"build": build, "leader": leader, "systemLeader": system, **after(cl, alice, app, follower)}
        start, tries, first = time.monotonic(), 0, None
        while True:
            tries += 1
            try:
                alice.call(app, "set", {"key": "b", "value": "2"}, node=follower)
                answer = "200"
            except Exception as e:  # noqa: BLE001
                answer = f"{getattr(e, 'code', None) or getattr(e, 'status', '')} {type(e).__name__}: {e}"[:160]
            took = round(time.monotonic() - start, 2)
            first = first or (answer, took)
            if answer == "200" or took > GIVE_UP_S:
                break
            time.sleep(0.05)
        return {"build": build, "leader": leader, "systemLeader": system, "first": first[0], "first_s": first[1],
                "served": answer == "200", "served_s": took, "tries": tries}
    finally:
        cl.stop()


def stream(cl, alice, app, node):
    """What the requests sent in the time after the freeze are answered, by kind."""
    head = {"authorization": f"Bearer {alice.key}"}
    kinds = {
        "call": lambda i: alice.call(app, "set", {"key": f"s{i}", "value": "1"}, node=node),
        "apps": lambda i: rv2.http("GET", cl.url(node) + "apps", None, head, 30),
        "me": lambda i: rv2.http("GET", cl.url(node) + "auth/me", None, head, 30),
    }
    seen, lock = {k: {} for k in kinds}, threading.Lock()

    def send(kind, i):
        try:
            kinds[kind](i)
            answer = "200"
        except Exception as e:  # noqa: BLE001
            answer = f"{e}"[:120]
            answer = next((c for c in ("NOT_CAUGHT_UP", "UNAVAILABLE", "UNAUTHENTICATED") if c in answer), answer)
        with lock:
            seen[kind][answer] = seen[kind].get(answer, 0) + 1

    ws = []
    for i in range(STREAM_S * 10):
        for kind in kinds:
            ws.append(threading.Thread(target=send, args=(kind, i)))
            ws[-1].start()
        time.sleep(0.1)
    for w in ws:
        w.join()
    return {"stream": seen}


def main():
    bins, rounds, out = Path(sys.argv[1]).resolve(), int(sys.argv[2]), Path(sys.argv[3]).resolve()
    clock = Path("/sys/devices/system/clocksource/clocksource0/current_clocksource")
    print("clock source:", clock.read_text().strip(), "cpus:", os.cpu_count(), flush=True)
    rows = []
    for r in range(rounds):
        for i in range(len(BUILDS)):
            build = BUILDS[(r + i) % len(BUILDS)]
            row = once(bins, build, out / f"{build}-{r}")
            rows.append(row)
            print(json.dumps(row), flush=True)
    print(f"\n{'build':14} {'first call served':>18} {'first answer s':>32} {'served after s':>32}")
    for b in BUILDS:
        mine = [x for x in rows if x["build"] == b]
        ok = sum(x["first"] == "200" for x in mine)
        spread = lambda k: f"{min(x[k] for x in mine):.2f} / {statistics.median(x[k] for x in mine):.2f} / {max(x[k] for x in mine):.2f}"  # noqa: E731
        print(f"{b:14} {f'{ok} of {len(mine)}':>18} {spread('first_s'):>32} {spread('served_s'):>32}")
    streams = []
    for r in range(rounds):
        for i in range(3):
            build = BUILDS[(r + i) % 3]
            row = once(bins, build, out / f"stream-{build}-{r}", stream)
            streams.append(row)
            print(json.dumps(row), flush=True)
    for b in BUILDS[:3]:
        for kind in ("call", "apps", "me"):
            total = {}
            for x in streams:
                if x["build"] == b:
                    for answer, n in x["stream"][kind].items():
                        total[answer] = total.get(answer, 0) + n
            print(f"{b:14} {kind:6} {json.dumps(total)}")
    (out / "rows.json").write_text(json.dumps(rows + streams))


main()
