"""Deep cases: governance read paths (outbound approvals, the cluster's releases) and the
operator's state (quotas, per-organization overrides, pools, sign-up invites, counts, backups)."""

from __future__ import annotations

import base64
import hashlib
import json
import random
import re
import shutil
import time
from pathlib import Path

import ed25519_sign
from rollout import OPERATOR_SEED
from upgrade_deep import (DeepCase, anyone, check, decision, decisions, eq, host, hosts, install, join, kv_wasm,
                          new_org, ops, ops_text, person, refused, release_key, rolled_from, same_decisions, same_read,
                          scrub, signed_ops, snap, subset, until)
from upgrade_deep import not_covered
from rv2 import CliError, HttpError, items, next_page
from upgrade_path import Failed, case


def _keyed(rows, key):
    """A list route's rows by `key`: a released node answered a map."""
    return rows if isinstance(rows, dict) else {r[key]: r for r in rows}


def _versions(v):
    if isinstance(v, dict):
        for k in ("releases", "approved", "approvedReleases"):
            if k in v:
                return _versions(v[k])
        return []
    return [r if isinstance(r, str) else (r.get("version") or r.get("release")) for r in v or []]


@case
class Approvals(DeepCase):
    name = "outbound-approvals"
    since = "1.0.0-rc.42"
    area = "Governance"
    seeds = "an organization's outbound approval for a package and an account's own"
    verifies = ("each approval as its holder reads it (or the same refusal, where governance gives it to the "
                "operator); every release the cluster approved stays approved after the roll")

    def populate(self, w):
        oli = person(w, "oli")
        org = new_org(oli, "Outbound Org")
        s = {"org": org, "decisions": {
            "org outbound": decision(lambda: oli.raw("post", f"orgs/{org}/outbound", {
                "package": "com.calimero.upgrade.kv-a", "prefixes": ["https://api.example.com/"], "replace": True})),
            "own outbound": decision(lambda: oli.raw("post", "auth/outbound", {
                "package": "com.calimero.upgrade.kv-a", "prefixes": ["https://own.example.com/"], "replace": True})),
        }}
        s["me"] = scrub(oli.get("auth/me")).get("outboundApprovals")
        s["org_read"] = snap(oli, f"orgs/{org}")
        s["releases"] = _versions(anyone(w, "GET", "releases"))
        return s

    def check(self, w, s):
        oli = person(w, "oli")
        eq(oli.get("auth/me").get("outboundApprovals"), s["me"], "the account's outbound approvals")
        same_read(oli, f"orgs/{s['org']}", s["org_read"], "the organization's approvals")
        now = _versions(anyone(w, "GET", "releases"))
        lost = [v for v in s["releases"] if v not in now]
        check(not lost, f"approved releases dropped: {lost} (now {now})")


@case
class UpgradePolicies(DeepCase):
    name = "upgrade-policies"
    area = "Governance"
    since = "1.0.0-rc.42"
    seeds = "an organization's update policy asking for a second approver, with a two-day hold (`org upgrade-policy`)"
    verifies = ("the policy as the organization's owner reads it on every node; dropped on the new release and "
                "read back as the defaults")

    def populate(self, w):
        pru = person(w, "pru")
        org = new_org(pru, "Policy Org")
        pru.raw("post", f"orgs/{org}/upgrade-policy", {"policy": {"secondApprover": True, "holdHours": 48}})
        s = {"org": org, "policy": pru.get(f"orgs/{org}/upgrade-policy")}
        eq(s["policy"]["policy"], {"autoApply": "never", "holdHours": 48, "secondApprover": True},
           "the update policy as set")
        return s

    def check(self, w, s):
        pru = person(w, "pru")
        for n in w.members():
            eq(pru.get(f"orgs/{s['org']}/upgrade-policy", node=n), s["policy"],
               f"the organization's update policy on node {n}")

    def exercise(self, w, s):
        pru = person(w, "pru")
        pru.raw("post", f"orgs/{s['org']}/upgrade-policy", {"policy": None})
        s["policy"] = pru.get(f"orgs/{s['org']}/upgrade-policy")
        eq(s["policy"]["source"], "default", "the update policy dropped")


def _backup_answer(w, node, every=False):
    """What `POST /ops/backup` (`?all=true` with `every`) answers on `node`. A 500 `raft stopped` from a node of
    the release rolled from is tried again for 20 seconds: 1.0.0-rc.42 fails a whole backup for a tenant group it
    stops holding while the backup runs, which on more than three nodes it drops as a non-holder
    (https://github.com/calimero-network/core/issues/5961); a new backup lists the groups it holds again. This
    tree's nodes skip such a group, so there the 500 fails the case. A node runs one asked backup
    at a time: a case waits for the turn of another."""
    deadline = time.time() + 20
    turn = time.time() + 60
    path = "ops/backup?all=true" if every else "ops/backup"
    while True:
        try:
            out = ops(w, "POST", path, {}, node=node)
            break
        except HttpError as e:
            if e.status == 409 and "BACKUP_IN_PROGRESS" in str(e.body) and time.time() < turn:
                time.sleep(0.25)
                deadline = time.time() + 20
                continue
            dropped = rolled_from(w, node) and "raft stopped" in str(e.body)
            if e.status != 500 or not dropped or time.time() > deadline:
                raise
            time.sleep(0.5)
    check(out is not None and isinstance(out.get("written"), int), f"a backup on node {node}: {out}")
    return out


def _backup(w, node):
    """How many files `POST /ops/backup` wrote on `node`."""
    return _backup_answer(w, node)["written"]


@case
class OpsState(DeepCase):
    name = "ops-state"
    since = "1.0.0-rc.42"
    exclusive = True  # quotas and pools are the cluster's
    area = "Ops"
    seeds = "account quotas changed, a per-organization quota override, a compute pool"
    verifies = ("quotas, overrides, pools, the cluster's sign-up policy as before (its invites are `sign-up-invites`'); a quota changed, "
                "an organization's backups left uncompressed and a backup written on each new node")

    def populate(self, w):
        org = new_org(person(w, "quin"), "Quota Org")
        w.fleet.operate("set-quotas", json.dumps({"maxApiKeysPerAccount": 49}))
        w.fleet.operate("set-quotas", json.dumps({"org": org, "maxConcurrentRuns": 2, "maxFileBytes": 123456789}))
        # Defining pools takes the cluster off its one implicit pool: keep `standard` (where a
        # job node with no pool serves, RUNS_PER_JOB_NODE runs each) the pool every run goes
        # to (the smallest that fits), and add one beside it.
        w.fleet.operate("set-pools", json.dumps({"standard": {"runsPerNode": 2, "maxMemoryMib": 1_000_000},
                                                 "batch": {"runsPerNode": 1, "maxMemoryMib": 2_000_000}}))
        s = {"org": org}
        self._record(w, s)
        check(s["quotas"].get("maxApiKeysPerAccount") == 49 and org in json.dumps(s["quotas"].get("orgs")),
              f"the quota changes: {s['quotas']}")
        check("batch" in json.dumps(s["pools"]), f"the pool: {s['pools']}")
        return s

    def _record(self, w, s):
        s["quotas"] = ops(w, "GET", "ops/quotas")
        s["pools"] = ops(w, "GET", "ops/pools")
        s["signup"] = anyone(w, "GET", "sign-up")

    def check(self, w, s):
        subset(ops(w, "GET", "ops/quotas"), s["quotas"], "quotas and overrides")
        subset(scrub(ops(w, "GET", "ops/pools"), {"nodes", "running"}), scrub(s["pools"], {"nodes", "running"}), "pools")
        subset(anyone(w, "GET", "sign-up"), s["signup"], "the sign-up policy")

    def exercise(self, w, s):
        w.fleet.operate("set-quotas", json.dumps({"maxApiKeysPerAccount": 48, "maxClientConnectionsPerNode": 8000,
                                                  "backupKeptDays": 8}))
        w.fleet.operate("set-quotas", json.dumps({"org": s["org"], "uncompressedBackups": True}))
        self._record(w, s)
        eq(s["quotas"]["orgs"][s["org"]], {"maxConcurrentRuns": 2, "maxFileBytes": 123456789, "uncompressedBackups": True},
           "an organization's backups left uncompressed on the new release")
        eq(s["quotas"].get("maxApiKeysPerAccount"), 48, "a quota changed on the new release")
        eq(s["quotas"].get("maxClientConnectionsPerNode"), 8000, "a connection cap set on the new release")
        eq(s["quotas"].get("backupKeptDays"), 8, "a backup limit set on the new release")
        # A node writes a group's backup only for a snapshot the backup directory does not hold yet,
        # and waits up to 5 s for the snapshot of what it applied (the quota write above) before it
        # falls back to the one it had: under load the system group's new snapshot can come later, and
        # every snapshot older than it was backed up before. Asked again, the new one is written.
        until("a backup written on the new release",
              lambda: check(sum(_backup(w, n) for n in w.members()) > 0, "no node wrote a backup"), 60, 2)


def _owned(p):
    return len(p.get("auth/me").get("orgs", []))


