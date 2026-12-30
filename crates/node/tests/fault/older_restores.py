"""Older minutes of a running cluster, restored from what its nodes uploaded and deleted since.

Three `merod run --dev` processes, each with the real upload program beside it (`bucket.py`). The lead of an app moves
twice, and a file is removed. Then the disk of the backups fills up, so that the nodes themselves delete what is
uploaded and what a newer full copy replaces, until none can build the minutes from before. For each of them the
real program brings the files back to the app's present leader, which builds the state from those alone and
restores it. Rows and files must be as they were then, and the other apps must not notice.

On the way the program that brings the files back is killed, and so is the node while it builds.

    cargo build --release -p merod -p meroctl
    target/release/meroctl app build apps/fixture-kv --out target/app-components/kv.wasm
    python3 -I crates/node/tests/fault/older_restores.py

It takes about 40 minutes, nearly all of it waiting for backups and for the clean-up, which looks every ten. Ports 7686-7688
(+ WORKFLOW_PORT_OFFSET). The backups lie on a small disk of their own: `mount` through sudo on Linux, `hdiutil` on
a Mac. A failed run keeps its work directory.
"""

from __future__ import annotations

import argparse
import contextlib
import os
import shutil
import subprocess
import sys
import threading
import time
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rebuild as rb  # noqa: E402
import rv2  # noqa: E402
import upgrade_deep as deep  # noqa: E402
import upgrade_path as up  # noqa: E402
from bucket import Uploads  # noqa: E402
from rebuild import App, check, clock, say  # noqa: E402
from rollout import wait  # noqa: E402

BASE_PORT = 7685
DISK_MIB = 512
FREE_PERCENT = 17  # below 20 the nodes delete early, below 15 they write no pack
DELETED_S = 2400  # two looks of the clean-up, and the full copy of a new leader before them
BROUGHT_S = 300
FOLDER = ".brought-back"


@contextlib.contextmanager
def small_disk(at: Path, image: Path):
    """A disk of DISK_MIB at `at`."""
    at.mkdir(parents=True)
    if sys.platform == "darwin":
        subprocess.run(["hdiutil", "create", "-quiet", "-size", f"{DISK_MIB}m", "-fs", "APFS", "-volname", "backups", str(image)], check=True)
        subprocess.run(["hdiutil", "attach", "-quiet", "-nobrowse", "-mountpoint", str(at), str(image)], check=True)
        end = ["hdiutil", "detach", "-quiet", "-force", str(at)]
    else:
        subprocess.run(["sudo", "-n", "mount", "-t", "tmpfs", "-o", f"size={DISK_MIB}m,mode=1777", "tmpfs", str(at)], check=True)
        end = ["sudo", "-n", "umount", str(at)]
    try:
        yield
    finally:
        subprocess.run(end, check=False)


def fill(disk: Path) -> Path:
    """Leaves FREE_PERCENT of the disk free."""
    found = os.statvfs(disk)
    size = found.f_bavail * found.f_frsize - found.f_blocks * found.f_frsize * FREE_PERCENT // 100
    filler = disk / "filler"
    with open(filler, "wb") as f:
        for _ in range(size >> 20):
            f.write(os.urandom(1 << 20))
        f.flush()
        os.fsync(f.fileno())
    return filler


def ops(nodes, node, method, path, body=None):
    return rv2.http(method, nodes.url(node) + path, body, {"authorization": f"Bearer {nodes.ops_token}"}, timeout=300)


def build(nodes, node, app, minute, request=None):
    """What `node` built of `app` at `minute`, and the code it refused with."""
    body = {"minute": minute, **({"broughtBack": request} if request else {})}
    try:
        return ops(nodes, node, "POST", f"ops/apps/{app.id}/build", body), None
    except rv2.HttpError as e:
        return None, e.body.get("error") if isinstance(e.body, dict) else str(e.body)


