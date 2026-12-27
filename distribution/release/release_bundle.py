#!/usr/bin/env python3
"""Write the release contract consumed by the native release/update publisher."""
import argparse
import json
import os
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from release.channel import (
    TARGETS,
    extract_changelog_section,
    file_name,
    make_release_id,
    require_password_free_config,
    sha256,
    stable_json,
    version_tuple,
)


def bundle(version, repository, windows, ubuntu, android, source_archive, output, build_config,
           changelog_file=None, compare_configs=()):
    version_tuple(version)
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("Expected the GitHub owner/repository")
    cfg = json.loads(build_config.read_text())
    for path in compare_configs:
        if stable_json(json.loads(path.read_bytes())) != stable_json(cfg):
            raise ValueError("Platform build configurations differ")
    if compare_configs:
        channel = json.loads((ROOT / "config/client-channel.json").read_bytes())
        if stable_json({k: cfg.get(k) for k in channel}) != stable_json(channel):
            raise ValueError("Build identity differs from the checked-out channel")
    expected_build = os.environ.get("BUILD_NUMBER")
    if compare_configs and expected_build and str(cfg["build_number"]) != expected_build:
        raise ValueError("The recorded build number differs from the plan")
    require_password_free_config(cfg)
    if cfg["app"] != "GeodomDesk" or cfg["version"] != version:
        raise ValueError("Build must use the GeodomDesk source version")
    release_id = make_release_id(version, cfg["build_number"])
    if cfg["release_id"] != release_id:
        raise ValueError("Build revision mismatch")
    commit = cfg["source_commit"]
    if not re.fullmatch(r"[a-f0-9]{40}", commit) or os.environ.get("GITHUB_SHA", commit) != commit:
        raise ValueError("Release artifacts were built from a different source commit")
    output.mkdir(parents=True, exist_ok=True)
    artifacts = []
    payloads = list(zip((windows, ubuntu, android), TARGETS))
    for payload, (platform, arch, fmt) in payloads:
        name = file_name(release_id, platform, fmt)
        if not 1000000 <= payload.stat().st_size <= 512 * 1024 * 1024:
            raise ValueError("Unexpected build artifact size")
        destination = output / name
        if destination.resolve() != payload.resolve():
            shutil.copyfile(payload, destination)
        artifacts.append(
            {
                "platform": platform,
                "arch": arch,
                "format": fmt,
                "file_name": name,
                "size": destination.stat().st_size,
                "sha256": sha256(destination),
            }
        )
    source_name = f"geodomdesk-{release_id}-source.tar.gz"
    if not 0 < source_archive.stat().st_size <= 512 * 1024 * 1024:
        raise ValueError("Unexpected source archive size")
    destination = output / source_name
    if source_archive.resolve() != destination.resolve():
        shutil.copyfile(source_archive, destination)
    descriptor = {
        **cfg,
        # Schema v1 publishers read the source revision from upstream_commit.
        "upstream_commit": commit,
        "customization_commit": commit,
        "schema_version": 1,
        "repository": repository,
        "artifacts": artifacts,
        "source": {
            "file_name": source_name,
            "size": destination.stat().st_size,
            "sha256": sha256(destination),
        },
    }
    if changelog_file is not None and changelog_file.is_file():
        changelog = extract_changelog_section(
            changelog_file.read_text(encoding="utf-8"), version, release_id=release_id
        )
        if changelog:
            descriptor["changelog"] = changelog
    (output / "geodomdesk-build.json").write_bytes(stable_json(descriptor))
    print("Release assets ready in " + str(output))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ["version", "repository"]:
        parser.add_argument("--" + arg, required=True)
    for arg in ["windows", "ubuntu", "android", "source-archive", "output", "build-config"]:
        parser.add_argument("--" + arg, required=True, type=Path)
    parser.add_argument("--changelog-file", type=Path)
    parser.add_argument("--compare-config", nargs=2, type=Path, default=[])
    args = parser.parse_args()
    bundle(
        args.version,
        args.repository,
        args.windows,
        args.ubuntu,
        args.android,
        args.source_archive,
        args.output,
        args.build_config,
        args.changelog_file,
        args.compare_config,
    )
