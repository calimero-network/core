# Backups bench: what is measured and the pass rule

The first rule was written before the first run and is unchanged; the agreed rule was written after that run failed the first one, and before the repeat.

Three release `merod` processes on one runner, real HTTP calls, the kv app, records of the eight app kinds of `realistic.rs`, the 50 ms access lease.
The apps are filled once per runner; both binaries then run on that same data, each start with an empty backup directory.
Base and change are built on one runner.
A warm-up of each, then five pairs in alternating order, on three runners per shape: 100 apps, 1,000 apps, one app of 1 GB.

Measured in every run:

- the first round of backups of every app and, once a round has written nothing, one more with nothing changed: time, CPU and disk reads of the three nodes;
- 16 writers on one app with no backup asked for, then with a round of changed apps every 20 s: writes per second, p99, node CPU per write;
- the time a new node takes to found the cluster again from those backups, until its system state names every app: the median of five foundings a run in the repeat, one in the first run.
  Each app is then restored by the operator's own signed call, which is not measured here.

A node also backs up by itself every 60 s, on both sides, as in production.

## First rule

Judged per runner on the median of five runs, with at least 4 of the 5 pairs going that way; a figure fails when two runners say so.

- Writes per second not more than 3 % lower, node CPU per write not more than 3 % higher, p99 not more than 10 % higher, with and without backups running.
- No more request errors or crashes than the base.
- The change checks what it wrote, so a first round costs more by design: its time and its CPU at most twice the base's.
- A round with nothing changed must not read the backups again: its CPU at most 10 % more than the base's, disk reads at most 1 MB more.
- Founding a cluster at most 10 % slower.

## Agreed rule, for the repeat

The first run failed the first rule on the backup a node now reads back after writing it, and on a round with nothing changed at 1,000 apps.
Reading it back stays: it is what makes a backup known to be good.
Both rules are reported; this one differs only here:

- Beside running backups: p99 at most 20 % higher, node CPU per write at most 10 % higher.
- A round with nothing changed: at most 0.03 CPU seconds more over the three nodes.

While no backup runs nothing may be worse than the first rule allows, and writes per second and the founding keep their limits.

Runners whose CPU steal is over the shared limits (`compare.py`) are discarded.

## The unchanged round, again

The repeat failed the agreed limit on a round with nothing changed at 1,000 apps: 0.04 to 0.05 CPU seconds more on three of three machines.
The change now lists a group's backup directory again only once that directory changed.
This run measures that figure alone, 1,000 apps on three machines, and stops after it.

The rule, fixed before the run: at most 0.03 CPU seconds more over the three nodes, the medians of five pairs compared, with the file caches dropped before the round as before.
Worse on two of three machines fails.
Before it both sides wait 5 s and make one more round: the change lists each directory once after it changed, and a node does that once per change, not once a minute.
That listing round is reported too, as is the round with the caches warm; neither is judged.
