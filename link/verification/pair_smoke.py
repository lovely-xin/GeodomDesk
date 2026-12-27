"""Local package test, two clean user profiles, cross-process via 127.0.0.1 only.

Usage: python verification/pair_smoke.py /path/to/unpacked/package
No CLI or GeodomDesk configuration is read from outside the package.
"""
import ctypes
from concurrent.futures import ThreadPoolExecutor
import json
import multiprocessing
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import socket
import urllib.request


def endpoint(channel, folder, root):
    os.environ["GEODOMLINK_HOME"] = folder
    path = root / ("geodomlink.dll" if os.name == "nt" else "lib/libgeodomlink.so")
    core = ctypes.CDLL(str(path))
    call = core.geodom_link_call
    call.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
    call.restype = ctypes.c_void_p
    core.geodom_link_free.argtypes = [ctypes.c_void_p]
    core.geodom_link_free.restype = None
    core.geodom_link_stop.restype = None
    try:
        while True:
            item = channel.recv()
            if item is None:
                break
            payload = json.dumps(item).encode()
            reply = call(payload, len(payload))
            if not reply:
                raise RuntimeError("Empty FFI result")
            try:
                channel.send(json.loads(ctypes.string_at(reply)))
            finally:
                core.geodom_link_free(reply)
    finally:
        core.geodom_link_stop()
        channel.close()


class Node:
    def __init__(self, ctx, folder, root):
        self.ctx, self.folder, self.root = ctx, folder, root
        self.start()

    def start(self):
        self.channel, child = self.ctx.Pipe()
        self.proc = self.ctx.Process(target=endpoint, args=(child, self.folder, self.root))
        self.proc.start()
        child.close()
        try:
            self.id = self.call(_timeout=25)["id"]
        except BaseException:
            if self.proc.is_alive():
                self.proc.terminate()
            self.proc.join(3)
            self.channel.close()
            raise

    def call(self, op="snapshot", _timeout=8, **args):
        self.channel.send(dict(op=op, **args))
        if not self.channel.poll(_timeout):
            raise TimeoutError(op)
        result = self.channel.recv()
        if not result["ok"]:
            raise RuntimeError(f"Failed {op}: {result.get('error')}")
        return result

    def cli(self, *args):
        path = self.root / ("geodomlink-cli.exe" if os.name == "nt" else "geodomlink-cli")
        result = subprocess.run([str(path), *args, "--json"], env=dict(os.environ, GEODOMLINK_HOME=self.folder),
                                capture_output=True, timeout=10, check=True)
        return json.loads(result.stdout)

    def wait(self, peer, phase):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            for row in self.call()["links"]:
                if row["id"] == peer.id and row["phase"] == phase:
                    return row
            time.sleep(.04)
        raise AssertionError(f"missing {phase}")

    def close(self):
        if not self.proc.is_alive():
            return
        self.channel.send(None)
        self.proc.join(4)
        if self.proc.exitcode is None:
            self.proc.terminate()
            self.proc.join()
        self.channel.close()
        assert self.proc.exitcode == 0, self.proc.exitcode


def test(root):
    context = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-a-") as one, tempfile.TemporaryDirectory(prefix="gl-b-") as two:
        a = Node(context, one, root)
        b = None
        try:
            b = Node(context, two, root)
            a.call("rename", name="验收 A")
            b.call("rename", name="验收 B")
            assert a.id != b.id
            a.call("listen", ip="127.0.0.1", port=0, reopen=True)
            h = a.call()["host"]
            assert h["addr"].startswith("127.0.0.1:")
            assert "invite" not in a.cli("status")["host"]
            original = a.id
            start = time.perf_counter()
            sid = b.call("join", code=h["invite"], remember=True)["session"]
            a.wait(b,"pending")
            a.call("decide", id=b.id, session=sid, choice="trust")
            assert b.wait(a, "ready")["permanent"]
            paired_ms = round((time.perf_counter()-start)*1000)
            assert b.cli("status")["links"][0]["terminal"] is False
            b.cli("signal", a.id, sid, "available")
            end = time.monotonic() + 5
            while a.call()["links"][0]["received"] != "available":
                assert time.monotonic() < end, "status update was not delivered"
                time.sleep(.05)
            for _ in range(5):
                existing = b.cli("reconnect", a.id)
                assert existing["session"] == sid and existing["reused"]
            assert a.cli("reconnect", b.id)["reused"]
            with ThreadPoolExecutor(max_workers=4) as pool:
                maps = list(pool.map(lambda _: b.cli("map", a.id, sid), range(4)))
            assert len({item["port"] for item in maps}) == 1
            assert sum(not item["reused"] for item in maps) == 1
            result = maps[0]
            assert result["port"] > 0
            assert b.cli("map", a.id, sid)["reused"]
            assert "url" not in b.cli("status")["links"][0]["board"]
            local_url = b.call()["links"][0]["board"]["url"]
            assert local_url.startswith("http://127.0.0.1:")
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(local_url, timeout=2) as response:
                board = json.load(response)
                assert board["name"] == "验收 A" and board["id"] == a.id
            b.cli("unmap", a.id, sid, str(result["port"]))
            assert b.cli("status")["links"][0]["board"] is None
            result = b.cli("map", a.id, sid)
            assert not result["reused"]
            b.cli("disconnect", a.id, sid)
            a.wait(b,"closed")
            with socket.socket() as sock:
                sock.settimeout(.5)
                assert sock.connect_ex(("127.0.0.1", result["port"])) != 0
            a.close()
            b.close()
            a.start()
            b.start()
            assert a.id == original
            restored = a.call()["host"]
            assert restored["addr"] == h["addr"] and not restored["offering"]
            assert "invite" not in restored
            b.cli("refresh")
            assert b.cli("status")["peers"][0]["online"]
            start = time.perf_counter()
            with ThreadPoolExecutor(max_workers=4) as pool:
                started = list(pool.map(lambda _: b.cli("reconnect", a.id), range(4)))
            assert len({item["session"] for item in started}) == 1
            assert sum(not item["reused"] for item in started) == 1
            sid2 = started[0]["session"]
            assert sid2 != sid and b.wait(a,"ready")["permanent"]
            reconnect_ms = round((time.perf_counter()-start)*1000)
            final_port = b.cli("map", a.id, sid2)["port"]
            a.call("revoke",id=b.id)
            assert b.wait(a,"revoked")["board"] is None
            assert not b.cli("status")["peers"] and not a.cli("status")["peers"]
            with socket.socket() as sock:
                sock.settimeout(.5)
                assert sock.connect_ex(("127.0.0.1", final_port)) != 0
            a.call("pause")
            a.close()
            a.start()
            assert a.call()["host"] is None and a.call()["reopen"] is None
            print(json.dumps(dict(ok=True, platform=sys.platform, paired_ms=paired_ms,
                                  reconnect_ms=reconnect_ms, initial_approvals=1, subsequent_approvals=0,
                                  concurrent_maps=len(maps), concurrent_reconnects=len(started))))
        finally:
            try:
                a.close()
            finally:
                if b is not None:
                    b.close()


if __name__ =="__main__":
    test(Path(sys.argv[1]).resolve(strict=True))
