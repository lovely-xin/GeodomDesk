"""Resolve the validation platforms for Desk and Link before expensive builds."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess


def windows_only(product, paths):
    """Shared runner edits require both Windows checks, never a cross-platform release."""
    shared = ("shared/windows/", "distribution/packaging/windows_flutter.ps1")
    own = (
        ("source/", "distribution/", ".github/workflows/build-client.yml",
         ".github/workflows/windows-engine.yml")
        if product == "desk" else
        ("link/", "LICENSE", ".github/workflows/build-link.yml",
         "distribution/release/github_release.py", "distribution/release/build_scope.py")
    )
    paths = [path for path in paths if not path.endswith(".md")]
    return (any(path.startswith(shared) for path in paths)
            and not any(path.startswith(own) and not path.startswith(shared) for path in paths))


def platforms(product, event, payload, paths):
    if event == "workflow_dispatch":
        inputs = payload.get("inputs", {})
        scope = inputs.get("scope") or ("desktop" if product == "desk" else "all")
        if scope == "desktop" and str(inputs.get("validate_android")).lower() == "true":
            scope = "all"
    elif windows_only(product, paths):
        scope = "windows"
    elif product == "desk" and event == "push" and "[cli-only]" in (
            payload.get("head_commit") or {}).get("message", "").lower():
        scope = "desktop"
    else:
        scope = "all"
    allowed = ["windows", "ubuntu"] + (["android"] if product == "desk" else [])
    if scope == "all":
        return allowed
    if scope == "desktop" and product == "desk":
        return allowed[:2]
    if scope not in allowed:
        raise ValueError("Unknown build scope")
    return [scope]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("product", choices=("desk", "link"))
    args = parser.parse_args()
    payload = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
    event = os.environ["GITHUB_EVENT_NAME"]
    paths = []
    if event in ("push", "pull_request"):
        base = payload["before"] if event == "push" else payload["pull_request"]["base"]["sha"]
        if not re.fullmatch("[a-f0-9]{40}", base):
            raise ValueError("Expected a full base commit")
        if base != "0" * 40:
            changed = subprocess.check_output(
                ["git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--"])
            paths = [os.fsdecode(p) for p in changed.split(b"\0") if p]
    selected = platforms(args.product, event, payload, paths)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("matrix=" + json.dumps(selected), file=output)
        for name in ("windows", "ubuntu", "android"):
            print(f"{name}={str(name in selected).lower()}", file=output)
    print(f"Checking {args.product} on {', '.join(selected)}")


if __name__ == "__main__":
    main()
