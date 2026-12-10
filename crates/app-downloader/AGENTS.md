# calimero-app-downloader - Fetching Releases from a Registry

Fetches a signed release (`.mpk`) by `package@version` from the operator's
package registry (`--registry-url`) and hands back the bytes **unverified**.
That is the whole crate: one type, `HttpRegistry`, with two calls: `fetch`, and
`deny_lists`, which hands back the registry's signed deny-lists (`GET
{base}/api/deny-list`), also unverified (`crates/node/src/deny_list.rs` checks them).

What it deliberately does **not** do: verify signatures or digests, install,
record the release, or ask a peer. Those belong to the node
(`calimero_bundle::VerifiedBundle`, `InstallPackage`, `Node::release_wasm` in
`crates/node/src/packages.rs`). Spec:
[Installing a release](https://calimero-network.github.io/core/protocol/applications/#installing-a-release).

## Package Identity

- **Crate**: `calimero-app-downloader`
- **Entry**: `src/lib.rs`
- **Public API**: `HttpRegistry` (`new`, `with_header`, `fetch`, `deny_lists`), `RegistryStatus`
- **Consumer**: `calimero-node` only (`crates/node/src/packages.rs`, `Node::registry`)
- **Deps**: `reqwest`, `url`, `serde`/`serde_json` (refusal body), `tracing`,
  `calimero-primitives` (`utils::loggable_url`)

## Commands

```bash
cargo test -p calimero-app-downloader
cargo clippy -p calimero-app-downloader --all-targets -- -D warnings
```

## Where it sits

```mermaid
sequenceDiagram
    participant C as Installer (meroctl / POST /packages/install)
    participant N as calimero-node (packages.rs)
    participant D as HttpRegistry (this crate)
    participant R as Package registry

    C->>N: install package@version
    N->>D: HttpRegistry::new(--registry-url)  (no credential)
    N->>D: fetch(package, version)
    D->>R: GET {base}/artifacts/{p}/{v}/{p}-{v}.mpk
    R-->>D: 200 bytes | 404 | 401/403/other
    D-->>N: Ok(Some(bytes)) | Ok(None) | Err(RegistryStatus)
    Note over N: 401/403 → retry with the URL's credential<br/>and the x-calimero-install-account header
    N->>N: verify signature, digests, WASM → InstallPackage
```

## What `fetch` answers

```text
fetch(package, version)
 │
 ├─ coordinates unsafe? ──────────────► Err("… cannot address an artifact")   no request made
 │
 ├─ GET {base}/artifacts/{p}/{v}/{p}-{v}.mpk   (no redirects, 15 s connect, 300 s total)
 │
 ├─ 200..299 ─► read body ≤ 512 MiB ──► Ok(Some(bytes))       larger: Err
 ├─ 404 ──────────────────────────────► Ok(None)              "not published there"
 └─ anything else (3xx, 401, 403, 5xx) ► Err(RegistryStatus { status, url, error })
                                                         error = JSON body's "error", if any
```

The node maps these to its API: `Ok(None)` → `404`, `Err` → `503`, except that
it `downcast_ref`s a `RegistryStatus` out of the report to recognise a `401`/`403`
(retry with the credential) and `403 { "error": "account_not_linked" }`
(`403 ACCOUNT_NOT_LINKED`).

## File Organization

```
src/
├── lib.rs            # Crate docs and the public surface: HttpRegistry, RegistryStatus
├── registry.rs       # HttpRegistry: the client (timeouts, no redirects), fetch, capped body read
├── base.rs           # base::check — which registry base URLs are accepted
├── base/tests.rs     #   unit tests for base::check
├── artifact.rs       # artifact::url — package@version → artifact URL, coordinate validation
├── artifact/tests.rs #   unit tests for artifact::url
└── status.rs         # RegistryStatus — a non-200/404 answer, carried inside eyre::Report
tests/registry/       # one integration-test binary, against a real loopback socket
├── main.rs           #   declares the modules
├── server.rs         #   answer_once / response: a one-request fake registry
└── fetch.rs          #   each fetch outcome, headers sent, redirects, refused coordinates
```

Each module has one job; unit tests sit in a `tests.rs` beside the module
they test, and everything that needs a socket lives in `tests/registry/`.

## Security rules (and where they live)

| Rule | Where | Why |
|---|---|---|
| Base is `https`, or plain `http` only to `localhost` / a loopback, private, unique-local or link-local IP literal | `base::check`, once in `HttpRegistry::new` | a bundle never crosses the internet in the clear; any other hostname would need resolving to classify, so it counts as public |
| No host allow-list | — | the base is the operator's own, routinely private or air-gapped |
| A coordinate is 1–128 bytes of `[A-Za-z0-9._-]`, not `.`, no `..` | `artifact::is_safe_coord` | it is the untrusted part of the URL; an unsafe one is refused, never escaped, so it cannot leave the base |
| Unsafe coordinates are `Err`, never `Ok(None)` | `HttpRegistry::fetch` | `None` would claim a fetch that never ran |
| Redirects are not followed | `Policy::none()` in `HttpRegistry::new` | an artifact has one home; following would let the server pick the next host this node dials |
| Body capped while reading (`MAX_ARTIFACT_BYTES` = 512 MiB, refusals 16 KiB) | `read_capped` | `Content-Length` can lie or be missing |
| URLs logged without userinfo or query | `loggable_url` | the base can carry the registry credential |

The crate is in `TRUST_BOUNDARY_PATHS` (`scripts/check-trust-boundary.py`): a PR
touching it answers the PR template's Trust boundary block.

## Common Gotchas

- `fetch` does not verify anything. Never install or run its bytes without the
  node's checks.
- The credential is the base URL's userinfo. The node builds a second
  `HttpRegistry` with it only after the anonymous fetch was refused; a release
  served without it is public.
- `with_header` takes a `&'static str` name (`HeaderName::from_static`), which
  panics on an invalid name: pass a lower-case literal.

Part of [crates/](../AGENTS.md).
