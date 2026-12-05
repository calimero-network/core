"""Deep cases: organizations: members and roles, capabilities, invites, ownership,
deletion, the recovery key, and guests of an instance."""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
import uuid

import ed25519_sign
import upgrade_relay
from rv2 import b64url
from upgrade_deep import (DeepCase, anyone, check, decision, decisions, eq, install, invite, join, kv_wasm, new_org,
                          not_covered, ops, people, person, refused, roles, same_decisions, same_read, scrub,
                          signed_ops, snap, subset, team_id, until)
from upgrade_path import Failed, case


@case
class Members(DeepCase):
    name = "org-members-roles"
    since = "1.0.0-rc.42"
    area = "Organizations"
    seeds = ("an organization with metadata, an admin, members (one granted CREATE_TEAM), a guest, member "
             "metadata, a removed member, a member who left, an organization app")
    verifies = ("the organization as the owner, a member and a guest read it; the members' security view; "
                "who reaches the app (members yes; removed, departed and outsider no; the guest as before) "
                "and who may read security and write metadata; CREATE_TEAM makes a team on the new release, "
                "a plain member is refused; metadata written there")

    def populate(self, w):
        olga, adam, mia, mox, gus, rex, lea, otto = people(w, "olga", "adam", "mia", "mox", "gus", "rex", "lea", "otto")
        del otto  # an outsider: signed up, in no organization
        org = new_org(olga, "Olga Inc")
        olga.raw("post", f"orgs/{org}/metadata", {"metadata": {"plan": "pro", "seats": 9}})
        join(olga, org, adam, role="admin")
        join(olga, org, mia, mox, rex, lea)
        join(olga, org, gus, role="guest")
        olga.raw("post", f"orgs/{org}/members/{mia.id}/metadata", {"metadata": {"desk": "4F"}})
        olga.raw("post", f"orgs/{org}/capabilities", {"account": mia.id, "capabilities": (1 << 5) | (1 << 2)})
        app = olga.deploy(kv_wasm(w), "org-app", org=org)
        mia.call(app, "set", {"key": "by", "value": "mia"})
        olga.raw("delete", f"orgs/{org}/members/{rex.id}")
        lea.raw("delete", f"orgs/{org}/members/{lea.id}")
        s = {"org": org, "app": app, "made": 0}
        self._record(w, s)
        s["decisions"] = self._decide(w, s)
        check(s["decisions"]["mia writes"] == "ok" and s["decisions"]["rex reads"] != "ok",
              f"organization access as seeded: {s['decisions']}")
        return s

    def _record(self, w, s):
        s["reads"] = {who: snap(person(w, who), f"orgs/{s['org']}") for who in ("olga", "mia", "gus")}
        s["security"] = snap(person(w, "olga"), f"orgs/{s['org']}/members?detail=security")

    def _decide(self, w, s):
        app, org = s["app"], s["org"]
        p = lambda n: person(w, n)  # noqa: E731
        return decisions({
            "mia writes": lambda: p("mia").call(app, "set", {"key": "m", "value": "1"}),
            "mox reads": lambda: p("mox").view(app, "get", {"key": "by"}),
            "gus reads": lambda: p("gus").view(app, "get", {"key": "by"}),
            "rex reads": lambda: p("rex").view(app, "get", {"key": "by"}),
            "lea reads": lambda: p("lea").view(app, "get", {"key": "by"}),
            "otto reads": lambda: p("otto").view(app, "get", {"key": "by"}),
            "otto org": lambda: p("otto").get(f"orgs/{org}"),
            "rex org": lambda: p("rex").get(f"orgs/{org}"),
            "mox security": lambda: p("mox").get(f"orgs/{org}/members?detail=security"),
            "adam security": lambda: p("adam").get(f"orgs/{org}/members?detail=security"),
            "mox org metadata": lambda: p("mox").raw("post", f"orgs/{org}/metadata", {"metadata": {"plan": "x"}}),
        })

    def check(self, w, s):
        for who, want in s["reads"].items():
            same_read(person(w, who), f"orgs/{s['org']}", want, "the organization")
        same_read(person(w, "olga"), f"orgs/{s['org']}/members?detail=security", s["security"], "members' security")
        same_decisions(self._decide(w, s), s["decisions"], "organization access")
        eq(person(w, "mox").result(s["app"], "get", {"key": "by"}), "mia", "the organization app's data")

    def exercise(self, w, s):
        olga, mia, mox = people(w, "olga", "mia", "mox")
        s["made"] += 1
        made = mia.raw("post", f"orgs/{s['org']}/teams", {"name": f"mia-{s['made']}", "join": "invite"})
        check(team_id(made), f"a team made with CREATE_TEAM on the new release: {made}")
        refused(("REJECTED", "FORBIDDEN"),
                lambda: mox.raw("post", f"orgs/{s['org']}/teams", {"name": "mox", "join": "invite"}),
                "a member without CREATE_TEAM makes a team")
        olga.raw("post", f"orgs/{s['org']}/metadata", {"metadata": {"plan": "enterprise"}})
        self._record(w, s)
        eq(s["reads"]["olga"].get("metadata"), {"plan": "enterprise"}, "metadata written on the new release")


