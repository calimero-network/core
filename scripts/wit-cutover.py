#!/usr/bin/env python3
"""The `calimero:app` versions this tree declares a `[[cutover]] wit` for, one per line.

An app built before such a move cannot load on this tree's node, so CI does not run the
previous release's apps against it. Prints nothing when no WIT cutover is declared.

    python3 -I scripts/wit-cutover.py [api-deprecations.toml]
"""

import sys
import tomllib
from pathlib import Path

DEPRECATIONS = Path(__file__).resolve().parent.parent / "crates/node/api-deprecations.toml"


def wit_cutovers(text: str) -> list[str]:
    return [c["wit"] for c in tomllib.loads(text).get("cutover", []) if "wit" in c]


if __name__ == "__main__":
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEPRECATIONS
    print("\n".join(wit_cutovers(path.read_text())))
