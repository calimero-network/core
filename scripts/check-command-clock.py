#!/usr/bin/env python3
"""A logged `SystemCmd` takes its time from `command_time(node)`, never the wall clock.

Every replica judges a command by the time it carries (waits, expiries, rate windows), so the
node stamps it from one helper (`crates/node/src/api.rs`). That keeps a move to a
deterministic clock to one place and lets a test move every stamp with `Node::advance_clock`.

REFUSED in a `SystemCmd::Name { .. }` literal in node code:

  * `now_secs`, `now_ms`, `update_now`, `SystemTime` or `UNIX_EPOCH` inside the literal;
  * a field `at`, `now` or `*_at` filled from a local that the enclosing function last set
    from `now_secs()`.

A command that stays on the wall clock for a reason goes in the allow file, one line each:
`<file> | <CommandName> | <why>`. An entry that matches nothing is reported.

Usage: python3 scripts/check-command-clock.py
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1] / "crates" / "node" / "src"
ALLOWLIST = Path(__file__).resolve().parent / "check-command-clock.allow"

SKIP = re.compile(r"/tests?/|_test\.rs|/tests\.rs|/testing\.rs")  # matched on the path under the repo root
TEST_MODULE = re.compile(r"^[ \t]*#\[cfg\(test\)\]\s*\n\s*(?:pub(?:\([\w:]+\))?\s+)?mod \w+\s*\{", re.M)
COMMAND = re.compile(r"SystemCmd::(\w+)\s*\{")
WALL = re.compile(r"\b(now_secs|now_ms|update_now|SystemTime|UNIX_EPOCH)\b")
TIME_FIELD = re.compile(r"(?:^|[,{\s])((?:at|now|\w+_at))\s*(?::\s*([A-Za-z_]\w*)\s*(?=[,}\n])|(?=[,}\n]))")
FN = re.compile(r"\bfn\s+\w+")
LET_WALL = r"let\s+{name}\s*(?::\s*u64\s*)?=[^;]*\bnow_secs\(\)"


def strip_tests(text: str) -> str:
    """Blank `#[cfg(test)] mod` bodies, keeping offsets."""
    out = text
    for m in TEST_MODULE.finditer(text):
        depth, i = 1, m.end()
        while depth and i < len(text):
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            i += 1
        out = out[: m.start()] + re.sub(r"[^\n]", " ", out[m.start() : i]) + out[i:]
    return out


def block_end(text: str, start: int) -> int:
    depth, i = 1, start
    while depth and i < len(text):
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        i += 1
    return i


def wall_local(text: str, name: str, block_start: int) -> bool:
    """Whether `name`'s last `let` in the enclosing function is a `now_secs()` call."""
    fns = list(FN.finditer(text, 0, block_start))
    scope = text[fns[-1].start() : block_start] if fns else ""
    lets = list(re.finditer(r"let\s+" + name + r"\b[^;]*;", scope))
    return bool(lets) and bool(re.search(LET_WALL.format(name=name), lets[-1].group(0)))


def findings(text: str) -> list[tuple[str, int, str]]:
    text = strip_tests(text)
    found = []
    for m in COMMAND.finditer(text):
        body = text[m.end() : block_end(text, m.end())]
        line = text.count("\n", 0, m.start()) + 1
        if WALL.search(body):
            found.append((m[1], line, "reads the wall clock"))
        for field, value in TIME_FIELD.findall(body):
            name = value or field
            if wall_local(text, name, m.start()):
                found.append((m[1], line, f"`{field}` is `{name}`, set from now_secs()"))
    return found


def allowed() -> set[tuple[str, str]]:
    pairs = set()
    for raw in ALLOWLIST.read_text().splitlines():
        if raw.strip() and not raw.lstrip().startswith("#"):
            file, cmd, _why = (p.strip() for p in raw.split("|", 2))
            pairs.add((file, cmd))
    return pairs


def main() -> int:
    allow, used, bad = allowed(), set(), []
    scanned = 0
    for path in sorted(ROOT.rglob("*.rs")):
        rel = path.relative_to(ROOT.parents[2]).as_posix()
        if SKIP.search("/" + rel):
            continue
        scanned += 1
        for cmd, line, why in findings(path.read_text()):
            if (rel, cmd) in allow:
                used.add((rel, cmd))
            else:
                bad.append(f"{rel}:{line}: SystemCmd::{cmd} {why}; use command_time(node)")
    if not scanned:
        bad.append(f"no source files scanned under {ROOT}")
    bad += [f"{f} | {c}: allow entry matches nothing" for f, c in sorted(allow - used)]
    print("\n".join(bad))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