@case
class Invites(DeepCase):
    name = "org-invites"
    since = "1.0.0-rc.42"
    area = "Organizations"
    seeds = ("invites: a multi-use one used once, an unused single-use one, a used-up one, a revoked one, "
             "a guest invite into one team (app-only access)")
    verifies = ("the invite list; the revoked and used-up invites are refused; the guest reaches its team's "
                "app only; the unused and multi-use invites made on the old release redeem on the new one")

    def populate(self, w):
        ivy, jo, kay, lee, ned, gil = people(w, "ivy", "jo", "kay", "lee", "ned", "gil")
        del kay, ned  # they redeem on the new release
        org = new_org(ivy, "Ivy Ltd")
        team = team_id(ivy.raw("post", f"orgs/{org}/teams", {"name": "support", "join": "invite"}))
        app = ivy.deploy(kv_wasm(w), "support-app", org=org)
        other = ivy.deploy(kv_wasm(w), "org-wide", org=org)
        ivy.raw("post", f"apps/{app}/access", {"grants": [{"kind": "team", "team": team}]})
        for a in (app, other):
            ivy.call(a, "set", {"key": "t", "value": "1"})
        multi = invite(ivy, org, uses=3)
        jo.raw("post", f"invites/{multi}/redeem", {})
        single = invite(ivy, org, uses=1)
        used = invite(ivy, org, uses=1)
        lee.raw("post", f"invites/{used}/redeem", {})
        listed = {i.get("inviteKey") for i in ivy.get(f"orgs/{org}/invites")["invites"]}
        revoked = invite(ivy, org)
        new_key = ({i.get("inviteKey") for i in ivy.get(f"orgs/{org}/invites")["invites"]} - listed).pop()
        ivy.raw("delete", f"orgs/{org}/invites/{new_key}")
        gil.raw("post", f"invites/{invite(ivy, org, role='guest', teams=[team])}/redeem", {})
        s = {"org": org, "team": team, "app": app, "other": other, "multi": multi, "single": single,
             "used": used, "revoked": revoked, "invites": snap(ivy, f"orgs/{org}/invites"), "redeemed": False}
        s["decisions"] = self._decide(w, s)
        return s

    def _decide(self, w, s):
        gil, ned = people(w, "gil", "ned")
        return decisions({
            "gil reads team app": lambda: gil.view(s["app"], "get", {"key": "t"}),
            "gil writes team app": lambda: gil.call(s["app"], "set", {"key": "g", "value": "1"}),
            "gil reads org app": lambda: gil.view(s["other"], "get", {"key": "t"}),
            "ned reads org app": lambda: ned.view(s["other"], "get", {"key": "t"}),
        })

    def check(self, w, s):
        ivy, ned = people(w, "ivy", "ned")
        if not s["redeemed"]:
            same_read(ivy, f"orgs/{s['org']}/invites", s["invites"], "invites")
            same_decisions(self._decide(w, s), s["decisions"], "invited access")
        for label in ("revoked", "used"):
            refused(("REJECTED", "NOT_FOUND", "BAD_REQUEST", "FORBIDDEN", "GONE"),
                    lambda t=s[label]: person(w, "otto2").raw("post", f"invites/{t}/redeem", {}),
                    f"a {label} invite redeemed")
        eq(roles(ivy, s["org"]).get(person(w, "gil").id), "guest", "the guest's role")
        if not s["redeemed"]:
            check(ned.id not in roles(ivy, s["org"]), "ned joined without redeeming")

    def exercise(self, w, s):
        ivy, kay, ned = people(w, "ivy", "kay", "ned")
        kay.raw("post", f"invites/{s['single']}/redeem", {})
        ned.raw("post", f"invites/{s['multi']}/redeem", {})
        got = roles(ivy, s["org"])
        eq((got.get(kay.id), got.get(ned.id)), ("member", "member"), "invites made on the old release, redeemed")
        eq(ned.result(s["other"], "get", {"key": "t"}), "1", "a member who joined on the new release reads")
        refused(("REJECTED", "NOT_FOUND", "BAD_REQUEST", "FORBIDDEN", "GONE"),
                lambda: person(w, "otto2").raw("post", f"invites/{s['single']}/redeem", {}),
                "a single-use invite used on the new release, used again")
        s["redeemed"] = True


