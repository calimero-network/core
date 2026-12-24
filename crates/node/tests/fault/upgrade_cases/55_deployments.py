"""Deep cases: deployments (a deployment's secrets for the apps its offered releases use, its offer
moving and its customers' instances kept to it) and the operator's deployer grants."""

from __future__ import annotations

import json
import urllib.parse

import ed25519_sign
from rv2 import b64url, items
from upgrade_deep import (DeepCase, anyone, check, decision, eq, install, kv_component, new_org, ops,
                          pack, people, person, refused, signed_ops, subset)
from upgrade_deep import not_covered, until
from upgrade_path import case

USED = "com.calimero.upgrade.used-secrets"
NOTES = "com.calimero.upgrade.uses-secrets"
HOST = "api.example.com"


@case
class DeploymentUsedSecrets(DeepCase):
    name = "deployment-used-secrets"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = ("a deployment offering a release that uses (`uses`) another package, whose release declares a "
             "secret, and the deployment's value of that secret")
    verifies = ("the deployment's secrets as its manager reads them: the value's fingerprint, the release that "
                "declares it (`declaredBy`) and the offered app that uses it; an outsider is refused the list, "
                "and a name nothing it reaches declares is refused; a new value set on the new release")

    def populate(self, w):
        dex = person(w, "dex")
        used = pack(dex, w, USED, "1.0.0", kv_component(w, "used-secrets"), {
            "outbound": [f"https://{HOST}/"],
            "secrets": {"NEAR_AI_API_KEY": {"host": HOST, "paths": ["/"], "header": "authorization",
                                            "format": "Bearer {}", "required": True}},
        })
        notes = pack(dex, w, NOTES, "1.0.0", kv_component(w, "uses-secrets"), {
            "uses": {"inference": {"package": USED, "range": "^1", "version": "1.0.0"}},
        })
        for mpk in (used, notes):
            package, version = w.registry.publish(mpk)
            dex.raw("post", "packages/install", {"package": package, "version": version})
        d = dex.raw("post", "deployments", {"name": "dex-labs", "owner": {"account": dex.id}})["id"]
        dex.raw("post", f"deployments/{d}/apps", {"app": "notes", "package": NOTES, "version": "1.0.0"})
        set_ = dex.raw("put", f"deployments/{d}/secrets/NEAR_AI_API_KEY", {"value": "dex-key-1"})
        check("dex-key-1" not in json.dumps(set_), f"the answer carries the value: {set_}")
        return {"deployment": d, "fingerprint": set_["fingerprint"]}

    def check(self, w, s):
        dex, dot = people(w, "dex", "dot")
        d = s["deployment"]
        listed = dex.get(f"deployments/{d}/secrets")
        row = listed.get("secrets", {}).get("NEAR_AI_API_KEY", {})
        eq(row.get("set"), True, "the deployment holds the secret")
        eq(row.get("fingerprint"), s["fingerprint"], "the secret's fingerprint")
        eq(row.get("apps"), ["notes"], "the offered app that uses it")
        eq(row.get("declaredBy"), [{"package": USED, "version": "1.0.0"}], "the release that declares it")
        check("dex-key" not in json.dumps(listed), f"the list carries a value: {listed}")
        refused(("FORBIDDEN", "NOT_FOUND"), lambda: dot.get(f"deployments/{d}/secrets"),
                "an outsider reads the deployment's secrets")
        refused(("UNDECLARED_SECRET",), lambda: dex.raw("put", f"deployments/{d}/secrets/OTHER", {"value": "x"}),
                "a name nothing the deployment reaches declares")

    def exercise(self, w, s):
        dex = person(w, "dex")
        set_ = dex.raw("put", f"deployments/{s['deployment']}/secrets/NEAR_AI_API_KEY", {"value": "dex-key-2"})
        check(set_["fingerprint"] != s["fingerprint"], f"a new value has a new fingerprint: {set_}")
        s["fingerprint"] = set_["fingerprint"]
        self.check(w, s)


