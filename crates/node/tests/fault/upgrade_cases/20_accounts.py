"""Deep cases: accounts, passkeys, sessions, activity, the recovery code, API keys and aliases."""

from __future__ import annotations

import json
import time

from rv2 import items
from upgrade_deep import (DeepCase, anyone, check, decisions, eq, fixture, install, join, kv_wasm, new_org, ops,
                          people, person, refused, same_decisions, signed_ops)
from upgrade_deep import not_covered, until
from upgrade_path import case


@case
class Passkeys(DeepCase):
    name = "account-passkeys"
    since = "1.0.0-rc.42"
    area = "Accounts"
    seeds = "an account with three passkeys: one labelled, one removed"
    verifies = ("the passkey list and labels; every kept passkey signs in on each node, the removed one is "
                "refused; a label set on the new release")

    def populate(self, w):
        pat = person(w, "pat")
        files = {"laptop": pat.home / "laptop.json", "lost": pat.home / "lost.json"}
        for f in files.values():
            pat.cli("account", "device", "add", "--dev-passkey", str(f), "--approve-with", str(pat.passkey))
        ids = [p["id"] for p in pat.get("auth/me")["passkeys"]]
        check(len(ids) == 3, f"three passkeys, got {ids}")
        pat.raw("post", f"auth/passkeys/{ids[1]}", {"label": "laptop"})
        pat.cli("account", "device", "revoke", ids[2], "--dev-passkey", str(pat.passkey))
        return {"kept": ids[:2], "labels": {ids[1]: "laptop"}, "files": {k: str(v) for k, v in files.items()},
                "tries": 0}

    def check(self, w, s):
        pat = person(w, "pat")
        me = pat.get("auth/me")
        eq([p["id"] for p in me["passkeys"]], s["kept"], "passkeys")
        eq({p["id"]: p["label"] for p in me["passkeys"] if p.get("label")}, s["labels"], "passkey labels")
        s["tries"] += 1
        for n in w.members():
            home = pat.home / f"laptop-{s['tries']}-{n}"
            w.fleet.cli(n, "login", "--dev-passkey", s["files"]["laptop"], home=home)
            eq(w.fleet.cli(n, "whoami", home=home)["accountId"], pat.id, f"the second passkey signs in on node {n}")
        refused(("PASSKEY_UNKNOWN_HERE", "UNAUTHENTICATED"),
                lambda: w.fleet.cli(w.members()[0], "login", "--dev-passkey", s["files"]["lost"],
                                    home=pat.home / f"lost-{s['tries']}"),
                "the removed passkey signs in")

    def exercise(self, w, s):
        pat = person(w, "pat")
        pat.raw("post", f"auth/passkeys/{s['kept'][0]}", {"label": "phone"})
        s["labels"][s["kept"][0]] = "phone"
        self.check(w, s)


def _tok(sess, field):
    return sess.get(field) or sess.get({"session_token": "sessionToken", "refresh_token": "refreshToken",
                                        "expires_at": "expiresAt"}[field])


