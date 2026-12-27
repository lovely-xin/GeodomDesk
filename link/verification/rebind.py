"""Repeated revoke and immediate port reuse. Temporary local identities only."""
import argparse
from contextlib import ExitStack
import json
import multiprocessing
from pathlib import Path
import socket
import sys
import tempfile

from agent_smoke import invoke
from pair_smoke import Node
from resilience import pair


def test(root, rounds):
    with ExitStack() as cleanup:
        def node():
            folder = cleanup.enter_context(tempfile.TemporaryDirectory(prefix="gl-rebind-"))
            local = Node(multiprocessing.get_context("spawn"), folder, root)
            cleanup.callback(local.close)
            return local

        host, guest = node(), node()
        ports = [0, 0]
        previous = None
        old_maps = set()
        sides = [(host, guest), (guest, host)]
        for i in range(rounds):
            sid = pair(host, guest)
            assert previous != sid
            for index, (local, remote) in enumerate(sides):
                record = local.cli("map", remote.id, sid, str(ports[index]))
                assert not record["reused"] and record["mapping_id"] not in old_maps
                old_maps.add(record["mapping_id"])
                if previous is not None:
                    assert record["port"] == ports[index]
                    invoke(root, local.folder, "disconnect", remote.id, previous, error="stale_session")
                    assert local.cli("status", remote.id)["board"]["mapping_id"] == record["mapping_id"]
                ports[index] = record["port"]
            initiator, peer = sides[i % 2]
            initiator.call("revoke", id=peer.id)
            # Do not yield, wait or retry between a successful revocation and
            # a fresh listener taking the exact port on either endpoint.
            with socket.socket() as own:
                own.bind(("127.0.0.1", ports[i % 2]))
                own.listen()
                assert peer.wait(initiator, "revoked")["board"] is None
                with socket.socket() as other:
                    other.bind(("127.0.0.1", ports[1 - i % 2]))
                    other.listen()
            assert not host.call()["peers"] and not guest.call()["peers"]
            previous = sid

        print(json.dumps(dict(ok=True, platform=sys.platform, rounds=rounds,
                              immediate_rebinds=len(old_maps), rejected_stale_calls=2*(rounds-1))))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--rounds", type=int, default=12)
    args = parser.parse_args()
    if not 2 <= args.rounds <= 100:
        parser.error("--rounds must be between 2 and 100")
    test(args.root.resolve(strict=True), args.rounds)
