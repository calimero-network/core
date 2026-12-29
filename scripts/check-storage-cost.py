#!/usr/bin/env python3
"""Fail when the node's disk bytes per billed byte of app state rise more than 5%.

Writes each app kind's records (crates/node/benches/realistic.rs) through the log store with
its real RocksDB tuning, compacts, and compares the state column's SST bytes per billed byte
with crates/node/benches/storage-cost-baseline.json.

    scripts/check-storage-cost.py            # check against the baseline
    scripts/check-storage-cost.py --update   # measure again and rewrite the baseline
"""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "crates/node/benches/storage-cost-baseline.json"
MB = 40  # billed MB per app kind: enough to reach the bottommost level
TOLERANCE = 1.05  # the most a kind's disk per billed byte may rise


def measure() -> dict[str, float]:
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "compression.json"
        subprocess.run(
            ["cargo", "bench", "--profile", "dev", "-p", "calimero-node", "--bench", "state_compression",
             "--features", "testing", "--", "--mb", str(MB), "--out", str(out)],
            cwd=ROOT, check=True,
        )
        apps = json.loads(out.read_text())["apps"]
    return {a["app"]: round(a["compacted"]["sstBytes"] / a["billedBytes"], 4) for a in apps}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--update", action="store_true", help="rewrite the baseline from this run")
    update = parser.parse_args().update

    measured = measure()
    if update:
        BASELINE.write_text(json.dumps({"mb": MB, "diskPerBilledByte": measured}, indent=2) + "\n")
        print(f"wrote {BASELINE.relative_to(ROOT)}")
        return 0

    baseline = json.loads(BASELINE.read_text())
    if baseline["mb"] != MB:
        sys.exit(f"{BASELINE.name} was made at {baseline['mb']} MB per app, not {MB}: run with --update")
    failed = False
    print(f"{'app':8} {'baseline':>9} {'now':>9} {'change':>8}")
    for app, was in baseline["diskPerBilledByte"].items():
        now = measured[app]
        bad = now > was * TOLERANCE
        failed |= bad
        print(f"{app:8} {was:9.4f} {now:9.4f} {now / was - 1:+8.1%}{'  FAIL' if bad else ''}")
    if failed:
        sys.stdout.flush()
        print(
            f"disk per billed byte rose more than {TOLERANCE - 1:.0%}; if that is intended, "
            "run scripts/check-storage-cost.py --update and commit the baseline",
            file=sys.stderr,
        )
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