@case
class Sessions(DeepCase):
    name = "account-sessions"
    since = "1.0.0-rc.42"
    area = "Accounts"
    seeds = "sessions opened on old nodes, one revoked; an account signed out everywhere"
    verifies = ("a refresh token an old node issued refreshes on every node; its session token is accepted "
                "while that node is in the cluster and refused once it is removed; the revoked session's and "
                "the signed-out account's refresh tokens are refused; a session revoked on the new release ends")

    def populate(self, w):
        sam, lou = people(w, "sam", "lou")
        n = w.members()
        keep = sam.session(n[0])
        other = sam.home / "other"
        w.fleet.cli(n[1 % len(n)], "login", "--dev-passkey", str(sam.passkey), home=other)
        gone = json.loads((other / "meroctl" / "sessions.json").read_text())[w.fleet.url(n[1 % len(n)])]
        listed = items(sam.http("GET", "auth/sessions", token=_tok(gone, "session_token")), "sessions")
        revoked = next(x["session"] for x in listed if x.get("current"))
        sam.raw("delete", f"auth/sessions/{revoked}")
        lou_session = lou.session(n[0])
        lou.cli("logout", "--all", node=n[0])
        return {"keep": keep, "issuer": n[0], "gone": gone, "revoked": revoked, "lou": lou_session}

    def check(self, w, s):
        sam = person(w, "sam")
        for n in w.members():
            fresh = sam.http("POST", "auth/refresh", {"refreshToken": _tok(s["keep"], "refresh_token")}, node=n)
            eq(sam.http("GET", "auth/me", token=_tok(fresh, "session_token"), node=n)["accountId"], sam.id,
               f"a session refreshed on node {n} from an old node's refresh token")
            # The session token itself is good while the node that issued it is in the
            # cluster (and it lives, 15 minutes); once that node is removed, it is refused
            # and the client refreshes.
            old = lambda n=n: sam.http("GET", "auth/me", token=_tok(s["keep"], "session_token"), node=n)  # noqa: E731
            if s["issuer"] not in w.fleet.members:
                refused("UNAUTHENTICATED", old, f"a removed node's session token on node {n}")
            elif int(_tok(s["keep"], "expires_at")) > time.time() + 10:
                eq(old()["accountId"], sam.id, f"an old node's session token on node {n}")
            refused("UNAUTHENTICATED", lambda n=n: sam.http(
                "POST", "auth/refresh", {"refreshToken": _tok(s["gone"], "refresh_token")}, node=n),
                f"the revoked session's refresh token on node {n}")
            refused("UNAUTHENTICATED", lambda n=n: sam.http(
                "POST", "auth/refresh", {"refreshToken": _tok(s["lou"], "refresh_token")}, node=n),
                f"a refresh token from before logout --all on node {n}")
        live = {x["session"] for x in items(sam.get("auth/sessions"), "sessions")}
        check(s["revoked"] not in live, "the revoked session is listed again")

    def exercise(self, w, s):
        sam = person(w, "sam")
        n = w.members()[-1]
        home = sam.home / "on-new"
        w.fleet.cli(n, "login", "--dev-passkey", str(sam.passkey), home=home)
        mine = json.loads((home / "meroctl" / "sessions.json").read_text())[w.fleet.url(n)]
        sid = next(x["session"] for x in items(sam.http("GET", "auth/sessions", token=_tok(mine, "session_token"),
                                                            node=n), "sessions") if x.get("current"))
        sam.raw("delete", f"auth/sessions/{sid}", node=w.members()[0])
        refused("UNAUTHENTICATED", lambda: sam.http("GET", "auth/me", token=_tok(mine, "session_token"), node=n),
                "a session revoked on the new release", retry_for=5)


@case
class Activity(DeepCase):
    name = "account-activity"
    since = "1.0.0-rc.42"
    area = "Accounts"
    seeds = "sign-ins and passkey approvals (an API key made, a confirm method called)"
    verifies = "every seeded activity entry is still listed; an approval and a sign-in on the new release add theirs"

    def populate(self, w):
        ann = person(w, "ann")
        ann.cli("account", "api-key", "create", "--label", "ci", "--dev-passkey", str(ann.passkey))
        app = ann.deploy(kv_wasm(w), "activity")
        ann.cli("call", "--instance", app, "clear", "--dev-passkey", str(ann.passkey))
        log = items(ann.get("auth/activity"), "activity")
        kinds = {e["kind"] for e in log}
        check({"approval", "signIn"} <= kinds, f"activity kinds {kinds}: {log}")
        return {"log": log}

    def check(self, w, s):
        log = items(person(w, "ann").get("auth/activity"), "activity")
        have = {json.dumps(e, sort_keys=True) for e in log}
        lost = [e for e in s["log"] if json.dumps(e, sort_keys=True) not in have]
        # A sign-in with the passkey of the newest entry, itself a sign-in, moves that entry's time instead of
        # adding one (`types::record_activity`): a later sign-in on a node without a session (one the roll
        # added, or another the five-node run sent a request to) does that to the newest seeded entry.
        if lost and lost[0] is s["log"][0] and lost[0]["kind"] == "signIn":
            same = {k: v for k, v in lost[0].items() if k != "at"}
            if any({k: v for k, v in e.items() if k != "at"} == same and e["at"] >= lost[0]["at"] for e in log):
                lost = lost[1:]
        check(not lost, f"activity entries lost: {lost[:3]}")

    def exercise(self, w, s):
        ann = person(w, "ann")
        before = items(ann.get("auth/activity"), "activity")
        # An approval, then a sign-in (a sign-in right after another of the same passkey
        # only moves that entry's time).
        ann.cli("account", "api-key", "create", "--label", "on-new", "--dev-passkey", str(ann.passkey))
        ann.sign_in(w.members()[0])
        # Read where she signed in: a write is read at once on the node it went through, and her home
        # node may not have applied the sign-in's root half yet (reads.mdx, the read-index lease).
        after = items(ann.get("auth/activity", node=w.members()[0]), "activity")
        # Entries of one second are listed by digest, not arrival (`report::newest_first_page`).
        eq(sorted(e["kind"] for e in after[:2]), ["approval", "signIn"], "the newest activity on the new release")
        eq(len(after), len(before) + 2, "activity entries after an approval and a sign-in on the new release")