@case
class Ownership(DeepCase):
    name = "org-ownership"
    since = "1.0.0-rc.42"
    area = "Organizations"
    seeds = "an organization whose owner handed it to a member"
    verifies = "the roles after the hand-over; the former owner is refused owner-only actions; the new owner changes a role on the new release"

    def populate(self, w):
        owen, tia = people(w, "owen", "tia")
        org = new_org(owen, "Owen Co")
        join(owen, org, tia)
        owen.raw("post", f"orgs/{org}/members", {"account": tia.id, "role": "owner"})
        got = roles(tia, org)
        eq(got.get(tia.id), "owner", "tia owns it")
        return {"org": org, "roles": got}

    def check(self, w, s):
        owen, tia = people(w, "owen", "tia")
        eq(roles(tia, s["org"]), s["roles"], "roles after a hand-over")
        refused(("REJECTED", "FORBIDDEN"), lambda: owen.raw("delete", f"orgs/{s['org']}"),
                "the former owner deletes the organization")
        refused(("REJECTED", "FORBIDDEN"),
                lambda: owen.raw("post", f"orgs/{s['org']}/members", {"account": owen.id, "role": "owner"}),
                "the former owner takes it back")

    def exercise(self, w, s):
        tia, owen = people(w, "tia", "owen")
        tia.raw("post", f"orgs/{s['org']}/members", {"account": owen.id, "role": "member"})
        s["roles"][owen.id] = "member"
        self.check(w, s)


@case
class Deleted(DeepCase):
    name = "org-deleted"
    since = "1.0.0-rc.42"
    area = "Organizations"
    seeds = "an organization with an app and a team, deleted"
    verifies = "the organization and its app stay gone; the owner makes a new one on the new release"

    def populate(self, w):
        dora = person(w, "dora")
        org = new_org(dora, "Doomed")
        app = dora.deploy(kv_wasm(w), "doomed-app", org=org)
        dora.raw("post", f"orgs/{org}/teams", {"name": "t", "join": "everyone"})
        dora.raw("delete", f"orgs/{org}")
        return {"org": org, "app": app}

    def check(self, w, s):
        dora = person(w, "dora")
        refused("NOT_FOUND", lambda: dora.get(f"orgs/{s['org']}"), "a deleted organization")
        refused("NOT_FOUND", lambda: dora.view(s["app"], "len"), "a deleted organization's app")
        check(all(o["orgId"] != s["org"] for o in dora.get("auth/me")["orgs"]), "the deleted organization is listed")

    def exercise(self, w, s):
        dora = person(w, "dora")
        org = new_org(dora, "Reborn")
        check(any(o["orgId"] == org for o in dora.get("auth/me")["orgs"]), "a new organization on the new release")
        self.check(w, s)


