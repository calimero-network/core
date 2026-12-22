"""Runs a command and writes what it spent: spent.py OUT.json COMMAND..."""

import json
import resource
import subprocess
import sys

code = subprocess.call(sys.argv[2:])
r = resource.getrusage(resource.RUSAGE_CHILDREN)
with open(sys.argv[1], "w") as f:
    json.dump({"cpuSeconds": r.ru_utime + r.ru_stime, "diskBytes": r.ru_oublock * 512}, f)
sys.exit(code)