@case
class RecoveryCode(DeepCase):
    name = "account-recovery-code"
    since = "1.0.0-rc.42"
    area = "Accounts"
    seeds = "an account recovery code made on the old release"
    verifies = ("`recoveryCode` stays set; the code begins a recovery on every node and a wrong code is "
                "refused; removed on the new release, it is refused")

    def populate(self, w):
        rita = person(w, "rita")
        made = rita.raw("post", "auth/recovery", {})
        code = made.get("code") or made.get("recoveryCode")
        check(code, f"no code in {made}")
        return {"code": code, "removed": False}

    def check(self, w, s):
        rita = person(w, "rita")
        eq(bool(rita.get("auth/me")["recoveryCode"]), not s["removed"], "recoveryCode")
        wrong = ("A" if s["code"][0] != "A" else "B") + s["code"][1:]
        refused(("UNAUTHENTICATED", "401"), lambda: anyone(w, "POST", "auth/recovery/begin", {"code": wrong}),
                "a wrong recovery code")
        for n in w.members():
            if s["removed"]:
                refused(("UNAUTHENTICATED", "401"),
                        lambda n=n: anyone(w, "POST", "auth/recovery/begin", {"code": s["code"]}, node=n),
                        f"a removed recovery code on node {n}")
            else:
                begun = anyone(w, "POST", "auth/recovery/begin", {"code": s["code"]}, node=n)
                check(begun.get("challengeId"), f"recovery/begin on node {n}: {begun}")

    def exercise(self, w, s):
        gone = person(w, "rita").raw("delete", "auth/recovery")
        # From cluster version 1.0.2 a removal waits a day (`pending`): the code works until then.
        s["removed"] = not (isinstance(gone, dict) and gone.get("pending"))
        self.check(w, s)


def _version(v):
    return tuple(int(x) for x in v.split("-")[0].split("."))


@case
class ChangesThatWait(DeepCase):
    name = "account-changes-that-wait"
    since = "1.0.2"
    area = "Accounts"
    seeds = ("once the cluster version 1.0.2 is logged: a passkey added and used to remove the account's first "
             "one, and the recovery code replaced, both waiting their day")
    verifies = ("`/auth/me` lists both changes under way and keeps both passkeys and the old code; "
                "`/auth/activity` lists each change; on the new release the first passkey cancels the code change, "
                "which leaves the removal alone")

    def populate(self, w):
        until("the cluster version that brings the waits is logged",
              lambda: check(_version(ops(w, "GET", "ops/placement")["clusterVersion"] or "0.0.0") >= (1, 0, 2),
                            "cluster version below 1.0.2"), timeout=120)
        wes = person(w, "wes")
        first = wes.get("auth/me")["passkeys"][0]["id"]
        laptop = wes.home / "waits-laptop.json"
        wes.cli("account", "device", "add", "--dev-passkey", str(laptop), "--approve-with", str(wes.passkey))
        wes.cli("account", "device", "revoke", first, "--dev-passkey", str(laptop))
        wes.raw("post", "auth/recovery", {})
        replaced = wes.raw("post", "auth/recovery", {})
        check(replaced.get("pending"), f"the second code waits: {replaced}")
        return {"first": first, "kinds": ["removePasskey", "recoveryCode"]}

    def check(self, w, s):
        wes = person(w, "wes")
        me = wes.get("auth/me")
        eq(sorted(c["change"]["kind"] for c in me.get("pendingChanges", [])), sorted(s["kinds"]), "the changes under way")
        check(any(p["id"] == s["first"] for p in me["passkeys"]), "the first passkey stays until the removal finishes")
        eq(me["recoveryCode"], True, "recoveryCode")
        kinds = {a["kind"] for a in items(wes.get("auth/activity"), "activity")}
        check({"passkeyAdded", "changeStarted"} <= kinds, f"activity: {kinds}")

    def exercise(self, w, s):
        wes = person(w, "wes")
        wes.raw("post", "auth/changes/cancel", {"change": {"kind": "recoveryCode"}})
        s["kinds"] = ["removePasskey"]
        self.check(w, s)