@case
class RecoveryKey(DeepCase):
    name = "org-recovery-key"
    since = "1.0.0-rc.42"
    area = "Organizations"
    seeds = "an organization with a recovery key, and a recovery a member started with it on the old release"
    verifies = ("the recovery key and the pending recovery; finishing early and a recovery signed with another "
                "key are refused; the owner keeps the organization; the owner cancels it on the new release and "
                "the member starts it again")

    SEED = bytes(range(1, 33))

    def _start(self, w, s, who):
        p = person(w, who)
        nonce = uuid.uuid4().hex
        msg = b"calimero.org-recovery.v1\0" + f"{s['org']}\0{p.id}\0{nonce}".encode()
        sig = b64url(ed25519_sign.sign(self.SEED, msg))
        return p.raw("post", f"orgs/{s['org']}/recovery/start", {"nonce": nonce, "signature": sig}, approve=False)

    def populate(self, w):
        rhea, rob = people(w, "rhea", "rob")
        org = new_org(rhea, "Rhea Org")
        join(rhea, org, rob)
        rhea.raw("post", f"orgs/{org}/recovery", {"publicKey": b64url(ed25519_sign.public_key(self.SEED))})
        s = {"org": org}
        started = self._start(w, s, "rob")
        check(started.get("readyAt"), f"recovery/start: {started}")
        s["recovery"] = rhea.get(f"orgs/{org}").get("recovery")
        check(s["recovery"], f"no recovery in the organization after a start: {rhea.get(f'orgs/{org}')}")
        return s

    def check(self, w, s):
        rhea, rob = people(w, "rhea", "rob")
        eq(rhea.get(f"orgs/{s['org']}").get("recovery"), s["recovery"], "the recovery key and the pending recovery")
        refused(("RECOVERY_NOT_READY", "CONFLICT"), lambda: rob.raw("post", f"orgs/{s['org']}/recovery/finish", {}),
                "a recovery finished before readyAt")
        bad = {"nonce": "n1", "signature": b64url(ed25519_sign.sign(bytes(32), b"x"))}
        refused(("WRONG_RECOVERY_KEY", "FORBIDDEN"),
                lambda: rob.raw("post", f"orgs/{s['org']}/recovery/start", bad, approve=False),
                "a recovery signed with another key")
        eq(roles(rhea, s["org"]).get(rhea.id), "owner", "the owner while a recovery is pending")

    def exercise(self, w, s):
        rhea = person(w, "rhea")
        rhea.raw("post", f"orgs/{s['org']}/recovery/cancel", {})
        self._start(w, s, "rob")
        s["recovery"] = rhea.get(f"orgs/{s['org']}").get("recovery")
        self.check(w, s)


@case
class OrdinaryOrgs(DeepCase):
    name = "ordinary-orgs"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an account signed up (a sign-up makes no organization), an instance it made naming none (in a new "
             "organization of its own), and its data")
    verifies = ("the account is in that one organization, its owner, not personal; the instance there with its "
                "data; another instance naming none joins it; a transfer to someone outside it is refused")

    def populate(self, w):
        orla, odin = people(w, "orla", "odin")
        del odin  # an outsider
        check(not [o for o in orla.get("auth/me").get("orgs", [])], "a sign-up made an organization")
        app = orla.deploy(kv_wasm(w), "orla-1")
        orla.call(app, "set", {"key": "k", "value": app})
        org = orla.get(f"apps/{app}").get("org")
        return {"org": org, "apps": [app]}

    def check(self, w, s):
        orla = person(w, "orla")
        mine = [o for o in orla.get("auth/me").get("orgs", [])]
        eq([(o["orgId"], o["role"], o.get("personal")) for o in mine], [(s["org"], "owner", False)],
           "the account's organizations")
        for app in s["apps"]:
            eq(orla.get(f"apps/{app}").get("org"), s["org"], "the instance's organization")
            eq(orla.result(app, "get", {"key": "k"}), app, "the instance's data")

    def exercise(self, w, s):
        orla, odin = people(w, "orla", "odin")
        app = orla.deploy(kv_wasm(w), f"orla-{len(s['apps']) + 1}")
        orla.call(app, "set", {"key": "k", "value": app})
        s["apps"].append(app)
        refused(("REJECTED",), lambda: orla.raw("post", f"apps/{app}/transfer", {"to": odin.id}),
                "a transfer outside the organization")
        self.check(w, s)


