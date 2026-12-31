# Process-level tests (`merod run --dev`, one process per node)

Black-box tests of a 3-node cluster whose nodes are separate `merod` processes, so
a test can SIGKILL, SIGSTOP, restart or upgrade one node. They replaced merobox's
cloud-v2 backend, which core no longer uses: its examples, its fuzzy load and
soak report, and the release-image smoke. CI runs them in `e2e.yml`'s
`process-suite` (nightly `--nightly`, and `release-process-suite` against the
latest release image's `merod`) and in `release.yml`'s `E2E on the merod image`
(`--smoke`).

| File | What it is |
| --- | --- |
| `suite.py` | The entry point: every test below, the PR / nightly / smoke sets |
| `rv2.py` | The cluster: ports, flags, kill/pause/resume/restart, per-node binaries, a package registry on 127.0.0.1, meroctl per account home; the tests write `instance`/`--instance`, and `spelled_for` gives a meroctl from before 1.0.0-rc.26 (the upgrade path's old release) `context`/`--context` |
| `users.py` | People who read and write while a test breaks or rolls the cluster: what failed for each, and the acknowledged writes to read back |
| `power.py` | A node's volume whose power a test cuts: what the system had not handed to the device is lost (Linux, `sudo -n`) |
| `soak.py` | Soak metrics and the report format (`{"version": 1, "runs": [...]}`), `soak.py report` renders it |
| `rooms_fault.py`, `linearizable.py` | Rooms under a randomized nemesis, checked for linearizability and idempotency (A4) |
| `upgrade_path.py`, `rollout.py`, `upgrade_cases/` | The upgrade path (ci-checks.yml's `Upgrade path`): a cluster on the release in `.github/upgrade-from`, rolled onto this tree's merod as mdma does (`rollout.py`'s `Fleet` and `roll_forward`, reusable), with the data its cases (`upgrade_cases/NN_*.py`: `seed`, `mixed`, `verify`, `extend`) write and read; run by `scripts/upgrade-path.sh` (docs: contribute/testing, "Upgrade path") |
| `upgrade_relay.py` | The upgrade path on more than three nodes (`--nodes 5`, CI's five-node leg): `Holders` sends each request naming an organization or app first to a node that holds no copy, and `relays` reads what the nodes relayed (docs: contribute/testing, "Five nodes: organizations held elsewhere") |
| `upgrade_runner_test.py` | Unit tests of the upgrade-path runner (the concurrent case pool, account-name claims, the build wait) with no cluster: `python3 -I crates/node/tests/fault/upgrade_runner_test.py`; `scripts/upgrade-path.sh` runs it first |
| `upgrade_deep.py`, `upgrade_cases/20_*.py`.. | The deep cases: one per user-visible functionality (`DeepCase`: `populate`, `check`, `during_mix`, `exercise`, `since`), their toolkit and the coverage matrix (`--matrix`; `--write-matrix`, which the docs build runs); what no case covers yet is a `not_covered(...)` call in its area's file; fixtures from `scripts/build-upgrade-deep-fixtures.sh` |
| `upgrade_fixture.py` | Writes a release's replay fixture (`../fixtures/upgrade/<release>/`: a data directory and the answers it gave) for `../upgrade_replay.rs` |
| `compute_e2e.py` | Compute actions end to end, apart from the suite: 3 replicas and 2 job nodes (`merod run --job-node`), the compute fixture and `apps/compute-redact` installed from signed packages, a job node killed mid-run, cancel, the caps and the quota; base port 7660 (7661-7665); `e2e.yml`'s `compute-e2e` (work dir `COMPUTE_E2E_DIR`, default `target/compute-e2e`) |
| `rebuild.py`, `bucket.py` | A cluster lost whole and founded again only from what the released upload program put in a stand-in bucket (`bucket.py`, which fetches that program at a pinned release): rows, files, accounts, keys and memberships, with the lead moving while packs are written, a pack missing and one node's uploads missing; ports 7691-7693; `e2e.yml`'s nightly `rebuild` |
| `older_restores.py` | Minutes that the leader of an app deleted from its full disk, brought back from the bucket by the same program and restored: rows, files, a file removed since, the lead moved, false uploads of another node, that program and the node killed on the way, other apps untouched; ports 7686-7688; `e2e.yml`'s nightly `older_restores` |
| `footprint.py` | Bytes on disk, in the bucket and in memory per live byte, each under a limit; ports 7695-7697; `e2e.yml`'s nightly `footprint` |
| `ed25519_sign.py` | Ed25519 signing in the standard library, for test keys (an organization's recovery key, a publisher binding) |

## Tests

| Test | Sets | Replaces (merobox's, unless noted) | Checks |
| --- | --- | --- | --- |
| `kv-failover` | pr, smoke | merobox `workflow-examples/cloud-v2/kv-store-failover.yml` | kill node 1, read through the survivors, write with 2 of 3, restart it; freeze node 2, write through node 3, thaw; node 2 then node 1 catch up (stale reads at the write's index); indices increase |
| `frozen-leader` | pr, smoke | `frozen-leader.yml` | SIGSTOP the app's leader; a write through a follower lands within 14.4 s (two forward timeouts, an election, slack); the thawed leader reads it |
| `orgs-and-keys` | pr, smoke | `orgs-and-keys.yml` | an org, an invite redeemed; a member writes; an outsider gets `NOT_FOUND`; a confirm method answers `CONFIRM_REQUIRED`, then runs with the owner's passkey; a read-only app-scoped key reads (`len` = 0) and is `FORBIDDEN` to write; a removed member gets `NOT_FOUND` within 5 s |
| `packages` | pr, smoke | `packages.yml` | two signed kv-store releases published to a registry on 127.0.0.1 and installed by name; an app from the first; every node serves it from its own verified copy; upgraded by version, data kept; uninstall refused while an app runs it, allowed after the app is deleted; no packages left |
| `rolling-upgrade` | pr | `rolling-upgrade.yml` | the target build differs from the running one; each node restarted on it in turn while a writer keeps sending keyed writes; the app answers through the mixed cluster, each node rejoins the app's group, writes keep landing; writes on the new build; `ops/status` counts one app; no acknowledged write lost |
| `kv-soak` | pr, smoke | `workflows/fuzzy-tests/kv-store/scenarios/fuzzy-test.json` (merobox's `fuzzy_test`) | four org members, ten seeded keys, the workflow's weighted operations (`set_and_verify` 40, `write_burst` 25, `random_read` 15, `list_entries` 10, `cross_node_write_read` 3) for `--soak-seconds`; at least 99 % pass; the latency/throughput report |
| `rooms-fault` | nightly | (core's own) `rooms_fault.py` | runs it for `--rooms-iterations` with the suite's seed and ports |
| `all-killed` | pr | (core's own) | twelve people write; every node gets SIGKILL at once, three times over; every acknowledged write is read back after each |
| `power-cut` | nightly | (core's own) `power.py` | the same, but every node's volume also loses what was not synced |
| `lost-server` | nightly | (core's own) | node 3 is killed for good under load, node 4 takes its place: every app is back on three voters, node 3 is out of the cluster, no acknowledged write is lost, and nobody has more than one failed request |
| `records-on-disk` | pr | (core's own) | three nodes restarted one at a time with `--records-on-disk` while six people write: each brings its rows to the new shape, and every node answers the same records and lists from its own replica; then node 1 gets SIGKILL under load, node 4 takes node 3's place and is filled by snapshots, and node 1 goes back to records in memory; the nodes hold the same, no acknowledged write is lost, and each app's leader finds no replica's state digest different |
| `filling-cluster` | nightly | (core's own) | 288 organizations with an app each, made by 16 people at once, none refused; organization changes a second are then at least 40 % of what they were before |

`--nightly` runs every test three times, a 900 s soak and 50 rooms-fault
iterations. `--smoke` is the release-image set: no `rolling-upgrade` (one image,
one build), no `all-killed`, no `records-on-disk` and no nightly test.

## Running

```bash
cargo build --release -p merod -p meroctl
export PATH=$PWD/target/release:$PATH
meroctl app build apps/fixture-kv --out target/app-components/kv.wasm
for v in 1.0.0 1.1.0; do
  meroctl app pack --wasm target/app-components/kv.wasm \
    --package com.calimero.kv-store --app-version "$v" --out "dist/com.calimero.kv-store-$v.mpk"
done
cargo test --release -p calimero-node --test it rooms::    # the Rooms component, for rooms-fault only

python3 -I crates/node/tests/fault/suite.py --list
python3 -I crates/node/tests/fault/suite.py                       # the PR set, 30 s soak
python3 -I crates/node/tests/fault/suite.py --nightly
python3 -I crates/node/tests/fault/suite.py --only frozen-leader --iterations 10
python3 -I crates/node/tests/fault/suite.py --smoke --merod /tmp/merod   # e.g. a release image's
python3 -I crates/node/tests/fault/suite.py --only kv-soak --soak-seconds 120 --soak-report soak.json
python3 -I crates/node/tests/fault/soak.py report soak.json --title "kv-store soak"
```

Inputs: `--merod`/`--meroctl` (else `RV2_MEROD`/`RV2_MEROCTL`, else
`RV2_BIN_DIR`, default `target/release`), `--kv-wasm` (`KV_STORE_WASM`, default `target/app-components/kv.wasm`),
`--kv-mpk`/`--kv-mpk-next` (`KV_STORE_MPK`/`KV_STORE_MPK_NEXT`, default
`dist/com.calimero.kv-store-{1.0.0,1.1.0}.mpk`), `--upgrade-merod` (default: a
copy of merod with one byte appended, CI's `merod-next`), `--rooms-wasm`,
`--soak-seconds` (`SOAK_SECONDS`, or the old `MEROBOX_FUZZY_SECONDS`), `--soak-report`
(`SOAK_REPORT`, or the old `MEROBOX_SOAK_REPORT`), `--json` (results), `--seed`,
`--workdir` (default `target/fault-suite`; `/dev/shm/...` keeps the disk free),
`--keep` (keep passing tests' directories too; a failed test's is always kept,
with `nodeN.log`).

Ports: test `T` uses its base (`suite.py --list` order: all-killed 7600,
power-cut 7604, filling-cluster 7608, lost-server 7655, rooms-fault 7610,
kv-failover 7620, frozen-leader 7625, orgs-and-keys 7630, packages 7635,
rolling-upgrade 7640, records-on-disk 7645, kv-soak 7650; `compute_e2e.py` 7660; `upgrade_path.py` 7670, nodes 1-6 and job nodes 9 and 10; `rebuild.py` 7690; `footprint.py` 7694; `older_restores.py` 7685) + node, plus `WORKFLOW_PORT_OFFSET`, so two
checkouts can run at once. `scripts/soak-flamegraph.sh` finds kv-soak's node by
that port.

Each account is a meroctl home with a file passkey and its own API key: calls
and views go over plain HTTP with the key (`--dev` allows it), to the account's
own node first (`index % 3 + 1`), skipping one that does not answer, as merobox
did; ceremonies (sign-up, confirmations, upgrades) go through meroctl.

## Why not `merod local`

`merod local` starts every node in one process (`calimero_node::local::start`),
so a test cannot crash, freeze or upgrade one node, and the image's entry point
is `merod run`, which is what the smoke should exercise. The suite starts
`merod run --dev` per node in every mode, smoke included.
