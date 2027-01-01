"""Run native packaging tools against inert fixtures; never installs a client."""

import hashlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from unittest import mock
from pathlib import Path

from packaging import repack_deb


class WindowsBundleTests(unittest.TestCase):
    def test_windows_build_refreshes_both_binaries_and_requires_cli_without_cargo(self):
        source = Path(__file__).resolve().parents[2] / "source/build.py"
        spec = importlib.util.spec_from_file_location("build_client", source)
        build = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(build)
        with tempfile.TemporaryDirectory() as tmp:
            previous = Path.cwd()
            try:
                os.chdir(tmp)
                release = Path("target/release")
                (release / "deps").mkdir(parents=True)
                (release / "deps/dylib_virtual_display.dll").write_bytes(b"display")
                core = release / "librustdesk.dll"
                core.write_bytes(b"core")
                cli = release / "geodomdesk-cli.exe"
                output = Path("flutter/build/windows/x64/runner/Release")
                output.mkdir(parents=True)
                bundled = output / cli.name
                build.win_arch = "x64"
                build.flutter_build_dir_2 = str(output)
                with mock.patch.object(build, "system2") as command, mock.patch.object(subprocess, "run"):
                    for skip in (False, True):
                        build.skip_cargo = skip
                        bundled.write_bytes(b"old")
                        staged_core = output / core.name
                        staged_core.write_bytes(b"old!")
                        shutil.copystat(core, staged_core)
                        cli.write_bytes(b"current")
                        command.reset_mock()
                        build.build_flutter_windows("1.5.5", "flutter", True)
                        self.assertEqual(bundled.read_bytes(), b"current")
                        self.assertEqual(staged_core.read_bytes(), b"core")
                        self.assertEqual(any("--bin geodomdesk-cli" in c.args[0]
                                             for c in command.call_args_list), not skip)
                    cli.unlink()
                    with self.assertRaisesRegex(FileNotFoundError, "geodomdesk-cli"):
                        build.build_flutter_windows("1.5.5", "flutter", True)
            finally:
                os.chdir(previous)


class RustRunnerTests(unittest.TestCase):
    def test_windows_media_tests_follow_the_client_decoder_features(self):
        from packaging import run_rust_tests

        with mock.patch.object(run_rust_tests, "run_step") as step, mock.patch.object(
            run_rust_tests.sys, "platform", "win32"
        ):
            for features in ("hwcodec", "hwcodec,vram"):
                step.reset_mock()
                run_rust_tests.main(["--features", features, "--skip-subcrates"])
                (cmd,) = [args[0] for args, _ in step.call_args_list if "scrap" in args[0]]
                actual = cmd[cmd.index("--features") + 1].split(",")
                self.assertIn("hbb_common/isolated-test-config", actual)
                self.assertEqual("vram" in actual, "vram" in features)
                self.assertEqual("hwcodec::tests::" in cmd, "vram" in features)

    def test_conflicting_subcrate_scopes_fail_before_running_cargo(self):
        from packaging import run_rust_tests

        with mock.patch.object(run_rust_tests, "run_step") as step:
            with mock.patch("sys.stderr", new_callable=io.StringIO) as errors:
                with self.assertRaises(SystemExit) as rejected:
                    run_rust_tests.main(["--subcrates-only", "--skip-subcrates"])
            self.assertEqual(rejected.exception.code, 2)
            self.assertIn("--subcrates-only", errors.getvalue())
            self.assertIn("--skip-subcrates", errors.getvalue())
            step.assert_not_called()
            run_rust_tests.main(["--subcrates-only"])
            self.assertEqual(step.call_count, len(run_rust_tests.SUBCRATE_COMMANDS))
            step.reset_mock()
            run_rust_tests.main(["--skip-subcrates"])
            step.assert_called()


