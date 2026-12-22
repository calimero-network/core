"""Deep cases: units and the apps an instance uses: an instance created with the apps its
release creates (`uses`, `mode = "create"`), upgraded and deleted whole; an app attached to an
instance's `attach` reference, and a person's grant letting that instance act as them there.

The packages are the release's own units examples (`apps/calendar`, `apps/planner`,
`apps/booking`), built from its tag and packed from each crate's metadata and
`calimero.lock` by its own meroctl, and its kv component packed as a unit
(scripts/build-upgrade-deep-fixtures.sh)."""

from __future__ import annotations

import json

from rv2 import items, run_apps, run_targets
from upgrade_deep import (DeepCase, Failed, check, decision, eq, install, join, kv_component, new_org, pack, people,
                          person, refused, scrub, subset, until)
from upgrade_path import case

CALENDAR = "com.calimero.example.calendar"
PLANNER = "com.calimero.example.planner"
BOOKING = "com.calimero.example.booking"
KV_UNIT = "com.calimero.upgrade.kv-unit"
GROWS = "com.calimero.upgrade.unit-grows"
GROWS_KV = "com.calimero.upgrade.unit-grows-kv"
GROWN = "com.calimero.upgrade.app-grows"
GROWN_KV = "com.calimero.upgrade.app-grows-kv"


def _create(p, name, package, version, org):
    return p.raw("post", "apps", {"name": name, "package": package, "version": version, "org": org})


def _release(p, app):
    r = p.get(f"apps/{app}").get("release") or {}
    return r.get("package"), r.get("version")


def _gone(p, app, what):
    refused(("NOT_FOUND", "FORBIDDEN"), lambda: p.get(f"apps/{app}"), what)


def _run_done(p, org, run):
    status = p.get(f"orgs/{org}/upgrades/{run}")
    if status.get("finished") is not True:
        raise Failed(f"the unit's upgrade run is still going: {json.dumps(status)[:300]}")
    return status


def _update(p, app):
    """What `GET /apps/{app}/update` says that the signed manifests decide: whether the
    instance is a unit and the update's release, class, reasons and destinations."""
    u = p.get(f"apps/{app}/update")
    a = u.get("available")
    keep = ("package", "version", "source", "class", "reasons", "egress")
    return {"unit": u.get("unit"), "available": a and {k: a[k] for k in keep if k in a}}


