"""People who keep reading and writing while a test breaks the cluster under them.

Each person sends one request at a time and never sends a failed one again, so `failures` holds what
a person would have seen fail. Every write takes the next number to the person's next key: a key that
reads lower than its last acknowledged number lost a write, whatever unanswered ones landed since.
"""

from __future__ import annotations

import threading
import time

KEYS = 20  # a person's keys, written in turn


class Users:
    """`people` people who go through `apps` in turn, with `write(person, app, key, value)` and
    `read(person, app, key)`, inside its `with` block or until `stop`."""

    def __init__(self, apps, people, write, read):
        self.apps, self.write, self.read = list(apps), write, read
        self.acked: dict[tuple[str, str], int] = {}
        self.failures: list[tuple[float, int, str]] = []  # when, who, what the answer was
        self.lost: list[str] = []
        self.answered = 0
        self.slowest = 0.0
        self._turns = [0] * people
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._threads: list[threading.Thread] = []

    def __enter__(self):
        """They begin, or go on where they stopped."""
        self._stop.clear()
        self._threads = [threading.Thread(target=self._run, args=(i,), daemon=True) for i in range(len(self._turns))]
        for t in self._threads:
            t.start()
        return self

    def __exit__(self, *_exc):
        self.stop()

    def stop(self):
        self._stop.set()
        for t in self._threads:
            t.join(timeout=90)

    def progress(self, more, timeout=60):
        """Wait until `more` further requests were answered."""
        want, deadline = self.answered + more, time.monotonic() + timeout
        while self.answered < want:
            if time.monotonic() > deadline:
                raise AssertionError(f"the load stalled: {self.answered} answers, waited for {want}; "
                                     f"last failures {self.failures[-3:]}")
            time.sleep(0.05)

    def _run(self, who):
        while not self._stop.is_set():
            self._turns[who] += 1
            n = self._turns[who]
            app, key = self.apps[(who + n) % len(self.apps)], f"user{who}-{n % KEYS}"
            self._timed(who, lambda: self._write(who, app, key, n))
            self._timed(who, lambda: self._check(who, app, key))

    def _write(self, who, app, key, n):
        self.write(who, app, key, str(n))
        self.acked[app, key] = n

    def _check(self, who, app, key):
        want = self.acked.get((app, key))
        got = self.read(who, app, key)
        if want is not None and int(got or 0) < want:
            self.lost.append(f"{key} of {app} reads {got}, {want} was acknowledged")

    def _timed(self, who, request):
        t0 = time.monotonic()
        try:
            request()
            with self._lock:
                self.answered += 1
        except Exception as e:  # noqa: BLE001 -- whatever a person would see
            self.failures.append((round(time.time(), 1), who, f"{type(e).__name__}: {str(e)[:160]}"))
            time.sleep(0.2)
        finally:
            self.slowest = max(self.slowest, time.monotonic() - t0)

    def verify(self, read):
        """Every acknowledged write, read again with `read(app, key)`: what is lost."""
        for (app, key), n in sorted(self.acked.items()):
            got = read(app, key)
            if int(got or 0) < n:
                self.lost.append(f"{key} of {app} reads {got}, {n} was acknowledged")
        return self.lost
