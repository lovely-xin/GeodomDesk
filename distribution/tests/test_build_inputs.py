import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release import build_inputs


class BuildInputsTests(unittest.TestCase):
    def test_version_and_checkout_are_recorded_without_source_edits(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory)
            manifest = source / "Cargo.toml"
            original = '[package]\nname = "geodomdesk"\nversion = "1.6.1"\n'
            manifest.write_text(original, encoding="utf-8")
            commit = "2" * 40
            with patch.dict(os.environ, {"GITHUB_SHA": commit}), patch.object(
                subprocess, "check_output", return_value=commit + "\n"
            ):
                self.assertEqual(build_inputs.stamp(source, 16701), "1.6.1-r16701")
            recorded = json.loads((source / build_inputs.CONFIG_NAME).read_text(encoding="utf-8"))
            self.assertEqual(recorded["source_commit"], commit)
            self.assertIs(recorded["native_config"], True)
            self.assertNotIn("upstream_commit", recorded)
            self.assertEqual(manifest.read_text(encoding="utf-8"), original)

    def test_revisions_honor_the_existing_channel_order(self):
        self.assertEqual(build_inputs.build_revision(26, 141, 1), 16701)
        release = {
            "tag_name": "1.5.3",
            "assets": [{"name": "geodomdesk-1.5.3-r16601-windows-x64.exe"}],
        }
        build_inputs.check_newer_release(release, "1.5.3", 16701)
        with self.assertRaises(ValueError):
            build_inputs.check_newer_release(release, "1.5.3", 16601)
        with self.assertRaises(ValueError):
            build_inputs.check_newer_release(release, "1.5.2", 50001)
