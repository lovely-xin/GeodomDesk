"""Windows guest against a WSL Linux host. Only the standard WSL localhost path.

Usage from Windows: python windows_wsl.py <Windows bundle> <Linux bundle> <distro>
The two fixtures use ephemeral profiles and exchange the invite on a private pipe.
"""
import json
import multiprocessing
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace

from pair_smoke import Node


def until(probe, name):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        if probe():
            return
        time.sleep(.05)
    raise TimeoutError(name)


def linux(path):
    assert os.name == "posix"
    client = SimpleNamespace(id=input().strip())
    with tempfile.TemporaryDirectory(prefix="gl-wsl-") as profile:
        a = Node(multiprocessing.get_context("spawn"), profile, path)
        try:
            a.call("listen", ip="127.0.0.1", port=0)
            h = a.call()["host"]
            assert h["addr"].startswith("127.0.0.1:")
            print(json.dumps({"id": a.id, "invite": h["invite"]}), flush=True)
            pending = a.wait(client, "pending")
            assert pending["id"] == client.id and pending["os"] == "windows"
            a.call("decide", id=client.id, session=pending["session"], choice="trust")
            observed=a.cli("wait-signal",client.id,pending["session"],"available","8")
            assert observed["received"]=="available" and observed["session"]==pending["session"]
            a.call("signal", id=client.id, session=pending["session"], value="received")
            a.wait(client, "closed")
            print("closed", flush=True)
            ready = a.wait(client, "ready")
            assert ready["session"] != pending["session"] and ready["permanent"]
            assert a.cli("wait-signal",client.id,ready["session"],"finished","8")["received"]=="finished"
            a.call("revoke", id=client.id)
            assert not a.call()["peers"]
            until(lambda: not a.call()["links"][0]["board"], "board cleanup")
            # Keep the fixture alive until the other end receives the revocation.
            assert input().strip() == "received"
            print("done", flush=True)
        finally:
            a.close()


def windows(path, linux_root, distro):
    assert os.name == "nt"
    wsl = ["wsl.exe", "-d", distro, "--exec"]
    script = subprocess.check_output(wsl + ["wslpath", "-u", str(Path(__file__).resolve())],
                                     timeout=20).decode("utf8").strip()
    assert script.startswith("/") and linux_root.startswith("/")
    with tempfile.TemporaryDirectory(prefix="gl-win-") as profile:
        b = Node(multiprocessing.get_context("spawn"), profile, path)
        host = subprocess.Popen(wsl + ["/usr/bin/python3", "-B", script, "--host", linux_root],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        incoming = queue.Queue()

        def reader():
            for line in host.stdout:
                incoming.put(line.rstrip())
            incoming.put(None)

        def reply(value):
            host.stdin.write((value + "\n").encode("ascii"))
            host.stdin.flush()

        threading.Thread(target=reader, daemon=True).start()
        try:
            reply(b.id)
            auth = json.loads(incoming.get(timeout=45))
            a = SimpleNamespace(id=auth["id"])
            time.sleep(.55)
            sid = b.call("join", code=auth["invite"], remember=True)["session"]
            link = b.wait(a, "ready")
            assert link["permanent"] and link["os"] == "linux"
            assert link["endpoint"].startswith("127.0.0.1:")
            b.cli("signal", a.id, sid, "available")
            assert b.cli("wait-signal",a.id,sid,"received","8")["received"]=="received"
            assert b.cli("devices","--ready")["devices"][0]["session"]==sid
            assert b.cli("reconnect", a.id)["reused"]
            b.cli("disconnect", a.id, sid)
            assert incoming.get(timeout=15) == b"closed"
            new = b.cli("reconnect", a.id)
            assert not new["reused"] and b.wait(a, "ready")["session"] == new["session"]
            assert b.cli("map", a.id, new["session"])["port"] > 0
            b.cli("signal", a.id, new["session"], "finished")
            assert b.wait(a, "revoked")["board"] is None
            reply("received")
            assert incoming.get(timeout=15) == b"done"
            assert host.wait(timeout=10) == 0
            print(json.dumps(dict(ok=True, transport="Windows localhost to WSL Linux",
                                  first_approval=1, second_approval=0, signals="both directions",
                                  wait_signal=True,ready_filter=True,mapped=True, revoked=True)))
        finally:
            host.stdin.close()
            try:
                host.wait(timeout=20)
            except subprocess.TimeoutExpired:
                host.terminate()
                host.wait(timeout=5)
            b.close()


if __name__ == "__main__":
    if sys.argv[1] == "--host":
        linux(Path(sys.argv[2]).resolve(strict=True))
    else:
        windows(Path(sys.argv[1]).resolve(strict=True), sys.argv[2], sys.argv[3])
