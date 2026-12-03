# calimero-app-wit - the `calimero:app` WIT world

## Package Identity

- **Crate**: `calimero-app-wit` (`publish = false`, prototype)
- **Entry**: `src/lib.rs`; WIT in `wit/calimero-app.wit`, vendored WASI 0.2.12 in `wit/deps/`
- **Docs**: [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run); the WIT in `wit/` is the authority

## What This Crate Does

Holds the `calimero:app@0.5.12` world: 0.5.0 plus `search`, below, plus the additive `files`, `runs` and `job` interfaces (0.5.1), `context.via` (0.5.2), `context.linked` (0.5.3), `xcall.batch` (0.5.4), `context.unit-of` (0.5.5), `context.visitor` and `context.grant-scope` (0.5.6) `storage.put-checked`, `delete-checked` and `add-checked` (0.5.7) `runs.grant-export` (0.5.8), `files.create-typed`, `runs.request-public` and `runs.make-private` (0.5.9), `crypto` (0.5.10), and `bytes.body` (0.5.11), `bytes.open` and `bytes.answer-stream` (0.5.12), and exposes `WIT_DIR`, `WORLD`, `COMPUTE_WORLD`, `allowed_imports()` (what the app world imports), `compute_allowed_imports()` (what the compute world imports) and `stubbed_imports()` (the nine WASI interfaces accepted at install and served by stubs that refuse). Anything in neither list is refused.

## The compute world

`runs.publish(id) -> result<blob-id, string>` turns a done run's output into a plain blob; it lives in `runs`, so the compute world cannot import it, and the engine test `a_compute_component_that_imports_the_publish_call_is_refused_at_prepare` pins the link-time refusal.
`world compute` is the compute methods of an app built as their own component for job nodes: it imports `types`, `files`, `job` (`run-id`, `inputs`, `progress`) and the WASI set a Rust guest needs, and exports `run(method, args)`.
`runs.uploader(id) -> option<string>` answers who uploaded a file (none for a file a call or a run made); it is in `runs` because the compute world imports `files` whole and must not see it, and it adds no field to `blob-info`.
`runs.grant-export(id, ttl-seconds) -> result<string, string>` (0.5.8) answers an export grant of a file for the run's caller ([Export grants](https://calimero-network.github.io/core/protocol/blobs/#export-grants)); in `runs` for the same reason.
`runs.request-public(id)` and `runs.make-private(id)` (0.5.9) ask that a file be readable by anyone, once a person approves, or make it private again ([Public files](https://calimero-network.github.io/core/protocol/blobs/#public-files)); logged writes only, in `runs` for the same reason.
The app world imports `runs` (`start`, `cancel`: logged writes only) and not `job`, so it has 25 imports.
It cannot be named `compute`, which is the world's name; the compute world does not import `runs`, so a run cannot start runs.
The compute world imports no state, xcall, context, events, blobs, search, action or `wasi:http`, so a compute component cannot even ask for them: the install-time import check is the enforcement.

## Interfaces the first world design did not have

- `interface search` (views only): the host keeps a full-text index from the app's state and answers queries from views.
- `xcall.call` and `xcall.view` (synchronous xcalls): beside `send`, the outbox, these wait for another app's answer in the same run (`docs/src/content/docs/protocol/xcall.mdx`, "Synchronous xcalls"); a node before them refuses a component that imports them (unknown import).

- `context.via` (0.5.2): for a call another app made as the person it serves, with their grant (`caller` is that person), the app it came through; see `docs/src/content/docs/protocol/xcall.mdx`, "As the person".
- `xcall.batch` (0.5.4): a list of `request { kind: call | view, app, method, args }`, answered in order; the node runs them at once, each with the checks, count and key of the same `call`/`view` alone. The SDK sends every synchronous xcall through it; `call` and `view` stay for components built before.
- `context.visitor` (0.5.6): the visitor a public link let in (`record visitor-caller { link, key }`), when `caller` is `public` because of one; `caller` stays `public` for it, so a component built before 0.5.6 sees an anonymous caller.
- `context.grant-scope` (0.5.6): the scope (JSON text) of the caller's grant on the instance, which its managers set for the app; none for a caller who is no person or is named without one, and in a compute run. The host asks `Directory::grant_scope`, which answers none by default.
- `storage.put-checked`, `delete-checked`, `add-checked` (0.5.7): the same writes as `put`, `delete` and `add`, but a write past the run's `MAX_WRITES` or `MAX_RUN_BYTES` answers `limit-exceeded { limit: run-limit, max, attempted }` instead of trapping, so the guest sees a typed error (the SDK's `StorageError::RunLimit`, `AppError` `RunLimit`); nothing is written or counted for it. `put`, `delete` and `add` keep trapping with their old details, for components built before.
- `interface bytes` (0.5.11): `body() -> option<blob-id>`, the ref of the byte body the call being run carried, and `none` in every other run; not in the compute world.
- `bytes.open` and `bytes.answer-stream` (0.5.12): `open(id)` is `files.open` in a call, a view or a timer (a read of at most 1 MiB, at most 64 MiB a run) while the node's file provider says the app's bytes egress is declared and on, else the soft error `EGRESS_OFF`; `stream(parts)` answers a view with the concatenation of byte ranges of files the app holds, for the node to send.
- `interface crypto` (0.5.10): `sign(data) -> result<list<u8>, string>` and `verify(data, tag) -> result<bool, string>`, an HMAC-SHA256 under a key derived from the cluster key and the app's id, so every node of the cluster checks a tag and no other cluster or app does; every run but a migration, and not in the compute world.
- `context.unit-of` (0.5.5): the app whose unit this one is a member of (the instance whose release created it); none otherwise and in a compute run. The host asks `Directory::unit_of`, which answers none by default.
- `context.linked` (0.5.3): the app linked under a name of the release's `uses` (a unit member or an attached app); none in a compute run. The host asks `Directory::linked`, which answers none by default.

## Rules

- A patch bump is additive only: no existing type or function changes, so a component built against an older 0.5.z still links (the engine accepts `calimero:app/*` imports at any 0.5 patch up to the world's).
- Change the WIT only together with the docs that describe it ([What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run)); keep `allowed_imports()` in step with the world.
- `wit/deps/sockets` is vendored only because `wasi:cli` and `wasi:http` reference it; it is not imported by the world.

## Verify

`cargo test -p calimero-app-wit`