@case
class AccountQuotaOverride(DeepCase):
    name = "account-quota-override"
    since = "1.0.0-rc.47"
    area = "Ops"
    seeds = ("one account's own bound on the organizations it owns (`POST /ops/quotas { org: account:{id}, maxOrgs }`), "
             "one above what it owns, and an organization made up to it")
    verifies = ("the override as the operator reads it (`orgs`); one organization past it refused `429 "
                "QUOTA_EXCEEDED` and none of the account's taken away, on every node of the rolled cluster")

    def populate(self, w):
        orgo = person(w, "orgo")
        new_org(orgo, "Orgo One")
        owned = _owned(orgo)
        signed_ops(w, "POST", "ops/quotas", {"org": f"account:{orgo.id}", "maxOrgs": owned + 1})
        new_org(orgo, "Orgo Two")
        return {"account": orgo.id, "max": owned + 1}

    def check(self, w, s):
        orgo = person(w, "orgo")
        eq(ops(w, "GET", "ops/quotas").get("orgs", {}).get(f"account:{s['account']}"), {"maxOrgs": s["max"]},
           "the account's override")
        eq(_owned(orgo), s["max"], "the organizations the account owns")
        refused("QUOTA_EXCEEDED", lambda: new_org(orgo, "Orgo Past"), "an organization past the account's bound")
        eq(_owned(orgo), s["max"], "the organizations the account owns after the refusal")

    def exercise(self, w, s):
        # The override stays as set: `ops-state` reads the quotas whole across the roll.
        self.check(w, s)


OPERATOR_STATEMENTS = "1.0.23"  # the cluster version that brings `Feature::OperatorStatements`


def _statements_brought(w):
    until("the cluster version brings operatorStatements", lambda: check(
        release_key(ops(w, "GET", "ops/placement")["clusterVersion"] or "0.0.0")
        >= release_key(OPERATOR_STATEMENTS), "the cluster version is below it"), 60)


@case
class OperatorStatements(DeepCase):
    name = "operator-statements"
    since = "1.0.0-rc.47"
    area = "Ops"
    seeds = ("an operator's decision (one account's bound on its organizations), signed and applied; the same one "
             "asked for again, signed and never sent")
    verifies = ("the bound as set, and a decision signed and applied while the releases mix; on the new release a "
                "statement whose nonce names no expiry is refused, one the node makes expires within a day and "
                "applies, once")

    BOUND = 40  # every decision sets it again: `ops-state` reads the quotas whole across the roll

    def _ask(self, w, s):
        """The signed proof for the bound, and the request it goes with."""
        body = {"org": f"account:{s['account']}", "maxOrgs": self.BOUND}
        try:
            ops(w, "POST", "ops/quotas", body)
        except HttpError as e:
            eq((e.status, e.body["error"]), (428, "OPERATOR_SIGNATURE_REQUIRED"), "an unsigned decision")
            asked = e.body["details"]
        else:
            raise Failed("an operator's decision applied unsigned")
        signature = ed25519_sign.sign(bytes.fromhex(OPERATOR_SEED), base64.b64decode(asked["message"])).hex()
        return {**body, "operatorProof": {"nonce": asked["nonce"], "signature": signature}}

    def _set(self, w, s):
        signed_ops(w, "POST", "ops/quotas", {"org": f"account:{s['account']}", "maxOrgs": self.BOUND})

    def populate(self, w):
        s = {"account": person(w, "stan").id}
        self._set(w, s)
        s["unsent"] = self._ask(w, s)
        return s

    def check(self, w, s):
        eq(ops(w, "GET", "ops/quotas").get("orgs", {}).get(f"account:{s['account']}"), {"maxOrgs": self.BOUND},
           "the account's bound")

    def during_mix(self, w, s):
        self.check(w, s)
        self._set(w, s)
        self.check(w, s)

    def exercise(self, w, s):
        _statements_brought(w)
        if len(s["unsent"]["operatorProof"]["nonce"]) == 22:
            refused("BAD_OPERATOR_SIGNATURE", lambda: ops(w, "POST", "ops/quotas", s["unsent"]),
                    "a statement signed on the old release")
        self.check(w, s)
        signed = self._ask(w, s)
        nonce = base64.urlsafe_b64decode(signed["operatorProof"]["nonce"])
        left = int.from_bytes(nonce[16:], "big") - time.time()
        check(len(nonce) == 24 and 0 < left <= 86400 + 60, f"{len(nonce)} bytes, {left} s left")
        ops(w, "POST", "ops/quotas", signed)
        self.check(w, s)
        check(decision(lambda: ops(w, "POST", "ops/quotas", signed)) != "ok", "a statement applied twice")


def _packs(w):
    """The packs in the nodes' backup directories."""
    return [f for node in w.members() for f in (w.fleet.backup_dir(node) / "pieces").glob("[!.]*.pack")]


@case
class BackupReport(DeepCase):
    name = "ops-backup-report"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.43"
    seeds = ("an app, then a backup of every group on each node (`POST /ops/backup?all=true`), whose answer names "
             "the groups it backed up, skipped and backed up behind what the node applied")
    verifies = ("a backup of every group on each node answers the groups it backed up (the system group and the "
                "app on each of its replicas), and that each one it skipped or backed up behind is one it listed")

    def _back_up_all(self, w, s):
        for node in w.members():
            out = _backup_answer(w, node, every=True)
            # Each list is left out when empty.
            for key in ("backedUp", "skipped", "behind"):
                out.setdefault(key, [])
                check(isinstance(out[key], list), f"node {node}'s backup answers `{key}` as a list: {out}")
            check(out["backedUp"], f"node {node}'s backup names the groups it backed up: {out}")
            backed = set(out["backedUp"])
            behind = {b.get("subject") for b in out["behind"]}
            for b in out["behind"]:
                check(isinstance(b.get("applied"), int) and b.get("subject"), f"node {node}: a group behind: {b}")
                check(b["index"] is None or b["subject"] in backed, f"node {node}: behind but not backed up: {b}")
            # A node never stops holding the system group, nor an app it holds a replica of here; on more
            # than three nodes a tenant group may leave it meanwhile, and that one is skipped.
            named = backed | behind
            check("system" in named and "system" not in out["skipped"],
                  f"node {node} names the system group's backup: {out}")
            if node in hosts(w, s["app"]):
                check(s["app"] in named and s["app"] not in out["skipped"],
                      f"node {node} holds a replica of the app and names its backup: {out}")
            check(not (set(out["skipped"]) & backed), f"node {node}: a group both skipped and backed up: {out}")

    def populate(self, w):
        bex = person(w, "bex")
        app = bex.deploy(kv_wasm(w), "backed-up")
        bex.call(app, "set", {"key": "k", "value": "before the backup"})
        s = {"app": app}
        self._back_up_all(w, s)
        return s

    def check(self, w, s):
        eq(person(w, "bex").result(s["app"], "get", {"key": "k"}), "before the backup", "the app's key")

    def exercise(self, w, s):
        person(w, "bex").call(s["app"], "set", {"key": "k", "value": "before the backup"})
        self._back_up_all(w, s)


@case
class BackupStatus(DeepCase):
    name = "ops-backup-status"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = "an app, then a backup of every group on each node (`POST /ops/backup?all=true`)"
    verifies = ("`GET /ops/status` on each node after such a backup says the cluster key's copy for its release opens, "
                "and so does the newest backup of every group it covered, and some node reports the app's")

    def populate(self, w):
        s = {"app": person(w, "bodil").deploy(kv_wasm(w, self.since), "backup-status")}
        self.check(w, s)
        return s

    def check(self, w, s):
        until("every node's newest backups open", lambda: self._all_good(w, s))

    def _all_good(self, w, s):
        reported = []
        for node in w.members():
            _backup_answer(w, node, every=True)
            backup, apps, more = None, [], None
            while True:
                page = ops(w, "GET", "ops/status" + (f"?{more}" if more else ""), node=node)
                backup = next((g.get("backup") for g in page["items"] if g["app"] == s["app"]), backup)
                apps += [g.get("backup") for g in page["items"]]
                more = next_page(page, "cursor")
                if more is None:
                    break
            found = page["backups"]
            check(found["keyCopy"] and found["keyCopy"]["good"], f"node {node}'s key copy: {found}")
            # The node's own pass (the groups it leads) may have ended since the one asked for. An app whose
            # new files that pass has yet to copy is not good.
            lack = sum((b or {}).get("reason") == "files" for b in apps)
            check(found["good"] + lack == found["groups"], f"node {node}'s newest backups: {found}")
            check(backup is None or backup["good"], f"node {node}'s backup of the app: {backup}")
            reported += [node] if backup else []
        check(reported, "no node reports the app's backup")

    def exercise(self, w, s):
        self.check(w, s)


@case
class BackupFiles(BackupStatus):
    name = "ops-backup-files"
    group = "backup-uploads"
    seeds = "an app that keeps a file, then a backup of every group on each node"
    verifies = ("the backup directory holds the bytes of each file the app keeps, beside its backups, every newest "
                "backup of the app is good, and the app still answers the file's bytes")

    def _keep(self, w, s, data):
        s["files"][person(w, "berta").a.put_file(s["app"], data)["id"]] = hashlib.sha256(data).hexdigest()

    def populate(self, w):
        s = {"app": person(w, "berta").deploy(kv_wasm(w, self.since), "backup-files"), "files": {}}
        self._keep(w, s, b"kept before the backup")
        self.check(w, s)
        return s

    def check(self, w, s):
        for node in w.members():
            _backup_answer(w, node, every=True)
        # Each node's own pass copies them, once a minute.
        until("the file's bytes are copied", lambda: self._copied(w, s), 150, 2)
        super().check(w, s)
        for file_id, sha256 in s["files"].items():
            eq(person(w, "berta").a.file_info(s["app"], file_id)["sha256"], sha256, f"file {file_id}")

    def _copied(self, w, s):
        # One sealed file per segment, and each of these files is one segment.
        for node in hosts(w, s["app"]):
            kept = (w.fleet.backup_dir(node) / s["app"] / "segments").glob("[!.]*")
            eq(len(list(kept)), len(s["files"]), f"the segments beside the app's backups on node {node}")

    def exercise(self, w, s):
        self._keep(w, s, b"kept after the roll")
        self.check(w, s)


