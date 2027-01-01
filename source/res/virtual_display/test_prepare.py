"""Run with python -B res/virtual_display/test_prepare.py."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import prepare


class DriverTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.release = self.root / "Release"
        self.release.mkdir()
        self.output = self.release / "virtual_display"
        self.archive = self.root / "x64.zip"
        self.files = {name: b"\x00\xff" + name.encode() for name in
                      ("MttVDD.cat", "MttVDD.inf", "MttVDD.dll")}
        with zipfile.ZipFile(self.archive, "w") as package:
            for name, data in self.files.items():
                package.writestr(name, data)
            package.writestr("vdd_settings.xml", "excluded")
            package.writestr("../outside", "excluded")
        self.data = self.archive.read_bytes()
        self.manifest = self.root / "files.sha256"
        self.manifest.write_text("".join(
            f"{hashlib.sha256(self.files[name]).hexdigest()}  {name}\n" for name in sorted(self.files)
        ), encoding="ascii")
        pins = patch.multiple(prepare, SIZE=len(self.data), SHA256=hashlib.sha256(self.data).hexdigest(),
                              MANIFEST=self.manifest)
        pins.start()
        self.addCleanup(pins.stop)

    @patch.object(prepare, "find_signtool", return_value="signtool.exe")
    @patch.object(prepare.subprocess, "run")
    @patch.object(prepare.sys, "platform", "win32")
    def test_only_verified_files_are_published(self, run, _tool):
        with patch.object(prepare.urllib.request, "urlopen", return_value=io.BytesIO(self.data)) as fetch:
            prepare.prepare(self.release)
        fetch.assert_called_once_with(prepare.URL, timeout=60)
        expected = {**self.files, "LICENSE.txt": prepare.LICENSE.read_bytes()}
        self.assertEqual({p.name: p.read_bytes() for p in self.output.iterdir()}, expected)
        self.assertEqual([c.args[0][1:] for c in run.call_args_list], [
            ["verify", "/pa", "MttVDD.cat"],
            ["verify", "/pa", "/c", "MttVDD.cat", "MttVDD.inf"],
            ["verify", "/pa", "/c", "MttVDD.cat", "MttVDD.dll"],
        ])
        self.assertTrue(all(c.kwargs["check"] for c in run.call_args_list))
        run.side_effect = [None, None, subprocess.CalledProcessError(1, "signtool")]
        with self.assertRaises(subprocess.CalledProcessError):
            prepare.prepare(self.release, self.archive)
        self.assertFalse(self.output.exists())
        self.assertEqual(set(self.root.iterdir()), {self.release, self.archive, self.manifest})

    def test_rejects_a_stale_or_incomplete_runtime_manifest(self):
        lines = self.manifest.read_text(encoding="ascii").splitlines(keepends=True)
        for case, contents in (
            ("changed hash", ["0" * 64 + lines[0][64:], *lines[1:]]),
            ("missing file", lines[:-1]),
            ("unexpected file", [*lines, lines[0].replace("MttVDD.cat", "other.cat")]),
        ):
            with self.subTest(case=case):
                self.manifest.write_text("".join(contents), encoding="ascii")
                with self.assertRaisesRegex(ValueError, "files.sha256"):
                    prepare.prepare(self.release, self.archive)
                self.assertFalse(self.output.exists())

    def test_corrupt_archive_or_license_retires_previous_files(self):
        for data in (self.data[:-1], self.data + b"x", b"x" + self.data[1:], self.data):
            self.output.mkdir()
            (self.output / "MttVDD.dll").write_bytes(b"old")
            self.archive.write_bytes(data)
            with patch.object(prepare, "LICENSE_SHA256", "bad"), self.assertRaisesRegex(
                ValueError, "license" if data == self.data else "archive"
            ):
                prepare.prepare(self.release, self.archive)
            self.assertFalse(self.output.exists())

    @patch.object(prepare.shutil, "which", return_value=None)
    def test_requires_signtool_and_finds_newest_x64_sdk(self, which):
        with patch.dict(os.environ, {"ProgramFiles(x86)": str(self.root)}, clear=True):
            with self.assertRaises(FileNotFoundError):
                prepare.find_signtool()
            folder = self.root / "Windows Kits/10/bin"
            for path in ("10.0.9.0/x64", "10.0.11.0/x64", "10.0.12.0/x86"):
                (folder / path).mkdir(parents=True)
                (folder / path / "signtool.exe").touch()
            self.assertEqual(prepare.find_signtool(), folder / "10.0.11.0/x64/signtool.exe")
            which.return_value = str(folder / "10.0.9.0/x64/signtool.exe")
            self.assertEqual(prepare.find_signtool(), Path(which.return_value).resolve())


if __name__ == "__main__":
    unittest.main()
