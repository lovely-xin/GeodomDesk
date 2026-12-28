"""Exercise the local interactive console on two private Linux pseudo-terminals.

The fixture uses throwaway identities, no shell, and 127.0.0.1 only. Never
print prompts, invitations, service URLs or the raw console transcript.
"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import termios
import time

from agent_smoke import invoke


@contextmanager
def console(root, directory):
    master, slave = pty.openpty()
    try:
        attrs = termios.tcgetattr(slave)
        attrs[3] &= ~termios.ECHO
        termios.tcsetattr(slave, termios.TCSANOW, attrs)
        env = dict(os.environ, GEODOMLINK_HOME=directory)
        process = subprocess.Popen([str(root / "geodomlink-cli"), "console"],
                                   stdin=slave, stdout=slave, stderr=slave, env=env)
        marker = b"GeodomLink > "

        def exchange(line=None):
            if line:
                data = (line + "\n").encode()
                assert os.write(master, data) == len(data)
            deadline = time.monotonic() + 10
            reply = bytearray()
            while not reply.endswith(marker):
                if (time.monotonic() >= deadline or process.poll() is not None
                        or len(reply) > 65536):
                    raise RuntimeError("console did not reach its next prompt")
                if select.select([master], [], [], .15)[0]:
                    reply.extend(os.read(master, 4096))
            return reply[:-len(marker)].decode().strip()

        try:
            assert "--trusted-only" in exchange()
            yield exchange
            os.write(master, b"quit\n")
            assert process.wait(timeout=8) == 0
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
    finally:
        os.close(master)
        os.close(slave)
    assert not (Path(directory) / "running.bin").exists()


def run(root):
    with tempfile.TemporaryDirectory(prefix="gl-tty-host-") as host, \
            tempfile.TemporaryDirectory(prefix="gl-tty-peer-") as peer:
        def here(op="status", *args):
            return invoke(root, host, op, *args)

        def there(op="status", *args):
            return invoke(root, peer, op, *args)

        def wait_pending():
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                for link in here()["links"]:
                    if link["phase"] == "pending":
                        return link
                time.sleep(.025)
            raise AssertionError("pending session missing")

        with console(root, host) as a, console(root, peer) as b:
            assert "wait-signal" in a("help")
            assert json.loads(a("rename 现场 A"))["ok"]
            primary = here()["id"]
            secondary = there()["id"].upper()
            prefix = secondary[:4] + " " + secondary[4:12]
            assert here()["name"] == "现场 A"
            assert a("listen 127.0.0.1 0 --remember").startswith("GL1.")
            assert json.loads(a("cancel-invite"))["ok"]
            assert not here()["host"]["offering"]
            original = here()["host"]["addr"]
            assert json.loads(b("join --once " + a("invite")))["ok"]
            once = wait_pending()
            assert not once["requested"]
            assert json.loads(a("once " + prefix))["ok"]
            ready = there("status", primary, "--wait-ready", "5")
            assert not ready["trusted"] and not ready["permanent"]
            assert there("disconnect", primary, ready["session"])["ok"]
            assert not there()["peers"] and not here()["peers"]
            assert json.loads(b("join " + a("invite")))["ok"]
            assert wait_pending()["requested"]
            assert json.loads(a("trust " + prefix))["ok"]
            assert there("status", primary, "--wait-ready", "5")["trusted"]
        with console(root, host) as a, console(root, peer) as b:
            assert here()["host"] == {"addr": original, "offering": False}
            assert json.loads(a("pause"))["ok"]
            addr = a("listen 127.0.0.1 " + original.split(":")[1] + " --trusted-only")
            assert original in addr and "GL1." not in addr
            assert there("reconnect", primary, "--wait-ready", "5")["ready"]
            # The other console may receive a revocation without issuing a
            # command. Its next quit must not silently discard a failed save.
            profile = Path(peer) / "identity.bin"
            backup = Path(peer) / "saved.bin"
            profile.rename(backup)
            profile.mkdir()
            assert json.loads(a("revoke " + secondary))["ok"]
            assert not here()["peers"]
            deadline = time.monotonic() + 6
            while not there("status", primary)["revocation_pending"]:
                assert time.monotonic() < deadline, "missing pending revocation"
                time.sleep(.05)
            warning = json.loads(b("quit"))
            assert warning["code"] == "revocation_pending" and warning["next"] == "retry_revocation"
            profile.rmdir()
            backup.rename(profile)
            assert json.loads(b("revoke " + primary))["ok"]
        with console(root, peer):
            assert not there()["peers"]
        print(json.dumps(dict(ok=True, interactive=True, once=True, trusted_only=True,
                              invitation_cancelled=True, reopen=True, revoked=True,
                              unsaved_exit_blocked=True)))


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
