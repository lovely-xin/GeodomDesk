"""Restore the pinned Windows engine, or leave the ordinary engine build enabled."""

import argparse
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import zipfile
import zlib

from .native_cache import input_hash, windows_toolchain

WORKFLOW = ".github/workflows/build-client.yml"
BUNDLE = "flutter-windows-engine"
DLL = "flutter_windows.dll"
LIMITS = {DLL: 64 << 20, "revision": 128, "engine.json": 1024}
MAX_ARCHIVE = 64 << 20
# Optional inputs can be missing on older runners. A bad bundle must never skip GN.
MISS = (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError,
        zipfile.BadZipFile, EOFError, zlib.error, NotImplementedError)


def fingerprint(root, env, tools):
    if (env["RUNNER_OS"], env["RUNNER_ARCH"]) != ("Windows", "X64"):
        raise ValueError("Expected Windows x64")
    pins = {name: env[name] for name in (
        "FLUTTER_ENGINE_REV", "DEPOT_TOOLS_REV", "CLANG_REV")}
    # The engine commit and the SDK archive hash are shared with manual runs.
    # The reusable workflow contains the runner image, dependency setup and GN/Ninja flags.
    paths = [root / ".github/workflows/windows-engine.yml",
             root / "distribution/packaging/windows_flutter.ps1",
             *sorted((root / "distribution/windows/engine").glob("*.patch"))]
    return input_hash(root, ["windows-x64-v1", pins, tools], paths)


def github(path, timeout=10):
    # gh handles artifact redirects. Never print a signed URL or a response body.
    result = subprocess.run(
        ["gh", "api", "--hostname", "github.com",
         "repos/" + os.environ["GITHUB_REPOSITORY"] + "/actions/" + path],
        capture_output=True, check=True, timeout=timeout)
    return result.stdout


def trusted_run(artifact, name, repo_id, runs):
    if (artifact["name"] != name or artifact["expired"] is not False
            or not isinstance(artifact["id"], int) or artifact["id"] <= 0
            or not isinstance(artifact["expires_at"], str)
            or datetime.fromisoformat(artifact["expires_at"].replace("Z", "+00:00")) <= datetime.now(timezone.utc)
            or not 0 < artifact["size_in_bytes"] <= MAX_ARCHIVE
            or not re.fullmatch(r"sha256:[a-f0-9]{64}", artifact["digest"])):
        return False
    origin = artifact["workflow_run"]
    if (origin["repository_id"] != repo_id or origin["head_repository_id"] != repo_id
            or origin["head_branch"] != "main"
            or not re.fullmatch("[0-9a-f]{40}", origin["head_sha"])):
        return False
    run = runs.get(origin["id"])
    return (run is not None and run["head_sha"] == origin["head_sha"]
            and run["repository"]["id"] == run["head_repository"]["id"] == repo_id
            and run["head_branch"] == "main" and run["event"] == "push"
            and run["path"] in (WORKFLOW, WORKFLOW + "@main", WORKFLOW + "@refs/heads/main")
            and run["status"] == "completed" and run["conclusion"] == "success")


def download(artifact):
    data = github(f"artifacts/{int(artifact['id'])}/zip", timeout=45)
    if (len(data) != artifact["size_in_bytes"]
            or "sha256:" + hashlib.sha256(data).hexdigest() != artifact["digest"]):
        raise ValueError("Engine archive digest mismatch")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        if sorted(archive.namelist()) != sorted(LIMITS):
            raise ValueError("Unexpected engine archive entries")
        for entry in archive.infolist():
            if (entry.flag_bits & 1
                    or entry.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                    or stat.S_IFMT(entry.external_attr >> 16) not in (0, stat.S_IFREG)
                    or not 0 < entry.file_size <= LIMITS[entry.filename]):
                raise ValueError("Invalid engine archive entry")
        return {name: archive.read(name) for name in LIMITS}


