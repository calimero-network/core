#!/usr/bin/env python3
"""Tests for check-command-clock.py: a logged command is stamped from `command_time`.

    python3 scripts/tests/check-command-clock-test.py
"""

import contextlib
import importlib.util
import io
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "check-command-clock.py"
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("check_command_clock", SCRIPT)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

FLAGGED = [
    ("a field filled inline", "fn f() { w(&SystemCmd::PutBundle { at: now_secs(), size }); }"),
    ("a qualified call", "fn f() { w(&SystemCmd::PutBundle { at: crate::types::now_secs() }); }"),
    ("a shorthand local", "fn f() {\n    let at = now_secs();\n    w(&SystemCmd::OfferDeployment {\n        at,\n    });\n}"),
    ("a renamed local", "fn f() {\n    let t = now_secs();\n    w(&SystemCmd::X {\n        created_at: t,\n    });\n}"),
    ("a local with a type", "fn f() {\n    let now: u64 = now_secs();\n    w(&SystemCmd::X { now });\n}"),
    ("a removed update clock", "fn f() { w(&SystemCmd::X { at: update_now() }); }"),
    ("a raw wall read", "fn f() { w(&SystemCmd::X { at: SystemTime::now() }); }"),
    ("a millisecond wall read", "fn f() { w(&SystemCmd::X { at: now_ms() / 1000 }); }"),
    ("an epoch read", "fn f() { w(&SystemCmd::X { at: UNIX_EPOCH.elapsed().unwrap().as_secs() }); }"),
    ("a wall read inside an expression", "fn f() { w(&SystemCmd::X { expires_at: now_secs() + 5 }); }"),
]
PASSES = [
    ("the command clock", "fn f() { w(&SystemCmd::PutBundle { at: command_time(&node) }); }"),
    ("a local from the command clock", "fn f() {\n    let now = command_time(node);\n    w(&SystemCmd::X { now });\n}"),
    ("a local shadowed by the command clock",
     "fn f() {\n    let now = now_secs();\n    let now = command_time(node);\n    w(&SystemCmd::X { now });\n}"),
    ("another function's local", "fn g() { let now = now_secs(); }\nfn f() { w(&SystemCmd::X { now }); }"),
    ("a test module", "#[cfg(test)]\nmod tests {\n    fn t() { w(&SystemCmd::X { at: now_secs() }); }\n}\n"),
]

failures = []
for name, text in FLAGGED:
    if not check.findings(text):
        failures.append(f"not flagged: {name}")
for name, text in PASSES:
    if check.findings(text):
        failures.append(f"flagged: {name}: {check.findings(text)}")

BAD_FILE = "fn f() { w(&SystemCmd::X { at: now_secs() }); }\n"


def run_main(root: Path) -> tuple[int, str]:
    """`main()` over a source tree, with an empty allow file."""
    allow = root / "empty.allow"
    allow.write_text("")
    check.ROOT, check.ALLOWLIST = root / "crates" / "node" / "src", allow
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        return check.main(), out.getvalue()


with tempfile.TemporaryDirectory() as tmp:
    for name, parent in [("a checkout under a tests directory", "tests"), ("a plain checkout", "work")]:
        src = Path(tmp) / parent / "crates" / "node" / "src"
        src.mkdir(parents=True, exist_ok=True)
        (src / "a.rs").write_text(BAD_FILE)
        rc, _ = run_main(Path(tmp) / parent)
        if rc != 1:
            failures.append(f"violation missed: {name}")
    empty = Path(tmp) / "empty" / "crates" / "node" / "src"
    empty.mkdir(parents=True)
    rc, _ = run_main(Path(tmp) / "empty")
    if rc != 1:
        failures.append("a scan of zero files passed")

if failures:
    print("\n".join(failures))
    sys.exit(1)
print(f"check-command-clock: {len(FLAGGED) + len(PASSES) + 3} cases pass")
