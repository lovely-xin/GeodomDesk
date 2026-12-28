"""Exercise the shipped CLI with local, temporary identities and loopback only.

Usage: python -B verification/agent_smoke.py <bundle> [older-bundle]
All prior profiles and running applications are left alone.
"""
from concurrent.futures import ThreadPoolExecutor
import json
import multiprocessing
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

from pair_smoke import Node


def invoke(root, folder, *args, error=None):
    program = root / ("geodomlink-cli.exe" if os.name == "nt" else "geodomlink-cli")
    proc = subprocess.run([str(program), *args, "--json"], timeout=18,
                          env=dict(os.environ, GEODOMLINK_HOME=folder), capture_output=True)
    assert not proc.stderr, (args[0], "unexpected stderr")
    data = json.loads(proc.stdout)
    assert data["ok"] == (proc.returncode == 0), args[0]
    if error:
        assert proc.returncode == 1 and data["code"] == error, (args[0], data.get("code"))
        assert data.get("next") and data.get("error")
    else:
        assert proc.returncode == 0, (args[0], data.get("code"))
    return data


def run(root):
    context = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-agent-h-") as h, tempfile.TemporaryDirectory(prefix="gl-agent-g-") as g:
        def cmd(*args, **kw):
            return invoke(root, g, *args, **kw)

        assert cmd("--version")["cli_schema"] == 1
        assert cmd("--help")["capabilities"]["terminal"] is False
        cmd("status", error="app_not_running")
        cmd("status", "short", error="invalid_id")
        if os.name == "posix":
            cmd("devices", "--query", b"\xff", error="invalid_arguments")
        cmd("map","c"*64,"s","79",error="invalid_port")
        cmd("unmap","c"*64,"s","0",error="invalid_port")
        cmd("devices","--query","z"*4096,error="invalid_arguments")
        cmd("reconnect", "a"*64, "--wait-ready", "91", error="invalid_wait")
        cmd("devices", "--limit", "0", error="invalid_arguments")
        host = Node(context, h, root)
        guest = None
        try:
            guest = Node(context, g, root)
            host.call("rename", name="临时工作站")
            host.call("listen", ip="127.0.0.1", port=0, reopen=True)
            cmd("status", host.id, error="device_unknown")
            cmd("reconnect", host.id, error="not_trusted")
            invite = host.call()["host"]["invite"]
            sid = guest.call("join", code=invite, remember=True)["session"]
            host.wait(guest, "pending")
            assert host.cli("status", guest.id)["next"] == "review_locally"
            before = time.monotonic()
            timed = cmd("status", host.id, "--session", sid, "--wait-ready", "1", error="wait_timeout")
            elapsed = time.monotonic()-before
            assert 0.9 <= elapsed < 9 and timed["next"] == "wait" and timed["session"] == sid
            assert timed["ready"] is False and timed["phase"] == "pending"
            cmd("map", host.id, sid, error="not_ready")
            with ThreadPoolExecutor(max_workers=4) as pool:
                callers = [pool.submit(cmd,"status",host.id,"--session",sid,"--wait-ready","8") for _ in range(4)]
                time.sleep(.25)
                current = cmd("status", host.id)
                assert current["phase"] == "pending" and not current["ready"]
                host.call("decide", id=guest.id, session=sid, choice="trust")
                ready = [future.result() for future in callers]
                assert all(v["ready"] and v["session"] == sid and v["trusted"] for v in ready)
            assert cmd("devices","--query","临时 工 作站","--online")["devices"][0]["id"] == host.id
            query = cmd("devices","--query",host.id[:12].upper(),"--limit","1")
            assert query["total"] == 1 and not query["truncated"]
            assert cmd("devices","--query","没有这台设备")["total"] == 0
            assert cmd("reconnect",host.id,"--wait-ready","4")["reused"]
            with socket.socket() as sock:
                sock.bind(("127.0.0.1",0))
                port = str(sock.getsockname()[1])
            with ThreadPoolExecutor(max_workers=4) as pool:
                maps = list(pool.map(lambda _:cmd("map",host.id,sid,port),range(4)))
            assert len({item["mapping_id"] for item in maps})==1
            assert sum(not item["reused"] for item in maps)==1
            original = maps[0]["mapping_id"]
            listing = cmd("devices","--ready","--limit","1")
            assert listing["total"]==1 and not listing["truncated"]
            row = listing["devices"][0]
            assert row["board"]["mapping_id"]==original and row["session"]==sid
            assert "url" not in row["board"] and "access" not in row["board"]
            cmd("unmap",host.id,sid,port,"--mapping-id",original)
            current = cmd("map",host.id,sid,port)
            assert current["mapping_id"] != original
            cmd("unmap",host.id,sid,port,"--mapping-id",original,error="stale_mapping")
            cmd("unmap",host.id,sid,port,error="mapping_id_required")
            focused = cmd("status",host.id,"--session",sid)
            assert focused["board"]["mapping_id"] == current["mapping_id"]
            assert "url" not in focused["board"] and invite not in json.dumps(focused)
            assert cmd("--help")["capabilities"]["wait_signal"]
            assert cmd("signal",host.id,sid,"available")["delivery"]=="local"
            assert host.cli("wait-signal",guest.id,sid,"available")["received"]=="available"
            with ThreadPoolExecutor(max_workers=4) as pool:
                listeners = [pool.submit(cmd,"wait-signal",host.id,sid,"received","7") for _ in range(4)]
                time.sleep(.12)
                host.cli("signal", guest.id, sid, "received")
                assert all(f.result()["received"]=="received" for f in listeners)
            timed_signal=cmd("wait-signal", host.id,sid,"finished","1",error="wait_timeout")
            assert timed_signal["session"]==sid and timed_signal["ready"] and timed_signal["received"]=="received"
            assert timed_signal["next"]=="wait"
            assert cmd("devices","--ready")["devices"][0]["received"]=="received"
            cmd("unmap",host.id,sid,port,"--mapping-id",current["mapping_id"])
            cmd("disconnect",host.id,sid)
            host.wait(guest,"closed")
            assert cmd("devices","--ready")["total"]==0
            ended=cmd("devices","--query",host.id)["devices"][0]
            assert ended["phase"]=="idle" and ended["next"]=="stop" and ended["last_phase"]=="closed"
            assert cmd("status",host.id,"--session",sid,"--wait-ready","3",error="session_ended")["next"]=="stop"
            guest.call("rename",name="新版名称")
            with ThreadPoolExecutor(max_workers=4) as pool:
                links = list(pool.map(lambda _:cmd("reconnect",host.id,"--wait-ready","6"),range(4)))
            assert all(v["ready"] for v in links)
            assert len({v["session"] for v in links})==1
            assert sum(not v["reused"] for v in links)==1
            assert host.cli("devices","--query","新版名称")["total"]==1
            cmd("status",host.id,"--session",sid,error="stale_session")
            cmd("disconnect",host.id,sid,error="stale_session")
            cmd("wait-signal",host.id,sid,"none",error="stale_session")
            assert cmd("status",host.id)["ready"]
            host.call("revoke",id=guest.id)
            guest.wait(host,"revoked")
            assert cmd("devices")["total"]==0
            assert cmd("status",host.id,"--wait-ready","2",error="revoked")["next"]=="stop"
            guest.close()
            cmd("devices",error="app_not_running")
            print(json.dumps(dict(ok=True, platform=sys.platform, wait_1s_ms=round(elapsed*1000),
                observers=len(ready),signal_observers=len(listeners),fixed_port_callers=len(maps),reconnect_callers=len(links),
                stale_session_blocked=True,stale_mapping_blocked=True,approval_count=1)))
        finally:
            if guest is not None:
                guest.close()
            host.close()