@case
class OrgCapabilities(DeepCase):
    name = "org-capabilities"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an organization created with member default capabilities (`POST /orgs { capabilities }`) and an "
             "invite carrying capabilities, redeemed by a new member")
    verifies = ("the organization's default capabilities and the member's own setting as the owner reads "
                "them; a member holding two capabilities may not mint an invite granting a third (`403`), "
                "and may mint one granting what they hold")

    def populate(self, w):
        owner, member = people(w, "cora", "cabe")
        org = owner.raw("post", "orgs", {"name": "Cora Co", "capabilities": 7})["orgId"]
        token = invite(owner, org, capabilities=3)
        member.raw("post", f"invites/{token}/redeem", {})
        return {"org": org}

    def check(self, w, s):
        owner, member = people(w, "cora", "cabe")
        o = owner.get(f"orgs/{s['org']}")
        eq(o.get("defaultCapabilities"), 7, "the organization's default capabilities")
        eq(o.get("capabilities", {}).get(member.id), 3, "the invited member's own capabilities")

    def exercise(self, w, s):
        member = person(w, "cabe")
        refused(("CANNOT_GRANT_UNHELD",), lambda: member.raw(
            "post", f"orgs/{s['org']}/invites", {"role": "member", "capabilities": 3 | 8}),
            "a member grants a capability they lack")
        token = member.raw("post", f"orgs/{s['org']}/invites", {"role": "member", "capabilities": 1})["token"]
        check(token, "a member mints an invite granting what they hold")
        self.check(w, s)


@case
class Guests(DeepCase):
    name = "instance-guests"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an organization's instance of a release that admits guests (`guests: allowed`): an outsider named on it "
             "with an app-defined scope (an `account` grant), and an instance invite with a scope that another "
             "outsider redeemed")
    verifies = ("who reads and writes it (the owner, a member, both guests, an outsider never named, no credential); "
                "the grants with their scopes as the owner reads them, a guest seeing only their own; each guest's "
                "scope as the app reads it (`env::grant_scope`); a guest reaches nothing of the organization; the "
                "invite's uses left; on the new release the organization turns guests off (`allowGuests`) and both "
                "are refused while its members are not")

    def populate(self, w):
        gale, gert, gwen, gabe, gina = people(w, "gale", "gert", "gwen", "gabe", "gina")
        del gina  # never named
        package, version = install(gale, w, "kv-guest-1.0.0.mpk")
        org = new_org(gale, "Guests Org")
        join(gale, org, gert)
        app = gale.raw("post", "apps", {"name": "guests", "package": package, "version": version, "org": org})["appId"]
        gale.call(app, "set", {"key": "k", "value": "guests"})
        gale.raw("post", f"apps/{app}/access", {"grants": [
            {"kind": "org"}, {"kind": "account", "account": gwen.id, "scope": {"desk": "front"}}]})
        token = gale.raw("post", f"apps/{app}/invites", {"uses": 2, "scope": {"desk": "back"}})["token"]
        joined = gabe.raw("post", f"invites/{token}/redeem", {})
        eq((joined.get("app"), joined.get("org")), (app, org), "the instance invite's redemption")
        s = {"org": org, "app": app, "guests_on": True}
        self._record(w, s)
        for want in ("gwen reads", "gabe reads", "gert reads"):
            check(s["decisions"][want] == "ok", f"{want}: {s['decisions'][want]}")
        for want in ("gina reads", "anonymous reads", "gwen reads the organization"):
            check(s["decisions"][want] != "ok", f"{want} was allowed")
        eq(s["invites_left"], [1], "the instance invite's uses left")
        return s

    def _record(self, w, s):
        gale, gwen, gabe = people(w, "gale", "gwen", "gabe")
        s["grants"] = gale.get(f"apps/{s['app']}").get("grants")
        accounts = [g for g in s["grants"] if g.get("kind") == "account"]
        eq(sorted(g["account"] for g in accounts), sorted([gwen.id, gabe.id]), "the guests' grants")
        s["decisions"] = self._decide(w, s)
        s["invites_left"] = self._invites_left(w, s)
        if s["guests_on"]:
            s["scopes"] = {p.name: p.result(s["app"], "grantScope") for p in (gwen, gabe)}
            s["own"] = {p.name: p.get(f"apps/{s['app']}").get("grants") for p in (gwen, gabe)}
            for p in (gwen, gabe):
                eq([g.get("account") for g in s["own"][p.name]], [p.id], f"{p.name} sees only their own grant")

    def _invites_left(self, w, s):
        """The uses each pending instance invite has left, as the owner lists them."""
        return [i.get("usesLeft") for i in person(w, "gale").get(f"apps/{s['app']}/invites").get("invites") or []]

    def _decide(self, w, s):
        app, out = s["app"], {}
        for who in ("gale", "gert", "gwen", "gabe", "gina"):
            p = person(w, who)
            out[f"{who} reads"] = decision(lambda p=p: p.view(app, "get", {"key": "k"}))
            out[f"{who} writes"] = decision(lambda p=p: p.call(app, "set", {"key": "w", "value": p.name}))
        out["gwen reads the organization"] = decision(lambda: person(w, "gwen").get(f"orgs/{s['org']}"))
        out["anonymous reads"] = decision(
            lambda: anyone(w, "POST", f"apps/{app}/views", {"method": "get", "args": {"key": "k"}}))
        return out

    def check(self, w, s):
        gale = person(w, "gale")
        eq(gale.get(f"apps/{s['app']}").get("grants"), s["grants"], "the grants as the owner reads them")
        eq(gale.get(f"orgs/{s['org']}").get("allowGuests"), s["guests_on"], "the organization's guests switch")
        same_decisions(self._decide(w, s), s["decisions"], "guests of an instance")
        eq(self._invites_left(w, s), s["invites_left"], "the instance invite's uses left")
        if s["guests_on"]:
            for name, scope in s["scopes"].items():
                p = person(w, name)
                eq(p.result(s["app"], "grantScope"), scope, f"{name}'s scope as the app reads it")
                eq(p.get(f"apps/{s['app']}").get("grants"), s["own"][name], f"{name}'s own grant")

    def exercise(self, w, s):
        gale, gwen = people(w, "gale", "gwen")
        gale.raw("post", f"orgs/{s['org']}/settings", {"allowGuests": False})
        s["guests_on"] = False
        until("a guest is refused once guests are off", lambda: refused(
            ("NOT_FOUND", "FORBIDDEN"), lambda: gwen.view(s["app"], "get", {"key": "k"}), "gwen reads"))
        self._record(w, s)
        for want in ("gwen reads", "gabe reads", "gwen writes", "gabe writes"):
            check(s["decisions"][want] != "ok", f"{want} with guests off")
        check(s["decisions"]["gert reads"] == "ok", f"a member with guests off: {s['decisions']['gert reads']}")