OFFERED = "com.calimero.upgrade.kv-o"
# The releases of the offered package the fixtures pack (kv-o-<v>.mpk): the deployment offers
# 1.0.0, then 1.1.0 (on the old release), then 1.2.0 (on the new one); 1.3.0 is never offered.
OFFERED_VERSIONS = ("1.0.0", "1.1.0", "1.2.0", "1.3.0")


def _update(p, app):
    """`GET /apps/{app}/update` as `p` reads it: the update offered, who approves it."""
    u = p.get(f"apps/{app}/update")
    a = u.get("available")
    return {"available": a and {k: a.get(k) for k in ("package", "version", "source")},
            "mayApprove": u.get("mayApprove"), "approvers": u.get("approvers")}


@case
class DeploymentOfferUpgrades(DeepCase):
    name = "deployment-offer-upgrades"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = ("a deployment offering release 1.0.0 of a package whose 1.1.0, 1.2.0 and 1.3.0 are installed too, and a "
             "customer's two instances from it; the customer's owner refused an upgrade outside the offer "
             "(`409 OUTSIDE_DEPLOYMENT`), then, the deployment offering 1.1.0, accepting it on one instance without "
             "naming a version")
    verifies = ("the deployment's offer; each instance's release and data, on the deployment; `GET /apps/{app}/update` "
                "(`available` with `source: deployment` where the instance runs another release than the offer, none "
                "where it runs the offer; `mayApprove` and `approvers` for the owner); every installed release but "
                "the offer and the one it runs refused `OUTSIDE_DEPLOYMENT` to each instance; on the new release the "
                "other instance takes the offer naming its version, the deployment offers 1.2.0 and the first "
                "instance accepts it naming none")

    def populate(self, w):
        dawn, cato = people(w, "dawn", "cato")
        for v in OFFERED_VERSIONS:
            install(dawn, w, f"kv-o-{v}.mpk")
        d = dawn.raw("post", "deployments", {"name": "dawn-offers", "owner": {"account": dawn.id}})["id"]
        dawn.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.0.0"})
        org = new_org(cato, "Offer Customer Org")
        s = {"deployment": d, "org": org, "offer": "1.0.0", "apps": {}, "running": {}}
        for k in ("early", "late"):
            app = cato.raw("post", "apps", {"name": f"offer-{k}", "deployment": d, "package": OFFERED,
                                            "org": org})["appId"]
            cato.call(app, "set", {"key": "made", "value": k})
            s["apps"][k], s["running"][k] = app, "1.0.0"
        self.check(w, s)
        dawn.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.1.0"})
        s["offer"] = "1.1.0"
        cato.raw("post", f"apps/{s['apps']['early']}/upgrade", {})
        s["running"]["early"] = "1.1.0"
        return s

    def check(self, w, s):
        dawn, cato = people(w, "dawn", "cato")
        d = s["deployment"]
        offers = [(o["app"], o["package"], o["version"]) for o in dawn.get(f"deployments/{d}").get("apps", [])]
        eq(offers, [("kv", OFFERED, s["offer"])], "the deployment's offer")
        for k, app in s["apps"].items():
            rec = cato.get(f"apps/{app}")
            eq(rec.get("deployment"), d, f"the {k} instance on the deployment")
            eq((rec.get("release") or {}).get("version"), s["running"][k], f"the {k} instance's release")
            eq(cato.result(app, "get", {"key": "made"}), k, f"the {k} instance's data")
            want = None
            if s["running"][k] != s["offer"]:
                want = {"package": OFFERED, "version": s["offer"], "source": "deployment"}
            eq(_update(cato, app), {"available": want, "mayApprove": True, "approvers": "owner-and-admins"},
               f"the {k} instance's update as its owner reads it")
            for v in OFFERED_VERSIONS:
                if v in (s["offer"], s["running"][k]):
                    continue
                refused("OUTSIDE_DEPLOYMENT", lambda app=app, v=v: cato.raw("post", f"apps/{app}/upgrade",
                                                                            {"version": v}),
                        f"the {k} instance upgraded to {v}, which the deployment does not offer")

    def exercise(self, w, s):
        dawn, cato = people(w, "dawn", "cato")
        late = s["apps"]["late"]
        cato.raw("post", f"apps/{late}/upgrade", {"version": s["offer"]})
        s["running"]["late"] = s["offer"]
        dawn.raw("post", f"deployments/{s['deployment']}/apps", {"app": "kv", "package": OFFERED, "version": "1.2.0"})
        s["offer"] = "1.2.0"
        early = s["apps"]["early"]
        eq(_update(cato, early)["available"], {"package": OFFERED, "version": "1.2.0", "source": "deployment"},
           "the new offer, before it is accepted")
        cato.raw("post", f"apps/{early}/upgrade", {})
        s["running"]["early"] = "1.2.0"
        self.check(w, s)