def move_lead(nodes, app, but):
    """Planned stops of the app's leader until another node than `but` leads it."""
    for _ in range(6):
        old = nodes.app_leader(app.id)
        nodes.stop_orderly(old)
        new = rb.new_leader(nodes, app, old)
        nodes.start_node(old)
        if new != but:
            return new
    raise RuntimeError(f"node {but} leads {app.name} each time")


def files_under(folder: Path) -> dict:
    return {str(p.relative_to(folder)): p.read_bytes() for p in folder.rglob("*") if p.is_file()}


def bring_back(nodes, uploads, node, app, minute, request, killed=False):
    """The real program brings back what a build of the minute needs, killed once while it works if `killed`."""
    folder = nodes.backup_dir(node) / FOLDER / request
    uploads.bucket.bring_back(node, request, app.id, minute)
    if killed:
        wait("the program begins to bring files back", lambda: (folder / ".unfinished").is_dir(), BROUGHT_S, 0.01)
        uploads.fetchers[node].kill()
        uploads.fetchers[node].wait()
        check(not (folder / "state.json").exists(), "the program was killed before it had all")
        _, code = build(nodes, node, app, minute, request)
        check(code == "NOT_BROUGHT_BACK", f"nothing is built from a part of the files: {code}")
        uploads.start_fetch(node)
    wait(f"the files of {clock(minute)} are brought back",
         lambda: (uploads.bucket.told.get(node, {}).get("request"), uploads.bucket.told[node]["step"]) == (request, "done"), BROUGHT_S, 1)
    check((folder / "state.json").exists(), f"the files for {clock(minute)} are there")
    return folder


def kill_while_it_builds(nodes, node, app, minute, request):
    """SIGKILL to the node as soon as it is asked for the state."""
    def ask():
        with contextlib.suppress(OSError):
            build(nodes, node, app, minute, request)
    asking = threading.Thread(target=ask)
    asking.start()
    wait("the build runs or has ended", lambda: ops(nodes, node, "GET", f"ops/apps/{app.id}/build")["minute"] == minute, 30, 0.01)
    nodes.kill(node)
    asking.join()
    nodes.start_node(node)
    wait("the node answers again", lambda: nodes.app_leader(app.id), 60)
    how = ops(nodes, node, "GET", f"ops/apps/{app.id}/build")
    check(not how["running"], f"after its start the node says how the build ended: {(how.get('error') or {}).get('error', 'built')}")


def restored(nodes, uploads, app, people, node, minute, request, folder):
    before = files_under(folder)
    built, code = build(nodes, node, app, minute, request)
    if built is None:
        check(False, f"{app.name} of {clock(minute)} is refused: {code}")
        return
    if built["missingSegments"]:
        uploads.bucket.bring_back(node, request, app.id, minute, "files")
        wait("the bytes of files are brought back", lambda: (folder / "files.json").exists(), BROUGHT_S, 1)
        before = files_under(folder)
    nodes.operate("restore", app.id, "--built", built["name"], node=node)
    wait(f"{app.name} answers", lambda: people[app.person.name].result(app.id, "entries") is not None, 90)
    wrong = app.wrong_at(people, built["asOf"], (minute + 1) * 60)
    check(built["proven"] and not wrong, f"{app.name} of {clock(minute)} is as it was: {len(wrong)} wrong {wrong[:5]}")
    check(files_under(folder) == before, "the node changed nothing of what was brought back")


