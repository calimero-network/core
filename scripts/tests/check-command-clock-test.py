#!/usr/bin/env python3
"""Tests for check-command-clock.py: a logged command is stamped from `command_time`.

    python3 scripts/tests/check-command-clock-test.py
"""

import importlib.util
import sys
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

if failures:
    print("\n".join(failures))
    sys.exit(1)
print(f"check-command-clock: {len(FLAGGED) + len(PASSES)} cases pass")