QUOTA_FILE_BYTES = 4096


def _held(p, payer):
    """The file bytes `p`'s `GET /auth/usage` shows under `payer` (an organization, or `account:<id>`)."""
    return int(p.get("auth/usage").get("fileBytes", {}).get(payer, 0))


@case
class DeploymentQuotaPayer(DeepCase):
    name = "deployment-quota-payer"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = ("a deployment offering a release, a customer organization's instance from it, and a file the instance "
             "keeps (`putBody`), seeded on the old release, where the file bytes count against the customer's "
             "organization")
    verifies = ("the file bytes held in all (customer plus developer) stay the file's size across the roll; once the "
                "cluster version 1.0.2 is logged the customer's organization holds none and the developer's account "
                "holds them, the developer's override refuses one more byte of the instance (`429 QUOTA_EXCEEDED`) "
                "while the customer's own quota is far from reached, and the override is put back")

    def populate(self, w):
        dev, cus = people(w, "quota-dev", "quota-cust")
        install(dev, w, "kv-o-1.0.0.mpk")
        d = dev.raw("post", "deployments", {"name": "quota-labs", "owner": {"account": dev.id}})["id"]
        dev.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.0.0"})
        org = new_org(cus, "Quota Customer Org")
        app = cus.raw("post", "apps", {"name": "quota-1", "deployment": d, "package": OFFERED, "org": org})["appId"]
        cus.a.put_file(app, b"q" * QUOTA_FILE_BYTES)
        return {"app": app, "org": org, "payer": f"account:{dev.id}"}

    def check(self, w, s):
        dev, cus = people(w, "quota-dev", "quota-cust")
        # Two requests, which may reach replicas that applied the version's crossing at different times.
        until("the instance's file bytes, whoever they count against",
              lambda: eq(_held(cus, s["org"]) + _held(dev, s["payer"]), QUOTA_FILE_BYTES, "the file bytes held"))

    def exercise(self, w, s):
        dev, cus = people(w, "quota-dev", "quota-cust")

        def developer_pays():
            eq((_held(cus, s["org"]), _held(dev, s["payer"])), (0, QUOTA_FILE_BYTES), "who holds the file bytes")

        until("the logged cluster version counts the instance against its developer", developer_pays, timeout=120)
        signed_ops(w, "POST", "ops/quotas", {"org": s["payer"], "maxFileBytes": QUOTA_FILE_BYTES})
        try:
            refused("QUOTA_EXCEEDED", lambda: cus.a.put_file(s["app"], b"y"),
                    "one more byte of the instance, past the developer's override")
        finally:
            signed_ops(w, "POST", "ops/quotas", {"org": s["payer"], "maxFileBytes": None})
        developer_pays()


def _cap(w, d, cap):
    """The operator sets deployment `d`'s instance cap; answers what it reads back."""
    return signed_ops(w, "PUT", f"ops/deployments/{d}/instance-cap", cap)


def _orgs(p):
    return sorted(o.get("orgId") for o in p.get("auth/me").get("orgs", []))