@case
class ApiKeys(DeepCase):
    name = "api-keys"
    since = "1.0.0-rc.42"
    area = "Keys"
    seeds = "API keys: read-only for one app, one method of one app, with a TTL, revoked; an alias"
    verifies = ("each key allowed and refused exactly as before (reads, writes, its method, its app, another "
                "app); the revoked key stays refused; the key list and the alias; a key made and one revoked "
                "on the new release")

    def populate(self, w):
        kim = person(w, "kim")
        a = kim.deploy(kv_wasm(w), "keys-a")
        b = kim.deploy(kv_wasm(w), "keys-b")
        for app in (a, b):
            kim.call(app, "set", {"key": "k", "value": "v"})

        def mk(label, **body):
            return kim.raw("post", "auth/apikeys", {"label": label, "readOnly": False, "allowConfirm": False, **body})

        keys = {"ro": mk("ro", apps=[a], readOnly=True), "get": mk("get", apps=[a], methods=["get"]),
                "ttl": mk("ttl", ttlSecs=86400), "revoked": mk("revoked")}
        kim.raw("delete", f"auth/apikeys/{keys['revoked']['keyId']}")
        kim.raw("put", "auth/aliases/main", {"app": a})
        s = {"a": a, "b": b, "keys": {k: v["key"] for k, v in keys.items()},
             "ids": sorted(x["keyId"] for x in items(kim.get("auth/apikeys"), "keys"))}
        s["decisions"] = self._decide(w, s)
        return s

    def _decide(self, w, s):
        kim = person(w, "kim")
        a, b, k = s["a"], s["b"], s["keys"]
        return decisions({
            "ro reads a": lambda: kim.view(a, "get", {"key": "k"}, key=k["ro"]),
            "ro writes a": lambda: kim.call(a, "set", {"key": "k", "value": "ro"}, key=k["ro"]),
            "ro reads b": lambda: kim.view(b, "get", {"key": "k"}, key=k["ro"]),
            "get reads a": lambda: kim.view(a, "get", {"key": "k"}, key=k["get"]),
            "get lists a": lambda: kim.view(a, "entries", key=k["get"]),
            "get writes a": lambda: kim.call(a, "set", {"key": "k", "value": "get"}, key=k["get"]),
            "ttl reads b": lambda: kim.view(b, "get", {"key": "k"}, key=k["ttl"]),
            "revoked reads a": lambda: kim.view(a, "get", {"key": "k"}, key=k["revoked"]),
            "revoked me": lambda: kim.http("GET", "auth/me", key=k["revoked"]),
            "unknown me": lambda: kim.http("GET", "auth/me", key="cal_" + "0" * 40),
            "ro me": lambda: kim.http("GET", "auth/me", key=k["ro"]),
            "ro makes a key": lambda: kim.http("POST", "auth/apikeys", {"label": "x", "readOnly": True,
                                                                         "allowConfirm": False}, key=k["ro"]),
        })

    def check(self, w, s):
        kim = person(w, "kim")
        same_decisions(self._decide(w, s), s["decisions"], "API keys")
        eq(sorted(x["keyId"] for x in items(kim.get("auth/apikeys"), "keys")), s["ids"], "key ids")
        eq(kim.get("auth/aliases/main").get("appId"), s["a"], "the alias")

    def exercise(self, w, s):
        kim = person(w, "kim")
        made = kim.raw("post", "auth/apikeys", {"label": "new", "apps": [s["b"]], "readOnly": True,
                                                "allowConfirm": False})
        eq(kim.result(s["b"], "get", {"key": "k"}, key=made["key"]), "v", "a key made on the new release")
        refused("FORBIDDEN", lambda: kim.call(s["b"], "set", {"key": "k", "value": "x"}, key=made["key"]),
                "a read-only key made on the new release writes")
        ttl = next(x["keyId"] for x in items(kim.get("auth/apikeys"), "keys") if x["label"] == "ttl")
        kim.raw("delete", f"auth/apikeys/{ttl}")
        refused("UNAUTHENTICATED", lambda: kim.view(s["b"], "get", {"key": "k"}, key=s["keys"]["ttl"]),
                "a key revoked on the new release", retry_for=5)
        s["decisions"]["ttl reads b"] = "UNAUTHENTICATED"
        s["ids"] = sorted([*(i for i in s["ids"] if i != ttl), made["keyId"]])


