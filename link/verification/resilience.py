"""Abnormal exits, stale callers, profile errors and recovery, using temporary loopback nodes only.

Usage: python -B verification/resilience.py <unpacked-dir> [--expiry]
"""
import json
import multiprocessing
from pathlib import Path
import socket
import sys
import tempfile
import time

from agent_smoke import invoke
from pair_smoke import Node


def stopped(port):
    with socket.socket() as client:
        client.settimeout(.3)
        return client.connect_ex(("127.0.0.1", port)) != 0


def crash(node):
    # Only terminate a child created by this fixture. Never search by PID/name.
    assert node.proc.is_alive() and node.proc in multiprocessing.active_children()
    node.proc.terminate()
    node.proc.join(5)
    assert not node.proc.is_alive()
    node.channel.close()


def pair(host, guest, remember=True):
    if host.call()["host"] is None:
        host.call("listen", ip="127.0.0.1", port=0, reopen=True)
    else:
        host.call("renew_invite")
    invite = host.call()["host"]["invite"]
    sid = guest.call("join", code=invite, remember=remember)["session"]
    host.wait(guest, "pending")
    host.call("decide", id=guest.id, session=sid, choice="trust" if remember else "once")
    assert guest.wait(host, "ready")["permanent"] == remember
    return sid


def crash_test(root, side, expire=False):
    ctx = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-robust-h-") as h, \
            tempfile.TemporaryDirectory(prefix="gl-robust-g-") as g, \
            tempfile.TemporaryDirectory(prefix="gl-robust-c-") as c:
        host = Node(ctx, h, root)
        guest = other = None
        try:
            guest = Node(ctx, g, root)
            sid = pair(host, guest)
            victim, survivor = (guest, host) if side == "guest" else (host, guest)
            # An unrelated incoming session on the survivor stays up throughout.
            other = Node(ctx, c, root)
            other_sid = pair(survivor, other, remember=False)
            untouched = survivor.cli("map", other.id, other_sid)
            survivor_map = survivor.cli("map", victim.id, sid)
            victim_map = victim.cli("map", survivor.id, sid)
            now = time.monotonic()
            crash(victim)
            invoke(root, victim.folder, "devices", error="app_not_running")
            assert stopped(victim_map["port"])
            recovery = survivor.wait(victim, "recovering")
            detected = time.monotonic() - now
            assert recovery["board"]["mapping_id"] == survivor_map["mapping_id"]
            assert 0 < recovery["remaining_seconds"] <= 35
            invoke(root, survivor.folder, "map", victim.id, sid, error="not_ready")
            invoke(root, survivor.folder, "signal", victim.id, sid, "finished", error="not_ready")
            if expire:
                while time.monotonic()-now < 42:
                    check = survivor.cli("status", victim.id, "--session", sid)
                    if check["phase"] == "failed":
                        assert check["board"] is None and stopped(survivor_map["port"])
                        break
                    assert check["phase"] == "recovering"
                    time.sleep(.4)
                else:
                    raise AssertionError("missed hard recovery deadline")
            elapsed = time.monotonic()-now
            original = victim.id
            victim.start()
            assert victim.id == original
            if side == "host":
                assert not host.call()["host"]["offering"]
                if not expire:
                    guest.wait(host, "closed")
            resumed = guest.cli("reconnect", host.id, "--wait-ready", "7")
            assert resumed["ready"] and resumed["trusted"] and resumed["session"] != sid
            assert host.wait(guest, "ready")["session"] == resumed["session"]
            assert stopped(survivor_map["port"])
            invoke(root, survivor.folder, "disconnect", victim.id, sid, error="stale_session")
            keep = survivor.cli("status", other.id, "--session", other_sid)
            assert keep["ready"] and keep["board"]["mapping_id"] == untouched["mapping_id"]
            original_port = str(survivor_map["port"])
            new_map = survivor.cli("map", victim.id, resumed["session"], original_port)
            invoke(root, survivor.folder, "unmap", victim.id, sid, original_port,
                   "--mapping-id", survivor_map["mapping_id"], error="stale_session")
            assert survivor.cli("status", victim.id)["board"]["mapping_id"] == new_map["mapping_id"]
            host.call("revoke", id=guest.id)
            assert guest.wait(host, "revoked")["board"] is None
            assert stopped(new_map["port"])
            assert survivor.cli("status", other.id)["ready"]
            print(json.dumps(dict(ok=True, crash=side, platform=sys.platform, expiry=expire,
                                  detected_ms=round(detected*1000), down_ms=round(elapsed*1000),
                                  identity_restored=True, repeat_approvals=0, other_session_preserved=True,
                                  stale_cleanup_blocked=True, revoked_port_released=True)), flush=True)
        finally:
            if other is not None:
                other.close()
            if guest is not None:
                guest.close()
            host.close()


