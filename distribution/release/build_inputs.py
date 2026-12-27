"""Read and record the version and commit used by a GeodomDesk build."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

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
    """Reject rollback, allowing the uploader to verify equal-revision retries."""
    published_version = published["tag_name"]
    if version_tuple(version) < version_tuple(published_version):
        raise ValueError(f"The release channel already serves {published_version}")
    if published_version == version:
        prefix = re.escape(f"geodomdesk-{version}-r")
        for asset in published.get("assets", []):
            match = re.match(prefix + r"([1-9][0-9]*)-", asset["name"])
            if match and int(match[1]) > build_number:
                raise ValueError(f"The release channel already serves revision {match[1]}")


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
    pubspec = (args.source / 'flutter/pubspec.yaml').read_text(encoding='utf-8')
    if not re.search(r'(?m)^version:\s*' + re.escape(version) + r'(?:\+[0-9]+)?$', pubspec):
        raise ValueError('Flutter and Rust client versions differ')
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