def _is_full_copy(name):
    """Whether a backup file's name is a full copy's (`<index>.<group>.<index>-<32 hex digits>.snap`)."""
    return re.search(r"\.\d+-[0-9a-f]{32}\.snap$", name) is not None


@case
class SessionBackups(DeepCase):
    name = "ops-session-backups"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.42"
    until = "1.0.0-rc.50"
    seeds = "a backup of every group on each node, the session groups' (`session-0` to `session-3`) among them"
    verifies = ("a node of the new release backs no session group up, and deletes such backups from its directory "
                "in its next backup while the others stay")

    def _held(self, w, node):
        return sorted(w.fleet.backup_dir(node).glob("session-*"))

    def populate(self, w):
        for node in w.members():
            _backup_answer(w, node, every=True)
        held = [d for node in w.members() for d in self._held(w, node)]
        check(held, "no node of the old release backed a session group up")
        # Kept aside for `exercise`: the nodes delete theirs.
        aside = w.fleet.workdir / "old-session-backups"
        for old in held:
            shutil.copytree(old, aside / old.name, dirs_exist_ok=True)
        return {"aside": str(aside)}

    def check(self, w, s):
        for node in w.members():
            if rolled_from(w, node):
                continue
            backed = _backup_answer(w, node, every=True).get("backedUp", [])
            check(not [b for b in backed if b.startswith("session-")], f"node {node} backed up {backed}")
            check(not self._held(w, node), f"node {node} holds {self._held(w, node)}")

    def exercise(self, w, s):
        node = w.members()[0]
        at = w.fleet.backup_dir(node)
        shutil.copytree(s["aside"], at, dirs_exist_ok=True)
        check(self._held(w, node), "the old backups are not beside the node's own")
        others = {d.name for d in at.iterdir()} - {d.name for d in self._held(w, node)}
        self.check(w, s)
        check(others <= {d.name for d in at.iterdir()}, f"node {node} deleted more than the session groups' backups")


@case
class UploadedBackups(DeepCase):
    name = "ops-uploaded-backups"
    # `ops-backup-pieces` writes the one state file of the uploader too, and a backup of every group, which other
    # cases ask for, writes a whole state of the app and deletes the uploaded ones before it.
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = ("an app and its owner's organization backed up twice on every node, then an uploader's state file "
             "(`MEROD_BACKUP_UPLOAD_STATE`) that names the organization's backups written until then as uploaded")
    verifies = ("a later backup deletes the organization's uploaded backups and keeps the newest one, on the rolled "
                "cluster the app's whole states, full copies and packs of the last 7 days stay though they are uploaded "
                "and a full copy replaces them, unless less than 20 % of the disk is free, and the app answers as before")

    def _files(self, w, node, subject):
        """The backups of `subject` and their manifests in `node`'s directory."""
        return list((w.fleet.backup_dir(node) / subject).glob("[!.]*.snap*"))

    def _backups(self, w, node, subject):
        return {f.name for f in self._files(w, node, subject) if f.name.endswith(".snap")}

    def _set_and_back_up(self, w, s):
        """One more backup of both on every node, told apart from the last by the second it was written in: the
        groups each node backed up. One that let a group go since keeps what it wrote of it."""
        s["n"] += 1
        ulrike = person(w, "ulrike")
        ulrike.call(s["app"], "set", {"key": "k", "value": str(s["n"])})
        ulrike.raw("post", f"orgs/{s['org']}/metadata", {"metadata": {"n": s["n"]}})
        time.sleep(1.1)
        return {node: _backup_answer(w, node, every=True).get("backedUp", []) for node in w.members()}

    def _says(self, w, files):
        """Has the uploader's state file name `files` as they are now. No segment counts as uploaded: the other
        cases' stay."""
        now = int(time.time())
        done = {f"{f.parent.name}/{f.name}": [f.stat().st_size, f.stat().st_mtime_ns, now] for f in files}
        path = w.fleet.upload_state
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps({"format": 1, "url": "https://manager.test", "answeredAt": now,
                                   "parts": {"keptBefore": 1, "at": now}, "done": done}))
        tmp.rename(path)

    def _clean_up(self, w, s):
        """Uploads the organization's backups as they are now, and waits until they went."""
        backed = self._set_and_back_up(w, s)
        subject = f"tenant-{s['org']}"
        old = {node: self._backups(w, node, subject) for node in backed if subject in backed[node]}
        check(old and all(old.values()), f"no backup of {subject} was written: {old}")
        self._says(w, [f for node in old for f in self._files(w, node, subject)])

        def gone():
            backed = self._set_and_back_up(w, s)
            held = [node for node in old if subject in backed.get(node, [])]
            check(held, f"{subject} is not backed up: {backed}")
            for node in held:
                left = self._backups(w, node, subject)
                check(left and not left & old[node],
                      f"node {node}: uploaded backups of {subject} left: {sorted(left & old[node])} of {sorted(left)}")

        try:
            until("the uploaded backups are deleted", gone, 60, 1)
        finally:
            # Still answering, for the case of the pieces.
            self._says(w, [])

    def _copied(self, w, s):
        """The node that backs the app up in pieces, and the index of its full copy, once that is proven."""
        for node in w.members():
            more = None
            while True:
                page = ops(w, "GET", "ops/status" + (f"?{more}" if more else ""), node=node)
                for g in page["items"]:
                    copy = ((g.get("backup") or {}).get("pieces") or {}).get("copy")
                    if g["app"] == s["app"] and g["status"]["is_leader"] and copy is not None:
                        proven = any((w.fleet.backup_dir(node) / s["app"]).glob("[!.]*.proof"))
                        check(proven, f"node {node}'s full copy of the app has no proof")
                        return node, copy
                more = next_page(page, "cursor")
                if more is None:
                    break
        raise Failed("no node has a full copy of the app")

    def _keep_the_week(self, w, s):
        """Uploads what the app's leader has of it and its packs, and checks that all is left after a clean-up,
        though its full copy replaces the whole states. With less than 20 % of the disk free those go."""
        node, copy = until("the app has a full copy", lambda: self._copied(w, s), 300, 2)
        old = [name for name in self._backups(w, node, s["app"])
               if not _is_full_copy(name) and int(name.split(".")[0]) <= copy]
        check(old, f"node {node}, the app's leader, has no whole state that its copy at {copy} replaces")
        packs = {p for p in _packs(w) if p.parent.parent == w.fleet.backup_dir(node)}
        files = {*self._files(w, node, s["app"]), *packs}
        short = self._disk_is_short(w)
        self._says(w, files)

        def looked():
            # So that the next minute has a pack.
            person(w, "ulrike").call(s["app"], "set", {"key": "k", "value": str(s["n"])})
            new = {p.name.split(".")[0] for p in _packs(w)
                   if p.parent.parent == w.fleet.backup_dir(node) and p not in packs}
            # A node looks after a minute's pack, and at the first uploaded file at once: by the next it did.
            check(len(new) > 2, f"node {node} wrote packs of {len(new)} minutes since")

        until("the node looks for backups to delete", looked, 300, 5)
        gone = {f.name for f in files if not f.exists()}
        if short or self._disk_is_short(w):
            gone = {name for name in gone if not name.startswith(tuple(old))}
        check(not gone, f"node {node} deleted uploaded backups of the last 7 days: {sorted(gone)} of {len(files)}")

    def _disk_is_short(self, w):
        disk = shutil.disk_usage(w.fleet.workdir)
        return disk.free * 5 < disk.total

    def populate(self, w):
        ulrike = person(w, "ulrike")
        org = new_org(ulrike, "Uploaded Org")
        s = {"app": ulrike.deploy(kv_wasm(w, self.since), "uploaded-backups", org=org), "org": org, "n": 0}
        self._clean_up(w, s)
        return s

    def check(self, w, s):
        eq(person(w, "ulrike").result(s["app"], "get", {"key": "k"}), str(s["n"]), "the app's key")
        for subject in (s["app"], f"tenant-{s['org']}"):
            # Also in the directory of a node that left.
            left = w.fleet.backup_dir(1).parent.glob(f"node*/{subject}/[!.]*.snap")
            check(any(left), f"no backup of {subject} is left")

    def exercise(self, w, s):
        # First: a node's first look at what is uploaded comes at once.
        self._keep_the_week(w, s)
        self._clean_up(w, s)
        self.check(w, s)


@case
class StateOfAMinute(DeepCase):
    name = "ops-build-minute"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = "an app, and a build of its state at a minute no node backed up, asked of each node"
    verifies = ("each node refuses the build (`POST /ops/apps/{app}/build`), as nothing of that minute is in its "
                "backup directory, and `GET` on the same path says so on each node that was asked, also before the "
                "roll or a restart, and `404 NOT_FOUND` on one that was not")

    def _last(self, w, s, node):
        last = ops(w, "GET", f"ops/apps/{s['app']}/build", node=node)
        check(last["running"] is False and last["minute"] == 0, f"node {node}'s last build: {last}")
        check(last["error"]["error"] in s["codes"], f"node {node}'s last build: {last}")

    def populate(self, w):
        # The second once nodes write full copies and packs.
        s = {"app": person(w, "bente").deploy(kv_wasm(w, self.since), "build-minute"),
             "codes": ["BACKUP_NOT_FOUND", "MINUTE_NOT_BACKED_UP"]}
        self.exercise(w, s)
        return s

    def check(self, w, s):
        for node in w.members():
            if node in s["asked"]:
                self._last(w, s, node)
            else:
                refused("NOT_FOUND", lambda node=node: ops(w, "GET", f"ops/apps/{s['app']}/build", node=node),
                        f"node {node} was never asked for a build")

    def exercise(self, w, s):
        s["asked"] = w.members()
        for node in s["asked"]:
            refused(s["codes"], lambda node=node: ops(w, "POST", f"ops/apps/{s['app']}/build", {"minute": 0}, node=node),
                    f"node {node} builds a minute nobody backed up")
            self._last(w, s, node)