@case
class StateCaps(DeepCase):
    name = "state-caps"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an organization with two teams and its own metadata, made while the operator held `maxTeamsPerOrg` at 2 "
             "and `maxMetadataBytesPerOrg` at 20 000 (a third team and team metadata past the bound refused "
             "`429 QUOTA_EXCEEDED`), then put the quotas back")
    verifies = ("the cluster's quotas at their defaults; the organization's two teams and metadata; its teams in "
                "pages of one (`limit`, `nextTeamsAfter`), then all of them; a third team on the defaults")

    BOUNDS = {"maxTeamsPerOrg": 2, "maxMetadataBytesPerOrg": 20_000}
    DEFAULTS = {"maxTeamsPerOrg": 1000, "maxMetadataBytesPerOrg": 1024 * 1024,
                "maxMetadataBytesPerAccount": 2 * 1024 * 1024}

    def populate(self, w):
        pola = person(w, "pola")
        org = new_org(pola, "Bounded Org")
        teams = [team_id(pola.raw("post", f"orgs/{org}/teams", {"name": n, "join": "invite"})) for n in ("a", "b")]
        signed_ops(w, "POST", "ops/quotas", self.BOUNDS)
        try:
            refused("QUOTA_EXCEEDED", lambda: pola.raw("post", f"orgs/{org}/teams", {"name": "c", "join": "invite"}),
                    "a third team past maxTeamsPerOrg")
            pola.raw("post", f"orgs/{org}/metadata", {"metadata": {"about": "x" * 15_000}})
            refused("QUOTA_EXCEEDED",
                    lambda: pola.raw("post", f"orgs/{org}/teams/{teams[0]}", {"metadata": {"about": "y" * 15_000}}),
                    "team metadata past maxMetadataBytesPerOrg")
        finally:
            signed_ops(w, "POST", "ops/quotas", self.DEFAULTS)
        return {"org": org, "teams": sorted(teams)}

    def check(self, w, s):
        pola = person(w, "pola")
        quotas = ops(w, "GET", "ops/quotas")
        eq({k: quotas.get(k) for k in self.DEFAULTS}, self.DEFAULTS, "the state bounds at their defaults")
        o = pola.get(f"orgs/{s['org']}")
        eq(sorted(o.get("teams", {})), s["teams"], "the organization's teams")
        eq(len(json.dumps(o.get("metadata"))), len(json.dumps({"about": "x" * 15_000})), "its metadata")
        eq(o.get("nextTeamsAfter"), None, "one page holds every team")
        paged, after = [], None
        for _ in s["teams"]:
            page = pola.get(f"orgs/{s['org']}?limit=1" + (f"&teamsAfter={after}" if after else ""))
            paged += list(page.get("teams", {}))
            after = page.get("nextTeamsAfter")
            if after is None:
                break
            eq(after, paged[-1], "the next page's cursor")
        eq(paged, s["teams"], "the teams in pages of one")
        eq(after, None, "the last page")

    def exercise(self, w, s):
        pola = person(w, "pola")
        made = pola.raw("post", f"orgs/{s['org']}/teams", {"name": "c", "join": "invite"})
        s["teams"] = sorted(s["teams"] + [team_id(made)])


