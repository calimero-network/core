# Design: visitors who listen and send

Status: proposal. Builds on public links and visitors
([organizations](../src/content/docs/protocol/organizations.mdx), "Public links and visitors"), events
([reads](../src/content/docs/protocol/reads.mdx), "Events"), [presence](../src/content/docs/protocol/presence.mdx)
and byte bodies ([blobs](../src/content/docs/protocol/blobs.mdx), "Byte bodies of calls").

## The problem

A visitor (`Bearer vis1.<link>.<key>.<at>.<sig>`, made by mero-js `useVisitor`) is an anonymous
person on a website, reaching one instance through one of its public links. Today a visitor may
call and view the instance's `#[app::public]` methods, and nothing else:

- **No live answers.** `GET /apps/{app}/events` (and `?watch=true`), the presence routes and
  `DELETE /watches/{sub}` call `gate(.., "*", ..)`, and `public_links::visitor_gate` refuses `*`
  with `403 VISITOR_ONLY` (`crates/node/src/api/public_links.rs:120`). A visitor can add a
  watch on a public view (`api/watches.rs:750`) but cannot open the stream it would arrive on.
  Even with a stream, `SystemState::hears` gives a subscriber without an account only
  `Audience::All` (`crates/control-plane/src/system.rs:6243`), and no audience names a visitor.
- **No byte bodies.** `store_body` takes the uploader from `Principal::uploader`, the caller's
  account, and refuses anyone else `403 FORBIDDEN` "a request body is sent by a person or an API
  key" (`crates/node/src/api/call_body.rs:108`).

Every public-facing app pays for this: a support chat, comments under an article, a form with an
attachment, an order's status page. [Mero Support](https://github.com/calimero-network/apps/tree/main/apps/mero-support), a
help desk in the apps repository, shows the cost:

- The widget polls its conversation every two seconds, a strong view each time: 1,000 open
  widgets are 500 views a second on the app's leader, to learn that nothing changed.
- "The agent is typing" reaches the customer only through that poll, and "the customer is
  typing" is a logged call every few seconds per typist, because presence refuses visitors.
- A file over the inline limit goes in 256 KiB pieces, one public call each: a 10 MB screenshot
  is 40 log entries carrying its bytes through Raft. A byte body, which never enters the log
  (the entry carries only a `CallBody` mark; the bytes are sealed on a majority as one segment,
  `node/component/uploads/body.rs`), is the cheaper path, and the one visitors are kept off.

## Why visitors are kept off

The code gives no reason beyond the `*` gate, but each refusal protects something real, and the
design keeps each protection:

| Refused | What it protects | Kept by |
| --- | --- | --- |
| Event streams | `All` means "everyone the app's members see": existing apps emit org data to `All` | Visitors hear only events addressed to them (below), never `All` |
| Presence | Members see each other's cursors and states; a visitor must not | A visitor sees only presence addressed to it, and its own is shown to members |
| Byte bodies | Body budgets are per account (`MAX_UNUSED_BODY_BYTES`, 256 MiB, per app and account); a visitor mints a new key for free, so a per-key budget bounds nothing | Budgets per public link, not per visitor key |

## The change

Three parts, each opt-in by the app's release, so an app that declares nothing behaves exactly
as today.

### 1. Events addressed to a visitor

- **A new audience.** `Audience::Visitors(Vec<VisitorKey>)` in the SDK (`crates/sdk/src/env.rs:76`),
  the WIT `audience` variant (`crates/app-wit/wit/calimero-app.wit`) and the control plane's
  `Audience`, capped like `Accounts` (`MAX_AUDIENCE_ACCOUNTS`, 1,000). A visitor key alone is
  enough: an event lands in one instance's ring, and only that instance's links admit a stream.
  `Audience::Caller` also comes to mean the visitor when a visitor ran the call:
  `EventRecord` gains `visitor: Option<VisitorKey>` beside `caller`.
- **Who hears it.** `hears` gains `(Audience::Visitors(keys), Subscriber::Visitor(k)) =>
  keys.contains(k)` and `(Audience::Caller, Subscriber::Visitor(k)) => emitter_visitor == k`.
  A visitor subscriber matches **no other audience, `All` included**.
- **The stream.** `events` admits a visitor through a new gate method, `"*events"`, which
  `visitor_gate` lets through like a public method (the link admits it, the visitor's bucket is
  taken once at open). `local_events` re-judges the link at every batch (`admitted_on`), so a
  revoked or expired link ends the stream at once. `?watch=true` streams only the visitor's own
  watches (`watch.rs` already keys each visitor as its own caller, `caller_key`).
- **Limits.** Visitor streams take from the anonymous share that `event_streams.rs` already has
  per app and per node, plus a new `MAX_EVENT_STREAMS_PER_LINK` (proposed 256) and
  `MAX_EVENT_STREAMS_PER_VISITOR` (proposed 4).
- **Opt-in.** The release declares `[package.metadata.calimero.visitors] events = true`; without
  it the route answers `403 VISITOR_ONLY` as now. The manifest is signed, so the owner sees it
  before installing.

### 2. Presence addressed to and from visitors

Presence is node memory, not log, so this part changes no entry.