@case
class BackupPieces(DeepCase):
    name = "ops-backup-pieces"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = "an app with a row, then the state file of a program that copies the backups away"
    verifies = ("the node that backs the app up writes its log entries into a pack, tells the piece and a full copy "
                "in `GET /ops/status`, and goes on with new pieces after a write")

    def populate(self, w):
        w.fleet.upload_state.write_text(json.dumps({"format": 1, "url": "https://manager.test",
                                                   "answeredAt": int(time.time()), "done": {}}))
        s = {"app": person(w, "bertil").deploy(kv_wasm(w, self.since), "backup-pieces"), "writes": 0}
        self._write(w, s)
        self.check(w, s)
        return s

    def _write(self, w, s):
        s["writes"] += 1
        person(w, "bertil").a.call(s["app"], "set", {"key": "k", "value": str(s["writes"])})

    def check(self, w, s):
        # The nodes' own passes write them, once a minute.
        until("the app's last entry is in a pack", lambda: self._in_a_pack(w, s), 200, 2)

    def _in_a_pack(self, w, s):
        found = []
        for node in w.members():
            more = None
            while True:
                page = ops(w, "GET", "ops/status" + (f"?{more}" if more else ""), node=node)
                found += [g for g in page["items"] if g["app"] == s["app"] and (g.get("backup") or {}).get("pieces")]
                more = next_page(page, "cursor")
                if more is None:
                    break
        check(found, "no node backs the app up in pieces")
        check(any(g["backup"]["index"] == g["status"]["applied"] for g in found), f"the last piece: {found}")
        check(_packs(w), "no pack in a backup directory")

    def exercise(self, w, s):
        self._write(w, s)
        self.check(w, s)


@case
class CompressedSystemBackup(DeepCase):
    name = "ops-compressed-system-backup"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.50"
    seeds = "an account, then a backup of every group on each node (`POST /ops/backup?all=true`)"
    verifies = ("once every node is upgraded the newest backup of the system group is a compressed full copy "
                "(backup format 2), and `GET /ops/groups` says it is good")

    def populate(self, w):
        s = {"account": person(w, "birgit").a.name}
        self.check(w, s)
        return s

    def check(self, w, s):
        until("the system group's newest backup is a good full copy", lambda: self._copied(w))

    def _copied(self, w):
        for node in w.members():
            _backup_answer(w, node, every=True)
            root = next(g for g in _ops_groups(w, node) if g["family"] == "root")
            if root.get("backup"):
                check(root["backup"]["good"], f"node {node}'s system backup: {root['backup']}")
        files = [f for f in Path(w.fleet.workdir).rglob("system/*.snap") if not f.name.startswith(".")]
        check(files, "no system backup")
        newest = max(files, key=lambda f: f.name)
        with newest.open("rb") as f:
            check(f.read(12) == b"CALIBKUP" + (2).to_bytes(4, "big"), f"{newest.name} is not a full copy")

    def exercise(self, w, s):
        self.check(w, s)


@case
class ControlGroups(DeepCase):
    name = "ops-control-groups"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = "an organization, so its voters host its tenant group beside root and the session groups"
    verifies = ("`GET /ops/groups` (every page) on every node lists root and the four session groups, the "
                "organization's tenant group is listed by the nodes that hold it (its voters, at least one), and each "
                "group has exactly one leader across the nodes")

    def populate(self, w):
        return {"org": new_org(person(w, "grouper"), "Grouped Org")}

    def check(self, w, s):
        until("every control-plane group listed, one leader each",
              lambda: check(*_one_leader_each(w, s["org"])))

    def exercise(self, w, s):
        self.check(w, s)


def _ops_groups(w, node):
    """Every control-plane group `node` hosts, `GET /ops/groups` page by page."""
    groups, more = [], None
    while True:
        page = ops(w, "GET", "ops/groups" + (f"?{more}" if more else ""), node=node)
        groups += items(page, "groups")
        more = next_page(page, "after")
        if more is None:
            return groups


def _one_leader_each(w, org):
    """`(ok, what is wrong)`: root and the session groups on every node, the organization's tenant group on
    the nodes that hold it (a tenant group lives on its voters and its organization's apps' replicas only, so a
    cluster of more than three nodes, as one mid-roll, has nodes without it), and one leader per group."""
    leaders, tenant_on, wrong = {}, [], []
    for n in w.members():
        groups = _ops_groups(w, n)
        families = [g["family"] for g in groups]
        if families.count("root") != 1 or families.count("session") != 4:
            wrong.append(f"node {n} lists root {families.count('root')}x, session {families.count('session')}x")
        if any(g["family"] == "tenant" and g["key"] == org for g in groups):
            tenant_on.append(n)
        for g in groups:
            leaders.setdefault(g["group"], [])
            if g["role"] == "leader":
                leaders[g["group"]].append(n)
    if not tenant_on:
        wrong.append(f"no node lists the tenant group of {org}")
    many = {g: ns for g, ns in leaders.items() if len(ns) != 1}
    if many:
        wrong.append(f"groups without exactly one leader: {many}")
    return not wrong, "; ".join(wrong)


OPERATOR_SCOPE = {"packages": ["com.calimero.upgrade.kv-secret"],
                  "signers": ["did:key:z6MkezcQjeyX4vsHEDqmAxaCB6j6mqxToPjvAHFBJKKottN3"],
                  "hosts": ["api.example.com"]}
OPERATOR_GRANTEE = "org:UpgradeCaseGrantee0000"


@case
class OperatorSecrets(DeepCase):
    name = "ops-operator-secrets"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = ("the cluster operator's secret `API_KEY`, scoped to a package, a signer and a host and granted to "
             "an organization")
    verifies = ("`GET /ops/secrets/API_KEY`, `GET /ops/secrets` and `GET /ops/secrets/API_KEY/grants` answer its "
                "fingerprint, scope and grant, never the value; set again with a new value it has a new "
                "fingerprint and keeps its grant")

    def populate(self, w):
        set_ = signed_ops(w, "PUT", "ops/secrets/API_KEY", {"value": "operator-key-1", **OPERATOR_SCOPE})
        signed_ops(w, "PUT", f"ops/secrets/API_KEY/grants/{OPERATOR_GRANTEE}")
        return {"fingerprint": set_["fingerprint"]}

    def check(self, w, s):
        one = ops(w, "GET", "ops/secrets/API_KEY")
        subset(one, {"name": "API_KEY", "fingerprint": s["fingerprint"], "grants": [OPERATOR_GRANTEE],
                     **OPERATOR_SCOPE}, "the operator's secret")
        eq(_keyed(items(ops(w, "GET", "ops/secrets"), "secrets"), "name").get("API_KEY"), one,
           "the operator's secret, listed")
        eq(items(ops(w, "GET", "ops/secrets/API_KEY/grants"), "grants"), [OPERATOR_GRANTEE], "its grants")
        check("operator-key" not in json.dumps(one), f"an operator secret's value in its answer: {one}")

    def exercise(self, w, s):
        set_ = signed_ops(w, "PUT", "ops/secrets/API_KEY", {"value": "operator-key-2", **OPERATOR_SCOPE})
        check(set_["fingerprint"] != s["fingerprint"], f"a new value has a new fingerprint: {set_}")
        s["fingerprint"] = set_["fingerprint"]
        self.check(w, s)


CEILING = {"requests": 1000, "units": {"tokens_in:*": 5000}, "total": {"requests": 100000}}


@case
class OperatorSecretCeiling(DeepCase):
    name = "ops-operator-secret-ceiling"
    area = "Ops"
    since = "1.0.0-rc.43"
    seeds = ("the cluster operator's secret `CAPPED_KEY` with a monthly ceiling per grantee (a request limit and "
             "a unit limit) and a secret-wide total, granted to an organization")
    verifies = ("`GET /ops/secrets/CAPPED_KEY` answers its limits, and `GET /ops/secrets/CAPPED_KEY/usage` the "
                "month, the limits and the grantee's use; set again without limits it has none")

    def populate(self, w):
        signed_ops(w, "PUT", "ops/secrets/CAPPED_KEY",
                   {"value": "capped-key-1", **OPERATOR_SCOPE, "limits": CEILING})
        signed_ops(w, "PUT", f"ops/secrets/CAPPED_KEY/grants/{OPERATOR_GRANTEE}")
        return {"limits": CEILING}

    def check(self, w, s):
        one = ops(w, "GET", "ops/secrets/CAPPED_KEY")
        eq(one.get("limits"), s["limits"], "the operator's secret's ceiling")
        usage = ops(w, "GET", "ops/secrets/CAPPED_KEY/usage")
        eq(usage.get("limits", {}), s["limits"] or {}, "the ceiling beside its use")
        eq(sorted(_keyed(items(usage, "grantees"), "grantee")), [OPERATOR_GRANTEE], "its grantee's use")
        eq(sorted(usage["total"]), ["requests", "units"], "its total's use")
        check("capped-key" not in json.dumps([one, usage]), f"an operator secret's value in its answer: {one}")

    def exercise(self, w, s):
        signed_ops(w, "PUT", "ops/secrets/CAPPED_KEY", {"value": "capped-key-2", **OPERATOR_SCOPE})
        s["limits"] = None
        self.check(w, s)