@case
class UpgradeKeys(DeepCase):
    name = "upgrade-keys"
    since = "1.0.0-rc.42"
    area = "Keys"
    seeds = "an upgrade key (an API key that may only move one app to releases of its package)"
    verifies = ("the key still cannot call or read the app; on the new release it upgrades the app to the "
                "next release, and is refused another app")

    def populate(self, w):
        uma = person(w, "uma")
        p, v1 = install(uma, w, "kv-u-1.0.0.mpk")
        app = uma.raw("post", "apps", {"name": "upgradable", "package": p, "version": v1})["appId"]
        other = uma.raw("post", "apps", {"name": "other", "package": p, "version": v1})["appId"]
        uma.call(app, "set", {"key": "k", "value": "kept"})
        key = uma.cli("account", "api-key", "create", "--label", "ci-upgrades", "--upgrades", app,
                      "--dev-passkey", str(uma.passkey))["key"]
        s = {"package": p, "v1": v1, "app": app, "other": other, "key": key}
        s["decisions"] = self._decide(w, s)
        check(s["decisions"]["reads"] != "ok", f"an upgrade key reads the app: {s['decisions']}")
        return s

    def _decide(self, w, s):
        uma = person(w, "uma")
        return decisions({
            "reads": lambda: uma.view(s["app"], "get", {"key": "k"}, key=s["key"]),
            "writes": lambda: uma.call(s["app"], "set", {"key": "k", "value": "x"}, key=s["key"]),
            "me": lambda: uma.http("GET", "auth/me", key=s["key"]),
        })

    def check(self, w, s):
        same_decisions(self._decide(w, s), s["decisions"], "the upgrade key")
        eq(person(w, "uma").result(s["app"], "get", {"key": "k"}), "kept", "the upgradable app's data")

    def exercise(self, w, s):
        uma = person(w, "uma")
        _, v2 = w.registry.publish(fixture(w, "kv-u-1.1.0.mpk"))
        # An install names its organization once an account may be in several: the app's.
        org = uma.get(f"apps/{s['app']}")["org"]
        uma.raw("post", "packages/install", {"package": s["package"], "version": v2, "org": org})
        refused(("FORBIDDEN", "NOT_FOUND", "REJECTED"),
                lambda: uma.http("POST", f"apps/{s['other']}/upgrade", {"version": v2}, key=s["key"]),
                "the upgrade key on another app")
        uma.http("POST", f"apps/{s['app']}/upgrade", {"version": v2}, key=s["key"])
        app = uma.get(f"apps/{s['app']}")
        check(v2 in json.dumps(app), f"the app after the key's upgrade: {app}")
        eq(uma.result(s["app"], "get", {"key": "k"}), "kept", "data across the key's upgrade")


