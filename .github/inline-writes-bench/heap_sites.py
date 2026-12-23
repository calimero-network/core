"""The call sites that hold the watched node's heap at each point, from heap_profile.py's dumps:
heap_sites.py OUT_DIR MEROD_WITH_SYMBOLS

A call site is the innermost frame that OUTSIDE does not match: not the allocator, a standard
library, or a container or buffer crate. Sizes are jemalloc's samples scaled as jeprof does.
"""

import collections
import json
import math
import re
import subprocess
import sys
from pathlib import Path

OUTSIDE = re.compile(
    r"^(je_|prof_|mallctl|malloc|calloc|realloc|posix_memalign|aligned_alloc|operator new|__rust|__rdl|_start|start_thread|clone"
    r"|\?\?|std::|core::|alloc::|hashbrown::|bytes::|smallvec::|indexmap::|serde_json::|serde::|ciborium|tokio::|futures"
    r"|void std::|__gnu_cxx|<(alloc|core|std|hashbrown|bytes|smallvec|indexmap|serde|serde_json|ciborium|tokio|futures)[a-z_]*::|<&?mut |<T as )")

# The same by source file: an inlined function's name comes without its module.
OUTSIDE_FILES = re.compile(
    r"/library/(alloc|core|std)/|/rustc/|/include/c\+\+/|/registry/src/[^/]+/"
    r"(bytes|hashbrown|smallvec|indexmap|serde|serde_json|serde_core|ciborium|tokio|futures)[a-z_-]*-\d")


def read(path):
    """A dump: `{stack: (objects, bytes)}`, scaled, and where the program is mapped."""
    text = path.read_text(errors="replace")
    rate = int(re.match(r"heap_v2/(\d+)", text)[1])
    body, maps = text.split("MAPPED_LIBRARIES:", 1)
    stacks = {}
    for at, objects, size in re.findall(r"^@ ([0-9a-fx ]+)\n\s+t\*: (\d+): (\d+)", body, re.M):
        objects, size = int(objects), int(size)
        if objects:
            scale = 1 / (1 - math.exp(-size / objects / rate))
            stacks[tuple(int(a, 16) for a in at.split())] = (objects * scale, size * scale)
    return stacks, maps


def base_of(maps, name):
    for ln in maps.splitlines():
        if m := re.match(rf"\s*([0-9a-f]+)-[0-9a-f]+ \S+ 0+ \S+ \d+\s+.*/{re.escape(name)}$", ln):
            return int(m[1], 16)
    raise SystemExit(f"{name} is not in the dump's mappings")


def symbols(merod, addresses):
    """Each address's frames, innermost first, with what was inlined."""
    asked = sorted(addresses)
    out = subprocess.run(["llvm-symbolizer", f"--obj={merod}", "--inlining", "--demangle", "--output-style=JSON"],
                         input="\n".join(hex(a) for a in asked), capture_output=True, text=True, check=True).stdout
    found = {}
    for ln in out.splitlines():
        got = json.loads(ln)
        found[int(got["Address"], 16)] = [
            (f"{s.get('FunctionName') or '??'} ({Path(s.get('FileName') or '?').name}:{s.get('Line', 0)})",
             bool(OUTSIDE_FILES.search(s.get("FileName") or ""))) for s in got.get("Symbol", [])]
    return found


def main():
    out, merod = Path(sys.argv[1]), sys.argv[2]
    points = json.loads((out / "points.json").read_text())
    dumps = {name: read(out / f"{row['dump']}.heap") for name, row in points.items()}
    base = base_of(next(iter(dumps.values()))[1], Path(merod).name)
    # A return address points behind its call.
    names = symbols(merod, {a - base - 1 for stacks, _ in dumps.values() for s in stacks for a in s if a > base})

    def frames(stack):
        return [f for a in stack for f in names.get(a - base - 1, [("??", True)])]

    def site(stack):
        return next((f for f, outside in frames(stack) if not outside and not OUTSIDE.match(f)), "unknown")

    sites, whole, total = {}, {}, {}
    for name, (stacks, _) in dumps.items():
        by, at = collections.Counter(), collections.Counter()
        for stack, (_, size) in stacks.items():
            by[site(stack)] += size
            at[stack] += size
        sites[name], whole[name], total[name] = by, at, sum(by.values())
    rise = {s: sites["peak"][s] - sites["before"][s] for s in {*sites["peak"], *sites["before"]}}
    top = sorted(rise, key=rise.get, reverse=True)
    grew = total["peak"] - total["before"]
    most = sorted({*whole["peak"], *whole["before"]}, key=lambda s: whole["peak"][s] - whole["before"][s], reverse=True)
    (out / "sites.json").write_text(json.dumps({
        "liveMB": {n: round(t / 1e6, 1) for n, t in total.items()},
        "residentMB": {n: r["residentMB"] for n, r in points.items()},
        "riseMB": round(grew / 1e6, 1),
        "shareOfTheFiveLargest": round(sum(max(rise[s], 0) for s in top[:5]) / grew, 3) if grew > 0 else None,
        "sites": [{"site": s, "riseMB": round(rise[s] / 1e6, 2), **{n: round(sites[n][s] / 1e6, 2) for n in sites}} for s in top[:60]],
        "stacks": [{"riseMB": round((whole["peak"][s] - whole["before"][s]) / 1e6, 2), "frames": [f for f, _ in frames(s)]} for s in most[:40]],
    }, indent=1))


if __name__ == "__main__":
    main()