def run(workdir, args):
    nodes = rb.fleet(workdir, args, base_port=BASE_PORT)
    disk = workdir / "backups"
    with small_disk(disk, workdir / "backups.dmg"):
        uploads = nodes.uploads = Uploads(nodes, workdir / "uploads", args.cache)
        apps = []
        try:
            nodes.start()
            uploads.start()
            ann, bob = everyone = deep.people(rb.world(nodes), "ann", "bob")
            people = {p.name: p for p in everyone}
            notes, other, quiet = apps = [App(ann, ann.deploy(args.kv_wasm, "notes"), "notes"),
                                          App(bob, bob.deploy(args.kv_wasm, "other"), "other"),
                                          App(bob, bob.deploy(args.kv_wasm, "quiet"), "quiet")]
            for app in apps:
                app.step()
                app.put(3_000_000)
            early = notes.put(1_000_000)
            notes.start()
            other.start()
            wait("a full copy of every app is uploaded", lambda: all(
                any(n.startswith(f"{a.id}/") and n.endswith(".snap") for n in uploads.bucket.names()) for a in apps), rb.UPLOADED_S, 5)
            first = nodes.app_leader(notes.id)
            minutes = [rb.a_whole_minute(nodes, uploads, notes)]
            notes.detach(early)
            say(f"{clock(minutes[0])} is whole; now a file is removed and the lead moves")
            second = move_lead(nodes, notes, first)
            minutes.append(rb.a_whole_minute(nodes, uploads, notes))
            say(f"{clock(minutes[1])} is whole; now the lead moves again")
            third = move_lead(nodes, notes, second)
            notes.end()
            say(f"nodes {first}, {second} and {third} led the app; now the disk fills up")
            filler = fill(disk)
            wait("no node can build either minute", lambda: all(
                build(nodes, i, notes, m)[1] in rb.REFUSALS for i in nodes.ids for m in minutes), DELETED_S, 30)
            filler.unlink()

            node = nodes.app_leader(notes.id)
            groups = {a.id: nodes.app_status(node, a.id)["group"] for a in (other, quiet)}
            uploads.start_fetch(node)
            folder = bring_back(nodes, uploads, node, notes, minutes[0], "older-1", killed=True)
            kill_while_it_builds(nodes, node, notes, minutes[0], "older-1")
            restored(nodes, uploads, notes, people, node, minutes[0], "older-1", folder)
            later = bring_back(nodes, uploads, node, notes, minutes[1], "older-2")
            check(not folder.exists(), "the program removed what it brought back before")
            restored(nodes, uploads, notes, people, node, minutes[1], "older-2", later)
            uploads.bucket.wanted.clear()
            wait("the program removes the files once nobody wants them", lambda: not later.exists(), BROUGHT_S, 1)

            other.end()
            for app in (other, quiet):
                wrong = app.wrong_at(people, time.time(), time.time())
                same = nodes.app_status(node, app.id)["group"] == groups[app.id]
                check(not wrong and same, f"{app.name} did not notice: {len(wrong)} wrong {wrong[:5]}")
            notes.set("after", "written")
            check(ann.result(notes.id, "get", {"key": "after"}) == "written", "the app takes writes again")
            again = [n for n in uploads.bucket.names() if FOLDER in n]
            check(not again and not uploads.bucket.refused, f"nothing that was brought back is uploaded again: {again[:5]}")
        finally:
            for app in apps:
                app._end.set()
            uploads.stop()
            nodes.stop()


def main():
    ap = argparse.ArgumentParser(description="Older minutes restored from uploads the nodes deleted")
    ap.add_argument("--merod", default=rv2.MEROD)
    ap.add_argument("--meroctl", default=rv2.CLI)
    ap.add_argument("--kv-wasm", default=str(up.TARGET / "app-components/kv.wasm"))
    ap.add_argument("--workdir", type=Path, default=up.TARGET / "older_restores")
    ap.add_argument("--cache", type=Path, default=up.TARGET / "backup-uploader")
    args = ap.parse_args()
    args.workdir, args.cache = args.workdir.resolve(), args.cache.resolve()
    shutil.rmtree(args.workdir, ignore_errors=True)
    try:
        run(args.workdir, args)
    except Exception as e:  # noqa: BLE001 -- told with what was found before it
        traceback.print_exc()
        rb.failures.append(f"{type(e).__name__}: {str(e)[:500]}")
    say(f"{len(rb.failures)} failures" + "".join(f"\n  {f}" for f in rb.failures))
    if not rb.failures:
        shutil.rmtree(args.workdir)
    return bool(rb.failures)


if __name__ == "__main__":
    sys.exit(main())