@case
class PackageKeys(DeepCase):
    name = "package-keys"
    since = "1.0.19"
    area = "Keys"
    seeds = "a package key (an API key held to one package in one organization), made on two packages' instances"
    verifies = ("the key still reaches its package's instance and nothing else, and its listed limits; on the new "
                "release it creates an instance of its package and none of the other's")

    def populate(self, w):
        ava = person(w, "ava")
        org = new_org(ava, "Package Keys")
        p, v = install(ava, w, "kv-u-1.0.0.mpk")
        app = ava.raw("post", "apps", {"name": "chat", "package": p, "version": v, "org": org})["appId"]
        other = ava.deploy(kv_wasm(w, self.since), "docs", org=org)
        for a in (app, other):
            ava.call(a, "set", {"key": "k", "value": "kept"})
        # The rolled cluster logs the version that brings `packageKeys` within seconds.
        key = until("a package key is made",
                    lambda: ava.raw("post", "auth/apikeys", {"label": "app", "package": p, "org": org}), 60)
        s = {"org": org, "package": p, "version": v, "app": app, "other": other, "key": key["key"],
             "id": key["keyId"]}
        s["decisions"] = self._decide(w, s)
        return s

    def _decide(self, w, s):
        ava = person(w, "ava")
        return decisions({
            "reads its app": lambda: ava.view(s["app"], "get", {"key": "k"}, key=s["key"]),
            "reads another": lambda: ava.view(s["other"], "get", {"key": "k"}, key=s["key"]),
            "writes another": lambda: ava.call(s["other"], "set", {"key": "k", "value": "x"}, key=s["key"]),
        })

    def check(self, w, s):
        same_decisions(self._decide(w, s), s["decisions"], "the package key")
        eq(s["decisions"], {"reads its app": "ok", "reads another": "FORBIDDEN", "writes another": "FORBIDDEN"},
           "what the package key reaches")
        listed = next(k for k in items(person(w, "ava").get("auth/apikeys"), "keys") if k["keyId"] == s["id"])
        eq((listed["package"], listed["org"]), (s["package"], s["org"]), "the package key's limits")

    def exercise(self, w, s):
        ava = person(w, "ava")
        made = ava.http("POST", "apps", {"name": "by key", "package": s["package"], "version": s["version"]},
                        key=s["key"])
        eq(ava.get(f"apps/{made['appId']}")["org"], s["org"], "the organization of an instance the package key made")
        refused("FORBIDDEN", lambda: ava.http("POST", "apps", {"name": "x", "package": "com.example.other"},
                                              key=s["key"]), "the package key making another app")


@case
class JointAccounts(DeepCase):
    name = "joint-accounts"
    area = "Accounts"
    since = "1.0.3"
    seeds = ("a joint account of three members that acts with two of them (`CreateJointAccount`, accepted by each), "
             "made while the operator's setting is on; an organization and two apps handed to it; one approval waiting "
             "on each app (`ApproveJointAction`)")
    verifies = ("the account's name, members and threshold; each waiting action with who approved it, as every node "
                "lists them; the apps' owner and data; on the new release a second member's approval carries one "
                "action out, once, and the operator alone restores no app that has its data (`jointRestores`)")

    def populate(self, w):
        jill, jack, june = people(w, "jill", "jack", "june")
        org = new_org(jill, "Joint Org")
        apps = [jill.deploy(kv_wasm(w, self.since), name, org=org) for name in ("room", "hall")]
        for app in apps:
            jill.call(app, "set", {"key": "k", "value": "kept"})
        # The rolled cluster logs the version that brings `jointAccounts` within seconds.
        until("the operator allows joint accounts",
              lambda: signed_ops(w, "POST", "ops/joint-accounts", {"allowed": True}), 60)
        members = [p.id for p in (jill, jack, june)]
        joint = until("a joint account is made",
                      lambda: jill.raw("post", "joint-accounts",
                                       {"name": "Three", "members": members, "threshold": 2}), 60)["accountId"]
        for p in (jack, june):
            p.raw("post", f"joint-accounts/{joint}/accept", {})
        join(jill, org, jack, june)
        # Nobody may change alone who reaches the apps, or the handover is refused.
        for account in (*members, None):
            jill.raw("post", f"orgs/{org}/capabilities",
                     {"capabilities": 0, **({"account": account} if account else {})})
        jill.raw("post", f"orgs/{org}/members", {"account": joint, "role": "owner"})
        for app in apps:
            jill.raw("post", f"apps/{app}/transfer", {"to": joint})
        s = {"joint": joint, "members": members, "apps": apps, "owners": {app: joint for app in apps}, "waiting": {}}
        for app, first in zip(apps, (jill, jack)):
            self._half(s, first, app)
        return s

    def _transfer(self, s, who, app):
        return who.raw("post", f"apps/{app}/transfer", {"to": s["members"][0], "jointAccount": s["joint"]})

    def _half(self, s, who, app):
        """The app's transfer to the first member, approved by `who` alone."""
        refused("JOINT_APPROVALS_NEEDED", lambda: self._transfer(s, who, app), "one of two members acts alone")
        s["waiting"][app] = [who.id]

    def check(self, w, s):
        june = person(w, "june")
        for n in w.members():
            listed = {a["accountId"]: a for a in june.get("joint-accounts", node=n)["items"]}
            joint = listed.get(s["joint"]) or {}
            eq((joint.get("name"), joint.get("threshold")), ("Three", 2), f"the joint account on node {n}")
            eq({m["accountId"]: m["accepted"] for m in joint["members"]}, {m: True for m in s["members"]},
               f"its members on node {n}")
            eq({a["subject"]: a["approvedBy"] for a in joint["actions"]}, s["waiting"],
               f"the approvals that wait, on node {n}")
        for app, owner in s["owners"].items():
            eq(june.get(f"apps/{app}")["owner"], owner, "the app's owner")
            eq(june.result(app, "get", {"key": "k"}), "kept", "the app's data")

    def exercise(self, w, s):
        jill, jack, june = people(w, "jill", "jack", "june")
        room = s["apps"][0]
        self._transfer(s, june, room)
        s["owners"][room] = jill.id
        del s["waiting"][room]
        # Handed back, the approvals that carried it out count no more.
        jill.raw("post", f"apps/{room}/transfer", {"to": s["joint"]})
        s["owners"][room] = s["joint"]
        self._half(s, jack, room)
        for app in s["apps"]:
            refused("REJECTED", lambda app=app: signed_ops(w, "POST", f"ops/apps/{app}/restore", {}),
                    "the operator restores an app that has its data")
        self.check(w, s)


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Accounts", "The operator's restore of a joint account's app in a cluster founded again (`jointRestores`, "
            "`AppRecord::unrestored`)",
            "it needs the whole cluster gone and founded again from its backups, and a founder refuses to start while a "
            "node of the old one answers, so no case can do it beside the others. The refusal for an app that has its data "
            "is `joint-accounts`'s. `the_apps_of_a_joint_account_come_back_after_a_founding_and_only_then` "
            "(`joint_accounts.rs`) covers the restore, and "
            "`below_its_version_the_operator_restores_no_app_of_a_joint_account` (`system/tests/joint.rs`) the state a "
            "cluster below that version left, on one build")