- **A visitor publishes.** `POST /apps/{app}/presence` from a visitor writes the author
  `(visitor:<key>, link:<id>)`. Its entry is shown to **members only**, never to other visitors.
- **A member addresses one visitor.** A member's update may carry `to: [visitorKey]` (at most
  16). Such an entry goes to those visitors' streams and to members as usual. This is "Dee is
  typing" in a support chat.
- **A visitor's stream** shows only entries addressed to that visitor. Its snapshot is filtered
  the same way.
- **Limits.** Visitor authors are a share of `MAX_AUTHORS_PER_APP` (proposed 128 of 512): a
  new visitor evicts the stalest visitor, never a member. Each update takes from the visitor's
  link bucket.
- **Mixed clusters.** `internal/presence` carries the new fields, which an older node would
  drop or mis-show. The routes refuse visitors with `409 FEATURE_NOT_ACTIVE` until the cluster
  version brings `Feature::VisitorPresence`. The gate is used for a route, not an entry, which
  `cluster_version.rs` has not done before; a node reads the logged version anyway.
- **Opt-in.** `[package.metadata.calimero.visitors] presence = true`.

### 3. Byte bodies from visitors

- **Per method.** `#[app::public] #[app::accepts_body(visitors, max = "10MiB")]` writes
  `"acceptsBody": { "visitors": true, "maxBytes": "10485760" }` into the ABI
  (`crates/sdk-macros/src/logic.rs:575`, `crates/app-host/src/abi.rs:71`). `max` is at most
  `PART_BYTES` (16 MiB). A visitor's body to any other method is refused `403 FORBIDDEN` as today.
- **Budgets per link.** A visitor's unused bodies count against its link:
  `MAX_UNUSED_LINK_BODY_BYTES` (proposed 256 MiB per app and link), inside the app's existing
  ceiling (`APP_UNUSED_BODY_CAPS`). The bytes are charged to the organization's
  `maxFileBytesPerOrg` when the entry is proposed, as an account's are. Each body also takes from
  the visitor's bucket, weighted by size (one token per started MiB), so a visitor at
  `ratePerMinute` 60 sends at most 60 MiB a minute.
- **The owner's switch.** A public link's terms gain `maxBodyBytes` (default 0: no bodies through
  this link), set when the link is made or later. This is a new field of the link command, so
  it needs `Feature::VisitorBodies`.
- **The entry.** `CallBody::uploader` today holds an account. It becomes
  `Uploader::{Account(id), Visitor { link, key }}`, a new entry shape, so it is proposed only
  once the cluster version brings `Feature::VisitorBodies`. `hold_body`
  (`node/component.rs:3203`) checks the visitor against the call's caller, as it checks an
  account.
- **What the app sees.** `files::body()` as today, and `env::caller()` is
  `Caller::Visitor { link, key }`, so the app records who sent the file.

## Compatibility

- **Door: two-way.** Every new entry shape is a `Feature` (`VisitorEvents` for the audience
  and `EventRecord::visitor`, `VisitorBodies` for the uploader and the link term). Every new
  route behaviour waits for the cluster version (`VisitorPresence`). A release that does not
  declare the opt-ins behaves as before.
- **WIT.** The new `audience` case and the `acceptsBody` object are a minor version of
  `calimero:app` (`crates/app-wit/AGENTS.md`, "Bump the version"). Old components keep linking.
- **ABI.** `acceptsBody: true` keeps meaning an account's body only. The object form is read by
  new nodes, and an old node refuses a bundle carrying it, which the release's
  `minRuntimeVersion` prevents.
- **Clients.** mero-js `useVisitor` gains `events()`, `presenceStream()`, `presencePublish()` and
  `callWithBody()`; `sdks/clients/` mirror them (the e2e `clients` job).

## Tests

- **Cluster tests** (`crates/node/tests/it/public_links.rs`):
  - A visitor hears an event addressed to its key and not one addressed to another visitor,
    nor an `All` event.
  - A revoked link ends its streams within one batch.
  - A visitor sees a member's presence addressed to it, and not the others'. Members see the
    visitor's presence; other visitors do not.
  - A visitor's body reaches `files::body()` only in a method that declares `visitors`, and only
    through a link whose `maxBodyBytes` admits it. The link budget refuses
    `429 TOO_MANY_UNUSED_BODIES` once spent, whatever key the visitor mints.
- **Harness.** `TestApp::visitor(link, key)` gains `events_for_visitor(key)` and
  `call_with_body`, with the same refusals.
- **Upgrade path.** A `DeepCase` per part (`crates/node/tests/fault/upgrade_cases/`). An app on
  the old release keeps answering visitors as before through the roll.
- **Load.** `cluster_throughput` with 1,000 visitor streams against 1,000 polling widgets,
  comparing the leader's view rate.

## Open questions

- Should `Audience::Visitors` take keys, or visitor ids the app was given? Keys are what the
  app already sees in `env::caller()`.
- Should a link's owner see how many visitors stream through it (`GET /apps/{app}/public-links`)?
- Are visitor events kept in the ring (`EVENT_RING`, 10,000) like the rest? A busy chat could
  push members' events out. A separate ring per audience kind may be needed.