def graceful_exit(root):
    durations={}
    for side in ["guest", "host"]:
        context=multiprocessing.get_context("spawn")
        with tempfile.TemporaryDirectory(prefix="gl-stop-a-") as h, tempfile.TemporaryDirectory(prefix="gl-stop-b-") as g:
            host=Node(context,h,root)
            guest=None
            try:
                guest=Node(context,g,root)
                host.call("listen",ip="127.0.0.1",port=0)
                sid=guest.call("join",code=host.call()["host"]["invite"],remember=False)["session"]
                host.wait(guest,"pending")
                host.call("decide",id=guest.id,session=sid,choice="once")
                guest.wait(host,"ready")
                leaving, remaining=(guest,host) if side=="guest" else (host,guest)
                port=remaining.cli("map",leaving.id,sid)["port"]
                start=time.monotonic()
                leaving.close()
                until=start+3
                while time.monotonic()<until:
                    row=remaining.call()["links"][0]
                    if row["phase"]=="closed" and row["board"] is None:
                        with socket.socket() as test:
                            test.settimeout(.1)
                            if test.connect_ex(("127.0.0.1",port))!=0:
                                break
                    time.sleep(.03)
                else:
                    raise AssertionError("A normal exit left a stale connection: "+side)
                durations[side]=round((time.monotonic()-start)*1000)
            finally:
                if guest is not None:
                    guest.close()
                host.close()
    print(json.dumps(dict(ok=True,normal_exit_ms=durations,peer_ports_released=True)))