@case
class DeploymentInstanceCap(DeepCase):
    name = "deployment-instance-cap"
    area = "Deployments"
    since = "1.0.0-rc.47"
    seeds = ("a deployment offering a release, a customer's instance from it, and the operator's cap on the "
             "deployment's instances (`PUT /ops/deployments/{id}/instance-cap`: a total of that one instance and "
             "a rate per minute); each install under a cap holds its place on root first (`ReserveInstance`)")
    verifies = ("the cap and the instances counted as the operator reads them, an instance and the place its install "
                "held counted once; an install past the total is refused `429 QUOTA_EXCEEDED` and makes no "
                "organization, into a named one or a new one; raised by one on the new release, the next install is "
                "made, and the cap is taken off")

    def populate(self, w):
        dev, cus = people(w, "cap-dev", "cap-cust")
        install(dev, w, "kv-o-1.0.0.mpk")
        d = dev.raw("post", "deployments", {"name": "cap-labs", "owner": {"account": dev.id}})["id"]
        dev.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.0.0"})
        org = new_org(cus, "Capped Customer Org")
        cus.raw("post", "apps", {"name": "capped-1", "deployment": d, "package": OFFERED, "org": org})
        # Once the logged cluster version brings it (`409 FEATURE_NOT_ACTIVE` before).
        until("the cluster version brings instance caps",
              lambda: _cap(w, d, {"total": 1, "perMinute": 60}), timeout=120)
        return {"deployment": d, "org": org, "total": 1}

    def check(self, w, s):
        cus = person(w, "cap-cust")
        d = s["deployment"]
        read = ops(w, "GET", f"ops/deployments/{d}/instance-cap")
        eq(read.get("cap"), {"total": s["total"], "perMinute": 60}, "the deployment's cap")
        eq(read.get("instances"), s["total"], "the instances made from it")
        orgs = _orgs(cus)
        refused("QUOTA_EXCEEDED", lambda: cus.raw("post", "apps", {"name": "past-cap", "deployment": d,
                                                                   "package": OFFERED, "org": s["org"]}),
                "an install past the deployment's total")
        refused("QUOTA_EXCEEDED", lambda: cus.raw("post", "apps", {"name": "past-cap", "deployment": d,
                                                                   "package": OFFERED,
                                                                   "newOrg": {"name": "Past Cap"}}),
                "an install past the deployment's total into a new organization")
        eq(_orgs(cus), orgs, "the customer's organizations after the refused installs")

    def exercise(self, w, s):
        cus = person(w, "cap-cust")
        d = s["deployment"]
        s["total"] += 1
        _cap(w, d, {"total": s["total"], "perMinute": 60})
        cus.raw("post", "apps", {"name": f"capped-{s['total']}", "deployment": d, "package": OFFERED,
                                 "org": s["org"]})
        self.check(w, s)
        eq(_cap(w, d, {}).get("cap"), {}, "the cap taken off")
        _cap(w, d, {"total": s["total"], "perMinute": 60})


@case
class DeploymentNamedToCustomers(DeepCase):
    name = "deployment-named-to-customers"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = "a deployment offering a release, and a customer's instance from it"
    verifies = ("`GET /apps/{app}/update` names the instance's deployment with its id and its owner's kind and name "
                "(names are not unique), as `GET /deployments/{id}` names the owner; on the new release a second "
                "instance from it is named the same way")

    def populate(self, w):
        drew, cass = people(w, "drew", "cass")
        install(drew, w, "kv-o-1.0.0.mpk")
        d = drew.raw("post", "deployments", {"name": "drew-labs", "owner": {"account": drew.id}})["id"]
        drew.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.0.0"})
        org = new_org(cass, "Named Customer Org")
        app = cass.raw("post", "apps", {"name": "named-1", "deployment": d, "package": OFFERED, "org": org})["appId"]
        return {"deployment": d, "org": org, "apps": [app]}

    def check(self, w, s):
        drew, cass = people(w, "drew", "cass")
        d = s["deployment"]
        owner = drew.get(f"deployments/{d}")["owner"]
        eq(owner.get("kind"), "account", "the deployment's owner kind")
        for app in s["apps"]:
            eq(cass.get(f"apps/{app}/update").get("deployment"), {"id": d, "name": "drew-labs", "owner": owner},
               f"instance {app}'s update names its deployment and owner")

    def exercise(self, w, s):
        cass = person(w, "cass")
        s["apps"].append(cass.raw("post", "apps", {"name": "named-2", "deployment": s["deployment"],
                                                   "package": OFFERED, "org": s["org"]})["appId"])
        self.check(w, s)


def _recovery_key(seed: bytes) -> str:
    return b64url(ed25519_sign.public_key(seed))


