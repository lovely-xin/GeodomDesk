import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from windows import check_legacy_imports as legacy


class WindowsLegacyTests(unittest.TestCase):
    def test_startup_graph_covers_plugins_and_does_not_follow_cycles(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            package = root / "archive.exe"
            for name in (*legacy.ROOTS, "plugin.dll", "optional.dll"):
                (root / name).touch()
            graph = {"geodomdesk.exe": [("plugin.dll", set())],
                     "plugin.dll": [("flutter_windows.dll", set())],
                     "flutter_windows.dll": [("plugin.dll", set())],
                     "optional.dll": [("dcomp.dll", set())]}
            with patch.object(legacy, "startup_imports", lambda p: graph.get(p.name, [])):
                self.assertEqual(len(legacy.check(package, root)), len(legacy.ROOTS) + 2)
                graph["plugin.dll"].append(("kernel32.dll", {"WaitOnAddress"}))
                graph[package.name] = [("dcomp.dll", set())]
                with self.assertRaises(ValueError) as error:
                    legacy.check(package, root)
                self.assertIn("plugin.dll -> kernel32.dll!WaitOnAddress", str(error.exception))
                self.assertIn("archive.exe -> dcomp.dll", str(error.exception))

    def test_missing_cli_fails_before_package_is_accepted(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "geodomdesk-cli.exe"):
                legacy.check(Path(tmp) / "archive.exe", Path(tmp))