def upgrade(root, old):
    """Retain the two 0.1 profiles when the program package is replaced."""
    context = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-upgrade-a-") as h, tempfile.TemporaryDirectory(prefix="gl-upgrade-b-") as g:
        host = Node(context, h, old)
        guest = None
        try:
            guest = Node(context, g, old)
            host.call("rename", name="现场主机")
            guest.call("rename", name="维护工作站")
            host.call("listen", ip="127.0.0.1", port=0, reopen=True)
            original = host.call()["host"]
            sid = guest.call("join", code=original["invite"], remember=True)["session"]
            host.wait(guest, "pending")
            host.call("decide", id=guest.id, session=sid, choice="trust")
            guest.wait(host, "ready")
            guest.cli("disconnect", host.id, sid)
            host.wait(guest, "closed")
            before = (host.id, guest.id)
            guest.close()
            host.close()
            host.root = guest.root = root
            host.start()
            guest.start()
            assert before == (host.id, guest.id)
            saved = host.call()["host"]
            assert original["addr"] == saved["addr"] and not saved["offering"]
            record = guest.cli("devices", "--query", "现场主机")["devices"]
            assert len(record) == 1 and record[0]["trusted"] and record[0]["next"] == "reconnect"
            result = guest.cli("reconnect", host.id, "--wait-ready", "6")
            assert result["session"] != sid and result["ready"] and not result["reused"]
            assert host.wait(guest, "ready")["permanent"]
            invoke(root, g, "disconnect", host.id, sid, error="stale_session")
            assert guest.cli("status", host.id)["ready"]
            print(json.dumps(dict(ok=True, platform=sys.platform, upgraded_profiles=2, names_retained=True,
                                  ids_retained=True, address_retained=True, repeat_approvals=0)))
        finally:
            if guest is not None:
                guest.close()
            host.close()


def mixed(host_root, guest_root):
    context=multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-version-a-") as h, tempfile.TemporaryDirectory(prefix="gl-version-b-") as g:
        host=Node(context,h,host_root)
        guest=None
        try:
            guest=Node(context,g,guest_root)
            host.call("listen",ip="127.0.0.1",port=0)
            sid=guest.call("join",code=host.call()["host"]["invite"],remember=True)["session"]
            host.wait(guest,"pending")
            host.call("decide",id=guest.id,session=sid,choice="trust")
            guest.wait(host,"ready")
            def version(node):
                return tuple(map(int, node.call()["version"].split(".")))
            current, older = sorted((host,guest),key=version,reverse=True)
            assert invoke(current.root, older.folder, "status")["version"] == older.call()["version"]
            if version(older) < (0,2,0):
                invoke(current.root, older.folder, "disconnect", current.id, sid, error="app_version_mismatch")
            else:
                assert invoke(current.root,older.folder,"devices","--online")["total"]==1
                assert invoke(older.root,current.folder,"devices","--online")["total"]==1
            if version(older)<(0,3,0):
                invoke(current.root, older.folder, "devices", "--ready", error="app_version_mismatch")
                invoke(current.root, older.folder, "wait-signal", "b"*64, sid,"none", error="app_version_mismatch")
            guest.cli("signal",host.id,sid,"need_help")
            end=time.monotonic()+6
            while host.call()["links"][0]["received"]!="need_help":
                assert time.monotonic()<end
                time.sleep(.05)
            guest.cli("disconnect",host.id,sid)
            host.wait(guest,"closed")
            resumed=guest.cli("reconnect",host.id)
            assert guest.wait(host,"ready")["session"]==resumed["session"]!=sid
            host.call("revoke",id=guest.id)
            guest.wait(host,"revoked")
            print(json.dumps(dict(ok=True,host=host.call()["version"],guest=guest.call()["version"],
                                  trust=True,signal=True,reconnect=True,revocation=True)))
        finally:
            if guest is not None:
                guest.close()
            host.close()


if __name__=="__main__":
    package=Path(sys.argv[1]).resolve(strict=True)
    run(package)
    graceful_exit(package)
    if len(sys.argv)>2:
        older=Path(sys.argv[2]).resolve(strict=True)
        mixed(older,package)
        mixed(package,older)
        upgrade(package,older)
