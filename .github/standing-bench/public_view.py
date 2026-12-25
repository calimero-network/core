"""public_view.py BASE CHANGE PAIRS: the time of one public view with two builds of the node's tests, taking turns."""
import os, re, statistics as st, subprocess, sys
bins, pairs = sys.argv[1:3], int(sys.argv[3])
test = ["public_views::the_time_of_one_public_view", "--exact", "--nocapture"]


def run(side, lease):
    r = subprocess.run([bins[side], *test], env={**os.environ, "ACCESS": lease}, capture_output=True, text=True, timeout=300)
    found = re.findall(r"FIGURE (\w+) (\S+) (\S+)", r.stdout)
    if r.returncode or len(found) != 2:
        sys.exit(r.stdout[-3000:] + r.stderr[-3000:])
    return {(who, f): float(v) for who, p50, p99 in found for f, v in (("p50", p50), ("p99", p99))}


print("| access lease | node | figure | base ms | branch ms | median change ms | pairs slower |\n|---|---|---|---|---|---|---|")
for lease in ("50", "0"):
    seen = []
    for n in range(pairs):
        got = {side: run(side, lease) for side in ((0, 1) if n % 2 == 0 else (1, 0))}
        seen.append(got)
    for key in seen[0][0]:
        a, b = ([g[s][key] for g in seen] for s in (0, 1))
        d = [y - x for x, y in zip(a, b)]
        print(f"| {lease} ms | {key[0]} | {key[1]} | {st.median(a):.2f} | {st.median(b):.2f} | {st.median(d):+.2f} | {sum(x > 0 for x in d)} of {pairs} |", flush=True)