ORG_CEILING = {"requests": 1000, "perOrg": {"requests": 10, "units": {"tokens_in:*": 500}}}


@case
class OperatorSecretOrgCeiling(DeepCase):
    name = "ops-operator-secret-org-ceiling"
    area = "Ops"
    since = "1.0.3"
    seeds = "the cluster operator's secret `ORG_CAPPED_KEY` with a monthly ceiling for each organization it reaches"
    verifies = ("`GET /ops/secrets/ORG_CAPPED_KEY` answers `limits.perOrg`; set again without it, it has none")

    def populate(self, w):
        signed_ops(w, "PUT", "ops/secrets/ORG_CAPPED_KEY",
                   {"value": "org-capped-key-1", **OPERATOR_SCOPE, "limits": ORG_CEILING})
        return {"limits": ORG_CEILING}

    def check(self, w, s):
        eq(ops(w, "GET", "ops/secrets/ORG_CAPPED_KEY").get("limits"), s["limits"], "each organization's ceiling")

    def exercise(self, w, s):
        signed_ops(w, "PUT", "ops/secrets/ORG_CAPPED_KEY",
                   {"value": "org-capped-key-1", **OPERATOR_SCOPE, "limits": {"requests": 1000}})
        s["limits"] = {"requests": 1000}
        self.check(w, s)


@case
class ManagedPackages(DeepCase):
    name = "ops-managed-packages"
    area = "Ops"
    since = "1.0.0-rc.43"
    seeds = ("a package the operator manages (`POST /ops/managed-packages`), and the operator's secret "
             "`DEPLOYED_KEY` granted to a deployment (`deployment:<id>`)")
    verifies = ("`GET /ops/managed-packages` names the package and its signer on every node, and an "
                "organization's outbound approval of it is refused `OPERATOR_MANAGED`; the secret's grants name "
                "the deployment; the operator stops managing the package, and deleting the deployment drops its "
                "grant")

    def populate(self, w):
        moe = person(w, "moe")
        package, _ = install(moe, w, "kv-c-1.0.0.mpk")
        signer = moe.get(f"packages/{package}")["signerId"]
        managed = signed_ops(w, "POST", "ops/managed-packages", {"package": package, "signer": signer})
        org = new_org(moe, "Managed Org")
        d = moe.raw("post", "deployments", {"name": "moe-labs", "owner": {"account": moe.id}})["id"]
        signed_ops(w, "PUT", "ops/secrets/DEPLOYED_KEY", {"value": "deployed-key-1", **OPERATOR_SCOPE})
        signed_ops(w, "PUT", f"ops/secrets/DEPLOYED_KEY/grants/deployment:{d}")
        eq(managed, {"managedPackages": {package: signer}}, "the package as managed")
        return {"package": package, "signer": signer, "org": org, "deployment": d, "managed": managed,
                "grants": [f"deployment:{d}"]}

    def check(self, w, s):
        moe = person(w, "moe")
        for n in w.members():
            got = _keyed(items(ops(w, "GET", "ops/managed-packages", node=n), "managedPackages"), "package")
            eq({"managedPackages": {p: m["signer"] if isinstance(m, dict) else m for p, m in got.items()}},
               s["managed"], f"the managed packages on node {n}")
        if s["managed"]["managedPackages"]:
            refused("OPERATOR_MANAGED", lambda: moe.raw("post", f"orgs/{s['org']}/outbound", {
                "package": s["package"], "prefixes": "manifest"}), "an organization's approval of a managed package")
        eq(items(ops(w, "GET", "ops/secrets/DEPLOYED_KEY/grants"), "grants"), s["grants"], "the deployment's grant")

    def exercise(self, w, s):
        moe = person(w, "moe")
        s["managed"] = signed_ops(w, "POST", "ops/managed-packages",
                                  {"package": s["package"], "signer": s["signer"], "managed": False})
        eq(s["managed"], {"managedPackages": {}}, "no package managed")
        moe.raw("delete", f"deployments/{s['deployment']}")
        s["grants"] = []
        self.check(w, s)


@case
class AppNames(DeepCase):
    name = "ops-app-names"
    area = "Ops"
    since = "1.0.3"
    seeds = "names the operator gives packages (`PUT /ops/app-names`)"
    verifies = ("`GET /ops/app-names` answers the names on every node; the operator replaces them whole")

    def populate(self, w):
        nox = person(w, "nox")
        package, _ = install(nox, w, "kv-c-1.0.0.mpk")
        names = {"kv": package, "later": "com.calimero.later"}
        return {"package": package, "names": self.set(w, names)}

    def set(self, w, names):
        eq(signed_ops(w, "PUT", "ops/app-names", {"names": names}), {"names": names}, "the names as set")
        return names

    def check(self, w, s):
        for n in w.members():
            eq(ops(w, "GET", "ops/app-names", node=n), {"names": s["names"]}, f"the app names on node {n}")

    def exercise(self, w, s):
        s["names"] = self.set(w, {"store": s["package"]})
        self.check(w, s)


@case
class BackupKeys(DeepCase):
    name = "backup-keys"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = "an organization's backup key (what the recovery disk seals its apps' files to)"
    verifies = ("each key as its holder reads it, or the same refusal where governance gives app upgrades "
                "to the operator; how many apps each covers")

    def populate(self, w):
        rae = person(w, "rae")
        org = new_org(rae, "Backup Org")
        s = {"org": org, "decisions": {
            "org key": decision(lambda: rae.raw("post", f"orgs/{org}/backup-key", {"publicKey": "ab" * 32})),
        }}
        s["org_key"] = scrub(rae.get(f"orgs/{org}/backup-key"))
        return s

    def check(self, w, s):
        rae = person(w, "rae")
        subset(scrub(rae.get(f"orgs/{s['org']}/backup-key")), s["org_key"], "the organization's backup key")


CARRIED_STANDINGS = "1.0.14"  # the cluster version that brings `Feature::CarriedStandings`


def _standings_carried(w):
    version = ops(w, "GET", "ops/placement")["clusterVersion"] or "0.0.0"
    return release_key(version) >= release_key(CARRIED_STANDINGS)


@case
class CarriedStandings(DeepCase):
    name = "carried-standings"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = "an organization's app whose admin, no owner, registered a web origin and asked to set the backup key"
    verifies = ("the admin's changes are answered as before in the mixed cluster and once the cluster version brings "
                "`carriedStandings` (the entry carries the admin's role), a plain member's are refused throughout, "
                "and the admin's too once they are made a member; the feature stays off while a node of a release "
                "without it is in the cluster")

    def populate(self, w):
        ulf, vito, wim = person(w, "ulf"), person(w, "vito"), person(w, "wim")
        org = new_org(ulf, "Standing Org")
        join(ulf, org, vito, role="admin")
        join(ulf, org, wim)
        # Only an app of an installed package registers origins.
        package, version = install(ulf, w, "kv-c-1.0.0.mpk")
        app = ulf.raw("post", "apps", {"name": "carried-standings", "package": package, "version": version, "org": org})
        s = {"org": org, "app": app["appId"]}
        s["admin"] = self._changes(vito, s)
        s["member"] = self._changes(wim, s)
        eq(s["admin"]["add origin"], "ok", "an admin registers an origin")
        check("ok" not in s["member"].values(), f"a member changed them: {s['member']}")
        return s

    def _changes(self, who, s):
        site = {"origin": f"https://{who.name}.example.test"}
        return decisions({
            "add origin": lambda: who.raw("post", f"apps/{s['app']}/origins", site),
            "remove origin": lambda: who.raw("delete", f"apps/{s['app']}/origins", site),
            "backup key": lambda: who.raw("post", f"orgs/{s['org']}/backup-key", {"publicKey": "ab" * 32}),
        })

    def check(self, w, s):
        same_decisions(self._changes(person(w, "vito"), s), s["admin"], "the admin's changes")
        same_decisions(self._changes(person(w, "wim"), s), s["member"], "a member's changes")

    def during_mix(self, w, s):
        self.check(w, s)
        oldest = min((w.fleet.health(n)["clusterVersion"] for n in w.members()), key=release_key)
        if release_key(oldest) < release_key(CARRIED_STANDINGS):
            check(not _standings_carried(w), "carriedStandings is off while an old node is in the cluster")

    def exercise(self, w, s):
        until("the cluster version brings carriedStandings", lambda: check(_standings_carried(w), "not yet"),
              timeout=120)
        self.check(w, s)
        ulf, vito = person(w, "ulf"), person(w, "vito")
        ulf.raw("post", f"orgs/{s['org']}/members", {"account": vito.id, "role": "member"})
        same_decisions(self._changes(vito, s), s["member"], "the former admin's changes")
        ulf.raw("post", f"orgs/{s['org']}/members", {"account": vito.id, "role": "admin"})
        self.check(w, s)


UNITS = "calimero_app_units_total{"  # what apps' actions reported they used, per node


def _units(w, app, unit):
    """`app`'s reported total of `unit`, summed over the nodes."""
    total = 0
    for node in w.members():
        for line in ops_text(w, "ops/metrics", node).splitlines():
            if line.startswith(UNITS) and f'app="{app}"' in line and f'unit="{unit}"' in line:
                total += int(line.split()[-1])
    return total


