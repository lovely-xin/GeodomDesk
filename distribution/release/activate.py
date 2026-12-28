#!/usr/bin/env python3
"""Activate only after a complete custom release is available and verified."""
import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from release.publisher import run, validate_repository

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repository", required=True)
    args = parser.parse_args()
    validate_repository(args.repository)
    path = Path("/etc/geodomdesk-publisher/config.json")
    config = json.loads(path.read_text())
    config.update(enabled=True, repository=args.repository, activate_portal=True)
    # Hold the publisher lock across verification, stopping the old producer and activation.
    run(config, activation_path=path)
    print("GeodomDesk download and update channel activated.")
