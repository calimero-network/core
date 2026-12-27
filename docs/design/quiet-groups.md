# Quiet groups: idle Raft groups stop heartbeating

Status: implemented (behind the `QuietGroups` feature, 1.0.0-rc.41). Part of [control plane at scale](control-plane-at-scale.md).

## Why

Every organization is its own Raft group (its tenant group), and every app instance is one
too. A group costs its node a Raft core whether or not anything happens in it: every 200 ms
the leader's tick sends each follower a heartbeat, which the follower's node admits
(`api::internal::admit_raft`) and its core handles (about 50 µs a message in
`calimero-log`'s `heartbeats` bench). Batching ([`network::Batcher`](https://github.com/calimero-network/core/blob/master/crates/log/AGENTS.md))
keeps that to about one network message per peer per tick, but every group's heartbeat is
still handled one by one at both ends. At 20,000 organizations on three nodes that is
100,000 heartbeats a second per node, for groups that are almost all idle: most
organizations write rarely.

A group nobody writes to has nothing to say. It should cost nothing until someone writes.

## What

A leader whose group has been idle for a while, with every follower caught up, tells its
followers the group is quiet. From then on:

- the leader's tick skips the group: no heartbeat;
- each follower turns the group's elections off (openraft's `runtime_config().elect(false)`),
  so its election timer, which no heartbeat resets now, never fires.

The next write's append, a vote or a snapshot wakes the group on the node that sees it: the
follower turns elections back on, and the leader's tick includes the group again. An empty
append from its leader, such as a read-index confirm, does not (see "A silent leader's write").

## Safety and liveness

Raft's safety does not rest on heartbeats or election timers: a quiet group commits and
elects exactly as any other once traffic resumes. What quiet groups change is liveness, who
notices that a leader is gone. A follower of a quiet group must still elect a new leader
when the old one dies, and must not elect one while it lives.

- **Node liveness.** Instead of each group's heartbeat, a node that leads quiet groups sends
  each of their other members one small `Alive` message per tick, whatever the number of
  groups. A follower that has not heard `Alive` (or any other message) from a quiet group's
  leader for an election timeout wakes every group that node quieted: elections are on again
  and run as usual (the first follower whose timer fires campaigns).
- **A leader whose group stops.** A leader's core can stop while its node lives (a disk
  error; it restarts with backoff). The leader's tick checks each quiet group it leads: one
  that stopped, lost its leadership or grew its log is woken, and its followers are told
  (`Wake`), so they elect if it does not come back.
- **A follower that restarts.** Its cores start with elections on and hear no heartbeat, so
  each would campaign. `Alive` carries the sender's start time, and a leader knows a
  follower's before it sends it a quiet notice (it asks with an `Alive` when it does not, and
  the group stays awake until that is answered); a leader that sees a
  follower's start time change sends it the quiet notices again, within a tick, before an
  election timeout (1.2 s) passes. A group that campaigns anyway just wakes and elects:
  safe, at the cost of one election.
- **A follower cut off from the leader alone.** It hears no `Alive`, wakes the group after an
  election timeout and campaigns, as it would without quiet groups. The other follower, whose
  leader lease ran out long ago, wakes on the vote request and may grant it; the old leader
  learns of the new term the next time it sends anything (a write runs a confirmation round
  first, which the new term refuses, and it steps down). Safe; one election.
- **Quiet only when caught up.** A leader quiets a group only when its log has not grown
  for `QUIET_AFTER` ticks, it applied all of it, and every follower's matched index is its
  last log index. A follower accepts a quiet notice only for the leader and term it knows,
  at the last index it holds. A follower behind refuses, and the group stays awake.
- **Races.** A write that arrives while a quiet notice is in flight: its append reaches the
  followers after the notice (the same leader sends both) and wakes them; the leader's next
  tick sees its log grew and wakes. A quiet notice a follower answers after it woke counts
  for nothing: the leader rechecks the group's log before it marks it quiet, and a follower
  that woke on a message after the notice keeps elections on.

## Rollout

`Quiet`, `Wake` and `Alive` are new Raft messages, which an earlier release cannot decode.
A node sends them only while the cluster version brings the `QuietGroups` feature (every
node runs a release that reads them); below it groups heartbeat as before.

## A silent leader's write

openraft 0.10's CheckQuorum refuses a write on a leader whose last quorum acknowledgement is
older than `election_timeout_max`. A quiet group's leader hears no acknowledgement while it
is silent, so a write (or a membership change) to a quiet group first runs one confirmation
round (`Group::renew_quorum_if_lapsed`). A read-index confirm is an empty append from the
leader, and it leaves a quiet follower quiet: waking it would let its election timer run
while the leader still holds the group quiet. It does not wait for the tick's heartbeat batch,
since a quiet group has no heartbeat in it (`network::HeartbeatPacing`). A round that no majority
answers within one heartbeat is asked again, up to `election_timeout_max` in all.

## Measured

`calimero-log`'s `heartbeats` bench (release build), idle groups all led by node 1 on three
engines in one process, over 5 s:

| Groups | Awake: messages to one peer per tick | Awake: process CPU | Quiet: messages per tick | Quiet: process CPU |
|---|---|---|---|---|
| 1,000 | 1.7 | 0.43 cores | 1.0 (an `Alive`) | 0.03 cores |
| 5,000 | 15.4 | 2.28 cores | 1.0 | 0.12 cores |
| 10,000 | 614 | 3.48 cores | 1.0 | 0.25 cores |
| 20,000 | | | 1.0 | 0.47 cores |

Memory is unchanged: about 76 KB per group per node, which a group's Raft core holds
whether it is quiet or not. Fewer groups (many organizations per group) is the step after
this one if that becomes the limit.

## Not yet

- An operator switch to keep a cluster's groups awake (today: the feature's cluster
  version).