not_covered("Keys", "An API key made with follow-ups (`POST /auth/apikeys { then }`): confirm calls approved by the "
            "key's one passkey prompt",
            "it adds no stored shape: the key's record is unchanged and each follow-up is an ordinary call entry of its "
            "app with the key's consent. "
            "`tests/it/key_follow_ups.rs` and `system::tests::accounts::credentials_need_the_accounts_own_passkey` cover it on one build")

not_covered("Accounts", ("A session bound to a browser's holder key (`login/begin { holderKey }`, `refresh "
                         "{ holderProof }`, `RefreshRecord::holder`): refreshed only with the key's proof, 7 days"),
            "the proof is an ECDSA P-256 signature, which the suite's standard-library Python cannot make, and "
            "meroctl binds no session to a holder key; a session without one is the `account-sessions` case's, and `tests/it/refresh.rs` covers binding, "
            "proofs and exchange on one build")

not_covered("Accounts", "Account recovery started and finished with a new passkey",
            "the start takes a WebAuthn registration made outside a session, which neither meroctl nor the "
            "suite's standard-library Python can make (P-256); the cluster tests cover it on one build. The "
            "recovery code (`account-recovery-code`) is covered")

not_covered("Accounts", "Finishing a sign-up with a cluster sign-up invite (`register/finish { invite }`, which spends a use)",
            "the finish carries a WebAuthn registration made by a new P-256 passkey, which the suite's standard-library "
            "Python cannot make; meroctl's `login --dev-passkey` registers a new file but takes no invite, and the "
            "release's meroctl is the one that seeds. Issuing, listing and revoking an invite and the node's refusal or "
            "acceptance of a token at `register/begin` are covered (`sign-up-invites`); "
            "`tests/sign_up.rs` covers the finish and the spent use on one build")

not_covered("Accounts", ("Consent-page approvals (`/consent/requests`: release, upgrade and outbound approvals; the "
                         "organization kinds `createOrg`, `createInvite`, `acceptInvite`, `leaveOrg`, `removeMember`, "
                         "`setMemberRole`, `setMemberTeams`, `removeMemberTeams`, `revokeInvite`, `renameOrg`, "
                         "`deleteOrg`, `addApps`, `setCapabilities`, `setAllApps`, `setEgress`) and the page's verifier link"),
            "a consent request is approved in a browser on the node's consent page; the cluster tests "
            "in `consent_page/` cover every kind on one build. What an approval writes is the same log entry as "
            "the API's route, which the organization and team cases cover; a `createOrg` asked from an app's "
            "frontend also makes that app's team in the same `CreateOrg`, the organization and team `ScopeApps` "
            "makes, which `app-teams` covers. The verifier link is a startup setting "
            "(`--attestation-verifier-url`) that stores nothing")

