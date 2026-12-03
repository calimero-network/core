# crates/utils - Owner-Only Secret Files and Post-Quantum TLS

`crates/utils` is a grouping directory with two sub-crates: `crates/utils/fs` (package `calimero-utils-fs`), writing a secret to disk so only its owner can read it, on Unix and on Windows; and `crates/utils/tls` (package `calimero-utils-tls`), the TLS configuration every HTTPS client in the workspace builds on (below, "calimero-utils-tls").

## Package Identity

- **Crate**: `calimero-utils-fs`
- **Entry**: `crates/utils/fs/src/lib.rs` (one file, its tests inline)
- **Deps**: none on Unix; `windows-sys` (`Win32_Security*`, `Win32_System_*`) on Windows; `tempfile` for tests

## Commands

```bash
cargo build -p calimero-utils-fs
cargo test -p calimero-utils-fs
```

## Functions

| Function | Purpose |
| --- | --- |
| `create_owner_only(path)` | Create `path` exclusively (`create_new`), mode `0600` on Unix set in the open call, a DACL naming only the current user on Windows; an existing path is an error |
| `write_owner_only(path, contents)` | `create_owner_only`, write, `sync_all` |
| `replace_owner_only(path, contents)` | Write a fresh owner-only sibling (`.<name>.<pid>.tmp`) and rename it over `path`, so an existing file's wider permissions are never kept and no reader sees half a file |
| `restrict_existing_to_owner(path)` | Narrow a path that already exists (`0600`, or `0700` for a directory; the owner-only DACL on Windows), for files a library created |

## Consumers (verified)

- `crates/merod/src/node_config.rs`: `replace_owner_only` for the node config
- `crates/meroctl/src/file.rs` (`create_owner_only`, a download's `.part` file) and `src/env.rs` (`replace_owner_only` in `write_private`, sessions and passkeys)
- `crates/meroctl/sign/src/lib.rs`: `write_owner_only` for the signing key file

`restrict_existing_to_owner` has no caller outside its own tests.

## Invariants and Gotchas

- **Creation is exclusive**: `OpenOptions::create(true)` would keep an attacker-placed file's ACL and follow a planted symlink or junction; `create_new` refuses both. Do not relax it to truncate-and-reuse.
- **On Windows the ACL is applied after creation**: if it fails, the file is deleted before the error returns, because a secret that exists unprotected is worse than none.
- **`PROTECTED_DACL_SECURITY_INFORMATION` is the point** of the Windows path: without it the parent's inheritable entries merge back in and the file is as readable as its directory.
- **Prefer `create_owner_only` over `restrict_existing_to_owner`** wherever the file is ours to create: restricting afterwards leaves a window in which the path was readable.

## calimero-utils-tls

Every HTTPS client core builds offers the hybrid post-quantum key exchange
`X25519MLKEM768` first, then X25519, P-256, P-384
([Post-quantum TLS](https://calimero-network.github.io/core/protocol/encryption/#post-quantum-tls)).
reqwest's own `rustls-tls` runs on ring, which has no ML-KEM, so every client takes
this crate's rustls `ClientConfig` (`use_preconfigured_tls`).

- **Entry**: `crates/utils/tls/src/lib.rs`; `src/testing.rs` behind the `testing` feature
- **Deps**: `rustls` (`aws_lc_rs`), `reqwest`, `webpki-roots`; `testing` adds `rcgen`, `tokio`, `tokio-rustls`

```bash
cargo test -p calimero-utils-tls
```

| Item | Purpose |
| --- | --- |
| `provider()` | aws-lc-rs with the groups in the order above |
| `web_roots()`, `web_roots_and(extra)` | The Mozilla roots (what reqwest's `rustls-tls` builds in), and extra roots beside them |
| `pem_certificates(pem)` | The certificates of a PEM bundle |
| `client_config(roots)`, `client_config_with_identity(roots, chain, key)` | TLS 1.2 and 1.3, HTTP/1.1 ALPN, optionally a client certificate |
| `http_client()`, `http_client_with(config)` | A `reqwest::ClientBuilder` on that configuration; set timeouts, proxies, redirects and resolvers on it as before |
| `testing::Server` | A loopback HTTPS server under its own CA offering chosen groups (`HYBRID`, `CLASSICAL`, `NIST_ONLY`); it answers each request with the group it negotiated |
| `testing::offered_groups()` | A listener that reports the groups a client's hello offers, for clients that trust the web roots alone |

Consumers: `calimero-outbound` (`HttpsTransport`, the secrets sidecar), `calimero-node`
(`peer_tls::peer_client`, with `--tls-extra-roots`), `calimero-kms-client`
(`build_kms_http_client`, with its CA and client identity), `calimero-app-downloader`,
`calimero-tee-release`, `calimero-tee-attestation` (collateral), `calimero-client`
(`Transport::connect`, `fetch_release_attestation`), `meroctl` (registry, Cloud, proxy),
mero-py (`sdks/clients/mero-py/src/client/tls.rs`).

- **Nothing bypasses it**: clippy's `disallowed-methods` (root `clippy.toml`, repeated in
  `crates/node/clippy.toml`) refuses `reqwest::Client::new`, `reqwest::Client::builder`,
  `reqwest::ClientBuilder::new` and `reqwest::get`; `http_client_with` is the one
  `#[expect]`. An integration test or bench whose clients speak plain HTTP to loopback
  allows the lint at its crate root.
- **TLS settings on the builder are ignored** once the configuration is preconfigured:
  `add_root_certificate`, `tls_built_in_root_certs`, `identity`. Pass roots and identity
  to `client_config*` instead.
- **Each client proves it**: a test per consumer asserts the hybrid group is offered first
  (`offered_groups`) or negotiated (`Server`), and one that a classical server still
  connects (`tests/handshake.rs`, outbound's and the node's `peer_tls` tests).

Part of [crates/](../AGENTS.md).
