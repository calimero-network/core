# Design: an organization's group held only where it is used

Status: proposal. Step 3 of [system state at scale](system-state-at-scale.md); the long-range
model is "Holding a range only on its voters" in [control plane at scale](control-plane-at-scale.md).

## The problem

Every node holds every organization's tenant group. Placement
([system-group placement](system-group-placement.md), `placement::family_voters`) puts each
tenant group on three voters, but `Node::add_system_learners` then adds every other system
member as a learner, so each node:

- runs a Raft core for every organization: about **76 KB per group** whether it is quiet or not
  ([quiet groups](quiet-groups.md)), so about **1.5 GB at 20,000 organizations** on every node,
  at 3 nodes or at 100;
- applies every organization's writes, and stores each tenant's state, including each tenant's
  replica of root's registries (packages, bundles, the fleet, deployments, members' accounts:
  `tenant_sync::RootRecord`), so the registries are held once per organization on every node.

Adding nodes spreads voting and leadership, but not memory, disk or apply work. At 100 nodes
every node still does the work of all 20,000 organizations.

The learners exist for reads: `Node::sys_org`, `Node::org_of`, `Node::org_fresh` and the
`standing` of accounts all read the tenant locally, and `org_fresh` waits until this node hosts
the tenant (`await_tenant_ready`). Root keeps a mirror of each organization (`MirrorTenant`), but
authority is never judged on it: it can lag the tenant (the mirror is written after the tenant
applies, with the reconcile loop as a backstop).

## Roles: who votes where

Every group is its own Raft log with its own members, and a member's role is per group:

- A **voter** has a vote in that group. A write commits once a majority of the voters (2 of 3)
  stored it, and a voter can be elected leader. At any moment each voter is the **leader** (one
  per group: takes every write, orders it, confirms fresh reads) or a **follower** (stores what
  the leader sends, votes in elections, forwards a write it receives to the leader).
- A **learner** receives the same entries and keeps a full copy, but never votes and is never
  elected; its copy may be a moment behind. It exists so its node reads the group locally.

Voters and learners are set by placement; leader and follower change with elections. Each kind
of group has its own three voters, and votes only on its own log:

| Group | Its log | Its voters |
|---|---|---|
| Root | the fleet, packages, accounts, where each group is | `membership::SYSTEM_VOTERS` (3) |
| Tenant (one per organization) | members, roles, invites, teams | `placement::FAMILY_VOTERS` (3) |
| Session (`SESSION_SHARDS`) | sign-ins and tokens | 3 each |
| App instance (one each) | the app's data | its replicas (`--replicas`, default 3) |

An organization's voters never vote on its apps' data, and an app's replicas never vote on the
organization: a chat message commits among the chat app's three replicas, a new member among the
tenant's three voters. A node plays many roles at once (the leader of one tenant, a follower of
an app, a learner of another tenant). Every write involves three nodes whatever the cluster's
size, which is what lets it grow.

## Who reads an organization, and why

| Reader | Where it runs | What it reads |
|---|---|---|
| Access checks on org routes (`api/orgs.rs`, `api/approvals.rs`, `consent_page/orgs.rs`) | the node the client reached | the org record: a role, `may_grant`, `standing_of` |
| App access (`may_reach` in `api.rs`, `api/calls.rs`, `node/component.rs`) | the node the client reached, then the app's leader | the org record of the app's organization |
| Host functions on a caller's standing (`component.rs`, `with_org`) | the app's replicas, during a run | the org record |
| Xcall delegation (`node/component.rs`) | the calling app's leader | the target app's org record |
| Invites, sign-up with an invite (`api/auth.rs`, `consent_page.rs`) | the node the client reached | the tenant's `invites` |
| Org writes (`sys_write` routed to the tenant) | forwarded to the tenant leader (`internal/system`) | the tenant's state, at apply |

Two groups of readers stand out:

- **App replicas read their organization on every run.** A node that hosts an app needs its
  organization's record at hand, as it needs the app's own state.
- **The node a client reached reads it once per request,** for the access check, before it
  forwards or answers.

## Design

### 1. Who holds a tenant group

A node holds organization X's tenant group when:

- it is one of the group's **three placed voters** (as now); or
- it **hosts a replica of one of X's apps**, as a learner; or
- the group is **moving** to it (a learner while it catches up, as now).