def metadata(dll, revision, key):
    offset = int.from_bytes(dll[60:64], "little")
    if (not 64 <= len(dll) <= LIMITS[DLL] or dll[:2] != b"MZ"
            or dll[offset:offset + 6] != b"PE\0\0\x64\x86"
            or offset + 24 > len(dll)
            or not (struct.unpack_from("<H", dll, offset + 22)[0] & 0x2000)):
        raise ValueError("Expected an x64 DLL")
    return {"inputs": key, "revision": revision, "sha256": hashlib.sha256(dll).hexdigest()}


def verify(files, revision, key):
    expected = metadata(files[DLL], revision, key)
    if (files["revision"].strip() != revision.encode("ascii")
            or json.loads(files["engine.json"]) != expected):
        raise ValueError("Engine inputs or DLL digest mismatch")
    return expected["sha256"]


def local_files(bundle):
    if sorted(p.name for p in bundle.iterdir()) != sorted(LIMITS):
        raise ValueError("Unexpected cached files")
    files = {}
    for name, limit in LIMITS.items():
        path = bundle / name
        if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= limit:
            raise ValueError("Invalid cached file")
        files[name] = path.read_bytes()
    return files


def restore(bundle, key, revision):
    if bundle.exists():
        if key and os.environ.get("CACHE_HIT") == "true":
            try:
                verify(local_files(bundle), revision, key)
                return "cache"
            except MISS:
                print("Discarding incomplete or inconsistent engine cache.")
        # The compiler must start with an empty output path even after a partial restore.
        bundle.rename(bundle.with_name("rejected-engine-bundle"))
    if not key:
        return "build"
    name = f"{BUNDLE}-{key}"
    try:
        repo_id = int(os.environ["GITHUB_REPOSITORY_ID"])
        candidates = json.loads(github(f"artifacts?name={name}&per_page=100"))["artifacts"]
        if not isinstance(candidates, list) or not candidates:
            return "build"
        history = github(f"workflows/{Path(WORKFLOW).name}/runs?branch=main&event=push"
                         "&status=success&per_page=100&exclude_pull_requests=true")
        runs = {run["id"]: run for run in json.loads(history)["workflow_runs"]
                if isinstance(run, dict) and "id" in run}
    except MISS:
        print("Engine artifact index unavailable.")
        return "build"

    attempts = 0
    for item in candidates:
        try:
            if not trusted_run(item, name, repo_id, runs):
                continue
            if attempts == 3:
                break
            attempts += 1
            files = download(item)
            verify(files, revision, key)
        except MISS:
            print("Skipping unavailable or invalid main engine artifact.")
            continue
        bundle.mkdir()
        for filename, content in files.items():
            (bundle / filename).write_bytes(content)
        print(f"Verified engine from main run {item['workflow_run']['id']}, artifact {item['id']}.")
        return "artifact"
    return "build"


def output(name, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
        print(f"{name}={value}", file=stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("key", "restore", "verify"))
    args = parser.parse_args()
    if args.operation == "key":
        try:
            key = fingerprint(Path(__file__).resolve().parents[2], os.environ, windows_toolchain())
        except MISS:
            print("Cannot identify Windows toolchain. Building for this run only.")
            key = ""
        output("key", key)
        output("name", f"{BUNDLE}-{key}" if key else BUNDLE)
        return

    bundle = Path(os.environ["RUNNER_TEMP"]) / "engine-bundle"
    key = os.environ["ENGINE_KEY"]
    revision = os.environ["FLUTTER_ENGINE_REV"]
    if args.operation == "restore":
        source = restore(bundle, key, revision)
        output("source", source)
        print(f"Windows engine source: {source}")
        return
    if os.environ["ENGINE_SOURCE"] == "build":
        record = metadata((bundle / DLL).read_bytes(), revision, key)
        (bundle / "engine.json").write_text(json.dumps(record) + "\n", encoding="utf-8")
    digest = verify(local_files(bundle), revision, key)
    output("sha256", digest)
    print(f"Windows engine {revision} SHA256 {digest}")


if __name__ == "__main__":
    main()