not_covered("Accounts", "A sign-up name past `MAX_ACCOUNT_NAME_CHARS`, or a passkey ceremony body past "
            "`MAX_PASSKEY_CEREMONY_BYTES`, refused at `register/begin`",
            "a refusal before any ceremony is held stores nothing, so an upgrade has nothing to carry; "
            "`tests/it/sessions.rs` covers it on one build")

not_covered("Accounts", "A node's pace of sign-ups (`SIGN_UPS_PER_MINUTE`, `--sign-ups-per-minute`): past it `register/begin` "
            "and `register/finish` are refused `429 RATE_LIMITED` with `Retry-After`",
            "the bucket is node-local memory, never stored or logged, so an upgrade has nothing to carry; "
            "`tests/it/sign_up.rs` covers it on one build")

not_covered("Accounts", "An account proof naming an organization its owner or an admin holds "
            "(`POST /auth/account-proof { org }`, a statement with `org`)",
            "a proof is signed on request and never stored or logged, so an upgrade has nothing to carry; "
            "`tests/it/account_proofs.rs` covers it on one build")

not_covered("Accounts", "Signing up or in on the node's account page (`POST /account/requests`, `/account/{id}`): a passkey "
            "held to no site and a session bound to the asking package and its holder key, sealed to the app's key",
            "the page's ceremony takes a WebAuthn registration made by a new P-256 passkey on the node's origin and the "
            "app's P-256 holder and seal keys, which the suite's standard-library Python cannot make; a request lives in "
            "one node's memory for minutes, and what the page writes is a sign-up's `CreateAccount` or a sign-in's "
            "`CreateRefresh`, and after a sign-up the recovery code's and second passkey's existing entries, whose stored "
            "shapes the `account-sessions` case covers. "
            "`a_passkey_made_on_the_account_page_approves_on_the_consent_page` and "
            "`the_account_page_offers_a_recovery_code_and_a_second_passkey_after_sign_up` (`consent_page/account_page.rs`) "
            "cover it on one build")

not_covered("Accounts", "A session that opens its publisher's other apps without the passkey (`opens` on `login/begin` and "
            "`/account/requests`, `POST /account/requests/{request}/open`, `RefreshRecord::opens`, `OpenAppSession`)",
            "both sessions are bound to browsers' P-256 holder keys, which the suite's standard-library Python cannot make. "
            "`one_approval_opens_the_publishers_other_apps` (`consent_page/account_page.rs`) and "
            "`a_session_opens_only_the_apps_its_passkey_approved` (control-plane) cover it on one build")

not_covered("Accounts", "The account screens on the node (`GET /account`, `POST /account/manage/*`): passkeys, the "
            "recovery code, organizations and apps, and an instance's export, each change approved with a passkey there",
            "the screens' sign-in is held in one node's memory for minutes and writes nothing; each change writes the "
            "entry its existing route writes (`RemovePasskey`, `AddPasskey`, `SetAccountRecoveryKey`, an export's log "
            "row), whose stored shapes the `account-sessions` and export cases cover. "
            "`the_account_screens_change_what_is_the_persons_with_a_passkey` (`consent_page/account_page.rs`) covers it "
            "on one build")

not_covered("Accounts", "An upgrade or an export a joint account's members approve (`jointAccount` on `/upgrade` and "
            "`/export`, `SpendJointExport`)",
            "their approvals wait and are used up as the transfer's are, which the `joint-accounts` case seeds. "
            "`a_waiting_approval_survives_restarts_and_new_leaders` (`joint_accounts.rs`) and "
            "`a_joint_account_exports_once_to_the_member_its_members_name` (`component_files/xcall_bytes.rs`) cover them "
            "on one build")

not_covered("Accounts", "Forgetting an expired sign-in (`expiredSignIns`)",
            "a refresh token lives at least 7 days, which no run waits for. "
            "`an_exchange_forgets_expired_sign_ins_only_from_the_cluster_version_on` (control-plane) covers a token stored "
            "before the version, and `every_node_forgets_an_expired_sign_in` (`refresh.rs`) a cluster that raises it")