@case
class DeploymentNeedsRecovery(DeepCase):
    name = "deployment-needs-recovery"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = "an organization with a recovery key, and a deployment it owns"
    verifies = ("the organization keeps its key; removing it is refused (`409 RECOVERY_KEY_REQUIRED`) while it owns "
                "the deployment, before the passkey; on the new release rotating it succeeds, and another "
                "organization without a key is refused a deployment")

    def populate(self, w):
        ruth = person(w, "ruth")
        org = new_org(ruth, "Recoverable Deployer Org")
        ruth.raw("post", f"orgs/{org}/recovery", {"publicKey": _recovery_key(b"\x11" * 32)})
        d = ruth.raw("post", "deployments", {"name": "ruth-labs", "owner": {"org": org}})["id"]
        return {"org": org, "deployment": d, "key": _recovery_key(b"\x11" * 32)}

    def check(self, w, s):
        ruth = person(w, "ruth")
        eq((ruth.get(f"orgs/{s['org']}").get("recovery") or {}).get("publicKey"), s["key"],
           "the deploying organization's recovery key")
        eq(ruth.get(f"deployments/{s['deployment']}").get("owner", {}).get("kind"), "org", "the org's deployment")
        refused("RECOVERY_KEY_REQUIRED", lambda: ruth.raw("post", f"orgs/{s['org']}/recovery", {"publicKey": None},
                                                         approve=False),
                "removing the recovery key of an organization that owns a deployment")

    def exercise(self, w, s):
        ruth = person(w, "ruth")
        s["key"] = _recovery_key(b"\x12" * 32)
        ruth.raw("post", f"orgs/{s['org']}/recovery", {"publicKey": s["key"]})
        bare = new_org(ruth, "Keyless Deployer Org")
        refused("RECOVERY_KEY_REQUIRED", lambda: ruth.raw("post", "deployments", {"name": "keyless",
                                                                                 "owner": {"org": bare}},
                                                         approve=False),
                "a deployment of an organization without a recovery key")
        self.check(w, s)


@case
class DeploymentOwnerForOperator(DeepCase):
    name = "deployment-owner-for-operator"
    area = "Deployments"
    since = "1.0.0-rc.45"
    seeds = "an account's deployment, and an organization's (with a recovery key)"
    verifies = ("`GET /ops/deployments/{id}` on every node: each deployment's owner by kind and id, as usage bills "
                "it; an account refused it, an unknown id `404 NOT_FOUND`")

    def populate(self, w):
        vera = person(w, "vera")
        org = new_org(vera, "Owner Lookup Org")
        vera.raw("post", f"orgs/{org}/recovery", {"publicKey": _recovery_key(b"\x13" * 32)})
        mine = vera.raw("post", "deployments", {"name": "vera-labs", "owner": {"account": vera.id}})["id"]
        theirs = vera.raw("post", "deployments", {"name": "vera-org-labs", "owner": {"org": org}})["id"]
        return {"owners": {mine: {"kind": "account", "id": vera.id}, theirs: {"kind": "org", "id": org}}}

    def check(self, w, s):
        vera = person(w, "vera")
        for n in w.members():
            for d, owner in s["owners"].items():
                eq(ops(w, "GET", f"ops/deployments/{d}", node=n), {"id": d, "owner": owner},
                   f"deployment {d}'s owner on node {n}")
        d = next(iter(s["owners"]))
        refused("FORBIDDEN", lambda: vera.get(f"ops/deployments/{d}"), "an account reads a deployment's owner id")
        refused("NOT_FOUND", lambda: ops(w, "GET", "ops/deployments/" + "0" * 32), "an unknown deployment")


