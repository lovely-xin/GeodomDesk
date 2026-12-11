import json
import os
import plistlib
from pathlib import Path
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
from unittest.mock import patch

from release import build_inputs


class BuildInputsTests(unittest.TestCase):
    def test_flutter_assets_and_export_options_parse(self):
        flutter = Path(__file__).resolve().parents[2] / "source/flutter"
        icons = sorted((flutter / "assets").rglob("*.svg"))
        self.assertTrue(icons)
        for icon in icons:
            with self.subTest(icon=icon.name):
                ET.parse(icon)
        with (flutter / "ios/exportOptions.plist").open("rb") as options:
            self.assertIsInstance(plistlib.load(options), dict)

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

    def test_stamp_rejects_device_password_presets_without_writing_a_build_config(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('[package]\nversion = "1.6.1"\n', encoding="utf-8")
            channel_file = root / "config/client-channel.json"
            channel_file.parent.mkdir()
            commit = "2" * 40
            settings = (
                {"password": "fixture"},
                {"server": {"permanent_password": "fixture"}},
                {"device": [{"default-connect-password": "fixture"}]},
            )
            with patch.dict(os.environ, {"GITHUB_SHA": commit}), patch.object(
                subprocess, "check_output", return_value=commit + "\n"
            ), patch.object(build_inputs, "DISTRIBUTION", root):
                for config in settings:
                    with self.subTest(config_fields=list(config)):
                        channel_file.write_text(json.dumps(config), encoding="utf-8")
                        with self.assertRaisesRegex(ValueError, "preset device passwords"):
                            build_inputs.stamp(root, 16701)
                        self.assertFalse((root / build_inputs.CONFIG_NAME).exists())

    def test_revisions_honor_the_existing_channel_order(self):
        self.assertEqual(build_inputs.build_revision(26, 141, 1), 16701)
        release = {
            "tag_name": "1.5.3",
            "assets": [{"name": "geodomdesk-1.5.3-r16601-windows-x64.exe"}],
        }
        build_inputs.check_newer_release(release, "1.5.5", 1)
        build_inputs.check_newer_release(release, "1.5.3", 16701)
        with self.assertRaises(ValueError):
            build_inputs.check_newer_release(release, "1.5.3", 16601)
        with self.assertRaises(ValueError):
            build_inputs.check_newer_release(release, "1.5.2", 50001)
