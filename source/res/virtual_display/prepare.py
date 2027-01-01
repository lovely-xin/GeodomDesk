"""Stage the pinned Virtual Display Driver x64 files for a Windows release."""
import argparse
import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zipfile


URL = ("https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/"
       "26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip")
SIZE = 189381
SHA256 = "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066"
# Upstream LICENSE at baae153a41ab5f2fae47a29268456116ecc12599.
LICENSE = Path(__file__).resolve().with_name("LICENSE.txt")
LICENSE_SHA256 = "c2285c867ddc9b88f43b4f8fa2c77a9eec66207166c1217b37353a2ccd62ac03"
MANIFEST = LICENSE.with_name("files.sha256")
CATALOG = "MttVDD.cat"
MEMBERS = ("MttVDD.inf", "MttVDD.dll")


def find_signtool():
    tool = shutil.which("signtool.exe")
    if tool:
        return Path(tool).resolve()
    tools = []
    for key in ("ProgramFiles(x86)", "ProgramFiles"):
        if root := os.environ.get(key):
            for path in (Path(root) / "Windows Kits/10/bin").glob("*/x64/signtool.exe"):
                version = path.parent.parent.name.split(".")
                if path.is_file() and all(part.isdecimal() for part in version):
                    tools.append((tuple(map(int, version)), path))
    if not tools:
        raise FileNotFoundError("Install SignTool from the Windows SDK or add it to PATH")
    return max(tools)[1]


def verify_catalog(directory):
    verify = [find_signtool(), "verify", "/pa"]
    subprocess.run([*verify, CATALOG], cwd=directory, check=True, timeout=60)
    for name in MEMBERS:
        subprocess.run([*verify, "/c", CATALOG, name], cwd=directory, check=True, timeout=60)


def prepare(release, archive=None):
    release = release.resolve(strict=True)
    destination = release / "virtual_display"
    if destination == LICENSE.parent:
        raise ValueError("The resource directory is not a release directory")
    if destination.is_symlink() or destination.resolve() != destination:
        raise ValueError("Refusing a linked virtual_display directory")
    if destination.exists():
        # Retire our own files before verification. Reject unexpected content.
        for name in (*MEMBERS, CATALOG, LICENSE.name):
            (destination / name).unlink(missing_ok=True)
        destination.rmdir()

    if sys.platform != "win32" and archive is None:
        raise ValueError("Use --archive for offline verification outside Windows")
    with (archive.open("rb") if archive else urllib.request.urlopen(URL, timeout=60)) as stream:
        data = stream.read(SIZE + 1)
    if len(data) != SIZE or hashlib.sha256(data).hexdigest() != SHA256:
        raise ValueError("Virtual Display Driver archive size or SHA-256 mismatch")
    license_data = LICENSE.read_bytes()
    if hashlib.sha256(license_data).hexdigest() != LICENSE_SHA256:
        raise ValueError("Virtual Display Driver license SHA-256 mismatch")

    with zipfile.ZipFile(io.BytesIO(data)) as package:
        files = {name: package.read(name) for name in (CATALOG, *MEMBERS)}
    # stage() in mttvdd.rs embeds this same manifest in the host executable.
    checksums = "".join(f"{hashlib.sha256(files[name]).hexdigest()}  {name}\n"
                        for name in sorted(files))
    if MANIFEST.read_bytes().replace(b"\r\n", b"\n") != checksums.encode("ascii"):
        raise ValueError("Virtual Display Driver files.sha256 does not match the pinned archive")

    # Keep partial or unverified files outside the application bundle.
    with tempfile.TemporaryDirectory(dir=release.parent) as tmp:
        payload = Path(tmp) / "virtual_display"
        payload.mkdir()
        for name, content in files.items():
            (payload / name).write_bytes(content)
        (payload / LICENSE.name).write_bytes(license_data)
        if sys.platform == "win32":
            verify_catalog(payload)
        payload.rename(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path, help="Existing Windows application Release directory")
    parser.add_argument("--archive", type=Path, help="Use a local pinned driver ZIP without downloading")
    args = parser.parse_args()
    prepare(args.release, args.archive)
    print("Virtual Display Driver x64 staged with catalog verification." if sys.platform == "win32"
          else "Offline hashes verified. Windows catalog verification still required.")