@case
class Units(DeepCase):
    name = "units"
    area = "Apps"
    since = "1.0.0-rc.42"
    seeds = ("planner 0.1.0 and 0.2.0, whose releases `use` a calendar with `mode = \"create\"`, and calendar 0.1.0 "
             "and 0.1.1: a planner instance created with its calendar (`links`) and events scheduled through it; a "
             "second unit upgraded to 0.2.0 in one consent (`upgrade-unit`, its calendar to the 0.1.1 the release "
             "pins); a third unit left to delete; a kv unit whose member reads the instance that created it")
    verifies = ("each instance's `links` and its member's record (name, organization, owner, release); the agenda the "
                "planner reads from its calendar through every node; the upgraded unit's run and both releases; a "
                "member deleted alone is refused `UNIT_MEMBER`; the release's `uses` on its capability card, the unit's "
                "destinations (`egress`) and its update's verdict; the kv member's `unitOf` and the instance's `linked` through every node; on the new release the first unit schedules again "
                "and upgrades in one consent keeping its agenda, and the third is deleted whole with its calendar")

    def populate(self, w):
        uri = person(w, "uri")
        for mpk in ("calendar-0.1.0.mpk", "calendar-0.1.1.mpk", "planner-0.1.0.mpk", "planner-0.2.0.mpk"):
            install(uri, w, mpk)
        org = new_org(uri, "Units Org")
        s = {"org": org, "units": {}, "agenda": [], "deleted": False}
        for name in ("kept", "moved", "doomed"):
            made = _create(uri, f"plan-{name}", PLANNER, "0.1.0", org)
            app, cal = made["appId"], (made.get("links") or {}).get("calendar")
            check(cal, f"plan-{name} was created without its calendar: {made}")
            s["units"][name] = {"app": app, "calendar": cal}
        kept = s["units"]["kept"]
        for i, at in enumerate(("2026-12-01T09:00", "2026-12-02T10:00")):
            title = f"standup {i}"
            uri.call(kept["app"], "schedule", {"title": title, "at": at})
            s["agenda"].append({"title": title, "at": at, "private": False})

        moved = s["units"]["moved"]
        run = uri.raw("post", f"apps/{moved['app']}/upgrade-unit", {"version": "0.2.0"})
        eq(run_targets(run), {moved["calendar"]: {"package": CALENDAR, "version": "0.1.1"}},
           "the unit's targets: its calendar to the release planner 0.2.0 pins")
        s["run"] = run["runId"]
        s["run_status"] = scrub(until("the unit's upgrade run finishes", lambda: _run_done(uri, org, s["run"]), 90))
        eq(run_apps(s["run_status"], "failed"), [], "the unit's upgrade run failed nothing")
        uri.call(moved["app"], "schedule", {"title": "after the upgrade", "at": "2026-12-03T11:00"})
        s["moved_agenda"] = [{"title": "after the upgrade", "at": "2026-12-03T11:00", "private": False}]

        s["versions"] = {"kept": ("0.1.0", "0.1.0"), "moved": ("0.2.0", "0.1.1"), "doomed": ("0.1.0", "0.1.0")}
        s["members"] = {k: scrub(uri.get(f"apps/{u['calendar']}")) for k, u in s["units"].items()}
        s["card"] = uri.get(f"packages/{PLANNER}/0.1.0/capabilities").get("uses")
        check(s["card"], "planner 0.1.0's card names no `uses`")
        s["egress"] = scrub(uri.get(f"apps/{kept['app']}/egress"))
        s["update"] = _update(uri, kept["app"])
        eq((s["update"]["unit"], (s["update"]["available"] or {}).get("version")), (True, "0.2.0"),
           "the first unit's update")

        # A kv unit: its member names the instance that created it (`env::unit_of`), and the
        # instance reads its member with `env::linked`.
        for mpk in ("kv-secret-1.0.0.mpk", "kv-unit-1.0.0.mpk"):
            install(uri, w, mpk)
        made = _create(uri, "kv-unit", KV_UNIT, "1.0.0", org)
        s["kv"] = {"app": made["appId"], "member": (made.get("links") or {}).get("member")}
        check(s["kv"]["member"], f"kv-unit was created without its member: {made}")
        return s

    def check(self, w, s):
        uri = person(w, "uri")
        for name, u in s["units"].items():
            if name == "doomed" and s["deleted"]:
                _gone(uri, u["app"], "the unit deleted whole")
                _gone(uri, u["calendar"], "the deleted unit's calendar")
                continue
            app = uri.get(f"apps/{u['app']}")
            eq(app.get("links"), {"calendar": u["calendar"]}, f"plan-{name}'s links")
            member = uri.get(f"apps/{u['calendar']}")
            subset(scrub(member), s["members"][name], f"plan-{name}'s calendar")
            eq((member.get("name"), member.get("org"), member.get("owner")),
               (f"plan-{name}.calendar", s["org"], uri.id), f"plan-{name}'s calendar is the unit's")
            want = s["versions"][name]
            eq((_release(uri, u["app"]), _release(uri, u["calendar"])),
               ((PLANNER, want[0]), (CALENDAR, want[1])), f"plan-{name}'s releases")
            eq(decision(lambda u=u: uri.raw("delete", f"apps/{u['calendar']}")), "UNIT_MEMBER",
               f"plan-{name}'s calendar deleted alone")
        kept, moved = s["units"]["kept"], s["units"]["moved"]
        for n in w.members():
            eq(uri.result(kept["app"], "agenda", node=n), s["agenda"], f"the first unit's agenda through node {n}")
        eq(uri.result(moved["app"], "agenda"), s["moved_agenda"], "the upgraded unit's agenda")
        subset(scrub(uri.get(f"orgs/{s['org']}/upgrades/{s['run']}")), s["run_status"], "the unit's upgrade run")
        subset(uri.get(f"packages/{PLANNER}/0.1.0/capabilities").get("uses"), s["card"], "planner 0.1.0's `uses`")
        subset(scrub(uri.get(f"apps/{kept['app']}/egress")), s["egress"], "the first unit's destinations")
        subset(_update(uri, kept["app"]), s["update"], "the first unit's update")
        kv = s["kv"]
        eq(uri.get(f"apps/{kv['app']}").get("links"), {"member": kv["member"]}, "kv-unit's links")
        for n in w.members():
            eq(uri.result(kv["member"], "unitOf", node=n), kv["app"], f"the member's unit through node {n}")
            eq(uri.result(kv["app"], "unitOf", node=n), None, f"the instance is no member, through node {n}")
            eq(uri.result(kv["app"], "linked", {"name": "member"}, node=n), kv["member"],
               f"the instance reads its member with `linked`, through node {n}")

    def exercise(self, w, s):
        uri = person(w, "uri")
        kept, doomed = s["units"]["kept"], s["units"]["doomed"]
        uri.call(kept["app"], "schedule", {"title": "after the roll", "at": "2026-12-04T12:00"})
        s["agenda"].append({"title": "after the roll", "at": "2026-12-04T12:00", "private": False})

        run = uri.raw("post", f"apps/{kept['app']}/upgrade-unit", {"version": "0.2.0"})
        eq(run_targets(run), {kept["calendar"]: {"package": CALENDAR, "version": "0.1.1"}},
           "the first unit's targets on the new release")
        status = until("the unit's upgrade run finishes", lambda: _run_done(uri, s["org"], run["runId"]), 90)
        eq(run_apps(status, "failed"), [], "the unit's upgrade run on the new release failed nothing")
        s["versions"]["kept"] = ("0.2.0", "0.1.1")
        s["members"]["kept"] = scrub(uri.get(f"apps/{kept['calendar']}"))
        s["update"] = _update(uri, kept["app"])
        eq(s["update"]["available"], None, "nothing newer once the unit runs 0.2.0")
        s["egress"] = scrub(uri.get(f"apps/{kept['app']}/egress"))

        gone = uri.raw("delete", f"apps/{doomed['app']}")
        eq(gone.get("members"), [doomed["calendar"]], "the unit deleted whole names its calendar")
        s["deleted"] = True
        self.check(w, s)


