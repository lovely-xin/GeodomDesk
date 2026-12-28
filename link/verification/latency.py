"""Measure both signal directions and host close over actual local TLS sessions."""
import argparse
import json
from pathlib import Path
import statistics
import tempfile
import time

from performance import node
from resilience import stopped


def elapsed(start):
    return round((time.perf_counter() - start) * 1000, 1)


def wait_phase(endpoint, other, phase):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        rows = endpoint.call()["links"]
        if rows and rows[0]["id"] == other.id and rows[0]["phase"] == phase:
            return rows[0]
        time.sleep(.005)
    raise AssertionError(f"missing phase {phase}")


def signal(sender, receiver, session, value):
    start = time.perf_counter()
    sender.call("signal", id=receiver.id, session=session, value=value)
    while True:
        state = receiver.call()["links"][0]
        assert state["phase"] == "ready" and state["session"] == session
        if state["received"] == value:
            return elapsed(start)
        assert elapsed(start) < 6500, "signal not received"
        time.sleep(.005)


def run(host_bundle, guest_bundle, rounds):
    with tempfile.TemporaryDirectory(prefix="gl-push-h-") as h, \
         tempfile.TemporaryDirectory(prefix="gl-push-g-") as g, \
         node(h, host_bundle) as host, node(g, guest_bundle) as guest:
        versions = [endpoint.call()["version"] for endpoint in (host, guest)]
        host.call("listen", ip="127.0.0.1", port=0)
        invitation = host.call()["host"]["invite"]
        sid = guest.call("join", code=invitation, remember=True)["session"]
        wait_phase(host, guest, "pending")
        wait_phase(guest, host, "pending")
        start = time.perf_counter()
        host.call("decide", id=guest.id, session=sid, choice="trust")
        assert wait_phase(guest, host, "ready")["permanent"]
        approval = elapsed(start)
        host_ms, guest_ms = [], []
        for n in range(rounds):
            value = ("need_help", "finished")[n % 2]
            # A guest update leaves the host replying just before its next local change.
            guest_ms.append(signal(guest, host, sid, value))
            host_ms.append(signal(host, guest, sid, value))
        port = guest.call("map", id=host.id, session=sid, port=0)["port"]
        start = time.perf_counter()
        host.close()
        after_close = elapsed(start)
        assert wait_phase(guest, host, "closed")["board"] is None and stopped(port)
        return dict(ok=True, host=versions[0], guest=versions[1], approval_ms=approval,
                    rounds=rounds, host_signal_ms=host_ms, guest_signal_ms=guest_ms,
                    host_median_ms=round(statistics.median(host_ms), 1),
                    guest_median_ms=round(statistics.median(guest_ms), 1),
                    host_exit_ms=after_close, port_released=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("guest", type=Path, nargs="?")
    parser.add_argument("--rounds", type=int, default=6)
    args = parser.parse_args()
    if not 2 <= args.rounds <= 100:
        parser.error("--rounds must be 2–100")
    print(json.dumps(run(args.host.resolve(strict=True),
                         (args.guest or args.host).resolve(strict=True), args.rounds)))