@case
class DeploymentTransfer(DeepCase):
    name = "deployment-transfer"
    area = "Deployments"
    since = "1.0.0-rc.42"
    seeds = ("an account's deployment offering a release, with a customer's instance from it, handed to an "
             "organization with a recovery key: offered by the account, accepted by the organization")
    verifies = ("the organization owns it (`GET /deployments/{id}`), its offer and the customer's instance stay, the "
                "previous owner changes nothing (`403`), and the "
                "customer's `GET /apps/{app}/update` names the new owner and whom it came from; on the new release "
                "the organization offers it back and cancels the offer, and a second offer waits for none")

    def populate(self, w):
        tilda, ursa, vik = people(w, "tilda", "ursa", "vik")
        install(tilda, w, "kv-o-1.0.0.mpk")
        d = tilda.raw("post", "deployments", {"name": "tilda-labs", "owner": {"account": tilda.id}})["id"]
        tilda.raw("post", f"deployments/{d}/apps", {"app": "kv", "package": OFFERED, "version": "1.0.0"})
        customer = new_org(vik, "Transfer Customer Org")
        app = vik.raw("post", "apps", {"name": "moved-1", "deployment": d, "package": OFFERED,
                                       "org": customer})["appId"]
        receiver = new_org(ursa, "Transfer Receiver Org")
        ursa.raw("post", f"orgs/{receiver}/recovery", {"publicKey": _recovery_key(b"\x13" * 32)})
        to = {"org": receiver}
        tilda.raw("post", f"deployments/{d}/transfer", {"to": to})
        ursa.raw("post", f"deployments/{d}/transfer/accept", {"to": to})
        return {"deployment": d, "app": app, "receiver": receiver}

    def check(self, w, s):
        tilda, ursa, vik = people(w, "tilda", "ursa", "vik")
        d = s["deployment"]
        got = vik.get(f"deployments/{d}")
        eq(got.get("owner"), {"kind": "org", "name": "Transfer Receiver Org"}, "the new owner")
        eq([(o["app"], o["version"]) for o in got.get("apps", [])], [("kv", "1.0.0")], "the offer stays")
        eq(vik.get(f"apps/{s['app']}").get("deployment"), d, "the customer's instance stays on it")
        shown = vik.get(f"apps/{s['app']}/update").get("deployment") or {}
        eq(shown.get("owner"), {"kind": "org", "name": "Transfer Receiver Org"}, "the update names the new owner")
        eq((shown.get("transferred") or {}).get("from"), {"kind": "account", "name": "tilda"},
           "the update names whom it came from")
        refused("FORBIDDEN", lambda: tilda.raw("post", f"deployments/{d}/apps",
                                              {"app": "kv", "package": OFFERED, "version": "1.0.0"}, approve=False),
                "the previous owner offering in it")
        eq([x.get("id") for x in items(ursa.get("deployments"), "deployments")], [d], "the receiver manages it")

    def exercise(self, w, s):
        tilda, ursa = people(w, "tilda", "ursa")
        d = s["deployment"]
        ursa.raw("post", f"deployments/{d}/transfer", {"to": {"account": tilda.id}})
        refused("TRANSFER_PENDING", lambda: ursa.raw("post", f"deployments/{d}/transfer",
                                                     {"to": {"account": tilda.id}}, approve=False),
                "a second offer while one waits")
        eq([x.get("id") for x in tilda.get("deployments").get("offered", [])], [d], "the offer waits for tilda")
        ursa.raw("delete", f"deployments/{d}/transfer", {})
        eq(tilda.get("deployments").get("offered", []), [], "the cancelled offer")
        self.check(w, s)


def _grants(w, node=None):
    """`GET /deployers` as the operator, each grant without its time of granting."""
    got = ops(w, "GET", "deployers", node=node)
    rows = items(got, "grants")
    got = {k: v for k, v in got.items() if k not in ("grants", "items", "next")}
    got["grants"] = sorted(({k: g.get(k) for k in ("key", "deployer", "until", "grantedBy")} for g in rows),
                           key=lambda g: g["key"])
    return got


