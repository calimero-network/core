# Design: compute you can test

Status: proposal. Builds on [compute actions](../src/content/docs/protocol/compute-actions.mdx)
("The job node", "One run's life"), the [operator](../src/content/docs/protocol/operator.mdx)
("The credential"), [Run local nodes](../src/content/docs/contribute/development.mdx#run-local-nodes)
and the [`TestApp` harness](../src/content/docs/contribute/testing.mdx#app-logic-testapp).

## The problem

An app with `#[app::compute]` methods cannot be run end to end on either tool core gives an app
developer:

- **Not on `meroctl local up`.** `merod local` founds its cluster with `operator_key: None`
  (`crates/node/src/local.rs:198`), and neither `merod local` (`LocalArgs`,
  `crates/merod/src/main.rs:205`) nor `meroctl local up` (`ClusterArgs`,
  `crates/meroctl/src/local.rs:37`) can set one. Registering a job node
  (`ops add-node ID URL --role job`, `api/ops.rs:334`) needs an operator signature, so it fails
  `403 no operator key is registered: start the nodes with --operator-key`
  (`api.rs:3333`). The key is fixed at genesis (`SystemCmd::Genesis`, `node.rs:4229`), so it
  cannot be added later. With no job node, `acquire` answers `Waiting`
  (`node/component/compute.rs:1137`), and after `QUEUED_RUN_TIMEOUT` (10 minutes) the run ends
  `NotGranted`.
- **Not in `TestApp`.** The harness runs no compute. `run_with` builds `HostCore` without
  `with_compute` (`crates/sdk/src/testing.rs:1039`), so the host has no compute ABI and
  `compute::start` fails "not a compute method". The runs a call started are dropped
  (`TestApp::finish` ignores `Outcome::compute_starts`), and calling a `#[app::compute_result]`
  method is refused `WrongKind` (`gate`, `testing.rs:1232`). So the logic that matters most
  (applying a verdict, retrying, freeing a queue slot) has no test until a real cluster with a
  job node exists. `apps/compute-redact/tests/harness.rs` says so: "The harness runs no compute,
  so a job fails at once."

The workaround is what `crates/node/tests/fault/compute_e2e.py` does by hand:

1. Start three `merod run --dev` nodes with `--operator-key`.
2. Write a seed file and read the cluster identity from `GET /ops/cluster`.
3. Start `merod run --job-node --cluster-identity ..`.
4. Sign `ops add-node --role job` with `--operator-key-file`.
5. Sleep until the job node has slots.

It is about 60 lines that every team writes again. Right after a cluster starts, step 4 can
also fail `409 CLUSTER_NOT_UPGRADED`, when `require_upgraded_nodes` has not yet read every
replica's release (`node/job.rs:712`, `PLACEMENT_RELEASE_WAIT` 2 s).

## The change

Neither part adds a log entry shape. `Genesis` already carries `operator_key`, and
`RegisterNode { role: job }` already exists, so no `Feature` is needed.

### 1. `meroctl local up --job-nodes N`

- **`merod local --job-nodes N`** (`LocalArgs`, `Options` in `crates/node/src/local.rs:68`):
  1. Generate an operator seed for the cluster (`OsRng`). Write it owner-only beside the
     cluster's data (`<dir>/operator.key`, 32 bytes as hex, the format `--operator-key-file`
     reads, `crates/meroctl/src/ops.rs:518`).
  2. Set `operator_key` on every node's `Config` to its public key, so genesis records it.
  3. Once the replicas are ready (`start_on`'s wait), start N job nodes in process (`run_job`,
     as `start_job` does, `crates/merod/src/main.rs:549`), with mock attestation, the cluster's
     name and identity, and ports after the replicas'.
  4. Register each with a signed `RegisterNode` through the same code `ops add-node` uses,
     retrying `409 CLUSTER_NOT_UPGRADED` until the deadline.
  5. Wait until every job node has slots (as `Cluster::wait_job_slots` does in the tests).
     Only then print "ops token", which `meroctl local up` takes as ready (`local.rs:497`).
- **`meroctl local up --job-nodes N`** passes the flag through (`merod_local_args`, l.815) and
  records `operatorKeyFile` in `meroctl-local.json` (`State`, l.157). Every later `meroctl ops`
  command against the local cluster finds the key there with no `--operator-key-file`, so
  `ops set-pools` and `ops set-quotas` work locally too.
- **`--operator-key HEX`** on both, for a developer who wants a key of their own (the public
  key, as `merod run --operator-key` takes). It makes no job node by itself.
- **Defaults.** `--job-nodes 0` keeps today's cluster exactly. `meroctl dev start` (the app
  template's loop) passes `--job-nodes 1` when the app's crate has a compute component.
- **`--fresh`** removes the operator key with the cluster's data. A cluster restarted without
  `--fresh` keeps its key, since genesis recorded it.
- **The 2 s race.** `require_upgraded_nodes` waits for replicas that have not answered
  `internal/system/index` yet. `merod local` waits for every replica's release before it
  registers, so the race never reaches the developer. A separate fix would make
  `ops add-node` itself wait up to a deadline, not fail at 2 s.

### 2. Compute in `TestApp`

Two levels: the app's own logic around runs (always), and the compute method itself (when the
test gives the harness the compute component).

