"""Deep cases: sealed files an app wrote itself, an upload session left half done across the
roll, and a deleted blob (the representative set covers uploaded blobs and files)."""

from __future__ import annotations

import hashlib
import random
import urllib.request

from upgrade_deep import (
    DeepCase,
    check,
    eq,
    fixture,
    kv_wasm,
    not_covered,
    person,
    refused,
    until,
)
from upgrade_path import case


def _data(u):
    return random.Random(u["seed"]).randbytes(u["size"])


def _put_part(w, p, app, u, k):
    """Part `k` of the upload session `u`, raw bytes, over `p`'s passkey session."""
    data = _data(u)[k * u["partBytes"]:(k + 1) * u["partBytes"]]
    node = p.order()[0]
    req = urllib.request.Request(w.fleet.url(node) + f"apps/{app}/files/uploads/{u['id']}/parts/{k}", data=data,
                                 method="PUT")
    req.add_header("authorization", f"Bearer {p.key}")
    req.add_header("content-type", "application/octet-stream")
    with urllib.request.urlopen(req, timeout=120) as r:
        r.read()


def _leader(w, app):
    leader = w.fleet.app_leader(app)
    check(leader, f"no leader of {app} yet")
    return leader


@case
class AppFiles(DeepCase):
    name = "sealed-files-sessions"
    area = "Blobs and files"
    seeds = ("files an app wrote itself and an upload session begun with one of its parts sent (the "
             "representative set uploads files of several segments)")
    verifies = ("each app-written file's size and SHA-256 as the app reads it; the half-done session expects "
                "its next part while its leader (an old node) leads and answers `UPLOAD_UNKNOWN` once the app moved "
                "(documented: the client begins again); a session begun on the new release completes with "
                "the right digest")

    def populate(self, w):
        fay = person(w, "fay")
        fapp = fay.deploy(fixture(w, "files.wasm"), "app-files")
        s = {"fapp": fapp, "written": {}}
        for label, size, seed in (("small", 70_000, 1), ("large", 2 * 1024 * 1024 + 5, 2)):
            out = fay.call(fapp, "putFile", {"len": str(size), "seed": str(seed)}, timeout=180)["result"]
            s["written"][label] = {"id": out["id"], "sha256": out["sha256"], "size": str(size)}
        kv = fay.deploy(kv_wasm(w), "uploads")
        s["kv"] = kv
        begun = fay.http("POST", f"apps/{kv}/files/uploads", {"size": 2 * 16 * 1024 * 1024 + 11})
        s["upload"] = {"id": begun["uploadId"], "partBytes": int(begun["partBytes"]), "parts": int(begun["parts"]),
                       "size": 2 * 16 * 1024 * 1024 + 11, "seed": 7, "done": [],
                       "leader": until("the app's leader", lambda: _leader(w, kv))}
        check(s["upload"]["parts"] >= 2, f"an upload session of several parts: {begun}")
        _put_part(w, fay, kv, s["upload"], 0)
        return s

    def check(self, w, s):
        fay = person(w, "fay")
        for label, f in s["written"].items():
            got = fay.result(s["fapp"], "blobInfo", {"id": f["id"]})
            eq((got or {}).get("size"), f["size"], f"the app's {label} file's size")
            eq(got["sha256"], f["sha256"], f"the app's {label} file's digest")
        # An upload session lives in its app leader's memory: a session whose leader
        # changed answers `404 UPLOAD_UNKNOWN` and the client begins again
        # (protocol/blobs). The leader that took the first part is an old node, so once
        # the app moved the session is gone; nothing of it was committed.
        u = s["upload"]
        status = lambda: fay.http("GET", f"apps/{s['kv']}/files/uploads/{u['id']}")
        if until("the app's leader", lambda: _leader(w, s["kv"])) == u["leader"]:
            eq(int(status()["next"]), 1, "the half-done upload's next part, under the leader that took it")
        else:
            refused("UPLOAD_UNKNOWN", status, "a half-done upload whose leader changed")
        for f in u["done"]:
            info = fay.http("GET", f"apps/{s['kv']}/files/{f['id']}")
            eq((int(info["size"]), info["sha256"]), (f["size"], f["sha256"]), "a file uploaded on the new release")

    def exercise(self, w, s):
        fay = person(w, "fay")
        old = s["upload"]
        begun = fay.http("POST", f"apps/{s['kv']}/files/uploads", {"size": old["size"]})
        u = {**old, "id": begun["uploadId"], "partBytes": int(begun["partBytes"]), "parts": int(begun["parts"])}
        for k in range(u["parts"]):
            _put_part(w, fay, s["kv"], u, k)
        done = fay.http("POST", f"apps/{s['kv']}/files/uploads/{u['id']}/complete", {})
        eq(done["sha256"], hashlib.sha256(_data(u)).hexdigest(), "an upload session on the new release")
        old["done"].append({"id": done["id"], "sha256": done["sha256"], "size": u["size"]})
        out = fay.call(s["fapp"], "putFile", {"len": str(1024 * 1024 + 1), "seed": "9"}, timeout=180)["result"]
        s["written"]["new"] = {"id": out["id"], "sha256": out["sha256"], "size": str(1024 * 1024 + 1)}
        self.check(w, s)


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Blobs and files", "An export grant (`runs.grant-export`) of a release declaring `files.grants = export`, "
            "used with `?grant=` on a file's export",
            "a grant is never stored and lasts at most ten minutes, so no grant crosses a roll; what does is the "
            "release's `PackageVersion::file_grants`, installed only from cluster version 1.0.0-rc.41 "
            "(`Feature::FileGrants`), and the upgrade path packs no release that declares it yet. "
            "`tests/it/file_grants.rs`, `system::cluster_version`'s per-feature entries and "
            "`calimero_bundle::update`'s `moving_into_a_release_that_grants_exports_is_red` cover it on one build")

not_covered("Blobs and files", "A public file: a run's `runs.request-public` of a release declaring `files.grants` `public`, "
            "the owner's passkey approval (`POST /apps/{app}/files/{id}/public`) and anyone's read of it",
            "the request and approval are stored on the file's record, but only from cluster version 1.0.0-rc.41 "
            "(`Feature::PublicFiles`), so the release the upgrade path starts on cannot seed one, and it packs no "
            "release that declares it yet. `tests/it/public_files.rs`, `component::blobs`' record round trips and "
            "`system::cluster_version`'s per-feature entries cover it on one build")

not_covered("Blobs and files", "The owner's switch of an app's file grants (`POST /apps/{app}/files/grants`) and its export log "
            "(`GET /apps/{app}/files/exports`)",
            "both are rows of the app's group written only from cluster version 1.0.0-rc.41 "
            "(`Feature::FileExportControl`), so the release the upgrade path starts on cannot seed them. "
            "`tests/it/public_files.rs`' `the_owner_turns_file_grants_off_and_sees_every_export`, "
            "`component::tests::runs`' `the_grants_switch_and_the_export_log_survive_a_restart_and_the_log_stays_bounded` "
            "and `system::cluster_version`'s feature list cover it on one build")
not_covered("Blobs and files", "A file sent with an xcall (`xcall.send-with-files`) to an app the release uses",
            "the release the upgrade path starts on cannot send one (`Feature::FilesInXcalls`, 1.0.0-rc.41), so no "
            "message carrying files is queued across the roll. `tests/it/xcall_files.rs`' "
            "`an_app_sends_a_file_to_an_app_its_release_uses_and_no_other` covers the send and the delivery on one build")