@case
class UnitGainsMembers(DeepCase):
    name = "unit-gains-members"
    area = "Apps"
    since = "1.0.0-rc.47"
    seeds = ("an instance of a release that creates no apps, upgraded (`upgrade-unit`) to the next release, whose "
             "`uses` creates a kv (`mode = \"create\"`): the upgrade creates the kv and links it before the instance moves")
    verifies = ("the instance's release and `links`; the member's record (name, organization, owner); the member's "
                "`unitOf` and the instance's `linked` through every node; a write the instance sends its member (xcall)")

    package, kv_package, org_name = GROWS, GROWS_KV, "Growing Unit Org"

    def upgrade(self, owner, org, app):
        run = owner.raw("post", f"apps/{app}/upgrade-unit", {"version": "2.0.0"})
        status = until("the unit's upgrade run finishes", lambda: _run_done(owner, org, run["runId"]), 90)
        eq(run_apps(status, "failed"), [], "the growing unit's upgrade run failed nothing")

    def owner(self, w):
        return person(w, "wren")

    def populate(self, w):
        owner = self.owner(w)
        grows, grows_kv = self.package, self.kv_package
        uses = {"kv": {"package": grows_kv, "range": "^1", "version": "1.0.0"}}
        for package, version, extra in ((grows_kv, "1.0.0", {}), (grows, "1.0.0", {}), (grows, "2.0.0", {"uses": uses})):
            mpk = pack(owner, w, package, version, kv_component(w, f"{package}-{version}", self.since), extra)
            published, at = w.registry.publish(mpk)
            owner.raw("post", "packages/install", {"package": published, "version": at})
        org = new_org(owner, self.org_name)
        app = _create(owner, "grows", grows, "1.0.0", org)["appId"]
        check(not owner.get(f"apps/{app}").get("links"), "the instance of a release that creates no apps has none")

        self.upgrade(owner, org, app)
        kv = (owner.get(f"apps/{app}").get("links") or {}).get("kv")
        check(kv, "the upgrade linked no kv")
        owner.call(app, "relay", {"app": kv, "key": "from-grows", "value": "hello"})
        until("the instance's write lands in its member",
              lambda: eq(owner.result(kv, "get", {"key": "from-grows"}), "hello", "the relayed write"))
        return {"org": org, "app": app, "kv": kv}

    def check(self, w, s):
        owner = self.owner(w)
        app, kv = s["app"], s["kv"]
        eq(_release(owner, app), (self.package, "2.0.0"), "the instance's release")
        eq(owner.get(f"apps/{app}").get("links"), {"kv": kv}, "the instance's links")
        member = owner.get(f"apps/{kv}")
        eq((member.get("name"), member.get("org"), member.get("owner"), _release(owner, kv)),
           ("grows.kv", s["org"], owner.id, (self.kv_package, "1.0.0")), "the member the upgrade created")
        eq(owner.result(kv, "get", {"key": "from-grows"}), "hello", "the instance's write in its member")
        for n in w.members():
            eq(owner.result(kv, "unitOf", node=n), app, f"the member's unit through node {n}")
            eq(owner.result(app, "linked", {"name": "kv"}, node=n), kv, f"the instance's `linked` through node {n}")

    def exercise(self, w, s):
        self.check(w, s)