@case
class ReportedUsage(DeepCase):
    name = "reported-usage"
    area = "Operations"
    since = "1.0.0-rc.42"
    seeds = "a kv instance whose action reported usage of a unit (`env::usage`)"
    verifies = ("a report adds its amount to the app's `calimero_app_units_total` series of that unit, on the node "
                "that ran the action, and a malformed unit adds nothing; the counters are each node's memory, so the "
                "roll starts them over, and no report counts while the cluster is mixed")

    def populate(self, w):
        tova = person(w, "tova")
        s = {"app": tova.deploy(kv_wasm(w), "reported-usage"), "unit": "tokens_in:m-1"}
        self._report(w, tova, s, 12)
        return s

    def _report(self, w, p, s, amount):
        before = _units(w, s["app"], s["unit"])
        p.call(s["app"], "reportUsage", {"unit": "Bad Unit", "amount": "5"})
        p.call(s["app"], "reportUsage", {"unit": s["unit"], "amount": str(amount)})
        until("the report counted", lambda: eq(_units(w, s["app"], s["unit"]), before + amount, "the reported total"))
        eq(_units(w, s["app"], "Bad Unit"), 0, "a malformed unit's count")

    def check(self, w, s):
        if w.phase != "mixed":  # below the version that brings it, an action's report is refused
            self._report(w, person(w, "tova"), s, 7)


DIGEST_COMPARE_SECS = 60  # `DIGEST_COMPARE_EVERY`: how often an app's leader compares its replicas' digests
DIVERGED = "calimero_group_diverged{"  # a series present only while a replica's digest differs
DIVERGENCES = "calimero_group_divergences_total"
COMPARISONS = "calimero_group_digest_comparisons_total{"  # a release before this one does not count them
COMPARISONS_HELP = "# HELP calimero_group_digest_comparisons_total"


def _divergences(w):
    """`{node: times it found a replica diverge}`, failing while any node shows a differing replica now."""
    found = {}
    for node in w.members():
        text = ops_text(w, "ops/metrics", node)
        lines = text.splitlines()
        check(not [x for x in lines if x.startswith(DIVERGED)], f"node {node} reports a diverged replica: "
              f"{[x for x in lines if x.startswith(DIVERGED)]}")
        counts = [x.split()[-1] for x in lines if x.startswith(DIVERGENCES + " ")]
        check(len(counts) == 1, f"node {node}: {len(counts)} {DIVERGENCES} samples")
        found[node] = int(counts[0])
    return found


def _comparisons(w, apps):
    """`{app: comparisons that could tell, over every node}` (the leader of a group counts them), or `None`
    while no node is on a release that counts them."""
    texts = [ops_text(w, "ops/metrics", node) for node in w.members()]
    if not any(COMPARISONS_HELP in t for t in texts):
        return None
    groups = {a["app"]: a["group"] for a in w.fleet.placement()["apps"]}
    total = {a: 0 for a in apps}
    for text in texts:
        for line in text.splitlines():
            if line.startswith(COMPARISONS):
                for app in apps:
                    if line.startswith(f'{COMPARISONS}group="{groups[app]}"}}'):
                        total[app] += int(line.split()[-1])
    return total


@case
class StateDigests(DeepCase):
    name = "state-digests"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = "two apps with data written, replicated on the old nodes (each leader compares its replicas' state digests)"
    verifies = ("on every node no replica is reported diverged and none ever was (`calimero_group_diverged`, "
                "`calimero_group_divergences_total`), in the mixed cluster, after the roll and after a restart; "
                "once every node runs the new release each app's leader has compared its replicas "
                "(`calimero_group_digest_comparisons_total` above zero for both groups) and compares again after "
                "new writes and after a restart, which tells a comparison that agreed from one that never ran")

    def populate(self, w):
        dax = person(w, "dax")
        s = {"apps": [dax.deploy(kv_wasm(w), f"digest-{i}") for i in range(2)]}
        for a in s["apps"]:
            for i in range(20):
                dax.call(a, "set", {"key": f"k{i:02}", "value": f"v{i}"})
        eq(_divergences(w), {n: 0 for n in w.members()}, "divergences while seeding")
        return s

    def during_mix(self, w, s):
        eq(_divergences(w), {n: 0 for n in w.members()}, "divergences while the cluster is mixed")

    def check(self, w, s):
        self.during_mix(w, s)

        def compared():
            seen = _comparisons(w, s["apps"])
            check(seen is None or all(seen.values()), f"no digest comparison has run for every app yet: {seen}")

        until("each app's leader has compared its replicas", compared, DIGEST_COMPARE_SECS + 45)

    def exercise(self, w, s):
        dax = person(w, "dax")
        before = _comparisons(w, s["apps"])
        for a in s["apps"]:
            for i in range(20):
                dax.call(a, "set", {"key": f"new{i:02}", "value": f"n{i}"})

        def compared_again():
            after = _comparisons(w, s["apps"])
            check(all(after[a] > before[a] for a in s["apps"]), f"a leader did not compare again: {before} then {after}")

        until("each leader compares again after the new writes", compared_again, DIGEST_COMPARE_SECS + 15)
        self.check(w, s)


@case
class ReplicaMoves(DeepCase):
    name = "replica-moves"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = "an app on three nodes with a key and a file (a call's byte body), no move of it under way"
    verifies = ("`GET /ops/placement` names three nodes for it and no move under way (`moving`), and it answers with its "
                "key and its file (size and SHA-256); each move the roll made of it counted two steps "
                "(`replicasEpoch`); on the new release, with five nodes, one of its nodes is replaced "
                "by one that does not hold it, on a statement that names the app's organization, "
                "and it takes writes. With three nodes that move names the nodes it is on and changes nothing. From a "
                "release before the steps the app is made after the roll, so no move of the roll touches it")

    def populate(self, w):
        ona = person(w, "ona")
        app = ona.deploy(kv_wasm(w), "moved")
        ona.call(app, "set", {"key": "kept", "value": "v"})
        data = random.Random(23).randbytes(70_000)
        s = {"app": app, "file": ona.a.put_file(app, data)["id"], "size": len(data),
             "sha256": hashlib.sha256(data).hexdigest()}
        self._count(w, s)
        return s

    def _steps(self, w, s):
        """The steps counted of the app's moves, and how often a rollout asked for one."""
        return person(w, "ona").get(f"apps/{s['app']}").get("replicasEpoch", 0), w.fleet.move_requests[s["app"]]

    def _count(self, w, s):
        s["steps"] = self._steps(w, s)

    def check(self, w, s):
        ona = person(w, "ona")
        row = next(a for a in ops(w, "GET", "ops/placement")["apps"] if a["app"] == s["app"])
        check("moving" not in row, f"a move never ended: {row}")
        eq(len(row["replicas"]), 3, "the app's nodes")
        steps, asked = (now - before for now, before in zip(self._steps(w, s), s["steps"]))
        # A move asked for again may begin anew.
        check(2 * min(asked, 1) <= steps <= 2 * asked, f"{steps} steps counted of {asked} moves asked for")
        eq(ona.result(s["app"], "get", {"key": "kept"}), "v", "what the app held")
        info = ona.a.file_info(s["app"], s["file"])
        eq((info["size"], info["sha256"]), (s["size"], s["sha256"]), "the app's file")

    def exercise(self, w, s):
        on = hosts(w, s["app"])
        joins = next((n for n in w.members() if n not in on), on[0])
        target = [*on[1:], joins]
        _statements_brought(w)
        try:
            ops(w, "POST", f"ops/apps/{s['app']}/replicas", {"replicas": target})
        except HttpError as e:
            eq((e.status, e.body["error"]), (428, "OPERATOR_SIGNATURE_REQUIRED"), "an unsigned move")
            org = person(w, "ona").get(f"apps/{s['app']}")["org"]
            eq(json.loads(e.body["details"]["args"]), {"org": org, "replicas": sorted(target)}, "what the operator signs")
        else:
            raise Failed("an operator's decision applied unsigned")
        until("the app moves", lambda: w.fleet.operate("move", s["app"], "--replicas", ",".join(map(str, target))), 60)
        eq(sorted(hosts(w, s["app"])), sorted(target), "the nodes it was moved onto")
        person(w, "ona").call(s["app"], "set", {"key": "later", "value": "w"})
        self._count(w, s)
        self.check(w, s)


DIFFERING = "calimero_apps_differing"


@case
class DigestDifference(DeepCase):
    name = "digest-difference"
    area = "Ops"
    since = "1.0.0-rc.49"
    seeds = "an app with data on three nodes, whose replicas agree"
    verifies = ("no node reports a difference between the app's replicas (`GET /ops/differences`, "
                "`calimero_apps_differing`); the operator's decision on one (`POST /ops/apps/{app}/digest-difference`) is "
                "answered `NO_DIFFERENCE` by every node once the cluster version records differences, "
                "`FEATURE_NOT_ACTIVE` before; `meroctl ops differences` asks every node and `meroctl ops "
                "digest-difference` finds none to sign; the app keeps its data")

    def populate(self, w):
        petra = person(w, "petra")
        app = petra.deploy(kv_wasm(w), "agreeing")
        petra.call(app, "set", {"key": "kept", "value": "v"})
        return {"app": app}

    def check(self, w, s):
        app, right = s["app"], host(w, s["app"])
        ours = [n for n in w.members() if DIFFERING in ops_text(w, "ops/metrics", n)]
        for node in ours:
            check(f"\n{DIFFERING} 0\n" in ops_text(w, "ops/metrics", node), f"node {node} reports a difference")
            eq(ops(w, "GET", "ops/differences", node=node)["items"], [], f"the differences node {node} reports")

        mixed = w.phase == "mixed"

        def answers():
            path = f"ops/apps/{app}/digest-difference"
            body = {"group": 1, "index": 1, "seen": "", "right": ""}
            want = ("NO_DIFFERENCE", "FEATURE_NOT_ACTIVE") if mixed else "NO_DIFFERENCE"
            for n in ours:
                refused(want, lambda n=n: ops(w, "POST", path, body, n), f"a decision on no difference at node {n}")

        if ours:
            until("every node answers a decision", answers, 60)
        if ours and not mixed:
            shown = w.fleet.operate("differences")
            eq((shown["items"], shown["unanswered"]), ([], []), "what meroctl reads of every node")
            try:
                said = w.fleet.operate("digest-difference", app, "--right", str(right), "--yes")
            except CliError as e:
                said = str(e)
            check("no such difference" in str(said), f"meroctl's decision on no difference: {said}")
        eq(person(w, "petra").result(app, "get", {"key": "kept"}), "v", "what the app holds")