@case
class DeployerGrants(DeepCase):
    name = "deployer-grants"
    since = "1.0.0-rc.42"
    governance = ("open",)  # the granted run names an owner, who alone grants then
    area = "Deployments"
    seeds = ("the operator's deployer grants on the open cluster (`POST /ops/deployers`, signed with the operator "
             "key): an account's without an end, an organization's until a date, and an account's revoked again "
             "(`DELETE /ops/deployers/{key}`)")
    verifies = ("`GET /deployers` as the operator on every node: `deployments: open`, `deployers: operator`, no "
                "owner, and each grant (key, deployer, end, `operator`); an account refused the list and the owner's "
                "grant route, a grant without the operator's signature answered `428`; on the new release the "
                "organization's grant revoked and another account's granted")

    def populate(self, w):
        grey, hank, iris = people(w, "grey", "hank", "iris")
        org = new_org(iris, "Deployer Org")
        signed_ops(w, "POST", "ops/deployers", {"deployer": {"account": grey.id}})
        signed_ops(w, "POST", "ops/deployers", {"deployer": {"org": org}, "until": "2099-01-01T00:00:00Z"})
        signed_ops(w, "POST", "ops/deployers", {"deployer": {"account": hank.id}})
        signed_ops(w, "DELETE", "ops/deployers/" + urllib.parse.quote(f"account:{hank.id}", safe=""))
        s = {"org": org, "read": _grants(w)}
        eq({(g["key"], g["until"]) for g in s["read"]["grants"]},
           {(f"account:{grey.id}", None), (f"org:{org}", "2099-01-01T00:00:00Z")}, "the grants as made")
        return s

    def check(self, w, s):
        grey, hank = people(w, "grey", "hank")
        for n in w.members():
            subset(_grants(w, n), s["read"], f"the deployer grants on node {n}")
        subset(s["read"], {"deployments": "open", "deployers": "operator", "owner": None}, "the deployer rules")
        refused("FORBIDDEN", lambda: grey.get("deployers"), "a granted account reads the deployers")
        refused("FORBIDDEN", lambda: grey.raw("post", "deployers", {"deployer": {"account": hank.id}}),
                "an account grants a deployer where the operator grants them")
        refused("OPERATOR_SIGNATURE_REQUIRED", lambda: ops(w, "POST", "ops/deployers",
                                                           {"deployer": {"account": hank.id}}),
                "a grant without the operator's signature")

    def exercise(self, w, s):
        jett = person(w, "jett")
        signed_ops(w, "DELETE", "ops/deployers/" + urllib.parse.quote(f"org:{s['org']}", safe=""))
        signed_ops(w, "POST", "ops/deployers", {"deployer": {"account": jett.id}, "until": "2098-06-01T00:00:00Z"})
        s["read"] = _grants(w)
        eq(len(s["read"]["grants"]), 2, f"the grants after a revocation and a grant: {s['read']['grants']}")
        self.check(w, s)


# What a sign-up beginning through a deployment gets, by the deployment's sign-up policy.
SIGN_UP_THROUGH = {"open": "ok", "none": "SIGN_UP_REFUSED"}


@case
class DeploymentSignUp(DeepCase):
    name = "deployment-sign-up"
    area = "Deployments"
    since = "1.0.0-rc.47"
    seeds = ("a deployment whose managers set its sign-up (`PUT /deployments/{id}/sign-up`): `none`, 5 a minute on "
             "each node, 50 in all")
    verifies = ("the setting as its manager lists it (`signUp`, `signedUp`) and its policy as anyone reads it; on every "
                "node a sign-up beginning through it (`register/begin { deployment }`) is refused `SIGN_UP_REFUSED`, "
                "and an outsider is refused the change; on the new release it is set `open` (a sign-up through it "
                "begins)")

    def _set(self, w, s, policy):
        dev = person(w, "signup-dev")
        body = {"policy": policy, "perMinute": 5, "total": 50}
        got = dev.raw("put", f"deployments/{s['deployment']}/sign-up", body)
        eq(got.get("signUp"), body, "the setting the log answered")
        s["policy"] = policy

    def populate(self, w):
        dev = person(w, "signup-dev")
        d = dev.raw("post", "deployments", {"name": "signup-labs", "owner": {"account": dev.id}})["id"]
        s = {"deployment": d}
        self._set(w, s, "none")
        return s

    def check(self, w, s):
        dev, out = people(w, "signup-dev", "signup-out")
        d = s["deployment"]
        mine = [x for x in items(dev.get("deployments"), "deployments") if x.get("id") == d]
        eq(len(mine), 1, "the deployment its manager lists")
        eq(mine[0].get("signUp"), {"policy": s["policy"], "perMinute": 5, "total": 50}, "its sign-up setting")
        eq(mine[0].get("signedUp"), 0, "the accounts made through it")
        eq(out.get(f"deployments/{d}").get("signUp"), s["policy"], "its policy as anyone reads it")
        for node in w.members():
            got = decision(lambda: anyone(w, "POST", "auth/passkey/register/begin",
                                          {"name": "deep", "deployment": d}, node=node))
            eq(got, SIGN_UP_THROUGH[s["policy"]], f"a sign-up beginning through it on node {node}")
        refused(("FORBIDDEN",), lambda: out.raw("put", f"deployments/{d}/sign-up", {"policy": "open"}),
                "an outsider sets the deployment's sign-up")

    def exercise(self, w, s):
        self._set(w, s, "open")
        self.check(w, s)


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Deployments", "A deployment's customer accepting its offer on the consent page",
            "the page is approved in a browser, and a consent request lives in one node's memory for minutes; what it "
            "logs is the `UpgradeApp` that `POST /apps/{app}/upgrade` without a version logs, which "
            "`deployment-offer-upgrades` covers with `GET /apps/{app}/update`'s `source: deployment`. "
            "`a_customer_accepts_its_deployments_offer_on_the_page` (`consent_page/upgrades.rs`) covers the page on one build")

