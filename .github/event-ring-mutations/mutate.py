"""Breaks one rule at a time and runs the ring's unit tests: green first as it is, then red for each. mutate.py PART OF"""
import re, subprocess, sys
A='crates/node/src/app.rs'; C='crates/node/src/component.rs'
M=[("what an entry added is not dropped",A,"dropped < step + added","dropped < step"),
   ("no step on dropping",A," && dropped < step + added",""),
   ("no step on counting",A,"            && read < ring.step()\n",""),
   ("no step on receipts",C,"            if read >= ring.step() {\n                return 0;\n            }\n",""),
   ("trims before every receipt was looked at",C,"            if read >= ring.step() {\n                return 0;","            if read >= ring.step() {\n                return u64::MAX;"),
   ("an entry's dropped index is not kept",A,"ring.last_dropped = row","let _unused = row"),
   ("counting never resumes",A,"        self.count_events(tx);\n","        if added_from == self.state.events_next { self.count_events(tx); }\n")]

def tests():
    r = subprocess.run(["cargo", "test", "-p", "calimero-node", "--lib", "--", "component::tests", "app::tests"],
                       capture_output=True, text=True)
    o = r.stdout + r.stderr
    if not re.search(r"^running [1-9]", o, re.M):
        sys.exit("the tests did not run:\n" + o[-3000:])
    return sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", o, re.M))), o

part, of = int(sys.argv[1]), int(sys.argv[2])
red, out = tests()
print("as it is =>", red or "green", re.findall(r"^test result.*", out, re.M), flush=True)
if red:
    sys.exit(out[out.index("\nfailures:"):][:6000])
missed = 0
for name, f, a, b in M[part::of]:
    s = open(f).read()
    assert s.count(a) == 1, name
    open(f, "w").write(s.replace(a, b))
    red, _ = tests()
    open(f, "w").write(s)
    missed += not red
    print(name, "=>", red or "NOT CAUGHT", flush=True)
sys.exit(missed)