INVITE_DAYS = 30


def _invite(w, tag):
    """A cluster sign-up invite the operator issues: `(token, its key)`."""
    token = f"deep-signup-{tag}-{'x' * 16}"
    expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + INVITE_DAYS * 86400))
    made = signed_ops(w, "POST", "ops/sign-up/invites", {"token": token, "uses": 1, "expiresAt": expires})
    return token, made["inviteKey"]


SIGN_UP_WANT = {"live": "ok", "revoked": "SIGN_UP_REFUSED", "unknown": "SIGN_UP_REFUSED"}  # what each kind of token gets
UNKNOWN_INVITE = "deep-signup-unknown-" + "y" * 16


@case
class SignUpInvites(DeepCase):
    name = "sign-up-invites"
    area = "Accounts"
    since = "1.0.0-rc.42"
    seeds = "two cluster sign-up invites issued by the operator (a token each), one of them revoked"
    verifies = ("the invite list as the operator reads it; on every node, new ones included, a sign-up beginning "
                "with a live token is taken and one with a revoked or an unknown token is refused `SIGN_UP_REFUSED`, "
                "for the tokens the old release issued and revoked as for the new release's; on the new release "
                "one more invite is issued and another issued and revoked, the old live one left live")

    def _begin(self, w, token, node):
        return decision(lambda: anyone(w, "POST", "auth/passkey/register/begin", {"name": "deep", "invite": token},
                                       node=node))

    def _judge(self, w, s):
        revoked = [s["keys"][t] for t in s["revoked"]]
        for node in w.members():
            # A sign-up's begin judges an invite on the node's applied state and reads fresh only to
            # confirm a refusal, so a node that has not applied a revoke yet still begins with that
            # token (the account it would make is refused where it applies). The node's own list is
            # read fresh: once it no longer shows a revoked key, that node has applied the revoke.
            listed = json.dumps(ops(w, "GET", "ops/sign-up/invites", node=node))
            check(not any(k in listed for k in revoked), f"node {node} still lists a revoked invite: {listed}")
            for kind, tokens in (("live", s["live"]), ("revoked", s["revoked"]), ("unknown", [UNKNOWN_INVITE])):
                for token in tokens:
                    eq(self._begin(w, token, node), SIGN_UP_WANT[kind], f"a {kind} token's sign-up on node {node}")

    def populate(self, w):
        s = {"live": [], "revoked": [], "keys": {}}
        for tag, kind in (("live", "live"), ("revoked", "revoked")):
            token, key = _invite(w, tag)
            s[kind].append(token)
            s["keys"][token] = key
        signed_ops(w, "POST", f"ops/sign-up/invites/{s['keys'][s['revoked'][0]]}/revoke", {})
        self._record(w, s)
        keys = json.dumps(s["invites"])
        check(s["keys"][s["live"][0]] in keys and s["keys"][s["revoked"][0]] not in keys, f"the invite list: {s['invites']}")
        return s

    def _record(self, w, s):
        s["invites"] = ops(w, "GET", "ops/sign-up/invites")
        self._judge(w, s)

    def check(self, w, s):
        subset(ops(w, "GET", "ops/sign-up/invites"), s["invites"], "the cluster sign-up invites")
        self._judge(w, s)

    def exercise(self, w, s):
        # The old release's live and revoked tokens stay in the table, so a restart still judges them.
        new_live, key = _invite(w, "new-live")
        s["live"].append(new_live)
        s["keys"][new_live] = key
        new_revoked, key = _invite(w, "new-revoked")
        s["keys"][new_revoked] = key
        signed_ops(w, "POST", f"ops/sign-up/invites/{key}/revoke", {})
        s["revoked"].append(new_revoked)
        self._record(w, s)
        listed = json.dumps(s["invites"])
        check(s["keys"][new_live] in listed and key not in listed and s["keys"][s["live"][0]] in listed,
              f"the invite list after the roll: {s['invites']}")


@case
class RestoreBackup(DeepCase):
    name = "restore-backup"
    group = "backup-uploads"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = ("an app with a key and a file (a call's byte body), backed up on every node (`POST /ops/backup?all=true`), then given another "
             "key and another file: the second ones are not in the backup")
    verifies = ("the app answers with both keys as before; on the new release the operator restores the old "
                "release's backup by name (`ops restore --backup`), not a newer one, through a node that holds no "
                "replica of the app where there is one (five nodes), and the restore names that "
                "backup: the app holds the first key and the first file (size and SHA-256) and neither of the "
                "second, and takes new writes")

    def _keys(self, w, s):
        rowan = person(w, "rowan")
        return {k: rowan.result(s["app"], "get", {"key": k}) for k in s["want"]}

    def _back_up(self, w, app):
        """Back up on every node; one that holds the app must hold all it applied in its directory.
        A snapshot can come late, and a backup another case asks for at the same time can write the file first.
        Once nodes write packs, only a backup of every group writes the whole state that `--backup` names."""
        answers = [_backup_answer(w, node, every=True) for node in w.members()]
        check(any(app in out.get("backedUp", []) and app not in [b["subject"] for b in out.get("behind", [])]
                  for out in answers), f"no node has a whole backup of {app}: {answers}")

    def _newest_backup(self, w, app):
        """The newest whole state of `app` in the nodes' backup directories (`<dir>/<app>/<name>`). A full copy
        (`<index>.<group>.<index>-<32 hex digits>.snap`) is for `ops build`: a restore by name refuses it."""
        files = [f.name for node in w.members() for f in (w.fleet.backup_dir(node) / app).glob("[!.]*.snap")
                 if not _is_full_copy(f.name)]
        check(files, f"no backup of {app} was written")
        return max(files)

    def _collect(self, w, s, node):
        """Puts the backup and the segments beside it into `node`'s directory, as an operator does, from the
        nodes that have them, also ones that left."""
        to = w.fleet.backup_dir(node) / s["app"]
        (to / "segments").mkdir(parents=True, exist_ok=True)
        for of in to.parent.parent.glob(f"node*/{s['app']}"):
            if of != to:
                for f in [*of.glob(f"{s['backup']}*"), *of.glob("segments/[!.]*")]:
                    shutil.copy2(f, to / f.relative_to(of))

    def populate(self, w):
        rowan = person(w, "rowan")
        app = rowan.deploy(kv_wasm(w), "restore-me")
        rowan.call(app, "set", {"key": "kept", "value": "before the backup"})
        kept = random.Random(21).randbytes(70_000)
        kept_id = rowan.a.put_file(app, kept)["id"]
        until("the app backed up", lambda: self._back_up(w, app), 60, 2)
        backup = self._newest_backup(w, app)
        rowan.call(app, "set", {"key": "lost", "value": "after the backup"})
        lost_id = rowan.a.put_file(app, random.Random(22).randbytes(70_000))["id"]
        s = {"app": app, "want": {"kept": "before the backup", "lost": "after the backup"},
             "kept": {"id": kept_id, "size": len(kept), "sha256": hashlib.sha256(kept).hexdigest()}, "lost": lost_id,
             "backup": backup}
        eq(self._keys(w, s), s["want"], "the app's keys before a restore")
        return s

    def _file(self, w, s):
        info = person(w, "rowan").a.file_info(s["app"], s["kept"]["id"])
        eq((info["size"], info["sha256"]), (s["kept"]["size"], s["kept"]["sha256"]), "the first file")

    def check(self, w, s):
        eq(self._keys(w, s), s["want"], "the app's keys")
        until("the first file reads back", lambda: self._file(w, s), 30)
        if not s["want"]["lost"]:
            refused("NOT_FOUND", lambda: person(w, "rowan").a.export_file(s["app"], s["lost"]),
                    "the file written after the backup")

    def exercise(self, w, s):
        # Sent to a node with no replica of the app where there is one (the five-node run): the seed
        # fetches the backup's segments before the restore is logged, so it hands them to the replicas.
        # On three nodes every node is a replica.
        replicas = hosts(w, s["app"])
        node = next((n for n in w.members() if n not in replicas), replicas[0])
        self._collect(w, s, node)
        out = w.fleet.operate("restore", s["app"], "--backup", s["backup"], node=node)
        eq((out.get("backup") or {}).get("name"), s["backup"], "the backup the restore names")
        s["want"] = {"kept": "before the backup", "lost": None}
        got = until("the restored app answers", lambda: self._keys(w, s), 60)
        eq(got, s["want"], "the restored app's keys: the write after the backup is gone")
        person(w, "rowan").call(s["app"], "set", {"key": "again", "value": "after the restore"})
        s["want"]["again"] = "after the restore"
        self.check(w, s)


def _job_nodes(w):
    """The ids of the job nodes the directory holds (`GET /ops/placement`)."""
    return sorted(n["id"] for n in ops(w, "GET", "ops/placement")["nodes"] if str(n.get("role")).lower() == "job")


