#!/usr/bin/env python3
"""Tests for wit-cutover.py: only a `[[cutover]]` with a `wit` key counts.

    python3 scripts/tests/wit-cutover-test.py
"""

import importlib.util
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "wit-cutover.py"
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("wit_cutover", SCRIPT)
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)

OTHER = '[[cutover]]\nfield = "ephemeral"\npr = 1\nwhy = "x"\n\n[[cutover]]\nroute = "GET /a"\npr = 2\nwhy = "y"\n'
WIT = '[[cutover]]\nwit = "0.6.0"\npr = 3\nwhy = "z"\n'
DEPRECATED = '[[deprecated]]\nwit = "0.1.0"\nremove_after = "1.0.0"\n'

assert w.wit_cutovers("") == []
assert w.wit_cutovers(OTHER) == [], "field and route cutovers are not WIT cutovers"
assert w.wit_cutovers(DEPRECATED + OTHER) == []
assert w.wit_cutovers(OTHER + WIT) == ["0.6.0"]
assert w.wit_cutovers(WIT + WIT.replace("0.6.0", "0.7.0")) == ["0.6.0", "0.7.0"]
assert w.wit_cutovers(Path(w.DEPRECATIONS).read_text()) is not None, "the tree's own file parses"
print("ok")
