# Replay fixtures

One directory per release the replay is pinned to (`upgrade_replay.rs`), written by
`crates/node/tests/fault/upgrade_fixture.py`. A hard cutover drops the fixtures of
the releases before it, since this tree no longer reads their data: 1.0.0-rc.20
(every app in an organization) dropped 1.0.0-rc.15's, 1.0.0-rc.33 (an
instance's access is its grants, #5194; public links are grants, #5195) dropped
every one before it, and 1.0.0-rc.40 (the system group is sharded by
organization) dropped 1.0.0-rc.33's, rc.34's and rc.35's. 1.0.0-rc.41 (openraft 0.10, store
format 5) reads no 1.0.0-rc.40 data, so no fixture of it is held. The first release after a cutover records the next fixture
here; a release that is itself the cutover writes data this tree reads, so it
records one too.

1.0.0 (#5896, first released as 1.0.0-rc.42) restarted every stored format at 1, so no
release candidate before it is read.
1.0.0-rc.47 (the search interface leaves the WIT) dropped 1.0.0-rc.42's, whose app imports it.

The pull request that pins a release in `.github/upgrade-from` adds its directory:
`upgrade-from-pin.yml` records it with the release's own linux x86_64 binaries when it
opens that pull request (RELEASING.md, "The upgrade path pin").

Held now: every release directory beside this file.
