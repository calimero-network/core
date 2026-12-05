"""Reads through nodes that hold no copy: the upgrade path's run on more than three nodes.

An organization's tenant group lives only on its three voters and the replicas of
its apps; any other node relays a request naming the organization or one of its
apps whole to a holder
([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder);
`crates/node/src/api/relay.rs`). On three nodes every node holds everything, so
nothing is relayed but through the new nodes while the cluster is mixed. `upgrade_path.py --nodes 5` (CI's five-node leg) starts the
cluster on five nodes and adds five in the roll, and `Holders` sends each
request naming an organization or an app first to a node that holds no copy of
that organization, when one is up, so every case's data is written and read back
through a relay before, during and after the roll.

`Holders` learns who holds what from each node's `GET /ops/groups` (the tenant
groups it hosts, keyed by organization) and every app's organization from
`GET /ops/apps`, and keeps both for `TTL_S`. `relays(fleet)` reads each node's
`calimero_relayed_requests_total` and `calimero_org_fresh_reads_without_copy_total`
(`/ops/metrics`): the runner fails a phase of the five-node run that relayed
nothing (the steering stopped reaching non-holders) or in which a node judged an
organization on root's mirror instead of relaying (the metric's own help says
anything but zero is a bug).
"""

from __future__ import annotations

import re
import threading
import time
import urllib.request

from rv2 import HttpError

TTL_S = 3.0  # how long a holder map is trusted: apps move and tenant learners change during the roll
PAGE = 100  # the most an ops report page holds (`MAX_REPORT_PAGE`)
_SUBJECT = re.compile(r"(?:^|/)(orgs|apps)/([^/?#\s]+)")
_ID = re.compile(r"[A-Za-z0-9_-]{22}")  # an organization's or app's id: 16 bytes, unpadded base64url
_RELAYED = re.compile(r'^calimero_relayed_requests_total\{path="[^"]*"\} (\d+)', re.MULTILINE)
_WITHOUT_COPY = re.compile(r"^calimero_org_fresh_reads_without_copy_total (\d+)", re.MULTILINE)


def _refused(e) -> bool:
    """A node's refusal of the harness's own query (a bad limit, a missing route): a bug to report, not
    a node starting or leaving."""
    return isinstance(e, HttpError) and 400 <= e.status < 500


def _pages(fleet, path, node, key):
    """Every item of an ops report paged by `after` (`GET /ops/apps`, `/ops/groups`)."""
    out, after = [], None
    while True:
        q = f"{path}?limit={PAGE}" + (f"&after={after}" if after is not None else "")
        page = fleet.ops_get(q, node)
        out += page.get(key) or []
        after = page.get("next")
        if after is None:
            return out


class Holders:
    """Which running replica nodes hold a copy of each organization, and each app's organization."""

    def __init__(self, fleet):
        self.fleet = fleet
        self._lock = threading.Lock()
        self._at = 0.0
        self._orgs: dict[str, set[int]] = {}
        self._apps: dict[str, str] = {}
        self.steered: dict[str, int] = {}  # case group -> requests sent first to a node holding no copy

    def _refresh(self, force=False):
        with self._lock:
            if not force and time.time() - self._at < TTL_S:
                return
            orgs: dict[str, set[int]] = {}
            up = [i for i in self.fleet.members if i in self.fleet.running() and i not in self.fleet.paused]
            for n in up:
                try:
                    groups = _pages(self.fleet, "ops/groups", n, "groups")
                except Exception as e:
                    if _refused(e):
                        raise
                    continue
                for g in groups:
                    if g.get("family") == "tenant" and g.get("role") != "none":
                        orgs.setdefault(g["key"], set()).add(n)
            apps = dict(self._apps)
            try:
                for a in _pages(self.fleet, "ops/apps", None, "apps"):
                    org = (a.get("scope") or {}).get("org")
                    if org:
                        apps[a["app"]] = org
            except Exception as e:
                if _refused(e):
                    raise
            self._orgs, self._apps, self._at = orgs, apps, time.time()

    def org_of(self, about) -> str | None:
        """The organization a request names: by its path (`orgs/{org}`, `apps/{app}`) or, for meroctl's
        arguments, any argument that is a known organization or app id."""
        words = [about] if isinstance(about, str) else [str(a) for a in about or ()]
        named = [ident for w in words for _, ident in _SUBJECT.findall(w)] + [w for w in words if _ID.fullmatch(w)]
        if not named:
            return None
        self._refresh()
        for fresh in (False, True):
            if fresh:
                # An id made a moment ago (or a word shaped like one): read again, at most once a second.
                if time.time() - self._at < 1.0:
                    return None
                self._refresh(force=True)
            for ident in named:
                org = ident if ident in self._orgs else self._apps.get(ident)
                if org in self._orgs:
                    return org
        return None

    def order(self, nodes: list[int], about, group: str | None) -> list[int]:
        """`nodes` (an account's order) with those holding no copy of what `about` names first."""
        if about is None:
            return nodes
        org = self.org_of(about)
        if org is None:
            return nodes
        held = self._orgs.get(org, set())
        first = [n for n in nodes if n not in held]
        if first:
            with self._lock:
                key = group or "(runner)"
                self.steered[key] = self.steered.get(key, 0) + 1
        return first + [n for n in nodes if n in held]

    def without_copy(self, org: str) -> list[int]:
        """The running replica nodes that hold no copy of `org` now."""
        self._refresh(force=True)
        up = [i for i in self.fleet.members if i in self.fleet.running()]
        return [n for n in up if n not in self._orgs.get(org, set())]

    def holding(self, org: str) -> list[int]:
        """The running replica nodes that hold a copy of `org` now."""
        self._refresh(force=True)
        return sorted(self._orgs.get(org, set()))


def tenant_of(fleet, org: str) -> dict[int, dict]:
    """Each running replica node that hosts `org`'s tenant group, with that group as the node reports it
    (`GET /ops/groups`: its role there, the leader, the voters and learners)."""
    out = {}
    for n in fleet.members:
        if n not in fleet.running():
            continue
        for g in _pages(fleet, "ops/groups", n, "groups"):
            if g.get("family") == "tenant" and g.get("key") == org and g.get("role") != "none":
                out[n] = g
    return out


def relays(fleet) -> dict[int, tuple[int, int]]:
    """Each running replica node's (requests relayed, organization reads judged without a copy) so far."""
    out = {}
    for n in fleet.members:
        if n not in fleet.running():
            continue
        req = urllib.request.Request(fleet.url(n) + "ops/metrics",
                                     headers={"authorization": f"Bearer {fleet.ops_token}"})
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                text = r.read().decode()
        except Exception:  # noqa: BLE001, S112 -- a node leaving
            continue
        relayed = sum(int(x) for x in _RELAYED.findall(text))
        m = _WITHOUT_COPY.search(text)
        out[n] = (relayed, int(m.group(1)) if m else 0)
    return out


def since(before: dict, after: dict) -> tuple[int, dict[int, int]]:
    """Requests relayed between two `relays` readings (a restarted node counts from zero), and the
    nodes whose count of reads judged without a copy grew, by how much."""
    relayed, bad = 0, {}
    for n, (r, w) in after.items():
        r0, w0 = before.get(n, (0, 0))
        if r < r0 or w < w0:  # restarted: its counters began again
            r0, w0 = 0, 0
        relayed += r - r0
        if w > w0:
            bad[n] = w - w0
    return relayed, bad
