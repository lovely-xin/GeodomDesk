#!/usr/bin/env python3
"""Archive the source and generated bindings corresponding to a release."""

import argparse
from pathlib import Path
import subprocess
import tarfile


GENERATED = (
    "src/bridge_generated.rs",
    "src/bridge_generated.io.rs",
    "flutter/lib/generated_bridge.dart",
    "flutter/lib/generated_bridge.freezed.dart",
    "flutter/macos/Runner/bridge_generated.h",
    "geodomdesk-build-config.json",
)


def archive(source, output):
    source = source.resolve()
    root = source.parent
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", source.name, "shared", "distribution",
         ".github/workflows", ".gitattributes", "README.md", "LICENSE",
         "CHANGELOG.md", "USER_GUIDE.md", "docs", "skills"],
        cwd=root,
    ).split(b"\0")
    paths = {root / name.decode() for name in tracked if name}
    if source / "Cargo.toml" not in paths:
        raise ValueError("The client source must be tracked by the GeodomDesk repository")
    for name in GENERATED:
        path = source / name
        if not path.is_file():
            raise ValueError(f"Missing generated build file: {name}")
        paths.add(path)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(output, "w:gz") as tar:
        for path in sorted(paths):
            if not path.resolve().is_relative_to(root) or not path.is_file():
                raise ValueError(f"Invalid source archive entry: {path.relative_to(root)}")
            tar.add(path, arcname=str(Path("geodomdesk-client") / path.relative_to(root)), recursive=False)
    print(f"Corresponding source archived to {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    archive(args.source, args.output)
