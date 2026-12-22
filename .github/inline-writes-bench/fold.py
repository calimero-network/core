"""Folds `perf script -F comm,ip,sym` on stdin into one line per distinct stack and its samples."""

import collections
import sys

stacks, comm, stack = collections.Counter(), None, []
for line in [*sys.stdin, ""]:
    line = line.rstrip()
    if not line:
        if comm:
            stacks[";".join([comm, *reversed(stack)])] += 1
        comm, stack = None, []
    elif line[0] not in " \t":
        comm = line.rstrip("0123456789 ")
    else:
        stack.append((line.split(None, 1) + ["?"])[1].replace(";", ","))
for folded, n in stacks.most_common():
    print(folded, n)
