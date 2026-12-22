# Backups bench: what is measured and the pass rule

Written before the first run; not changed after a result was seen.

Three release `merod` processes on one runner, real HTTP calls, the kv app, records of the eight app kinds of `realistic.rs`, the 50 ms access lease.
The apps are filled once per runner; both binaries then run on that same data, each start with an empty backup directory.
Base and change are built on one runner.
A warm-up of each, then five pairs in alternating order, on three runners per shape: 100 apps, 1,000 apps, one app of 1 GB.

Measured in every run:

- the first round of backups of every app and, once a round has written nothing, one more with nothing changed: time, CPU and disk reads of the three nodes;
- 16 writers on one app with no backup asked for, then with a round of changed apps every 20 s: writes per second, p99, node CPU per write;
- the time a new node takes to found the cluster again from those backups, until its system state names every app.
  Each app is then restored by the operator's own signed call, which is not measured here.

A node also backs up by itself every 60 s, on both sides, as in production.

## Pass rule

Judged per runner on the median of five runs, with at least 4 of the 5 pairs going that way; a figure fails when two runners say so.

- Writes per second not more than 3 % lower, node CPU per write not more than 3 % higher, p99 not more than 10 % higher, with and without backups running.
- No more request errors or crashes than the base.
- The change checks what it wrote, so a first round costs more by design: its time and its CPU at most twice the base's.
- A round with nothing changed must not read the backups again: its CPU at most 10 % more than the base's, disk reads at most 1 MB more.
- Founding a cluster at most 10 % slower.

Runners whose CPU steal is over the shared limits (`compare.py`) are discarded.