@case
class AppGainsMembers(UnitGainsMembers):
    name = "app-gains-members"
    seeds = ("an instance of a release that creates no apps, upgraded alone (`POST /apps/{app}/upgrade`) to the "
             "next release, whose `uses` creates a kv: the upgrade creates the kv and links it before the instance moves")
    package, kv_package, org_name = GROWN, GROWN_KV, "Grown App Org"

    def owner(self, w):
        return person(w, "ivo")

    def upgrade(self, owner, org, app):
        owner.raw("post", f"apps/{app}/upgrade", {"version": "2.0.0"})


def _delegation_required(f, what):
    """`f()` is refused as a listed method the person has not granted (`DELEGATION_REQUIRED`)."""
    got = decision(f)
    check(got != "ok" and "DELEGATION_REQUIRED" in str(got.detail), f"{what}: {got}")


def _free(s):
    """The offered slots bree is still free at: booking reads the busy times of the person
    it calls the calendar as, while they grant it."""
    busy = {e["at"] for e in s["mine"]}
    return [x for x in s["slots"] if x not in busy]


@case
class AttachedAppDelegation(DeepCase):
    name = "attached-app-delegation"
    area = "Apps"
    since = "1.0.0-rc.47"
    seeds = ("a booking page whose release `uses` a calendar with `mode = \"attach\"` and the methods it calls as the "
             "person; its owner attaches their calendar instance (`PUT /apps/{app}/links/calendar`); a member's "
             "booking is refused before they grant it; they grant it with their passkey "
             "(`PUT /apps/{app}/delegations/{target}`) and book one that lands in their own calendar")
    verifies = ("the attached app (`attached`, the link's row with its release and `inRange`) and the member's grant "
                "with its methods; booking reaches the attached calendar (`env::linked`) and acts as the member there "
                "(`env::via`): the member's own events, each one's free slots through every node, and a private "
                "booking through the app refused; on the new release a booking lands in the member's calendar, the "
                "grant is taken back and the next booking is refused")

    SLOTS = ["2026-12-07T09:00", "2026-12-07T10:00", "2026-12-07T11:00", "2026-12-07T12:00"]

    def populate(self, w):
        bran, bree = people(w, "bran", "bree")
        for mpk in ("calendar-0.1.0.mpk", "booking-0.1.0.mpk"):
            install(bran, w, mpk)
        org = new_org(bran, "Booking Org")
        join(bran, org, bree)
        cal = _create(bran, "bran-calendar", CALENDAR, "0.1.0", org)["appId"]
        booking = _create(bran, "bran-booking", BOOKING, "0.1.0", org)["appId"]
        row = bran.raw("put", f"apps/{booking}/links/calendar", {"app": cal})
        eq((row.get("app"), row.get("mode"), row.get("inRange")), (cal, "attach", True), "the attached calendar")
        # Only the owner as themselves (`Caller::Account`, a passkey session) sets the slots.
        bran.raw("post", f"apps/{booking}/intents", {"method": "setSlots", "args": {"slots": self.SLOTS}})
        s = {"org": org, "cal": cal, "mine": [], "app": booking, "slots": self.SLOTS,
             "granted": False}
        self._ungranted(w, s)
        _delegation_required(lambda: bree.call(booking, "book", {"at": self.SLOTS[0], "title": "before the grant"}),
                             "a booking before the grant")
        bree.raw("put", f"apps/{booking}/delegations/{cal}", {})
        s["granted"] = True
        self._book(w, s, self.SLOTS[1], "with the grant")
        s["private"] = decision(lambda: bree.call(booking, "book", {"at": self.SLOTS[2], "title": "secret",
                                                                       "private": True}))
        check(s["private"] != "ok", "a private booking through booking was taken")
        s["link"] = scrub(self._link(bran, s))
        return s

    def _book(self, w, s, at, title):
        person(w, "bree").call(s["app"], "book", {"at": at, "title": title})
        s["mine"].append({"title": title, "at": at, "private": False})

    @staticmethod
    def _ungranted(w, s):
        """Waits until an ungranted call is refused: the feature is on once its cluster version is logged."""
        until("the cluster version brings declaredXcalls",
              lambda: _delegation_required(lambda: person(w, "bree").result(s["app"], "freeSlots"), "bree's free slots"), 90)

    @staticmethod
    def _link(bran, s):
        rows = items(bran.get(f"apps/{s['app']}/links"), "links") or []
        return next((r for r in rows if r.get("name") == "calendar"), None)

    def check(self, w, s):
        bran, bree = people(w, "bran", "bree")
        eq(bran.get(f"apps/{s['app']}").get("attached"), {"calendar": s["cal"]}, "booking's attached calendar")
        subset(scrub(self._link(bran, s)), s["link"], "booking's calendar reference")
        granted = {s["cal"]: ["addEvent", "myEvents"]} if s["granted"] else {}
        listed = bree.get(f"apps/{s['app']}/delegations")
        got = {d["target"]: d["methods"] for d in listed["items"]} if "items" in listed else listed.get("delegations") or {}
        eq(got, granted, "bree's grant to booking")
        eq(bree.result(s["cal"], "myEvents"), s["mine"], "bree's own events in the calendar")
        if s["granted"]:
            for n in w.members():
                eq(bree.result(s["app"], "freeSlots", node=n), _free(s), f"bree's free slots through node {n}")
        if s["granted"]:
            eq(decision(lambda: bree.call(s["app"], "book", {"at": s["slots"][2], "title": "secret",
                                                             "private": True})),
               s["private"], "a private booking through booking")

    def exercise(self, w, s):
        bran, bree = people(w, "bran", "bree")
        self._book(w, s, self.SLOTS[3], "after the roll")
        eq(bree.result(s["cal"], "myEvents"), s["mine"], "the booking on the new release in bree's calendar")
        bree.raw("delete", f"apps/{s['app']}/delegations/{s['cal']}", approve=False)
        s["granted"] = False
        self._ungranted(w, s)
        _delegation_required(lambda: bree.call(s["app"], "book", {"at": self.SLOTS[2], "title": "after the grant"}),
                             "a booking once the grant is taken back")
        _delegation_required(lambda: bran.result(s["app"], "freeSlots"), "bran's free slots without a grant")
        self.check(w, s)
