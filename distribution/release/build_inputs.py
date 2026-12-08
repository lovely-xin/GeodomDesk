"""Read and record the version and commit used by a GeodomDesk build."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import urllib.error
import urllib.request

from release.channel import make_release_id, require_password_free_config, version_tuple


DISTRIBUTION = Path(__file__).resolve().parents[1]
CONFIG_NAME = "geodomdesk-build-config.json"


def source_version(source):
    manifest = (source / "Cargo.toml").read_text(encoding="utf-8")
    package = re.search(r"(?ms)^\[package\]\s*(.*?)(?=^\[|\Z)", manifest)
    match = re.search(r'^version\s*=\s*"([^"]+)"', package[1], re.M) if package else None
    if not match:
        raise ValueError("Missing client version in source/Cargo.toml")
    version_tuple(match[1])
    return match[1]


def build_revision(run, offset, attempt):
    if run < 1 or offset < 0 or not 1 <= attempt < 100:
        raise ValueError("Invalid GitHub build revision")
    return (run + offset) * 100 + attempt


def stamp(source, build_number):
    version = source_version(source)
    release_id = make_release_id(version, build_number)
    commit = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=source, text=True
    ).strip()
    expected = os.environ.get("GITHUB_SHA", commit)
    if not re.fullmatch(r"[a-f0-9]{40}", commit) or expected != commit:
        raise ValueError("Build checkout does not match its requested commit")
    channel = json.loads((DISTRIBUTION / "config/client-channel.json").read_text(encoding="utf-8"))
    require_password_free_config(channel)
    build = dict(channel, version=version, build_number=build_number,
                 release_id=release_id, source_commit=commit)
    (source / CONFIG_NAME).write_text(json.dumps(build, indent=2) + "\n", encoding="utf-8")
    return release_id


def check_newer_release(published, version, build_number):
    published_version = published["tag_name"].removeprefix("v")
    if version_tuple(version) < version_tuple(published_version):
        raise ValueError(f"The release channel already serves {published['tag_name']}")
    if published_version == version:
        prefix = re.escape(f"geodomdesk-{version}-r")
        for asset in published.get("assets", []):
            match = re.fullmatch(prefix + r"([1-9][0-9]*)-windows-x64\.exe", asset["name"])
            if match and int(match[1]) >= build_number:
                raise ValueError(f"The release channel already serves revision {match[1]}")


def require_publishable_version(repository, version, build_number):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("Expected the GitHub owner/repository")
    headers = {"User-Agent": "GeodomDesk-Release", "Accept": "application/vnd.github+json"}
    if os.environ.get("GITHUB_TOKEN"):
        headers["Authorization"] = "Bearer " + os.environ["GITHUB_TOKEN"]
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repository}/releases/latest", headers=headers
    )
    try:
        with urllib.request.urlopen(request, timeout=40) as response:
            raw = response.read(2 * 1024 * 1024 + 1)
            if len(raw) > 2 * 1024 * 1024:
                raise ValueError("GitHub release response too large")
            published = json.loads(raw)
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return
        raise
    check_newer_release(published, version, build_number)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("plan", "stamp"))
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--build-number", type=int)
    args = parser.parse_args()
    if args.operation == "stamp":
        if args.build_number is None:
            parser.error("stamp requires --build-number")
        print(stamp(args.source.resolve(), args.build_number))
        return
    version = source_version(args.source)
    revision = build_revision(
        int(os.environ["GITHUB_RUN_NUMBER"]),
        int(os.environ.get("GEODOMDESK_BUILD_RUN_OFFSET", "0")),
        int(os.environ.get("GITHUB_RUN_ATTEMPT", "1")),
    )
    output = f"version={version}\nbuild_number={revision}\n"
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
            stream.write(output)
    else:
        sys.stdout.write(output)


if __name__ == "__main__":
    main()
