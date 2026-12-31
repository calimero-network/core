"""Volumes whose power a test cuts: each a file system on a device of its own, on Linux as root (`sudo -n`).

A cut stops the device first, so no sync returns from then on and nothing is acknowledged on its
strength. What the system had not handed to the device yet is then dropped: the page cache, the file
system's journal, a rename not yet durable. What it had is kept, so a write the device held in a
volatile cache of its own counts as durable here.
"""

from __future__ import annotations

import subprocess
from pathlib import Path


def root(*args) -> str:
    out = subprocess.run(["sudo", "-n", *map(str, args)], capture_output=True, text=True)
    if out.returncode:
        raise RuntimeError(f"{' '.join(map(str, args))}: {out.stderr.strip()}")
    return out.stdout.strip()


class Volume:
    def __init__(self, image: Path, at: Path, mib: int = 2048):
        self.at, self.name = at, f"calimero-{at.name}"
        with open(image, "wb") as f:
            f.truncate(mib << 20)
        self.loop = root("losetup", "--find", "--show", image)
        self.sectors = mib * 2048
        self.closers = [("losetup", "--detach", self.loop)]
        root("dmsetup", "create", self.name, "--table", self._table())
        self.closers.append(("dmsetup", "remove", "--retry", self.name))
        root("mkfs.ext4", "-q", f"/dev/mapper/{self.name}")
        at.mkdir(parents=True, exist_ok=True)
        self._mount()
        root("chmod", "777", at)

    def _table(self, works=True):
        return f"0 {self.sectors} " + (f"linear {self.loop} 0" if works else "error")

    def _mount(self):
        root("mount", f"/dev/mapper/{self.name}", self.at)
        self.closers.append(("umount", self.at))

    def _switch(self, works):
        root("dmsetup", "load", self.name, "--table", self._table(works))
        root("dmsetup", "resume", self.name)

    def stop(self):
        """No write to the device ends from here on."""
        root("dmsetup", "suspend", "--nolockfs", "--noflush", self.name)

    def drop(self):
        """What waited for the stopped device, or is written from here on, is lost."""
        self._switch(works=False)

    def restore(self):
        """The power is back: what the device held is mounted again."""
        root(*self.closers.pop())
        root("dmsetup", "suspend", self.name)
        self._switch(works=True)
        self._mount()

    def close(self):
        while self.closers:
            root(*self.closers.pop())