def write_failure(root):
    ctx = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-write-h-") as h, \
            tempfile.TemporaryDirectory(prefix="gl-write-g-") as g:
        host = Node(ctx, h, root)
        guest = None
        try:
            guest = Node(ctx, g, root)
            sid = pair(host, guest)
            port = host.cli("map", guest.id, sid)["port"]
            path = Path(h) / "identity.bin"
            saved = Path(h) / "pre-test.bin"
            path.rename(saved)
            path.mkdir()
            try:
                host.call("revoke", id=guest.id)
            except RuntimeError as error:
                assert "重试撤销" in str(error)
            else:
                raise AssertionError("revocation reported durable when write failed")
            blocked = host.cli("status", guest.id)
            assert blocked["revocation_pending"] and not blocked["trusted"] and blocked["phase"] == "revoked"
            assert blocked["board"] is None and stopped(port)
            assert host.cli("devices")["devices"][0]["next"] == "retry_revocation"
            invoke(root, h, "reconnect", guest.id, error="revocation_pending")
            assert guest.wait(host, "revoked")["board"] is None
            path.rmdir()
            saved.rename(path)
            host.call("revoke", id=guest.id)
            host.close()
            host.start()
            assert not host.call()["peers"] and host.call()["host"] is None
            print(json.dumps(dict(ok=True, platform=sys.platform, revocation_write_failed=True,
                                  revoked_immediately=True, retry_saved=True,
                                  removed_after_restart=True)), flush=True)
        finally:
            if guest is not None:
                guest.close()
            host.close()


def profile_and_port(root):
    ctx = multiprocessing.get_context("spawn")
    with tempfile.TemporaryDirectory(prefix="gl-profile-") as d:
        path = Path(d)
        node = Node(ctx, d, root)
        try:
            original = node.id
            try:
                duplicate = Node(ctx, d, root)
            except RuntimeError as exc:
                assert "已有 GeodomLink" in str(exc)
            else:
                duplicate.close()
                raise AssertionError("two cores used the same profile")
            assert node.call()["id"] == original
            with socket.socket() as busy:
                busy.bind(("127.0.0.1", 0))
                busy.listen()
                try:
                    node.call("listen", ip="127.0.0.1", port=busy.getsockname()[1])
                except RuntimeError as exc:
                    assert "端口" in str(exc)
                else:
                    raise AssertionError("occupied port reported usable")
                assert node.call()["host"] is None
                node.call("listen", ip="127.0.0.1", port=0)
                assert node.call()["host"]["offering"]
            (path / "running.bin").write_bytes(b"incomplete test control record")
            invoke(root, d, "status", error="control_unavailable")
            assert node.call()["id"] == original
            node.close()
            node.start()
            assert node.cli("status")["id"] == original
        finally:
            node.close()
        identity = path / "identity.bin"
        identity.write_bytes(b"incomplete test identity")
        try:
            invalid = Node(ctx, d, root)
        except RuntimeError:
            pass
        else:
            invalid.close()
            raise AssertionError("corruption silently replaced identity")
        assert identity.read_bytes() == b"incomplete test identity"
        assert not (path / "running.bin").exists()
        print(json.dumps(dict(ok=True, platform=sys.platform, duplicate_rejected=True, port_retry=True,
                              local_control_recovered=True, corrupt_identity_preserved=True)), flush=True)


if __name__ == "__main__":
    package = Path(sys.argv[1]).resolve(strict=True)
    profile_and_port(package)
    write_failure(package)
    crash_test(package, "guest")
    crash_test(package, "host")
    if "--expiry" in sys.argv[2:]:
        crash_test(package, "host", expire=True)