def _attested(w, states=("admitted",)):
    """`{job node: its attestation answer}` as the node's check reports it: each in one of `states`."""
    got = {}
    for job in _job_nodes(w):
        got[job] = until(f"job node {job} is attested", lambda job=job: _in_states(
            ops(w, "GET", f"ops/job-nodes/{job}/attestation"), job, states), 30)
    check(got, "no job node is registered")
    return got


def _in_states(answer, job, states):
    check(answer.get("state") in states and answer.get("node") == job, f"job node {job}: {answer}")
    return answer


@case
class JobNodeAttestation(DeepCase):
    name = "job-node-attestation"
    area = "Ops"
    since = "1.0.0-rc.42"
    seeds = "the job node the cluster registered (compute runs use it); nothing is stored beyond its registration"
    verifies = ("the operator's read of each registered job node's attestation answers `admitted`: the old "
                "release's nodes judging the old job node, then every new node judging that old job node once it "
                "serves again after the roll (and a compute run started then is placed on it and ends), then the new nodes "
                "judging the new one; while the cluster is mixed the "
                "old job node, which an earlier case stopped, may be `unreachable`; a replica's id is refused `404`")

    def populate(self, w):
        _attested(w)
        return {}

    def check(self, w, s, states=("admitted",)):
        _attested(w, states)
        replica = w.members()[0]
        refused(("NOT_FOUND", "404"), lambda: ops(w, "GET", f"ops/job-nodes/{replica}/attestation"),
                "the attestation of a replica node")

    def during_mix(self, w, s):
        # An earlier case stops the old job node before the roll, so it is still registered and unreachable.
        self.check(w, s, ("admitted", "unreachable"))

    def with_old_job(self, w, s):
        for job in sorted(w.fleet.jobs):
            for node in w.members():
                until(f"node {node} admits the old job node {job}", lambda: _in_states(
                    ops(w, "GET", f"ops/job-nodes/{job}/attestation", node=node), job, ("admitted",)), 60)
        self._run_places_on(w, sorted(w.fleet.jobs)[0])

    def _run_places_on(self, w, job):
        """A compute run started now, with the old job node the only one registered, is placed on it and ends."""
        jory = person(w, "jory")
        package, version = w.registry.publish(w.fixtures["compute_from"])
        jory.raw("post", "packages/install", {"package": package, "version": version})
        org = new_org(jory, "Old Job Org")
        app = jory.raw("post", "apps", {"name": "old-job", "package": package, "version": version, "org": org})["appId"]
        file_id = jory.a.put_file(app, random.Random(31).randbytes(50_000))["id"]
        run = jory.call(app, "startDigest", {"inputs": [file_id]}, timeout=60)["result"]

        def placed():
            nodes = [a["node"] for a in jory.get(f"apps/{app}/runs/{run}")["attempts"]]
            check(nodes, "the run is not placed yet")
            return nodes

        eq(until("the run is placed", placed, 120)[0], job, "the node the run was placed on")

        def ended():
            outcome = jory.result(app, "outcome", {"run": run})
            check(outcome, "the run has no outcome yet")
            return json.loads(outcome)

        eq(until("the run ends", ended, 240)["status"], "done", "the run on the old job node")


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Governance", "The egress switch (`POST /orgs/{org}/egress`, `POST /apps/{app}/egress`; `Org::egress_off`, "
            "`AppRecord::egress_off`, `SetEgress`)",
            "no case seeds it yet. "
            "`tests/it/egress.rs` covers the switch, its refusals and the consent page on one build")

not_covered("Governance", "A release deadline that passes while a cluster rolls (`SystemState::retired`: the old nodes are "
            "placed no new app mid-roll)",
            "a deadline is judged at the command's own time, so the granted run sets a passed one on the old nodes' own "
            "release, which retires no node; one on the new release would stop placement on the old nodes before the roll "
            "and needs a deadline timed to the rollout. `a_release_deadline_stops_new_work_but_not_running_apps` "
            "(`cluster/release_approvals.rs`) covers retired nodes on one build")

not_covered("Operations", "Peers' quotes queued apart from anonymous `/attestation` requests (`attest::Lane::Peer`, "
            "`x-calimero-peer-attest`)",
            "it stores nothing and changes no answer, so a roll has no data to carry. `a_flood_of_attestations_does_not_keep_peers_from_attesting` "
            "(`cluster/attestation.rs`) and `a_peer_passes_a_full_anonymous_queue` (`attest.rs`) cover it on one build")

not_covered("Operations", "Interval quotes (`GET /attestation?form=interval`, `attest::IntervalQuotes`, `IntervalProof`)",
            "it stores nothing: the interval key and its quote live in memory and are made again at every start, so a "
            "roll has no data to carry. While a cluster rolls, the new nodes ask the old ones for the form, which they "
            "ignore and answer with a quote over the nonce as before, and the old nodes ask the new ones for nothing "
            "new, so every roll in the upgrade path attests across both releases. "
            "`new_clients_attest_and_sign_in_while_the_quote_queue_is_full` (`cluster/attestation.rs`) and "
            "`an_interval_answer_verifies_for_its_own_request_only` (`attest.rs`) cover it on one build")

not_covered("Operations", "Peers attest each other with a quote over their own nonce (`Policy::require_fresh_quote`)",
            "it stores nothing and changes no answer a node gives: a node asks its peers without `form` and refuses "
            "an interval proof from them, and still answers `form=interval` to a node that asks for it, so a roll "
            "has no data to carry and attests across both releases. "
            "`a_peer_is_attested_with_a_quote_over_its_own_nonce` (`attest.rs`) and "
            "`a_flood_of_attestations_does_not_keep_peers_from_attesting` (`cluster/attestation.rs`) cover it on one build")

not_covered("Ops", "Deleting an app's uploaded packs and older full copies",
            "a node keeps all of the last 7 days, and a script cannot make a file older: the clean-up reads when it was "
            "written from its manifest, which the cluster's key seals, and when it came from its `ctime`. "
            "`pieces/clean_up.rs` covers it on one build, `ops-uploaded-backups` that all of the last 7 days stays")

not_covered("Ops", "Deleting the uploaded packs and full copies of an app another node backs up now "
            "(`internal/backup-base`), and of a deleted one (the node's own row `backed-up-apps`)",
            "they go once the leader has a full copy of its own and they were there for a day, or 7 days after the "
            "deletion. An older node answers 404, and theirs stay. `pieces/clean_up/elsewhere.rs` covers both on one build")

not_covered("Ops", "A replica move with steps (`MoveStep`) after a roll of three nodes",
            "it needs a fourth node, which only the path with five has: `replica-moves` moves its app there. "
            "`component_files/replica_moves.rs` covers the steps, a restart at each and the files on one build")

not_covered("Ops", "A node drained before its apps move (`POST /ops/nodes/{id}/drain`, `DrainNode`'s `before_moves`)",
            "it is for a cluster that goes below three nodes, and every other case needs the nodes it would take away. "
            "`a_cluster_shrinks_to_one_node_once_the_others_are_drained` (`component_files/replica_moves.rs`) covers it "
            "on one build")

not_covered("Ops", "A decision that was recorded on a difference between an app's replicas (`DecideDifference`)",
            "replicas of a healthy build never differ, and no case makes them: a node's store is not written from "
            "outside, and only a node of the cluster may report a difference. `digest-difference` covers the route, its "
            "refusals and what every node reports; `cluster/differences.rs` a decision recorded, kept and refused below "
            "its cluster version on one build")

not_covered("Ops", "A granted run receiving the operator's secret value across the roll (`AppIdentity::operator`)",
            "a value is seen only in a run's outbound request, and the process suite's nodes run without an outbound "
            "echo host to receive one; `ops-operator-secrets` carries the secret, its scope and its grant across the "
            "roll, and `an_operator_secret_reaches_the_instances_its_grants_name` (`component_cluster/secrets.rs`) "
            "covers the value reaching a granted run on one build")

not_covered("Operations", "From which entry on a replica's state came from its log (the group's meta row `installed`)",
            "nothing a client sees shows it, and a node that starts on a store of an earlier release writes it from the "
            "index it finds. `a_state_an_earlier_release_left_came_from_where_it_was_found` "
            "(`crates/log/src/machine/installed.rs`) reads such a store on one build")
not_covered("Ops", "The state of a minute, built and restored (`POST /ops/apps/{app}/build`, `ops restore --built`)",
            "it needs full copies and packs, which no node writes yet. `tests/it/builds.rs` writes them from a running "
            "cluster's log, and covers the build, its restore and a node that restarts on one build")

not_covered("Ops", "The release an app names once it is restored to an earlier one (`restoredReleases`)",
            "no case restores an app to another release than the one it runs. "
            "`an_app_restored_to_an_earlier_release_of_its_package_is_upgraded_again` (`system/tests/apps.rs`) covers it "
            "on one build, and the cluster version below which a restore names none")

not_covered("Operations", "Apps' records read from disk (`merod run --records-on-disk`, `calimero_log::records`)",
            "the setting is off unless an operator gives it, and the old release does not know the flag, so a roll "
            "carries no store of its shape; the first release that has it can be rolled from with it on. The suite's "
            "`records-on-disk` restarts nodes with it on and off in one cluster, and `any_other_store_is_refused_and_left_as_it_was` "
            "(`crates/log/src/format.rs`) covers the store's format")
not_covered("Ops", "When the cluster was last founded again (`foundedAgain` in `GET /health` and `GET /ops/status`)",
            "a roll founds no cluster again, and one never founded again writes nothing for it. "
            "`a_cluster_founded_again_says_so_and_leaves_a_hidden_folder_of_its_backups_alone` (`tests/it/restore.rs`) "
            "covers it on one build, `what_a_founding_noted_reads_back` (`system/rows_tests.rs`) a state without it")