class PrinterBundleTests(unittest.TestCase):
    def test_required_components_are_verified_and_bad_archives_fail(self):
        from packaging import prepare_printer
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "config").mkdir()
            cache = root / "cache"
            cache.mkdir()
            assets = []
            for name, member in [
                ("rustdesk_printer_driver_v4-1.4.zip", "rustdesk_printer_driver_v4-1.4/RustDeskPrinterDriver.inf"),
                ("printer_driver_adapter.zip", "printer_driver_adapter.dll"),
            ]:
                path = cache / name
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr(member, b"inert printer fixture")
                assets.append({"file_name": name, "url": "https://invalid.example/", "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
            (root / "config/printer-assets.json").write_text(json.dumps({"assets": assets}))
            with mock.patch.object(prepare_printer, "ROOT", root):
                prepare_printer.prepare(root / "bundle", cache)
                self.assertTrue((root / "bundle/printer_driver_adapter.dll").is_file())
                self.assertTrue((root / "bundle/drivers/RustDeskPrinterDriver/RustDeskPrinterDriver.inf").is_file())
                (cache / assets[0]["file_name"]).write_bytes(b"corrupt")
                with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                    prepare_printer.prepare(root / "bundle", cache)


@unittest.skipUnless(
    os.name == "posix" and shutil.which("dpkg-deb"), "Linux packaging tools required"
)
class PackagingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="geodomdesk-package-test-")
        self.root = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def stub_deb(self):
        package = self.root / "input"
        (package / "DEBIAN").mkdir(parents=True)
        (package / "DEBIAN/control").write_text(
            "Package: rustdesk\nVersion: 1.5.2\nArchitecture: amd64\nMaintainer: Fixture <fixture@example.com>\nDescription: Inert packaging test\nConflicts: rustdesk-other\n"
        )
        original = package / "usr/share/rustdesk/rustdesk"
        original.parent.mkdir(parents=True)
        original.write_bytes(b"#!/bin/sh\nexit 99\n")
        original.chmod(0o755)
        (package / "DEBIAN/preinst").write_text(
            "#!/bin/sh\n# Must be discarded; never executed.\nservice rustdesk stop\n"
        )
        (package / "DEBIAN/preinst").chmod(0o755)
        drm_dir = package / "usr/lib/geodomdesk"
        drm_dir.mkdir(parents=True)
        (drm_dir / "libdrmtap.so.0.6.1").write_bytes(b"test DRM payload")
        (drm_dir / "libdrmtap.so.0").symlink_to("libdrmtap.so.0.6.1")
        payload = self.root / "input.deb"
        subprocess.run(
            ["dpkg-deb", "--root-owner-group", "-b", str(package), str(payload)],
            check=True,
            capture_output=True,
        )
        return payload

    def test_deb_isolated_paths_and_service_scripts(self):
        from release.publisher import check_deb

        payload = self.stub_deb()
        output = self.root / "geodomdesk.deb"
        cli = self.root / "geodomdesk-cli"
        cli.write_bytes(b"#!/bin/sh\nexit 37\n")
        repack_deb.repack(payload, output, "1.5.2", 101, cli=cli)
        check_deb(output, "1.5.2", 101)
        extracted = self.root / "unpacked"
        subprocess.run(["dpkg-deb", "-R", str(output), str(extracted)], check=True)
        self.assertEqual(
            os.readlink(extracted / "usr/bin/geodomdesk"), "/usr/share/geodomdesk/geodomdesk"
        )
        self.assertEqual(os.readlink(extracted / "usr/bin/geodomdesk-cli"),
                         "../share/geodomdesk/geodomdesk-cli")
        self.assertEqual(subprocess.run([str(extracted / "usr/bin/geodomdesk-cli")]).returncode, 37)
        drm = extracted / "usr/lib/geodomdesk/libdrmtap.so.0"
        self.assertTrue(drm.is_symlink())
        self.assertEqual(drm.read_bytes(), b"test DRM payload")
        self.assertFalse((extracted / "usr/lib/rustdesk").exists())
        self.assertFalse((extracted / "usr/bin/rustdesk").exists())
        self.assertFalse((extracted / "DEBIAN/preinst").exists())
        service_unit = (extracted / "usr/lib/systemd/system/geodomdesk.service").read_text()
        self.assertIn("KillMode=mixed", service_unit)
        postinst = (extracted / "DEBIAN/postinst").read_text()
        self.assertIn("[ -d /run/systemd/system ]", postinst)
        self.assertIn("update-desktop-database", postinst)
        fakebin = self.root / "fakebin"
        fakebin.mkdir()
        log = self.root / "systemctl.log"
        fake = fakebin / "systemctl"
        fake.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$TEST_SYSTEMCTL_LOG"\n')
        fake.chmod(0o755)
        env = {
            **os.environ,
            "PATH": str(fakebin) + ":" + os.environ["PATH"],
            "TEST_SYSTEMCTL_LOG": str(log),
        }
        subprocess.run(["sh", str(extracted / "DEBIAN/prerm"), "upgrade", "1.5.2"], check=True, env=env)
        subprocess.run(["sh", str(extracted / "DEBIAN/postinst"), "configure", "1.5.1"], check=True, env=env)
        subprocess.run(["sh", str(extracted / "DEBIAN/postinst"), "configure"], check=True, env=env)
        subprocess.run(["sh", str(extracted / "DEBIAN/prerm"), "remove"], check=True, env=env)
        if Path("/run/systemd/system").is_dir():
            self.assertEqual(
                log.read_text().splitlines(),
                [
                    "daemon-reload",
                    "is-enabled --quiet geodomdesk.service",
                    "restart --no-block geodomdesk.service",
                    "daemon-reload",
                    "enable --now geodomdesk.service",
                    "stop geodomdesk.service",
                    "disable geodomdesk.service",
                ],
            )
        else:
            self.assertFalse(log.exists())

    def test_source_archive_contains_tracked_source_and_generated_bindings(self):
        import tarfile
        from packaging import archive_source

        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        source = self.root / "source"
        tracked = [
            "source/Cargo.toml",
            "source/src/terminal_exec/ssh_embedded.rs",
            "shared/windows/flutter_runner.cpp",
            "source/libs/hbb_common/Cargo.toml",
            "distribution/config/client-channel.json",
        ]
        for name in tracked:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fixture", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", *tracked], check=True)
        for name in archive_source.GENERATED:
            path = source / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("generated fixture", encoding="utf-8")
        signing = source / "flutter/android/key.properties"
        signing.parent.mkdir(parents=True)
        signing.write_text("fixture signing data", encoding="utf-8")
        output = self.root / "client-source.tar.gz"
        archive_source.archive(source, output)
        with tarfile.open(output) as package:
            entries = set(package.getnames())
        expected = set(tracked) | {f"source/{name}" for name in archive_source.GENERATED}
        self.assertIn("geodomdesk-client/source/flutter/macos/Runner/bridge_generated.h", entries)
        self.assertEqual(entries, {f"geodomdesk-client/{name}" for name in expected})

if __name__ == "__main__":
    unittest.main()
