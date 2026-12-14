#!/usr/bin/env python3
"""Drives one operation against a running `reseetz serve` over one keep-alive HTTP/1.1 connection.

    drive.py seed  ADDR USERS          create USERS users (the large-state fixture)
    drive.py time  ADDR OP USERS N     1 warm-up call, then N timed calls: prints JSON
    drive.py loop  ADDR OP USERS SECS  call OP back to back for SECS (while perf samples the server)

OPs: `healthz`, `users-page` (first page, served from the users cache after the first call),
`users-deep` (a page near the end of USERS users, a different cursor each call, so every call
misses the cache and the store walks to the cursor), `users-create`. See docs/development.md,
"Where an operation's time goes".
"""

import base64
import http.client
import json
import statistics
import sys
import time


def cursor(user_id):
    # reseetz_core::paginator::encode: URL-safe base64, no padding, of {"v":1,"d":<id>}. `seed` checks
    # this against a cursor the server issued, so a format change fails loudly here.
    raw = json.dumps({"v": 1, "d": user_id}, separators=(",", ":")).encode()
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


class Conn:
    def __init__(self, addr):
        host, port = addr.rsplit(":", 1)
        self.c = http.client.HTTPConnection(host, int(port), timeout=30)

    def call(self, method, path, body=None):
        headers = {"content-type": "application/json"} if body is not None else {}
        self.c.request(method, path, body=body, headers=headers)
        r = self.c.getresponse()
        data = r.read()
        if r.status >= 400:
            sys.exit(f"{method} {path}: {r.status} {data[:200]!r}")
        return data


def request(op, users, i):
    if op == "healthz":
        return "GET", "/healthz", None
    if op == "users-page":
        return "GET", "/api/users?pageSize=20", None
    if op == "users-deep":
        # Cursors from the last half of the users, one per call, wrapping: each is a cache miss
        # until it wraps, after 30 s's worth of calls (the cache TTL).
        span = max(users // 2, 1)
        after = users - 21 - (i % span)
        return "GET", f"/api/users?pageSize=20&cursor={cursor(max(after, 1))}", None
    if op == "users-create":
        return "POST", "/api/users", json.dumps({"name": f"profile-{i}"})
    sys.exit(f"unknown op {op}")


def seed(addr, users):
    conn = Conn(addr)
    have = len(json.loads(conn.call("GET", "/api/users?pageSize=100"))["items"])
    if have >= 100:
        sys.exit("seed: the server already has users; start a fresh `reseetz serve`")
    for i in range(users - have):
        conn.call("POST", "/api/users", json.dumps({"name": f"user-{i:07d}"}))
    page = json.loads(conn.call("GET", "/api/users?pageSize=1"))
    issued = page.get("nextCursor")
    if issued != cursor(page["items"][0]["id"]):
        sys.exit(f"seed: cursor format changed (server issued {issued}); update cursor() in drive.py")


def timed(addr, op, users, n):
    conn = Conn(addr)
    conn.call(*request(op, users, 0))  # warm-up
    times = []
    for i in range(1, n + 1):
        method, path, body = request(op, users, i)
        t = time.perf_counter()
        conn.call(method, path, body)
        times.append(time.perf_counter() - t)
    times.sort()
    p90 = times[min(len(times) - 1, int(len(times) * 0.9))]
    print(json.dumps({"op": op, "n": n, "median_ms": statistics.median(times) * 1e3, "p90_ms": p90 * 1e3,
                      "min_ms": times[0] * 1e3, "max_ms": times[-1] * 1e3}))


def loop(addr, op, users, secs):
    conn = Conn(addr)
    end = time.monotonic() + secs
    start = i = max(users // 4, 1000)  # past the cursors `time` used, so users-deep keeps missing
    # users-deep has users // 2 distinct cursors; once i passes them they repeat, and a repeat
    # within 30 s is a cache hit, not a store walk.
    wraps = max(users // 2, 1) if op == "users-deep" else None
    while time.monotonic() < end:
        conn.call(*request(op, users, i))
        i += 1
        # The next call repeats the cursor of the first: `wraps` calls after start, not at the next
        # multiple of wraps (the two differ when start isn't one).
        if wraps is not None and i - start == wraps:
            print(f"warning: users-deep reuses its cursors after {wraps} calls ({wraps} distinct with "
                  f"{users} users): later samples include page-cache hits. Use a larger -u or a "
                  f"shorter -s.", file=sys.stderr)
            wraps = None


if __name__ == "__main__":
    cmd, addr = sys.argv[1], sys.argv[2]
    if cmd == "seed":
        seed(addr, int(sys.argv[3]))
    elif cmd == "time":
        timed(addr, sys.argv[3], int(sys.argv[4]), int(sys.argv[5]))
    elif cmd == "loop":
        loop(addr, sys.argv[3], int(sys.argv[4]), float(sys.argv[5]))
    else:
        sys.exit(__doc__)