- **See the runs a call started.** `TestApp` keeps the `StartedRun`s of each applied call. The
  host needs `with_compute(abi, runs)` with the app's ABI, so `compute::start` is checked as on a
  node: `NOT_A_COMPUTE_METHOD`, the run limits, the same run deduplicated.
  `t.take_compute_starts() -> Vec<StartedRun { run, method, args, inputs, starter }>` hands them
  out oldest first, as `take_xcalls` does. `t.take_compute_cancels()` does the same for cancels.
- **Deliver an outcome.** `t.deliver_compute(run, ComputeOutcome)` runs the app's
  `#[app::compute_result]` method for that run, as the node's final does: as `System`, the
  outcome as its one argument, the outputs' files added to the app (`MemoryFiles`) so the result
  method can store their `BlobRef`s. A run the harness never started is refused (`UNKNOWN_RUN`).
  Helpers build the common outcomes: `ComputeOutcome::done(run, result_json, outputs)`,
  `failed(run, reason)` and `cancelled(run)`.
- **Run the compute method itself.** `TestApp::with_compute_component(bytes)` takes the compute
  component that `calimero_app_build::build_compute_component` builds, which apps' harnesses
  already make (`apps/compute-redact/tests/harness.rs:29`). Then `t.run_started_compute()` runs
  each started run on `WasmtimeEngine::for_compute()`, through the same `run_compute` that
  `meroctl local compute run` uses (`crates/meroctl/compute/src/lib.rs:103`). It runs with the
  run's inputs read from the harness's files, the method's declared caps and a seed derived from
  the run id, then delivers the outcome as above. `meroctl-compute`'s runner depends only on
  `calimero-app-engine-wasmtime` and `calimero-app-host`, so it moves into `calimero-app-host`
  (or a small shared crate) where both use it.
- **Job deliveries.** `#[app::job_delivery]` methods (`JobDelivery`, `JobEnd`) get
  `t.deliver_job(run, JobDelivery)` the same way. `WrongKind` stays for every other caller.
- **Not modelled** (listed in the crate's `AGENTS.md`, as the byte-body limits are): placement
  on a job node, attempts after a lost node (`JOB_LOST_AFTER`), the org's fuel and concurrent
  run quotas, and the leader's poll (`JOB_POLL`, 2 s).

## Compatibility

- **Door: two-way.** No log entry, stored row or wire format changes.
- **CLI.** New flags only. `meroctl-local.json` gains a field that older meroctl ignores.
- **Harness.** New methods only. `compute::start` in a `TestApp` now succeeds where it failed,
  and a test that relied on the failure sees the run in `take_compute_starts()` instead.
- **Docs to update:** [Run local nodes](../src/content/docs/contribute/development.mdx#run-local-nodes),
  [merod](../src/content/docs/operate/merod.mdx) ("local"), [meroctl](../src/content/docs/operate/meroctl.mdx),
  [compute actions guide](../src/content/docs/build/guides/compute-actions.mdx) ("Test it before
  you deploy"), [testing for apps](../src/content/docs/build/testing.mdx) (`TestApp`), and the
  SDK's `AGENTS.md`.

## Tests

- **Process suite.** `compute_e2e.py` gains a case that does nothing but
  `meroctl local up --local --nodes 3 --job-nodes 1` and runs `apps/fixture-compute` to done,
  with no other step. The rest of the script stays as the test of hand-started job nodes.
- **CLI.** `meroctl local up --job-nodes 1` then `meroctl ops set-quotas ..` succeeds with no key
  flag, and `--fresh` leaves no `operator.key`.
- **Harness.** `apps/compute-redact`'s harness covers a verdict applied, a failure retried and
  a cancel, with `deliver_compute`. `fixture-compute` runs each method through
  `run_started_compute`, and the result matches `meroctl local compute run --twice`.
- **Upgrade path.** No new kind of stored data, so no `DeepCase`.

## Open questions

- Should `merod local` accept `--job-nodes` without the mock attestation it always uses, for a
  developer on TDX hardware? Today `local` is mock-only.
- Should the harness charge fuel to the org's quota (`compute_fuel_per_org`), so a test sees
  `QUOTA_EXCEEDED`? This design leaves quotas to the node.
