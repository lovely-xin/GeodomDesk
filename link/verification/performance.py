"""Compare installed release bundles with real temporary peers on loopback.

Run with the older bundle first. Versions see the same profile, never the
operator's directory. The timing includes a Python pipe, FFI and JSON decode.
"""
import argparse
from contextlib import contextmanager
import json
import multiprocessing
from pathlib import Path
import statistics
import tempfile
import time

from pair_smoke import Node
from resilience import pair


@contextmanager
def node(folder, root):
    instance = Node(multiprocessing.get_context("spawn"), folder, root)
    try:
        yield instance
    finally:
        instance.close()


def populate(folder, root, count):
    with node(folder, root) as directory:
        for i in range(count):
            with tempfile.TemporaryDirectory(prefix="gl-perf-peer-") as place, node(place, root) as peer:
                peer.call("rename", name=f"协作节点 {i:03}")
                sid = pair(peer, directory)
                directory.call("disconnect", id=peer.id, session=sid)
                peer.wait(directory, "closed")
        assert len(directory.call()["peers"]) == count


def measure(read, samples):
    last = read()
    sizes = len(json.dumps(last, ensure_ascii=False, separators=(",", ":")).encode())
    timings = []
    for _ in range(5):
        start = time.perf_counter_ns()
        for _ in range(samples):
            read()
        timings.append((time.perf_counter_ns() - start) / (1000 * samples))
    return dict(median_us=round(statistics.median(timings), 1), reply_bytes=sizes)


def run(root, folder, count, samples):
    with node(folder, root) as endpoint:
        snap = endpoint.call()
        assert len(snap["peers"]) == count and not snap["links"]
        revision = snap.get("revision")

        def poll():
            if revision is None:
                result = endpoint.call()
                assert len(result["peers"]) == count
            else:
                result = endpoint.call("poll", revision=revision)
                assert result.get("unchanged") and result["revision"] == revision
            return result

        def devices():
            result = endpoint.call("devices", query="", online=False, limit=12)
            assert result["total"] == count and len(result["devices"]) == min(count, 12)
            return result

        return dict(version=snap["version"], devices=count, samples_per_batch=samples,
                    idle_poll=measure(poll, samples), first_page=measure(devices, samples))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundles", nargs="+", type=Path)
    parser.add_argument("--devices", type=int, default=32)
    parser.add_argument("--samples", type=int, default=80)
    opts = parser.parse_args()
    if not 0 <= opts.devices <= 128 or not 1 <= opts.samples <= 1000:
        parser.error("expected 0–128 devices and 1–1000 samples")
    bundles = [p.resolve(strict=True) for p in opts.bundles]
    with tempfile.TemporaryDirectory(prefix="gl-perf-") as tmp:
        if opts.devices:
            populate(tmp, bundles[0], opts.devices)
        for bundle in bundles:
            print(json.dumps(run(bundle, tmp, opts.devices, opts.samples)), flush=True)
