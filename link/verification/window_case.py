"""Same isolated identity, startup and shutdown assertions for both desktops."""
import argparse
from contextlib import contextmanager, ExitStack
import json
import multiprocessing
import os
import tempfile
from pathlib import Path
import time

from agent_smoke import invoke
from pair_smoke import Node
from resilience import pair, stopped


@contextmanager
def workspace(root, paired):
    with ExitStack() as stack:
        profile = stack.enter_context(tempfile.TemporaryDirectory(prefix="gl-window-"))
        peer = owner = None
        if paired:
            ctx = multiprocessing.get_context("spawn")
            folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gl-window-peer-"))
            peer = Node(ctx, folder, root)
            stack.callback(peer.close)
            owner = Node(ctx, profile, root)
            try:
                owner.call("rename", name="本机工作站")
                peer.call("rename", name="现场工作站")
                pair(owner, peer)
            finally:
                owner.close()
            peer.wait(owner, "closed")
        yield WindowCase(root, profile, owner, peer)


class WindowCase:
    def __init__(self, root, profile, owner, peer):
        self.root, self.profile = root, profile
        self.owner, self.peer = owner, peer
        self.env = dict(os.environ, GEODOMLINK_HOME=profile, HOSTNAME="本机工作站", COMPUTERNAME="本机工作站")
        self.marker = Path(profile) / "running.bin"
        self.port = None

    def ready(self, settle):
        def status():
            return invoke(self.root, self.profile, "status")

        info = status()
        assert not info["links"] and info["capabilities"]["terminal"] is False
        if self.peer is None:
            assert not info["host"]
            return
        deadline = time.monotonic() + 8
        while not info["host"] and time.monotonic() < deadline:
            time.sleep(.1)
            info = status()
        assert info["id"] == self.owner.id and not info["host"]["offering"]
        live = self.peer.cli("reconnect", self.owner.id, "--wait-ready", "8")
        assert live["ready"] and live["trusted"] and not live["reused"]
        self.peer.cli("signal", self.owner.id, live["session"], "need_help")
        self.port = self.peer.cli("map", self.owner.id, live["session"])["port"]
        deadline = time.monotonic() + 8
        while status()["links"][0]["received"] != "need_help":
            assert time.monotonic() < deadline, "did not receive signal"
            time.sleep(.08)
        time.sleep(settle)

    def exited(self, start, width, height, settle, close_requests=1):
        elapsed = round((time.monotonic() - start)*1000)
        assert not self.marker.exists(), "stale control endpoint after exit"
        invoke(self.root, self.profile, "status", error="app_not_running")
        if self.peer is not None:
            assert self.peer.wait(self.owner, "closed")["board"] is None
            assert stopped(self.port), "peer still accepting on old port"
        print(json.dumps(dict(ok=True, size=[width, height], connected=self.peer is not None,
                              exit_ms=elapsed, gui_cli_same_profile=True, close_requests=close_requests,
                              settle_ms=round(settle*1000) if self.peer is not None else None,
                              control_endpoint_removed=True,
                              peer_mapping_released=True if self.peer is not None else None)), flush=True)


def exercise(run, description, screenshots=False):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("root", type=Path)
    if screenshots:
        parser.add_argument("image", nargs="?")
    parser.add_argument("--paired", action="store_true")
    parser.add_argument("--repeat", type=int, default=1)
    args = parser.parse_args()
    if not 1 <= args.repeat <= 100:
        parser.error("--repeat must be between 1 and 100")
    root = args.root.resolve(strict=True)
    # Vary closing relative to initial rendering, UI polls and heartbeats.
    delays = (1.35, .01, .25, .61, .89, 1.12, 1.6, 1.78, 2)
    for i in range(args.repeat):
        with workspace(root, args.paired) as case:
            extra = dict(image=args.image if i == 0 else None) if screenshots else {}
            run(case, delays[i % len(delays)], **extra)