No other node holds it. `add_system_learners` becomes `tend_tenant_learners`: the tenant's
leader adds the replica nodes of the organization's apps (from root's mirror, which names each
app's replicas) and removes learners that no longer host one. A node that leaves a group drops
its data (`Engine::remove_group`).

So a node holds the tenants it votes in plus those whose apps it runs: about `3/N` of the
organizations, plus the ones its apps belong to. App runs keep reading the organization locally,
with no new round trip on the hot path.

A tenant always has three voters; how many learners it has depends on its apps. Each app has
three replicas, and a replica on one of the tenant's voters adds nothing, while one elsewhere adds
that node as a learner: an organization with no apps, or with apps only on its voters, has none;
one whose apps are spread over 40 nodes is held on about 43. Those nodes run its apps, so they
need its record at hand anyway; placement preferring an organization's voters for its apps would
keep the count low (see open questions).

### 2. Root records where each tenant lives

Root keeps `tenant_groups: org → group` and, until its leader first records its voters, its
founding voters (`founding`, `FoundGroup`; `NoteGroupVoters` drops them, from
`Feature::FoundingUntilVoters` on). It gains `group_voters: group → voters` (a `TrackedMap`, one
row per group), written by a tenant or session group's leader when its voters change
(`NoteGroupVoters`, like an app's replica move), so a node that holds no copy knows where to ask. A node keeps the leader it last heard from each group and
follows `NotLeader` redirects.

### 3. A node that holds no copy: ask the leader, or send the client to a holder

Every node still answers every request. A request for organization X that reaches a node holding
no copy of X is answered one of two ways: the node asks X's leader a question, or it passes the
whole request to a node that holds X.

**Ask the leader (`internal/org-read`).** A new peer route answers a small typed question about
one organization, with the read index it answered at:

```text
OrgQuery::Role { account }               -> Option<OrgRole>
OrgQuery::Standing { accounts }          -> standing_of(accounts)
```

- The asking node finds the leader locally: root names X's tenant group (`tenant_groups`) and its
  voters (`group_voters`, step 1), every node holds root, and the node keeps the leader it last
  heard from each group, following a `NotLeader` redirect when leadership moved.
- The tenant's leader answers after it confirms leadership, in a round shared with the others
  asking (`led_read_index`), so the answer is as fresh as `org_fresh` is today. It rides the
  batched `internal/read-index` request when the asking node asks the same leader about other
  groups (`Node::leader_index`).
- An answer is reused within `Config::sys_read_lease`, as an index is today (zero by default:
  each request asks), and a write to X through this node drops X's answers.

**Pass the request to a holder (`api/relay.rs`).** A route naming X (`{org}`) or one of its
apps (`{app}`) goes whole to a node that holds X: the method, path, query, headers and body over
the peer channel, and the answer streams back, so an event stream passes through. For `{org}`
that is the leader that last answered for X's tenant group, then its voters; for `{app}`, the
app's replicas, each of which holds X. The holder judges the caller's credential (a bearer token
every node reads) and the request as if the client had reached it, and a passkey challenge it
begins is taken from it by whichever node the approval reaches (`internal/challenge/take`). A
read that reaches no holder tries the next; any other request is sent once, so a write that may
have applied is never sent twice. A relayed request is marked (`x-calimero-relayed`), and a node
that receives one for an organization it holds no copy of answers `503` rather than relay it on.
That refusal carries the same mark when nothing ran yet; the relaying node then reads the holders
again and asks one it has not asked, a write too, since the app may have moved meanwhile.
`internal/` and `ops/` routes are never relayed.

Why relay rather than answer `421` naming a holder: the clients follow `421 NOT_LEADER` only for
an app's calls, and only when asked to (`Transport::follow_leaders`, mero-js `followLeaders`);
mero-js moves on only on `421 WRONG_NODE`. A `421` for organization pages would have needed every
client changed and released. A relay changes no client, and it is how an app's calls already
reach its leader.

**Which cases take which path.** With mdma sending clients to a holder, these remain:

| Case | Why no single node fits | Path |
|---|---|---|
| A page across organizations | a person in five organizations; no node holds all five | org-read |
| A governance command judged in several organizations (`Node::standing`: approvals, undo, update policies, deployments) | the actor's standing in each organization the rules name | org-read |
| Account and session routes | any node serves them, and they read the person's standing | org-read |
| Any route naming one organization or one app (`{org}`, `{app}`) | the client reached a node without a copy | relay |
| A copy just moved | an app moved or a voter was drained after the client was routed | relay |
| A route that names one organization in its body (`POST /apps`, `POST /consent/requests`) | the organization is in the body, or chosen by the node (the account's only or personal organization, or one made for the instance) | relay from the handler, with the organization chosen (`x-calimero-relay-org`, from an identified peer only) |
| Sign-up with an invite | the client arrives before it knows the organization; root's `invite_org` names it, and the passkey ceremony stays on the node the person reached | org-read (the invite) |

An xcall needs nothing new: it reaches only apps of the calling app's organization
(`same_boundary`), and the calling app's leader runs an app of that organization, so it holds a
copy (section 1).

**Why a client reaches a node without a copy.** A client attests a node and keeps its sealed
channel, since a new one costs a new attestation check, so it stays on the node it signed in
through when it opens an organization; account routes have no right node; copies move after mdma
routed the client (rebalancing, a drain, an app's replica move); a holder fails and the client
reconnects to whichever node answers; and one session spans several organizations.

**Event streams need nothing new.** `/apps/{app}/events?watch=true` on a node that does not run
the app is relayed from one of its replicas (`internal/events`, `Node::peer_stream`), and the
replica judges each event against its own state. Every replica of an app holds its organization
(a voter or a learner, section 1), so a removed member stops receiving at once, as today; the
node the client reached only passes the bytes on.

**Latency is unchanged for a fresh read.** An access check on a node that is not the tenant's
leader already asks the leader for a read index and waits until its copy applied it
(`org_fresh`), one round trip per request with the default lease of zero:

| Where the request lands | Now | After |
|---|---|---|
| The tenant's leader | local | local |
| Another voter, or a learner | one round trip to the leader | the same |
| A node with no copy | (none now) | one round trip, which carries the answer |

A node with no copy pays what a follower pays now, and gets the answer instead of an index to
wait for. The costs: a round trip inside the cluster (about a millisecond in one datacenter, tens
between regions), more questions on tenant leaders (those that arrive together share one
confirmation), and one extra hop after a leader moves.

`Node::sys_org`, `org_of`, `standing` and `org_fresh` keep their signatures where they can. A
caller that only needs a role or a standing (governance standings, account routes, pages across
organizations) moves to the queries; the callers that pass a closure over the whole
`SystemState` (`sys_org(org, |s| ...)`) are on routes that name the organization, so the request
is relayed before they run.

The answer is the organization as the accounts asked about see it (`Org::as_seen_by`): every
field as it stands, each roster (members, capabilities, member metadata, each team's rows) cut to
those accounts, so every check that judges one of them (a role, a team, an app team, the
organization's mode) answers on it as on the whole record, and its size is that of the accounts
asked about (at most `MAX_ORG_READ_ACCOUNTS`, 16), not of the organization. `Role` and
`Standing` are both read from it.

**Why not forward the whole request** to a member, as app calls are forwarded? The request's
other reads (root, the caller's session) are on the node the client reached, an org page mixes
several organizations, and a forwarded request carries the caller's judged identity to another
node. A typed query keeps every judgment where it is made today and moves only the facts.
Forwarding stays as the path for org **writes** (as now).

### 4. Clients go where their organization is

mdma sends a client to a node that holds its organization where it can (one of the tenant's
voters, or a node that hosts the app it uses), so most requests read locally and the query path
is the fallback. Each node exposes the tenants it holds in `/ops/groups` (already per group).

### 5. Turned on by the cluster version

Since 1.0.0 this is on from genesis: the 1.0 hard cutover dropped every release candidate's
feature gates, `TenantsOnReplicas` with them. What follows is how it rolled out before.

`Feature::TenantsOnReplicas`. Below it, every node holds every tenant (as now), so a node of the
release before never meets a tenant it does not hold. From the version on, tenant leaders stop
adding other learners and remove them; nodes answer and use `internal/org-read`. Nothing new is
logged below the mark: `NoteGroupVoters` is refused `409 FEATURE_NOT_ACTIVE` until then.

## What does not change

- Authority: a tenant still judges its entries from its own log; a remote answer is the
  tenant's own applied state at a read index, never root's mirror.
- Root's mirror stays on every node, for routing, placement, Raft admission and quotas. Since
  [calimero-network/core#5781](https://github.com/calimero-network/core/pull/5781) it is
  tables: each organization a row (`orgs`), its members, capabilities and member metadata rows
  of their own (`orgMembers`, ...), so a membership change writes one row on root too. It still
  holds every membership on every node and grows with people, so narrowing it to what root
  reads (no member lists) is a later step.
- Session groups: four, held by every node (sessions are read on every request). Not in this step.

## What it buys

| At 20,000 organizations | Now | After (100 nodes) |
|---|---|---|
| Tenant Raft cores per node | 20,000 (~1.5 GB) | ~600 voted + those of hosted apps |
| Tenant writes applied per node | all | its tenants' |
| Copies of root's registries per node | one per organization | one per held tenant |

The cost: a request that reaches a node holding no copy of its organization pays one round trip
to the tenant's leader, cached for the read lease. With mdma routing clients to a holder, that
is the exception.

## Tests

- **Holding:** a 5-node cluster, organization X on voters {1,2,3}, its app on {3,4}: X is held on
  {1,2,3,4}, not on 5; moving the app to {4,5} adds 5 and drops nothing else; deleting the app
  drops 4's and 5's copies.
- **Access judged fresh from a non-holder:** a member removed through node 1; a request from that
  member to node 5 is refused at once (the regression
  `a_member_removed_from_the_org_does_not_reach_its_app_on_a_follower_behind`, run against a
  non-holder).
- **Leader moves:** the tenant's leader changes; node 5's next query follows the redirect.
- **Relay:** a read, a write and a passkey-confirmed write of an organization through a node
  without a copy are answered by a holder; an app's call and strong view likewise reach a
  replica; and with no holder left a relayed request answers `503`, never relayed on.
- **Body-named organizations:** `POST /apps` through a node without a copy, with the
  organization named and chosen; a consent request made and approved on a holder; a sign-up
  with that invite through the node without a copy; an existing account accepting an invite
  there, and the spent invite leaving root's directory. None reads the organization fresh there.
- **Relay edges:** a client's own `x-calimero-relay-org` is ignored, sent to a holder or through
  a relay; a read goes on to the next holder when the first is down; a fresh read without a copy
  fails at once and is counted, so the counter the other tests check can move.
- **Rollout:** a cluster below the version keeps every learner; raising it removes them, and
  every org route still answers on every node.
- **Upgrade case:** `group_voters` is a new kind of stored data: a case in
  `crates/node/tests/fault/upgrade_cases/` once the upgrade path runs again (it is skipped while
  `.github/upgrade-from` declares rc.41's cutover).
- **Measure:** `scale_load --urls` on separate machines, groups and memory per node before and after.

## Steps

1. `NoteGroupVoters` and `group_voters` on root (gated), written by each tenant and session
   group's leader Done:
   [calimero-network/core#5816](https://github.com/calimero-network/core/pull/5816).
2. `internal/org-read` for `Node::standing`, and a relay of every route naming an organization
   or an app to a node that holds it (behaviour-preserving: a node that holds the tenant answers
   locally, and every node holds every tenant until step 3). Done:
   [calimero-network/core#5843](https://github.com/calimero-network/core/pull/5843).
   Then the routes that name an organization only in their body: `POST /apps` and consent
   requests are relayed from their handlers (`relay::for_subject`), with the organization the
   relaying node chose when the body named none; a sign-up with an invite, and the unbinding of
   a spent invite (`Node::unbind_if_spent`), ask the organization's leader (`internal/org-read`
   answers an invite and the member ids). `Node::org_fresh` on a node without a copy fails at
   once and is counted (`Node::fresh_without_copy`), never judged on root's mirror, so a route
   that does not relay yet shows in tests. What still reads root's mirror, as it does on every node
   today (a lag like a learner's, no worse): the listings across an account's organizations.
   `GET /apps` and `GET /auth/apps` read an organization from its tenant group on a node that holds
   a copy and from root's mirror on one that holds none (`GET /auth/apps` also judges an owner or
   admin from root's mirror everywhere); `GET /auth/me`, private releases in `GET /packages` and the
   updates page read root's mirror on every node, holders included. Decided: these listings stay on
   root's mirror with the lag documented on each route and in `reads.mdx`, and regression tests show
   each (`a_listing_through_a_node_without_a_copy_trails_a_membership_change_by_the_mirrors_lag`,
   `the_accounts_apps_through_a_node_without_a_copy_trail_a_removal_a_holder_sees_at_once`,
   `three_listings_read_roots_mirror_on_a_holder_too`). The fix, if the lag proves too long, is to
   ask each organization's holder (a bounded fan-out); making root's mirror read-your-writes was not
   chosen. A removed member sees a stale listing but cannot open the app, as each app route is
   relayed and judged fresh. The lag was measured in one process only (a five-node in-process
   cluster: a few milliseconds after a write, about half a second once root's mirror had been held
   back and released); nothing records it over a real network. What must not, and step 3
   settles: an app replica reads its organization on every run, watch and event (`component.rs`
   `with_org`, `api/watches.rs`, `local_events`), so a replica holds its organization's copy and
   waits for it, never root's mirror. An install whose organization is chosen on the consent
   page itself is approved on the node that holds the request; through a node without a copy of
   the chosen organization it answers `503`.
3. Done (on [calimero-network/core#5851](https://github.com/calimero-network/core/pull/5851)):
   from `TenantsOnReplicas` on, `Node::meant_to_hold` decides who holds a tenant group: the
   voters root names (`group_voters`, else `founding`), a node whose own copy says it votes until
   that copy has known no leader for `read_wait` (2 s), and the replicas of the organization's apps (`SystemMachine::apps_on`). The group's voting leader
   adds the replicas as learners and removes every other learner (`Node::tend_tenant_learners`,
   `calimero_log::Group::remove_learners`); a node no longer meant to hold a group drops its copy
   after `TENANT_DROP_GRACE` (10 s), so a move does not drop and catch up a copy in a turn. A
   move of a group's voters names the old and new voters on root together first
   (`Node::tend_placed_voters`), so the new ones hold the group before they join, and root keeps
   naming them until the last has caught up (`Node::record_group_voters`). "Holds no copy" is
   "is not meant to hold one" (`Node::reads_org_remotely`): a node meant to hold a copy it has
   not caught up yet waits for it. An organization made a moment ago is held everywhere until its
   group is founded, so a request waits for root to name the voters first
   (`Node::await_org_placed`) and never decides one way and judges the other. A system write
   about an organization a node holds no copy of is written by a holder
   (`internal/system/write`, `Node::sys_write_on_holder`): judging it and bringing the tenant's
   replica of root in step need the tenant's records. The switch `TENANTS_HELD_WHERE_USED` is
   gone. Test: `an_organization_is_held_by_its_voters_and_its_apps_replicas_only`.
4. Tests above, docs ([replication](https://calimero-network.github.io/core/protocol/replication/),
   [reads](https://calimero-network.github.io/core/protocol/reads/)), mdma routing to a holder, and
   a count of the requests that reach a node without a copy (by path), which decides whether
   `MayGrant`, `Invite` and `Record` become queries. Done on
   [calimero-network/core#5851](https://github.com/calimero-network/core/pull/5851): the tests and
   docs; every client in `sdks/clients/` and `calimero-client` follows `x-calimero-holders`, so an
   organization or app costs a client about one relay; `calimero_relayed_requests_total{path}`
   counts relays by route template and `calimero_org_fresh_reads_without_copy_total` the fresh
   reads refused on a node without a copy. Not done, each filed as an issue: mdma sending a client
   to a holder first (the holder hint already saves all but one relay per organization, and mdma
   would have to learn which nodes hold which organization); the listings across an account's
   organizations that still read root's mirror; a check that every route naming an organization or
   app relays or answers locally; the session groups, which every system member still holds; and
   measuring on separate machines (`scale_load --urls`).
5. Done: a new app is placed on its organization's tenant group voters first
   (`placement::choose` prefers them within its zone-first rule, `Node::place`), so an
   organization with one app on three replicas is held by three nodes, not up to six. A voter is
   passed over only for a zone the others leave uncovered or when it may not hold the app; apps
   already placed stay where they are. Test: `an_organizations_first_app_lands_on_its_tenant_voters`.
   Not done: a tenant group's voters, when they move, do not yet prefer nodes that run the
   organization's apps.

## Open questions

- **Organizations with apps everywhere.** An organization whose apps are on most nodes is held on
  most nodes. That is the right cost (those nodes run its apps); placement puts a new app on its
  organization's voters first (step 5), so only an organization with apps beyond them, or placed
  before step 5, reaches more nodes.
- **Invites looked up by key** (sign-up, `api/auth.rs`): root's `invite_org` maps the invite to
  its organization, so the node knows whom to ask. Confirm every invite path goes through it.
- **Very large organizations:** an `OrgQuery::Record`, if added, would return the whole member list. A member cap,
  or paged member queries, before an organization reaches hundreds of thousands of members.
- **Root's mirror size** at 1M people: measure, then decide whether the mirror drops member lists.