not_covered("Deployments", "A customer's instance outside every deployment on a granted cluster, refused at create and "
            "on an upgrade into a deployer's package (`403 DEPLOY_NOT_GRANTED`; `CreateApp { offers_only }` and "
            "`UpgradeApp` at apply)",
            "a refusal that stores nothing, on a granted cluster, which the open upgrade-path cluster is not and cannot "
            "become without turning every case that installs after the switch red. "
            "`on_a_granted_cluster_a_customer_creates_only_from_an_offer` (`deployments.rs`) and "
            "`system::tests::deployments::on_a_granted_cluster_an_instance_outside_every_deployment_is_a_deployers` and "
            "`..._keeps_out_of_a_deployers_package` cover it on one build")

not_covered("Deployments", ("An account made through a deployment (`register/finish { deployment }`, the account's "
                            "`deployment` and the deployment's `signedUp`), its allowance a minute and its total "
                            "(`429 QUOTA_EXCEEDED`), the cluster's `deployments` sign-up policy, and the refusal of a "
                            "deployment that does not offer the app of the sign-up's page"),
            "the finish carries a WebAuthn registration made by a new P-256 passkey, which the suite's standard-library "
            "Python cannot make, and meroctl's `login --dev-passkey` names no deployment; the cluster's policy is one "
            "every case shares, so switching it would refuse every other case's sign-ups. "
            "`a_deployment_admits_only_the_sign_ups_its_setting_allows`, "
            "`a_sign_up_names_only_a_deployment_that_offers_its_pages_app` (`tests/it/deployments.rs`) and "
            "`system::tests::sign_up` cover them on one build")
not_covered("Deployments", "A deployment's sign-up gate (`PUT /deployments/{id}/gate`, `SetDeploymentGate`, its "
            "`deployment_gates` row) and the admission a sign-up on the node's account page passes before its passkey",
            "the command is gated at cluster version 1.0.2, which the release in `.github/upgrade-from` cannot log, so "
            "nothing populated there can carry the row across; the admission itself lives in one node's memory with its "
            "account request for minutes and is never stored. "
            "`a_deployments_managers_name_its_sign_up_gate` (control plane) and "
            "`a_deployments_gate_admits_a_sign_up_before_its_passkey` (`consent_page/account_page.rs`) cover it on one build")

not_covered("Deployments", "A deployment's hub (`POST /deployments/{id}/hub`, `SetDeploymentHub`, the deployment's `hub`), its one-way "
            "sends to customers' instances, and an outbox delivering each target on its own (`xcallTargetQueues`)",
            "both are gated by cluster version 1.0.3, which the release in `.github/upgrade-from` cannot log, so nothing "
            "populated there can carry a hub across. `system::tests::deployments` "
            "(`a_deployments_hub_is_an_instance_its_owner_holds`, "
            "`a_deployment_from_before_hubs_reads_with_none_and_writes_as_before`) covers the record on one build")
