# merod

The Calimero node binary: the command line over the node
(`calimero-node`, which holds everything the node does). This crate only
turns a configuration into `calimero_node::Config` and calls `run`.

- `merod --node NAME init FLAGS` writes `{home}/{NAME}/config.toml`
  (`--home`/`CALIMERO_HOME`, default `~/.calimero`; mode 0600, it may hold the
  ops token); a second `init` needs `--force`.
- `merod --node NAME config FLAGS` changes it; `merod --node NAME run [FLAGS]`
  starts from it, flags and `MEROD_*` variables overriding it for that run. A
  container may `run` with flags only (no `--node`, no file).
- One struct (`node_config::NodeArgs`) is both the flags and the file: every
  field optional, `over` merges, kebab-case keys, unknown keys refused, the
  `[outbound]` table is the outbound policy (`--settings FILE` replaces it).
  Defaults are applied in `start`, not in the struct, so a file never records
  a default as if chosen.
- `merod run --job-node` (`calimero_node::run_job`): a node that runs compute for the
  cluster and holds no app, store, vote or key. `NodeArgs::job_node_conflicts` refuses
  the flags that would give it one (`--bootstrap`, `--public-url`, storage key and KMS flags,
  ops token, governance, registry, ...; a boolean given `false` asks for nothing); it keeps
  `--node-id`, `--listen`, `--cluster`, `--dev`, the TEE flags and `--kms-disk-evidence` (with it, its runs' files lie on
  that disk as they are; without it and off tmpfs, `JobConfig::seal_scratch` seals each of their segments
  under a key held in memory), and requires
  `--cluster-identity HEX` (`meroctl ops cluster`: the Ed25519 key derived from K_c whose
  signature the job node demands on every assignment and component), which become a
  `calimero_node::JobConfig` (no storage key exists in it; `--peers` and the peer-policy flags are refused). Its data dir holds only `scratch/`.
- `merod local` (a development cluster in process; `--bind 0.0.0.0` in a container, `calimero_node::local::start_on`;
  it refuses a `--nodes` other than the count its `--dir` holds, `calimero_node::local::existing_nodes`,
  unless `--fresh`: test `local_refuses_another_node_count_than_its_cluster_has`; `--snapshot-every` and
  `--snapshot-scale-bytes` set every node's schedule as `run`'s do, `node_config::raft_config`: test
  `merod_local_takes_the_snapshot_flags`; `--origins`, `--rp-id` and `--apps-domain` default to the `localhost` ones and are checked with `node_config::check_rp_id`: test `local_answers_cors_for_its_origins_and_takes_the_rp_id_and_apps_domain`), `merod inspect` (a stopped
  node's store, `calimero_node::inspect`), `merod kms disk-key` (for a
  TEE boot script, `calimero-kms-client`).
- `merod attest` (a release attestation, `calimero_node::attest::release_attestation`):
  a quote over a nonce and this merod's claim (version, executable SHA-256,
  `MERO_TEE_VERSION`/`MERO_TEE_PROFILE`, `--identity`'s peer id), made with no KMS
  key and no store, so a manager can check a fresh TD before mero-kms releases a
  key. `--serve ADDR` answers `GET /attestation/release?nonce=` until SIGINT/SIGTERM
  (`calimero_node::attest::serve_release`). Its logs go to stderr: stdout is the JSON.

```bash
cargo test -p merod          # NodeArgs merging; init/config/run/inspect/attest through the binary
cargo run -p merod -- --help
cargo run -p merod -- local
```