@case
class PlacedGroups(DeepCase):
    name = "placed-org-groups"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an organization with a member and metadata, whose tenant group is founded on voters placed across "
             "the fleet (on a three-node cluster, all three)")
    verifies = ("the organization's metadata as the owner and the member read it; a second organization made then, "
                "its metadata written and read; the first organization's metadata written again")

    def populate(self, w):
        plax, mavro = people(w, "plax", "mavro")
        org = new_org(plax, "Placed Org")
        join(plax, org, mavro)
        plax.raw("post", f"orgs/{org}/metadata", {"metadata": {"placed": 1}})
        return {"org": org, "meta": {"placed": 1}, "more": []}

    def check(self, w, s):
        for who in ("plax", "mavro"):
            o = person(w, who).get(f"orgs/{s['org']}")
            eq(o.get("metadata"), s["meta"], f"the organization's metadata as {who} reads it")
        for org, meta in s["more"]:
            eq(person(w, "plax").get(f"orgs/{org}").get("metadata"), meta, "a later organization's metadata")

    def exercise(self, w, s):
        plax = person(w, "plax")
        s["meta"] = {"placed": s["meta"]["placed"] + 1}
        plax.raw("post", f"orgs/{s['org']}/metadata", {"metadata": s["meta"]})
        org = new_org(plax, f"Placed Org {len(s['more']) + 2}")
        meta = {"later": len(s["more"]) + 1}
        plax.raw("post", f"orgs/{org}/metadata", {"metadata": meta})
        s["more"].append([org, meta])


