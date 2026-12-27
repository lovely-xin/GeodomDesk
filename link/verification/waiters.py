"""End-to-end CLI wait pressure, cancellation and independent foreground status.

Run against one unpacked local GeodomLink bundle. Never uses a personal profile.
"""
from contextlib import ExitStack
import json
import multiprocessing
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from agent_smoke import invoke
from pair_smoke import Node


def stop_waiter(proc):
    if proc.poll() is None:
        proc.terminate()
    proc.wait(timeout=5)
    proc.stdout.close()
    proc.stderr.close()


def resolve(proc):
    output, errors = proc.communicate(timeout=8)
    assert not errors
    value = json.loads(output)
    assert value["ok"] == (proc.returncode == 0)
    return value


def test(root):
    ctx = multiprocessing.get_context("spawn")
    exe = root / ("geodomlink-cli.exe" if os.name == "nt" else "geodomlink-cli")
    with ExitStack() as cleanup:
        h = cleanup.enter_context(tempfile.TemporaryDirectory(prefix="gl-observe-h-"))
        g = cleanup.enter_context(tempfile.TemporaryDirectory(prefix="gl-observe-g-"))
        host = Node(ctx, h, root)
        cleanup.callback(host.close)
        guest = Node(ctx, g, root)
        cleanup.callback(guest.close)
        host.call("listen", ip="127.0.0.1", port=0)
        sid = guest.call("join", code=host.call()["host"]["invite"], remember=False)["session"]
        host.wait(guest, "pending")
        guest.wait(host, "pending")
        args = ["status", host.id, "--session", sid, "--wait-ready"]
        env = dict(os.environ, GEODOMLINK_HOME=g)
        jobs = []
        # Occupy all long waits. A thirteenth waiter gets a structured refusal,
        # while normal status and the local approval must remain available.
        for _ in range(13):
            proc = subprocess.Popen([str(exe), *args, "45", "--json"], env=env,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE)
            jobs.append(proc)
            cleanup.callback(stop_waiter, proc)
        deadline = time.monotonic() + 18
        while not any(p.poll() is not None for p in jobs):
            assert time.monotonic() < deadline, "wait capacity never reached"
            time.sleep(.03)
        done = [p for p in jobs if p.poll() is not None]
        assert len(done) == 1 and resolve(done[0])["code"] == "wait_busy"
        jobs.remove(done[0])
        start = time.monotonic()
        current = invoke(root, g, "status", host.id, "--session", sid)
        latency = time.monotonic() - start
        assert current["phase"] == "pending" and not current["ready"]
        stop_waiter(jobs.pop())
        # Only the cancelled CLI process exits. Its slot must be released
        # without waiting for its 45 s server-side deadline.
        deadline = time.monotonic() + 6
        while True:
            replaced = subprocess.run([str(exe), *args, "1", "--json"], env=env,
                                      timeout=6, capture_output=True)
            code = json.loads(replaced.stdout)["code"]
            assert replaced.returncode == 1 and not replaced.stderr
            if code == "wait_timeout":
                break
            assert code == "wait_busy" and time.monotonic() < deadline, code
            time.sleep(.05)
        host.call("decide", id=guest.id, session=sid, choice="once")
        for p in jobs:
            out = resolve(p)
            assert out["session"] == sid and out["ready"] and not out["trusted"]
        assert len(host.call()["links"]) == 1 and len(guest.call()["links"]) == 1
        guest.cli("disconnect", host.id, sid)
        host.wait(guest, "closed")
        print(json.dumps(dict(ok=True, platform=sys.platform, waiters=13, over_capacity=1,
                              cancelled=1, remaining_ready=len(jobs), approval_count=1,
                              slot_reused=True, foreground_status_ms=round(latency*1000))))


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve(strict=True))
