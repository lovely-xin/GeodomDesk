import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from release import native_cache


class NativeCacheTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.source = Path(work.name)
        self.env = dict(TARGET_TRIPLET="arm64-android", VCPKG_COMMIT="a" * 40,
                        RUNNER_OS="Linux", RUNNER_ARCH="X64", ANDROID_NDK_HOME=work.name)
        self.tools = dict(cc="gcc", clang="clang", cmake="cmake")
        self.inputs = ["vcpkg.json", "res/vcpkg/libvpx/portfile.cmake", "source.properties",
                       "res/vcpkg-triplets/arm64-android.cmake", "flutter/build_android_deps.sh"]
        for name in self.inputs:
            path = self.source / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(b"original")

    def key(self, **env):
        return native_cache.native_key(self.source, dict(self.env, **env), self.tools)

    def test_identical_dependencies_share_a_key_across_pr_and_release(self):
        pr = self.key(BUILD_NUMBER="1", GITHUB_SHA="1" * 40, GITHUB_EVENT_NAME="pull_request")
        (self.source / "geodomdesk-build-config.json").write_text("{}")
        main = self.key(BUILD_NUMBER="2", GITHUB_SHA="2" * 40, GITHUB_EVENT_NAME="push")
        self.assertEqual(pr, main)
        self.assertNotEqual(main, self.key(TARGET_TRIPLET="x64-linux"))
        self.assertNotEqual(main, self.key(VCPKG_COMMIT="e" * 40))
        self.assertNotEqual(main, self.key(VCPKG_DEFAULT_HOST_TRIPLET="arm64-linux"))

    def test_key_tracks_only_relevant_triplet_and_toolchain_inputs(self):
        arm64 = self.key()
        desktop = self.key(TARGET_TRIPLET="x64-linux")
        for name in self.inputs:
            with self.subTest(name=name):
                path = self.source / name
                path.write_bytes(b"changed")
                self.assertNotEqual(arm64, self.key())
                if name in self.inputs[2:]:
                    self.assertEqual(desktop, self.key(TARGET_TRIPLET="x64-linux"))
                path.write_bytes(b"original")
        for tool in self.tools:
            with patch.dict(self.tools, {tool: "updated"}):
                self.assertNotEqual(arm64, self.key())

    def test_missing_versions_leave_cache_disabled(self):
        (self.source / "source.properties").write_text("  ")
        with self.assertRaises(ValueError):
            self.key()
        output = self.source / "outputs"
        with patch.dict(os.environ, RUNNER_OS="Linux", GITHUB_OUTPUT=str(output)):
            for missing in ("", "   "):
                with patch.object(native_cache.subprocess, "check_output", return_value=missing):
                    native_cache.main()
                    self.assertFalse(output.exists())

    def test_windows_version_tracks_complete_sdks_and_the_default_toolset(self):
        tools = self.source / "VC/Auxiliary/Build/Microsoft.VCToolsVersion.default.txt"
        tools.parent.mkdir(parents=True)
        tools.write_text("14.44\n", encoding="utf-8-sig")
        vs = [{"installationPath": str(self.source), "installationVersion": "17.14"}]
        kits = self.source / "Windows Kits/10"
        with patch.dict(os.environ, {"ProgramFiles(x86)": str(self.source)}), \
                patch.object(native_cache.subprocess, "check_output", return_value=json.dumps(vs)):
            for file in ("Include/10.0.1/um/Windows.h", "Include/10.0.2/um/Windows.h"):
                (kits / file).parent.mkdir(parents=True)
                (kits / file).touch()
            with self.assertRaises(ValueError):
                native_cache.windows_toolchain()
            lib = kits / "Lib/10.0.1/um/x64/kernel32.lib"
            lib.parent.mkdir(parents=True)
            lib.touch()
            self.assertEqual(native_cache.windows_toolchain(),
                             {"vs": "17.14", "msvc": "14.44", "sdks": ["10.0.1"]})