@case
class HeldElsewhere(DeepCase):
    name = "org-held-elsewhere"
    area = "Organizations"
    since = "1.0.0-rc.42"
    seeds = ("an organization with a member and metadata and no app, so only its tenant group's three voters hold it "
             "(root's `group_voters`, `NoteGroupVoters`); on five nodes (CI's five-node leg) two hold no copy")
    verifies = ("every node hosting the group names the same three voters; each node that holds no copy answers the "
                "organization, its members and metadata as a voter does, relayed, with `x-calimero-holders` naming "
                "voters first; following that hint reaches a holder that answers without relaying; a metadata write "
                "sent to a node without a copy is written by a holder and read back everywhere")

    def populate(self, w):
        hale, hart = people(w, "hale", "hart")
        org = new_org(hale, "Held Elsewhere")
        join(hale, org, hart)
        hale.raw("post", f"orgs/{org}/metadata", {"metadata": {"held": 1}})
        return {"org": org, "meta": {"held": 1}, "reads": snap(hale, f"orgs/{org}")}

    def _placed(self, w, org):
        """`{node: group}` of the nodes hosting the tenant group, once every one of them names the same
        `min(3, nodes)` voters among the running nodes, and on more than three nodes some hold no copy."""
        tenant = upgrade_relay.tenant_of(w.fleet, org)
        voters = {tuple(sorted(g["voters"])) for g in tenant.values()}
        check(len(voters) == 1, f"the nodes hosting {org}'s group name one set of voters: {voters}")
        (named,) = voters
        up = w.members()
        check(len(named) == min(3, len(up)) and set(named) <= set(up), f"{org}'s voters {named} among {up}")
        check(set(named) <= set(tenant), f"every voter {named} hosts {org}'s group: {sorted(tenant)}")
        check(len(up) <= 3 or set(up) - set(tenant), f"on {len(up)} nodes some hold no copy of {org}: {sorted(tenant)}")
        return tenant, list(named)

    def check(self, w, s):
        hale, hart = people(w, "hale", "hart")
        org = s["org"]
        tenant, voters = until(f"{org}'s group placed", lambda: self._placed(w, org), timeout=60)
        port = {int(urllib.parse.urlsplit(w.fleet.url(n)).port): n for n in w.members()}
        for n in w.members():
            for who in (hale, hart):
                body, hint = _get(w, who, n, f"orgs/{org}")
                subset(scrub(body), s["reads"] if who is hale else {"metadata": s["meta"]},
                       f"{org} as {who.name} reads it on node {n}")
                eq(body.get("metadata"), s["meta"], f"{org}'s metadata on node {n}")
                check(hart.id in json.dumps(body.get("members")), f"{hart.name} among {org}'s members on node {n}")
            if n in tenant:
                eq(hint, None, f"node {n} holds {org}: it answers itself, naming no holders")
                continue
            check(hint, f"node {n} holds no copy of {org}: its answer is relayed and names the holders")
            named = [port.get(int(urllib.parse.urlsplit(u.strip()).port or 0)) for u in hint.split(",")]
            check(named and named[0] in voters and set(named) <= set(voters),
                  f"the holders node {n} names for {org} ({hint}) are its voters {voters}")
            _, again = _get(w, hale, named[0], f"orgs/{org}")
            eq(again, None, f"following the hint to node {named[0]} reaches a holder that does not relay")

    def exercise(self, w, s):
        hale = person(w, "hale")
        org = s["org"]
        tenant, _ = until(f"{org}'s group placed", lambda: self._placed(w, org), timeout=60)
        away = [n for n in w.members() if n not in tenant] or w.members()
        s["meta"] = {"held": s["meta"]["held"] + 1}
        hale.raw("post", f"orgs/{org}/metadata", {"metadata": s["meta"]}, node=away[0])
        s["reads"]["metadata"] = s["meta"]


not_covered("Organizations", "A request naming two organizations (`POST apps/{app}/move { toOrg }`) sent to a node "
            "that holds neither, or only the app's",
            "found by the five-node run: the request is relayed by its path to a holder of the app's organization, "
            "which judges `toOrg` without a copy (`app_move`'s fresh read of it) and answers `503`, on 1.0.0-rc.42 "
            "and on this tree. The five-node run sends such a request to a node holding both "
            "(`upgrade_relay.Holders`) until the move reads the other organization where it is held")


def _get(w, p, node, path):
    """`GET path` on `node` over `p`'s session (any node verifies it): the answer and its `x-calimero-holders`
    header (or None). An expired session token is refreshed once through meroctl, which saves the new one."""
    for attempt in (1, 2):
        req = urllib.request.Request(w.fleet.url(node) + path, headers={"authorization": f"Bearer {p.token()}"})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.loads(r.read() or b"null"), r.headers.get("x-calimero-holders")
        except urllib.error.HTTPError as e:
            body = e.read()[:300]
            if e.code == 401 and attempt == 1:
                p.get("auth/me")  # meroctl refreshes the session it holds for that node and saves it
                continue
            raise Failed(f"GET {path} on node {node} as {p.name}: {e.code} {body!r}") from None
    return None, None
