# Releasing

How a change in this repository becomes a release, and the rules every
calimero-network repository that ships releases follows. Agents and people read
this before committing, titling a pull request, or releasing.

This file is also the canonical copy of the shared rules: the section between
the `shared-release-rules` markers is copied verbatim into the `RELEASING.md` of
mero-js, mero-react, calimero-client-py, swift-sdk and kotlin-sdk.

<!-- shared-release-rules:start -->
## Shared rules

These rules are the same, word for word, in every calimero-network repository
that ships releases. The canonical copy is in
[core's RELEASING.md](https://github.com/calimero-network/core/blob/master/RELEASING.md);
change it there first, then copy the text between the `shared-release-rules`
markers into each repository unchanged. What differs per repository (branches,
tags, where things are published, manual steps) is in the repository section.

### The PR title is the release commit

Pull requests are squash-merged, so the PR title becomes the single commit that
lands on the default branch, and that commit is what release automation reads.
Commits inside the PR do not count. Write the title as a
[Conventional Commit](https://www.conventionalcommits.org/), lower case:
`<type>(<optional scope>): <subject>`.

Where a repository releases from its commits (semantic-release; the repository
section says whether it does), the type picks the version bump:

| PR title | Release |
| --- | --- |
| `feat: ...` | minor |
| `fix:`, `perf:` | patch |
| `docs:`, `chore:`, `refactor:`, `style:`, `test:`, `build:`, `ci:`, `revert:` | none |
| `<type>!: ...`, or a `BREAKING-CHANGE:` footer | major |

- Only the hyphenated `BREAKING-CHANGE:` footer keyword makes a major (besides
  `!`). The commit parser matches note keywords case-insensitively at the start
  of any line of the message, so with the default keyword `BREAKING CHANGE` a
  body line that happened to wrap onto "breaking change ..." published
  mero-react 7.0.0 from a commit that touched only CI and a test fixture. The
  `.releaserc.json` files therefore set `parserOpts.noteKeywords` to
  `["BREAKING-CHANGE"]`, and prose that says "breaking change" does nothing.
- Prefer `!` in the title over the footer: the title is visible in review,
  while the squash commit's body is whatever the merge dialog fills in.
- Only `feat:`, `fix:` and `perf:` release (plus a major from `!` or the
  footer); every other type releases nothing. A change to what users read in
  the package (a README shipped to npm, docstrings) that should reach them is
  titled `fix(docs):` (a patch). To ship a change that touches no feature or
  fix (e.g. a dependency bump consumers need), title it `fix(deps): ...`.
- Choose the type for what the change does to whoever depends on the release,
  not for the size of the diff.

### What counts as breaking

For a library (an SDK, a client, a package other code imports), a change is
breaking when code that built and worked against the previous release can stop
building or behave differently:

- an export, type, method, function or field is removed or renamed;
- a signature changes (a parameter added without a default, a parameter or
  return type changed, a call that becomes async);
- a field of a request, option or config type becomes required;
- accepted values narrow (an enum loses a member, validation refuses input it
  used to accept);
- the error a caller can catch or match on changes type or code.

Additions (a new export, method or optional field) are `feat`.

For an app or a service (a node, an image, a deployed backend), breaking is
what its users or operators must act on: an API route or field removed or
changed, stored data or a wire format that the previous release cannot read
or that cannot be read back, configuration or flags that must change, clients
that must upgrade first. Core declares these through its
[compatibility rules](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/operate/compatibility.mdx)
(deprecations, hard cutovers), not through the title alone.

### Releases happen on merge, through automation

- A repository's workflows release it, triggered by a merge to the release
  branch (or, where the repository section says so, by a tag a human pushes).
  When a workflow's tag or pull request must start another workflow, it acts as
  the organization's GitHub App (`vars.ACTIONS_APP_ID` /
  `secrets.ACTIONS_APP_PRIVATE_KEY`): anything pushed with `GITHUB_TOKEN`
  starts no workflow.
- Never push a tag, create a GitHub Release, publish a package or image, or
  edit a version number by hand, unless the repository section names that
  step as manual and a human asked for it.
- AI agents never do any of these without a human's explicit approval, even
  when the repository section lists the step. An agent's part ends at a pull
  request with the right title.
- A bad release is fixed by the next release (a `fix:` pull request), not by
  moving or deleting a tag: npm, PyPI, Maven Central and crates.io never take
  a published version back.

### SDK regenerate pull requests

The SDKs under `sdks/` generate their HTTP clients from `docs/public/openapi.json`.
When it changes on master,
[`sdk-regenerate.yml`](.github/workflows/sdk-regenerate.yml) regenerates every
SDK on the machine-owned branch `chore/sdk-regenerate` and opens (or refreshes)
one pull request in core. Core's classifier titles it from what changed for
callers: `feat(sdks)!:` (labelled `api-breaking`) when something a caller uses
was removed or changed, `feat(sdks):` when something was only added,
`chore(sdks):` otherwise. The SDKs ship with core's next release either way.

Don't retitle these down; retitle up if the classifier missed a break. Don't
push to `chore/sdk-regenerate`; the workflow force-pushes it. Fix the document
or the generator instead.

### A major stops the fleet's automatic bumps

When a package is published, its repository's fleet-bump workflow opens a pull
request in every consumer listed in its `.github/fleet.json`.
`bump-fleet.sh` skips a jump across a major version unless the run sets
`allow_major` (core's fleet bump does not: it crosses a major in a pull request
flagged breaking, see core's repository section), because such a bump
would arrive red on every release. So after a major, consumers stay on the old
major and stop receiving that package's releases until someone moves them on
purpose: plan the consumers' migration pull requests as part of shipping a
major, and expect an accidental major to cut the whole fleet off silently.

### Pre-release lines

Some repositories also publish pre-releases (core's `X.Y.Z-rc.N`).
Which branch makes which kind of release, and
how a pre-release line becomes a final, is in the repository section. Promoting
a line is a human's decision.

### Before you commit, title a pull request, or release

1. The title is a Conventional Commit whose type matches the table above and
   the breaking rules.
2. A breaking change has `!` in the title and says in the PR body what callers
   must change; where the repository keeps a hand-written changelog, the PR
   adds its entry.
3. Version fields, tags and release configuration are left alone unless that is
   the point of the PR and a human asked for it.
4. After the merge, check that the release landed as the repository section
   describes.
<!-- shared-release-rules:end -->

## This repository: core

Core does not release from commit types. Its release (`X.Y.Z`) is chosen by hand,
and each cut of it is numbered by CI; the rules above still apply to every title
(the `PR Title` check lints them) and to what counts as breaking.

### How a release is cut

- **Version.** The one release of every public crate, `merod` and `meroctl` is `version` under `[workspace.metadata.workspaces]` in the root
  `Cargo.toml` (`1.0.0-rc.47` at the time of writing). Only its `X.Y.Z` names the
  release; a candidate suffix the commit still carries (`-rc.47`) is ignored by a cut.
  The SDKs' root `VERSION` states the same (`python3 scripts/sdks.py version-sync`
  writes it into every SDK's version files; the `SDK scope` job fails while they differ).
- **The cut's name.** A cut of `X.Y.Z` is named `X.Y.Z-rc.N`, where `N` is one more
  than the highest `-rc.N` of any tag from 1.0.0 on (`scripts/release-cut.py`): one
  counter shared by every release, never reset (the 0.x lines
  kept their own; 0.11.0 reached rc.90). `release.yml` reads the tags and creates the
  new tag while holding a lock (the `release-cut-name` concurrency group), so two cuts
  never take the same number. The binaries, the image, the crates and the SDKs all
  carry that name: the binaries through `CALIMERO_RELEASE` (`--version` prints it as
  `X.Y.Z+rc.N`), the crates and SDKs through `scripts/release-cut.py stamp` in the job
  that publishes them. A re-run of a cut's run reuses the name its commit already
  carries.
- **Release pull request.** A pull request titled `chore(release): cut X.Y.Z`, where
  `X.Y.Z` is the release `Cargo.toml` carries (a title for another release fails the
  run). The title is what makes its merge a cut; the pull request changes whatever the
  cut needs (the upgrade path pin, docs), and the version only when the release itself
  moves (freezing moves master to the next minor). Cuts run from master only:
  cutting from `release/X.Y` branches waits on restricting who can create them.
  Deciding to cut a release and merging this pull request is
  a human's call; an agent drafts one only when asked. It runs `e2e.yml` in full
  before it merges (any other PR runs it after, on master): the merge publishes. Cut
  it from a green master, with no open `master is red` issue. Its
  `Release cut compatibility` check prints what the cut breaks and fails a flag day
  the body does not acknowledge (below, "Cutting a flag day").
- **Release notes, not a changelog file.** Core keeps no `CHANGELOG.md`: a
  hand-written one conflicted in nearly every pull request. The release's notes
  are generated when it is created (`gh release create --generate-notes`): every
  pull request merged since the previous release, by its title. So the title
  is the changelog entry: what changed, for whom, with `!` when it breaks
  something (a hard cutover always does). What a caller or operator must do goes
  in the PR body, which the notes link. Entries up to 1.0.0-rc.30 are in the
  [last `CHANGELOG.md`](https://github.com/calimero-network/core/blob/5757c837baf65fc1b58c79b111c489acfb05a300/CHANGELOG.md).
- **Merge to master.** [`release.yml`](.github/workflows/release.yml) runs on
  every push to master. Its `prepare` job looks for a cut among the
  pushed commits (`chore(release): cut X.Y.Z`, wherever the merge queue put it); for
  one, it names the cut and creates the GitHub pre-release and its tag `X.Y.Z-rc.N`
  (the bare version, no `v`) at the pushed head. Any other push builds and releases
  nothing. Only a cut builds the
  binaries and the image, tests the image (`E2E on the merod image`), and then
  publishes. A manual dispatch of `release.yml` builds and tests the version the tree
  states without publishing.
- **The upgrade path pin.** Once the cut's assets are up, `release.yml` opens the
  pull request `chore(release): upgrade path from X` that sets `.github/upgrade-from`
  to `X` and adds `X` to `upgrade_from` in `compat.yaml` (below, "The upgrade path
  pin"). Hard cutovers set the pin to `hard-cutover: ...` instead. See
  [CONTRIBUTING.md, "Cutting a release"](CONTRIBUTING.md#cutting-a-release) and
  [Compatibility](docs/src/content/docs/operate/compatibility.mdx).

### The upgrade path pin

Every PR's `Upgrade path` job rolls a cluster on the release in `.github/upgrade-from`
onto the PR's `merod`, and a release cut's `Upgrade range` rolls one from every build in
compat.yaml's `upgrade_from`, which is also what `Release cut compatibility` and mdma
read to decide whether clusters on the previous release roll in place. After a cut
publishes `X`, both must name `X`, so the next cut is tested as an in-place upgrade from
it.

[`upgrade-from-pin.yml`](.github/workflows/upgrade-from-pin.yml) does that: `release.yml`
calls it once the cut's binaries and kv fixture are uploaded (`Open the upgrade path PR`).
On master's tree it checks that `X` is published (the release is no draft and lists
`SHA256SUMS`, `kv-store-test-fixture.mpk` and `merod` and `meroctl` for both Linux triples;
`scripts/fetch-release.sh X` fetches them as the job does, checked against `SHA256SUMS`),
then [`scripts/release/upgrade-from-pin.py`](scripts/release/upgrade-from-pin.py) writes the
pin and `upgrade_from` and requires `compat.py check` to pass. With the binaries it
fetched, it records `X`'s replay fixture
([`upgrade_fixture.py`](crates/node/tests/fault/upgrade_fixture.py) into
`crates/node/tests/fixtures/upgrade/X`, which `upgrade_replay` replays) and requires
`scripts/check-replay-fixture.py`, the `Scope` job's check that the pin has one, to pass:
a pin without its fixture fails every check of its pull request. As the organization's
GitHub App, it pushes the branch `chore/upgrade-from-X` (rebuilt from master on a re-run)
and opens, or refreshes, the pull request `chore(release): upgrade path from X`; its own
`Upgrade path` run is the first from `X`. Only an open pull request is refreshed (below,
"How consumers are bumped"). Then it closes the pull requests an earlier
cut's run left open (`scripts/close-superseded-pins.py --kind upgrade-from`, below, "How
consumers are bumped"). Merging it is a human's call, like every pull request.

- `upgrade_from` keeps the builds it lists and gains `X`, except a build a declared hard
  cutover is newer than, which can no longer roll in place and is dropped (`compat.py
  check` refuses one). Pruning releases that left `support_window_days` stays with the
  release owners.
- After a hard cutover (the pin is `hard-cutover: ...`, `upgrade_from` is empty), the
  first cut that carries it puts a version back: the cutover's `since` is that cut or
  earlier, so `X` reads its own data and is listed. For example, `1.0.0-rc.46` carries
  the cutover core#6008 and core#6009 declare (`since: 1.0.0-rc.46`): after it, the pull
  request pins `1.0.0-rc.46`; after `1.0.0-rc.47`, `1.0.0-rc.47`, and the cut after that
  is tested as an upgrade from it.
- It opens nothing, and the run's summary says why, when the pin already names `X` or a
  later release (a re-run of an older cut), or when compat.yaml on master declares a hard
  cutover newer than `X` (one merged after `X` was cut). Then master does not read what
  `X` wrote: listing `X` would make mdma roll clusters across the cutover in place, and a
  pin `upgrade_from` does not list fails `compat.py check`, so the `hard-cutover:` pin
  stays and the next cut is a flag day for clusters on `X`, which its pull request
  acknowledges ("Cutting a flag day", below). That cut's own run then pins it.
- To run it by hand (a cut published before this workflow, or a run that failed):
  `gh workflow run upgrade-from-pin.yml -f version=X` writes the pin and the body to the
  run's summary, uploads the recorded fixture as the artifact `replay-fixture-X` and
  pushes nothing; add `-f dry_run=false` to open the pull request.
  Locally, with `gh release view X --json tagName,isDraft,assets > release.json`:
  `python3 scripts/release/upgrade-from-pin.py X --release release.json` prints what it
  would do (`--write` writes the two files).

### Cutting a flag day

A cut is a flag day for the clusters on the release before it when that release
cannot roll onto it in place: compat.yaml declares a `hard-cutover` break with
`since` after the previous published release and up to this cut, or its
`upgrade_from` does not list the previous release (mdma offers only the jumps it
lists). Every such cluster is recreated, and, with no data carried, every app on it
starts empty. 1.0.0-rc.46 was one (core#6008, core#6009) and nobody noticed until
after it was published; a cut now says so before it merges.

The `Release cut compatibility` check (`release-cut-compat.yml`, on every pull
request; any title but `chore(release): cut X.Y.Z` passes) runs
`scripts/release-cut.py check-compat`. It names the cut (`X.Y.Z-rc.N`, as
`release.yml` will), takes the previous published release (the highest candidate or
final tag from 1.0.0 on below it), and prints:

```text
This cut of 1.0.0 is named 1.0.0-rc.46; the previous published release is 1.0.0-rc.45.
Hard cutovers this cut introduces (compat.yaml breaks, since in (1.0.0-rc.45, 1.0.0-rc.46]):
  - since 1.0.0-rc.46 core#6008 core#6009: Receipt v2 changes the digest a job node signs ...
compat.yaml upgrade_from does not list 1.0.0-rc.45 (empty): mdma offers no in-place jump from it onto this cut.
FLAG DAY: every cluster on 1.0.0-rc.45 is recreated on 1.0.0-rc.46, not rolled; with no data carried, every app on it starts empty.
::error::this cut is a flag day for clusters on 1.0.0-rc.45: the PR body needs a line `Flag day accepted: ...` and a line `Data: ...`
```

A flag day passes only when the release pull request's body carries both lines
(leading `-` or `**` are fine; lines in HTML comments or code blocks do not count):

- `Flag day accepted: <why this release recreates clusters, and who agreed>`
- `Data: none carried`, or `Data: <the migration that carries the data>`

Once compat.yaml names a `baseline` (set at the freeze before 1.0.0 is promoted, or
once from `null` by any pull request: "The compatibility promise", below), `Data: none carried`
fails outright, as mdma refuses a release that names a baseline with
`data_handoff: none`: a flag day after a promoted release carries its data
("Flag day", below). A hard cutover whose `since` is after the cut's name fails too:
set it to the name the check prints.

Run it before opening the pull request, with the body in a file:

```bash
python3 scripts/release-cut.py check-compat --body pr-body.md
```

It reads the tags with `git ls-remote --tags origin` (`--tags FILE` lists them
instead) and checks the tree's release as a cut (`--subject` checks a title).
Edit the body and the check runs again. To make it gate merges, add
`Release cut compatibility` to the required status checks of the `master` ruleset;
it reports in the merge queue as skipped, which passes.

### compat.yaml

`compat.yaml` at the root declares what this release line promises, and
`scripts/release/compat.py` is its only reader in this repository:

- `version`: the line's `X.Y.Z` (the workspace version without `-rc.N`).
- `baseline`: the last promoted release the line moves from; `null` until the freeze
  before 1.0.0 is promoted sets it, or any pull request sets it once from `null`
  ("The compatibility promise", below).
- `upgrade_from`: every build a cluster may roll forward from in place, which is
  every release still inside `support_window_days`. For 1.0.0, the release owners
  write here, at freeze, every rc production clusters run (read from mdma).
  `.github/upgrade-from` names one of them, or declares a cutover and the list is empty.
- `breaks`: every declared break, oldest first (`since` its first build; `kind`
  `hard-cutover`, `client-visible` or `deprecation`). A deprecation is declared here
  at least 3 releases and 90 days before the removal.

Who reads it:

- `Release records` (`release-records.yml`, every PR): `compat.py check` fails unless
  `version` is the workspace's, `.github/upgrade-from` is in the range, no build in the
  range is older than a declared `hard-cutover` break, and a
  `hard-cutover` or `client-visible` break after `baseline` moves the major exactly
  once (and nothing else moves it). Which part moves is `compat.py part`.
- `upgrade-from-pin.yml`, after a cut publishes: adds the cut to the range ("The
  upgrade path pin", above).
- `E2E` on a release-cut PR: `Upgrade range` runs the upgrade path from every build in
  `upgrade_from`, besides `Upgrade path` from `.github/upgrade-from` on every PR.
- `Release cut compatibility` on a release-cut PR: the hard cutovers since the
  previous published release, and whether `upgrade_from` lists it ("Cutting a flag
  day", above).
- The promotion of `releases/production.yaml`: a move across a `hard-cutover` break is
  a flag day (`compat.py cutovers FROM TO` exits 4), which needs two approvers and a
  fresh backup; `compat.py notes FROM TO` lists the breaks for the PR body.
- mdma reads it at a release's tag: it offers a cluster only a jump `upgrade_from`
  lists, and takes the hard cutovers from `breaks` (this replaces its hand-written
  `CUTOVERS` list).

Versions order on the clean version, then the build counter: `1.0.0-rc.41` and
`1.0.0+rc.41` are one build.

### The compatibility promise

The rules are in [the compatibility page](docs/src/content/docs/operate/compatibility.mdx), which is their single source.

- The API has no version prefix; it changes only additively between majors.
- A deprecated route or field lasts at least 3 releases and at least 90 days, whichever is longer.
  `scripts/check-api-compat.py` refuses a removal before both (`MIN_DEPRECATION_RELEASES`, `MIN_DEPRECATION_DAYS`).
- A hard cutover ships only in a major release once 1.0.0 is promoted.
  `compat.py check` refuses a break after `baseline` on a version that does not move the major, and `scripts/check-api-compat.py` refuses a new `[[cutover]]` entry there.
  A `[[cutover]]` allows a removal after the baseline only if its `since` is after the baseline, so the entries from the release candidates allow nothing.
  `baseline` is set once, from `null`, by any pull request, to a final version whose major is the version's or above; after that only a release cut changes it, and only forward to a final version.
- A route, or a `.nest(...)`, under a version prefix (`/v1/...`) is refused by `scripts/check-api-compat.py`.
- A new or edited `[[deprecated]]` entry is dated the day of the change or up to 7 days before (CI re-dates a PR's merge commit), so the 90 days cannot be backdated far.
- `Upgrade path` warns on a pin behind the newest published tag, and fails a release cut, as a pull request or a merge-queue entry, until the pin names it.
  A cut is a change titled `chore(release): cut ...`, or one that moves `Cargo.toml` to a version with no GitHub Release (`scripts/is-release-cut.sh`, shared with `E2E`); the workflow passes the verdict as `PIN_BEHIND_FATAL`.
  An upgrade that loses data fails on any PR.
- `Upgrade path` fails on a `hard-cutover:` pin once `compat.yaml` names a `baseline` (unless that line moves the major). On one whose cut is already published (the pin must put a version back) it warns on an ordinary PR and fails a release cut, as a pin behind the newest tag does, so no PR is red between a cut's tag and its pin PR.

The baseline is set at the freeze, in the last pull request before the promotion: `compat.yaml` at `version: "1.0.0"` with `baseline: "1.0.0"`, and `.github/upgrade-from` pinned to a release candidate listed in `upgrade_from`, not to a `hard-cutover:` line.
`compat.py check` accepts that state, and from then on `Compatibility` and `Upgrade path` hold every change to the rules above.
Promoting 1.0.0 is a dispatch of `release.yml` with no pull request, so nothing sets the baseline for it.
If the freeze missed it, `Upgrade path` warns on every PR once a final release 1.0.0 or later is the newest tag, and fails a release cut (`compat.py baseline`); any pull request may then set `baseline: "1.0.0"`.
A baseline from an earlier major than the newest final release is reported the same way, and only a release cut moves it forward.
A failed lookup of the newest tag is reported by that check too: a warning, and an error on a release cut.

The freeze, then, does three things:

1. Fill `upgrade_from` with every build production clusters run.
2. Set `baseline: "1.0.0"` in that pull request.
3. Pin `.github/upgrade-from` to a version listed there, not a `hard-cutover:` line.

### Pins

`releases/staging.yaml` and `releases/production.yaml` say which core build and which
mero-tee release (node and KMS images) each environment runs. Production's pins are set
only from here; the production manager shows them read-only. `scripts/release/pins.py`
edits and checks them.

- **Staging.** When mero-tee publishes candidate `N`, it opens a PR here that sets
  staging's `platform:` to `N` and the core rc it bundles (`pins.py stage`). While
  `frozen:` names a `release/X.Y` branch, only that branch's candidates enter. A dropped
  candidate puts production's values back. The `rings:` map says which staging ring runs
  which set: the candidate pair runs `platform`, the production-line and services pairs
  run production's.
- **Production.** After core's promotion (`1.0.0` on the commit of `1.0.0-rc.N`) and
  mero-tee's `promote.yaml`, mero-tee opens a PR here that copies staging's set into
  production with the clean version (`pins.py promote`). `Release records` fails it
  unless staging ran that set for the soak time (72 hours; 24 for a hotfix; the
  `release:expedited-sev1` label uses the `SOAK_HOURS_SEV1` variable), nothing in it is a
  pre-release, the last `Release drift` run passed, and, across a hard cutover in
  `compat.yaml`, two people other than the author approved and a backup succeeded in the
  last 24 hours. The PR's check log lists the breaks it crosses.
- **The pin job.** On merge, `pin.yml` calls each manager's
  `POST /api/machine/releases/pin` with a GitHub OIDC token whose audience is the
  manager's URL; mdma accepts only this workflow on master. Production gets one active
  pin; staging gets one default per ring. The calls are idempotent, and a ring-less pin
  older than the active one is refused: roll forward. After a database restore, dispatch
  `pin.yml` (`dry_run` off) to re-apply the files.
- **Drift.** `release-drift.yml` runs hourly. It compares production's active pin, the
  catalog row (KMS and node policy digests) and staging's production-line and services
  rings with `production.yaml`. Host TCB, microcode and machine shapes are not compared yet.
- **Rings.** Pinning does not roll anything out. mdma then offers the release ring by
  ring (0: Calimero's apps; 1: dev apps and opted-in customers; 2: the shared cluster;
  3: everyone else), each app's approver approves, and the next ring opens when the
  previous one is healthy.

### Flag day (a release with a hard cutover)

After 1.0, a hard cutover ships only on a planned flag day, at most two a year, each
announced 60 to 90 days ahead with its data-migration path; a flag day without one
does not ship. mdma refuses an in-place rollout across a cutover, so a flag day
recreates clusters instead of rolling them. The release owners run it, on-call watches
it, and the product owner handles customer communication.

1. **Declare.** The PR that introduces the cutover adds a `hard-cutover` break to
   `compat.yaml`, empties `upgrade_from`, sets `.github/upgrade-from` to
   `hard-cutover: <PR> <why>`, and is titled with `!`. The version moves the major.
2. **Rehearse.** Run this exact procedure on the staging production-line pair first.
3. **Notice and consent.** Customers get the notice the commitments set. Each app's
   approver consents to the recreate of that app. A cluster's old nodes stay live
   until its last app has switched over.
4. **Promote.** The promotion PR on `releases/production.yaml` fails its flag-day
   check until two people other than the author approve it and a backup succeeded in
   the last 24 hours.
5. **KMS first.** The new release's KMS is created and probed before any cluster is
   recreated.
6. **Recreate, ring by ring, Calimero's clusters first.** For each cluster: hand its
   data from the old cluster to the new one only TEE-to-TEE, re-encrypted between the
   old and the new KMS; create the new cluster; import and verify the data; switch
   over. Until it switches, the old cluster stays live and untouched: that is its
   rollback point.
7. **Abort.** If ring 0 fails verification, stop: the remaining clusters keep running
   the old release. Keep the old KMS until every cluster has been verified.

Not built yet: the TEE-to-TEE handoff and the store migrations. 2.0.0, the first flag
day, ships them (store format 5, app-entry format 3); until then a cutover recreates
clusters with no data carried over, and the 1.0.0 notice names the customers affected.

### What a release publishes

All from `release.yml`. A cut (master only) publishes the candidate `X` =
`X.Y.Z-rc.N`; a promotion (below) makes the final `X.Y.Z`. What each channel gets
follows who installs it: what only Calimero runs (the binaries, the image) is
built once and promoted unchanged; what developers install through a package
manager (crates, npm, PyPI, Maven Central) is published as the candidate, then
rebuilt as the clean `X.Y.Z` from the same tag at promotion.

| What | Cut (`X.Y.Z-rc.N`) | Promotion (`X.Y.Z`) |
| --- | --- | --- |
| `merod` and `meroctl` (Linux x86_64 and aarch64), `meroctl` (macOS aarch64), `calimero-tee-verify` (Linux), `SHA256SUMS` with build provenance; `scripts/install.sh` installs them | the GitHub pre-release `X.Y.Z-rc.N` | the same files on the GitHub release `X.Y.Z`, marked Latest when it is the highest final |
| `kv-store-test-fixture.mpk`, the kv app bundle the upgrade path and clients test with | the GitHub pre-release | the same file |
| the `merod` image, multi-arch (`ghcr.io/calimero-network/merod`) | `X.Y.Z-rc.N` and `prerelease` | the same digest as `X.Y.Z`, and `latest` when it is the highest final |
| the `merod` and `meroctl` Homebrew formulas (`calimero-network/homebrew-tap`) | nothing | a pull request moving them to the final's files, when it is the highest final |
| the public crates (`cargo ws publish`) | crates.io `X.Y.Z-rc.N` | crates.io `X.Y.Z`, rebuilt and diffed against the candidate |
| mero-py | PyPI `X.Y.ZrcN` | PyPI `X.Y.Z`, rebuilt and diffed against the candidate |
| mero-kotlin | Maven Central `X.Y.Z-rc.N` | Maven Central `X.Y.Z`, rebuilt (not diffed yet, below) |
| mero-js, mero-react, mero-design, mero-icons, mero-tokens, mero-charts | npm `X.Y.Z-rc.N` under `next` | npm `X.Y.Z` under `latest` (`latest-X.Y` for an older line), rebuilt and diffed, once production's apps have moved (below) |
| mero-swift: SwiftPM installs it from this repository's root `Package.swift` | the tag `X.Y.Z-rc.N` | the tag `X.Y.Z` on the same commit |
| SDK pin bumps for consumers (cargo, tee; npm once the JS SDKs are out; mobile once mero-kotlin is on Maven Central) | pull requests opened by `fleet-bump.yml`; the apps repository takes them in `pins/staging/` (below) | the apps repository's `main` moves with `fleet-bump.yml` `mode: promotion`, dispatched apart (below) |

Each binary is `<binary>_<target triple>.tar.gz`, e.g.
`meroctl_x86_64-unknown-linux-gnu.tar.gz`. `meroctl` builds, packs, signs and
generates clients for apps too: `calimero-app-build` and the `calimero-app-abi`
it builds on are `publish = false`, so an app's CI downloads the archive (checked
against `SHA256SUMS`, as `scripts/install.sh` does) rather than running
`cargo install --git`. Releases before `meroctl` did (up to 1.0.0-rc.24) also
shipped `mero-sign` and `mero-app-build`.

The image holds `merod` only; `meroctl` and the other tools ship as the archives
above. No other image tags are pushed: there is no `edge` or per-commit image.

### Pre-releases

- Every cut is a candidate, `X.Y.Z-rc.N`: a GitHub pre-release, the
  `prerelease` image tag, and pre-release crate and SDK versions (npm under
  `next`, never `latest`). Homebrew does not move.
  Only a promotion makes a final `X.Y.Z`.

### Promoting a candidate

A promotion makes the candidate `X.Y.Z-rc.N` the final `X.Y.Z`: `release.yml`
dispatched from the candidate's tag with `promote`
(`gh workflow run release.yml --ref X.Y.Z-rc.N -f promote=true`). Production only
runs what staging ran: the binaries and the image are not rebuilt; only the
packages are, as the clean `X.Y.Z`, and each must match its candidate.

The run uses the workflow file at the candidate's tag, so a candidate is promoted
by the jobs its own tag carries: one cut before the package jobs below landed
gets the release, the image and nothing else.

- **Checks** (`Promote - check the candidate`, `scripts/release-cut.py promotion`):
  the run's ref is a candidate tag that its commit carries; the commit is on master
  (the head or behind it); the candidate's GitHub
  pre-release exists with its `SHA256SUMS`; and `X.Y.Z` is not tagged on another
  commit. Any failure stops it before anything is written.
- **What it writes**, in the `release-promotion` environment (its required reviewers
  approve each run): the tag `X.Y.Z` on the candidate's commit; the GitHub release
  `X.Y.Z` with the candidate's assets, checked against their `SHA256SUMS` (the binaries
  still print `X.Y.Z+rc.N`); and the image tag `X.Y.Z` on the candidate image's digest.
  Only a final higher than every other final is marked Latest and moves the `latest`
  image tag, so a hotfix of an older line never does. A re-run skips what exists.
- **Homebrew** (`Promote - Homebrew tap`): a pull request in
  `calimero-network/homebrew-tap` moving the `merod` and `meroctl` formulas to the
  release `X.Y.Z`, whose files are the candidate's; only for the highest final.
- **The packages**, after the release `X.Y.Z` exists: each is rebuilt from the
  candidate's commit with `scripts/release-cut.py stamp X.Y.Z`, then, before
  anything is uploaded, compared with the candidate the registry serves
  (`scripts/release-diff.py`): every spelling of the candidate's version
  (`X.Y.Z-rc.N`, PyPI's `X.Y.ZrcN`) reads as `X.Y.Z`, in paths and contents, which
  covers each package's version and its internal pins; any other difference, or a
  file one side lacks, stops that package. Per registry:
  - crates (`Promote - crates`, `.github/actions/publish-crates`): every
    publishable crate is packaged and compared, the checksums of this release's own
    crates in a packaged `Cargo.lock` aside (each is the hash of a package that
    holds the version), then published as a cut publishes them.
  - mero-py (`Promote - mero-py`, environment `pypi`): every wheel and the sdist
    has its twin, the `.dist-info` name, `METADATA`, `RECORD`, the sdist's
    `PKG-INFO`, and the `serialNumber` and `timestamp` of the SBOM maturin writes
    into each wheel (new on every build) aside. The compiled extension module is not compared: it compiles
    its version in (`m.add("VERSION", ...)` in `src/lib.rs`), so its bytes move with
    the version's length; the sdist it is built from is compared in full.
  - mero-kotlin (`Promote - mero-kotlin`, environment `maven-central`): rebuilt and
    published, not compared yet: the comparison waits for a reproducible Gradle
    build (`preserveFileTimestamps=false`, `reproducibleFileOrder=true`).
  - npm (`Promote - mero-js` and the five others, in the cut's order): `latest` is
    what production runs, and it moves 48 hours after Calimero's own apps in rings
    0 and 1 have moved to this release, if none of them has had an incident. The
    job `Promote - npm latest` waits in the `npm-latest` environment until a release
    owner approves it on that condition; then each package is rebuilt, compared
    and published under `latest` (`latest-X.Y` for a final of an older line; npm
    refuses a tag that is a semver range). GitHub keeps a pending approval for 30
    days; after that, dispatch the promotion again.
  - mero-swift needs nothing: the tag `X.Y.Z` is on the candidate's commit.

  Each skips what is already there (crates.io, npm, PyPI and Maven Central keep
  every version forever), so dispatching the promotion again resumes it.
  `Promote - install the finals as a set` then installs every npm package at
  `X.Y.Z` under its tag, imports mero-py `X.Y.Z`, resolves every crate at `=X.Y.Z`
  and waits for Maven Central to serve mero-kotlin `X.Y.Z`. A failure there is
  fixed forward.
- **Not here:** the apps repository's production pins move with `fleet-bump.yml`
  `mode: promotion` (below), dispatched once the production cluster runs the
  release, and the pin in mdma is the release process's promotion job's.

### Manual steps that need a human

- Opening and merging the release pull request; merging the upgrade path pull
  request the cut opens (`chore(release): upgrade path from X`).
- Dispatching a promotion, and approving it in the `release-promotion` environment;
  then mero-py in `pypi` and mero-kotlin in `maven-central`; then, 48 hours after
  Calimero's apps in rings 0 and 1 have moved with no incident, npm in
  `npm-latest`.
- A failed release build is fixed by re-running that same run (the tag points
  at its commit, and the re-run reuses its name), not by a new tag. A cut whose run
  was cancelled while it waited for the lock (a third cut arriving while one ran and
  one waited) is re-run the same way, and takes the next number. If the release could not be created because
  master moved on, the job's error prints the `gh api` commands to create the
  tag and release by hand; only a human runs them.
- Majors: core's fleet bump crosses a major rather than skipping it, and flags
  that pull request as breaking (below), so a core major reaches every consumer as
  a pull request someone has to make green on purpose. Only a pin marked
  `fleet-bump: hold` (a `pnpm-workspace.yaml` catalog entry, a mobile pin) stays
  where it is. `workflow_dispatch` on
  `fleet-bump.yml` (`dry_run` is on by default there) re-runs a bump for a
  version or a subset of repositories.

### Checking that a release landed

- The GitHub Release `X` exists with every asset above and `SHA256SUMS`.
- `docker pull ghcr.io/calimero-network/merod:X` works.
- crates.io lists the crates at `X`: `Release Crates` fails unless it serves every
  publishable crate at `X` (`scripts/check-publishable-crates.py --published X`).
- The fleet-bump pull requests are open, and the `Release` run on the merge commit
  is green.
- `chore(release): upgrade path from X` is open in core, or `Open the upgrade path PR`'s
  summary says why not (above, "The upgrade path pin").
- After a promotion: the release `X.Y.Z` carries the candidate's `SHA256SUMS`;
  `merod:X.Y.Z` has the candidate image's digest; the homebrew-tap pull request is
  open (highest final only); crates.io, PyPI and Maven Central serve `X.Y.Z`; and,
  once `npm-latest` is approved, `npm view @calimero-network/mero-js dist-tags`
  shows `latest: X.Y.Z` and `Promote - install the finals as a set` is green.

### How consumers are bumped

`fleet-bump.yml`, called by `release.yml` after the binaries are released,
opens one pull request per consumer in [`.github/fleet.json`](.github/fleet.json)
on the branch `chore/core-X`, as the organization's GitHub App, with
[`.github/scripts/bump-fleet.sh`](.github/scripts/bump-fleet.sh) doing the edits.

A bump that moves any pin across a major (`1.4.0` to `2.0.0-rc.60`, on any
surface, staged pins included) is still opened, flagged breaking: `!` in its title
(`chore(deps)!: pin the Calimero SDK to X`), the `breaking` label (created in the
consumer if missing), and a warning at the top of its body listing every pin that
crossed (`bump-fleet.sh` writes them to `MAJORS_OUT`). Within a major nothing
changes.

Only an open pull request on the branch is refreshed. When the branch's pull
request was closed or merged, the push does not reopen it (GitHub refuses to
reopen one whose branch was force-pushed after it closed), so a new one is
opened, its body starting `Replaces #N, closed (or merged) before this branch was
pushed again`. [`scripts/pin-pull-request.py`](scripts/pin-pull-request.py)
decides (`plan`), and at the end checks (`require-open`): a run whose pushed
branch has no open pull request fails, naming the closed ones. The same goes
for the upgrade path pin.

A later bump closes what an earlier one left open. Once the pull request for
`X` is opened or refreshed, [`scripts/close-superseded-pins.py`](scripts/close-superseded-pins.py)
closes every other open pull request in that repository that the App opened for
the same kind and an earlier version, commenting `Superseded by #N: X.`, and
deletes its branch when fleet-bump made it (the kind's branch name for that
version, in that repository, with the App's commit at its head, and no other
open pull request on it). The kind is the surface (`cargo`, `npm`, `mobile`,
`tee`), matched on every title fleet-bump has written for it, the `chore(deps):
pin ...` form included; a promotion (`chore(pins): promote core X: ...`) is a
kind of its own, so a cut never closes a promotion or the reverse. A person's
pull request, another kind's, and a later version's (a re-run of an older bump)
stay open. Core's own `chore(release): upgrade path from X` pull requests are the kind
`upgrade-from` ("The upgrade path pin", above). To see what it would close, without writing:
`python3 -I scripts/close-superseded-pins.py --repo calimero-network/apps --kind cargo --version X --dry-run`
(the token is `GH_TOKEN`, else `gh auth token`).

- `mode` (`cut`, the default and what `release.yml` runs, or `promotion`):
  matters only for the apps repository, whose `main` holds production's pins
  and `pins/staging/` (`pins.toml` plus a copy of every lockfile) the candidate
  set. A `cut` writes `X` into `pins/staging/` only, on the branch
  `chore/core-staging-X` for cargo and `chore/core-staging-sdks-X` for npm
  (`chore(pins): stage the Calimero SDK X as the candidate pins`):
  [`.github/scripts/fleet-pins.py`](.github/scripts/fleet-pins.py) applies the
  staging set in a scratch copy with apps' own `scripts/apply-pins.py`, moves
  every pin of the surface whose staging value is exactly the previous
  candidate (apps' `pins.staging_bump` decides which) with apps' `pins.write`,
  regenerates the lockfiles (`cargo update -p` for the core dependencies of each
  app, `pnpm install --lockfile-only` when a catalog entry moved) and copies the
  lockfiles, then the values, back. The npm cut also moves, to exactly `X`, every
  catalog pin of the six packages core publishes (mero-js, mero-react,
  mero-design, mero-icons, mero-tokens, mero-charts) whose value, exact or a
  `^`/`~` range, is an older version on core's line: that is what moves
  mero-design and mero-icons (the default catalog, not on the candidate's
  mero-js) with the SDKs. The two must stay on one version: mero-design depends
  on mero-icons at its own exact version, so an app pinning icons elsewhere gets
  two copies. mero-charts and mero-tokens are published with the set and move
  the same way where a consumer pins them (no apps catalog does today; app-registry
  pins mero-tokens and takes it in its ordinary bump). A pin on another line
  (the conformance rig's mero-js 26 / mero-react 10) stays, and a catalog entry
  marked `# fleet-bump: hold` never moves. apps' `--check staging` refuses a
  range among the staged npm pins, so the set names one version per package. A cut moves pins and
  lockfiles only: it does not regenerate the ABIs or clients, so staging builds
  run the committed (production) ABIs and clients and skip the ABI comparison.
- `main`'s committed pins move only at `promotion`, and only to the set staging
  tested: dispatch `fleet-bump.yml` with `mode: promotion`, `only: apps,sylence`,
  `surfaces: cargo`, `dry_run: false` and the promoted version `X`. It refuses,
  writing nothing, unless every core-version pin in `pins/staging/pins.toml` is
  `X` (the pins production carries at its core version, as apps'
  `pins.staging_bump` picks them, plus every npm pin of the six packages
  production carries on core's line and not held: mero-design and mero-icons
  reach `main` only from the same candidate as the SDKs); then it writes the staged values with apps'
  `pins.write`, copies every lockfile from `pins/staging/` unchanged (no
  `cargo update`, no `pnpm install`), and requires
  `scripts/apply-pins.py --check production` to pass. Then it regenerates the
  committed ABIs and the web and mobile clients with `X`'s meroctl, as the
  `cargo` bullet below describes, against the copied lockfiles; a lockfile that
  comes out different from its staged copy, or any step that cannot run, fails
  the promotion. On any failure it puts back every file it wrote (it starts
  from a clean tree). It refuses a version older than production's core pin, in
  semver order: a rollback is a revert pull request on apps' `main`.
  `pins/staging/` stays as it is. The pull request is
  `chore/core-X` (`chore(pins): promote core X: main takes the staged pins and
  lockfiles`), and merging it publishes the apps.
- The `mobile` surface on the apps repository has its own staged set, because
  apps' `pins.toml` does not cover the native files: `pins/staging/mobile.toml`,
  one `version`. A `cut` writes `X` there and leaves every native pin at
  production's (branch `chore/core-staging-mobile-X`, `chore(pins): stage the
  Calimero mobile SDKs X as the candidate pins`), so a store build never takes a
  candidate. Dispatch `mode: promotion`, `surfaces: mobile`, `only: apps` with the
  promoted `X` to move `main`'s native pins: it refuses, writing nothing, unless
  `pins/staging/mobile.toml` names `X` and no native pin is already newer, then
  rewrites them as the `mobile` bullet below describes (`chore/core-mobile-X`,
  `chore(pins): promote core X: the mobile apps take the staged SDK pins`). A
  candidate whose cut moved `main`'s native pins directly (before this) is
  promoted by merging that pull request.
- When to merge, by cluster. A `cut` pull request on apps may merge at any
  time: it affects only staging builds. Those builds are only meaningful once
  the staging cluster (`eu-shared-staging-1`) runs `X`. Dispatch a `promotion`
  only after the production cluster (`eu-shared-1`) runs `X`: it publishes
  every app to production with `minRuntimeVersion` `X`, which a node on an older
  core cannot run. What a cluster runs, read-only:
  - production: `curl https://manager.cloud.calimero.network/api/directory/eu-shared-1`
    lists the nodes; each node's `<url>/attestation?nonce=<64 hex>` (for example
    `openssl rand -hex 32`) returns `data.release.version`, the mero-tee release
    it runs; that release's `mero-tee/versions.json` (in calimero-network/mero-tee
    at tag `mero-tee-v<version>`) gives `merodVersion`, the core it runs. Every
    node must be on `X`.
  - staging: the same with
    `https://manager.staging.cloud.calimero.network/api/directory/eu-shared-staging-1`.
- Every other repository is bumped the same in both modes, as described below.
  An apps `main` without `pins/staging/` gets that committed-pin rewrite in both
  modes, with a warning.

- `cargo` surface (calimero-studio, and apps before its release line): pins
  `calimero-network/core` to the tag `X` (`chore(deps): pin the Calimero SDK to X`).
  A source-level break makes that pull request red until someone writes the code.
  Where the repository pins the client generator in `scripts/install-meroctl.sh`
  (`TAG="${MEROCTL_TAG:-X}"`, the apps repository; `scripts/install-mero-app-build.sh`
  with `MERO_APP_BUILD_TAG` before it moved to meroctl), the pin moves to `X` too,
  unless it runs ahead (on the apps release line the pin moves with the staged
  set instead, and the regeneration runs at promotion only), and what is generated with it is regenerated with `X`'s released
  `meroctl` (or `mero-app-build`) binary, after the lockfiles, in order: every committed
  ABI (`apps/*/logic/res/abi.json`, rebuilt by `scripts/component-build.sh`, since the
  SDK writes it, WIT world `calimero:app@X` included, when the app is compiled), every
  package's `codegen` (the web clients), and `scripts/mobile-codegen.sh` (the Swift and
  Kotlin clients). When a step cannot run (no binary for `X`, a build or codegen
  failure), the pull request's list of pins left unmoved names the commands to run.
- `tee` surface (mero-tee): sets `merodVersion` in `mero-tee/versions.json`,
  re-pins `mero-tee/build-inputs.lock.json` from the release's `SHA256SUMS`, and
  cuts a new image version (`chore(image): bundle merod X and cut a new image version`).
  The image itself is released by mero-tee's own workflows.
- `mobile` surface (apps, mero-tag and mero-ar among them): once Maven Central serves mero-kotlin `X`, moves the
  core package's `exactVersion` in XcodeGen `project.yml`, `exact:` in
  `Package.swift`, the core pin in `Package.resolved` (to the commit `X` is tagged
  at), and the `libs.versions.toml` version the `network.calimero:mero-kotlin`
  entries read (`chore(deps): pin the Calimero mobile SDKs to X`). A line marked
  `fleet-bump: hold` stays. On the apps release line a cut stages `X` instead and
  a promotion does this rewrite (above).
- `npm` entries in `fleet.json` are read by mero-js, mero-react and
  design-system, whose own fleet bumps move the npm packages.

The SDKs (mero-js, calimero-client-py, swift-sdk, kotlin-sdk) follow core's API
through the OpenAPI sync described in the shared rules, not through a pin.
