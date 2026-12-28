import base64
import contextlib
import copy
import errno
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

from release import channel

ROOT = Path(__file__).resolve().parents[1]


@unittest.skipUnless(os.name == "posix", "Publisher runs on Linux")
class DownloadTests(unittest.TestCase):
    def test_parallel_ranges_strip_credentials_and_verified_cache_skips_network(self):
        self.check_download()

    def test_corrupt_ranges_do_not_publish_partial_cache(self):
        for failure in ["short", "range", "hash"]:
            with self.subTest(failure=failure):
                self.check_download(failure)

    def check_download(self, failure=None):
        from release import publisher

        data = bytes(range(256)) * (5 * 1024 * 1024 // 256)
        requests = []

        class Response(io.BytesIO):
            status = 206

            def __init__(self, start, end):
                block = data[start : end + 1]
                if end > start:
                    if failure == "short":
                        block = block[:-1]
                    if failure == "hash":
                        block = b"x" + block[1:]
                super().__init__(block)
                self.headers = {"Content-Range": f"bytes {start}-{end}/{len(data)}"}
                if failure == "range" and end > start:
                    self.headers["Content-Range"] = "bytes 0-1/2"

            def geturl(self):
                return "https://release-assets.githubusercontent.com/fixture"

        class Opener:
            def open(self, request, **kwargs):
                requests.append(request)
                start, end = map(int, request.get_header("Range").removeprefix("bytes=").split("-"))
                return Response(start, end)

        with tempfile.TemporaryDirectory(prefix="geodomdesk-download-test-") as tmp:
            cache = Path(tmp)
            asset = {
                "name": "fixture.exe",
                "url": "https://api.github.com/repos/owner/repo/releases/assets/1",
                "size": len(data),
                "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
            }
            with mock.patch.object(publisher.urllib.request, "build_opener", return_value=Opener()):
                if failure:
                    with self.assertRaises(ValueError):
                        publisher.download(asset, cache, {"Authorization": "Bearer test-only"})
                    self.assertEqual(list(cache.iterdir()), [])
                    return
                result = publisher.download(asset, cache, {"Authorization": "Bearer test-only"})
                self.assertEqual(result.read_bytes(), data)
            expected_ranges = (len(data) + publisher.RANGE_CHUNK_BYTES - 1) // publisher.RANGE_CHUNK_BYTES
            self.assertEqual(len(requests), 1 + expected_ranges)
            self.assertTrue(requests[0].get_header("Authorization"))
            self.assertTrue(all(not r.get_header("Authorization") for r in requests[1:]))
            with mock.patch.object(
                publisher.urllib.request,
                "build_opener",
                side_effect=AssertionError("Unexpected download"),
            ):
                self.assertEqual(publisher.download(asset, cache, {}), result)

    def test_range_retries_refresh_expired_redirect_and_prune_cache(self):
        from release import publisher

        data = b"R" * (publisher.RANGE_CHUNK_BYTES + 128)
        calls = []

        class Response(io.BytesIO):
            status = 206

            def __init__(self, start, end, redirect_url):
                super().__init__(data[start : end + 1])
                self.headers = {"Content-Range": f"bytes {start}-{end}/{len(data)}"}
                self._url = redirect_url

            def geturl(self):
                return self._url

        class Opener:
            def __init__(self):
                self.version = 1
                self.failed_once = False

            def open(self, request, **kwargs):
                url = request.full_url
                calls.append(url)
                start, end = map(int, request.get_header("Range").removeprefix("bytes=").split("-"))
                if url.startswith("https://api.github.com/"):
                    return Response(start, end, f"https://cdn.example/v{self.version}")
                if not self.failed_once and start > 0:
                    self.failed_once = True
                    self.version = 2
                    raise publisher.urllib.error.HTTPError(
                        url, 403, "Expired redirect", {}, None
                    )
                return Response(start, end, url)

        with tempfile.TemporaryDirectory(prefix="geodomdesk-retry-test-") as tmp:
            cache = Path(tmp)
            asset = {
                "name": "fixture.exe",
                "url": "https://api.github.com/repos/owner/repo/releases/assets/9",
                "size": len(data),
                "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
            }
            with mock.patch.object(publisher.urllib.request, "build_opener", return_value=Opener()):
                result = publisher.download(asset, cache, {"Authorization": "Bearer test-only"})
            self.assertEqual(result.read_bytes(), data)
            self.assertGreaterEqual(sum(u.startswith("https://api.github.com/") for u in calls), 2)
            stale = []
            for idx in range(6):
                p = cache / f"stale-{idx}.bin"
                p.write_bytes(b"old")
                os.utime(p, (1000 + idx, 1000 + idx))
                stale.append(p)
            interrupted = cache / ".download-test_42"
            interrupted.write_bytes(b"interrupted")
            publisher.prune_cache(cache, [result], max_extra=2)
            self.assertFalse(interrupted.exists())
            self.assertTrue(result.exists())
            self.assertEqual(sorted(p.name for p in cache.glob("stale-*.bin")), ["stale-4.bin", "stale-5.bin"])


class ChannelTests(unittest.TestCase):
    def test_version_contract(self):
        self.assertLess(channel.version_tuple("1.5.2"), channel.version_tuple("1.5.10"))
        self.assertEqual(
            channel.release_parts(channel.make_release_id("1.5.1", 102)), ("1.5.1", 102)
        )
        for value in ["v1.5.2", "1.5.2-beta", "1.5.2/..", "1.05.2", "1.5", "1.5.65536", None]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                channel.version_tuple(value)

    def metadata(self):
        items = []
        for platform, arch, fmt in channel.TARGETS:
            name = channel.file_name("1.5.2", platform, fmt)
            items.append(
                {
                    "platform": platform,
                    "arch": arch,
                    "format": fmt,
                    "file_name": name,
                    "url": channel.release_url("1.5.2") + name,
                    "size": 1234,
                    "sha256": "a" * 64,
                }
            )
        return items

    def test_ed25519_signature_and_tamper(self):
        seed = bytes(range(32))
        metadata, signature = channel.signed_metadata(
            "1.5.2", "2026-11-04T00:00:00Z", self.metadata(), seed
        )
        sig = base64.b64decode(json.loads(signature)["signature"])
        key = Ed25519PublicKey.from_public_bytes(channel.public_key(seed))
        key.verify(sig, channel.SIGNATURE_CONTEXT + metadata)
        for context, data in [
            (channel.SIGNATURE_CONTEXT, metadata + b" "),
            (b"RustDesk update metadata v1\n", metadata),
        ]:
            with self.assertRaises(InvalidSignature):
                key.verify(sig, context + data)
        self.assertEqual(json.loads(metadata)["app"], "geodomdesk")

    def test_rejects_foreign_or_incomplete_artifacts(self):
        items = self.metadata()
        for changed in [
            items[:1],
            items * 2,
            [{**items[0], "url": "https://example.com/file"}, *items[1:]],
            [{**items[0], "sha256": "abc"}, *items[1:]],
            [{**items[0], "size": 0}, *items[1:]],
            [{**items[0], "file_name": "rustdesk.exe"}, *items[1:]],
        ]:
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                channel.signed_metadata("1.5.2", "2026-11-04T00:00:00Z", changed, bytes(32))

    def test_changelog_normalization_and_signed_metadata(self):
        from release import release_bundle

        dirty = "\r\n\x00- 修复连接\r\n\r\n\r\n- 提升速度\x1b[0m   \n"
        self.assertEqual(channel.normalize_changelog(dirty), "- 修复连接\n\n- 提升速度[0m")

        cn_long = "更新说明测试" * 1000
        bounded = channel.normalize_changelog(cn_long)
        self.assertLessEqual(len(bounded.encode("utf-8")), channel.CHANGELOG_MAX_BYTES)
        self.assertTrue(bounded.endswith("..."))

        md = """# 更新日志

## 1.5.4
- 下一版本内容

## v1.5.3 (2026-11-26)
- 新增更新日志弹窗确认
- 优化端到端性能

## 1.5.2
- 历史版本
"""
        self.assertEqual(
            channel.extract_changelog_section(md, "1.5.3"),
            "- 新增更新日志弹窗确认\n- 优化端到端性能",
        )
        self.assertEqual(channel.extract_changelog_section(md), "- 下一版本内容")
        self.assertEqual(channel.extract_changelog_section(md, "1.6.0", "1.6.0-r1"), "")

        md_rev = """## 1.5.3-r99
- 仅 r99 内容

## 1.5.3-r12
- 构建 12 修复

## 1.5.3
- 通用 1.5.3 说明
"""
        self.assertEqual(
            channel.extract_changelog_section(md_rev, "1.5.3", release_id="1.5.3-r12"),
            "- 构建 12 修复",
        )
        self.assertEqual(
            channel.extract_changelog_section(md_rev, "1.5.3", release_id="1.5.3-r1"),
            "- 通用 1.5.3 说明",
        )

        seed = bytes(range(32))
        metadata_plain, _ = channel.signed_metadata(
            "1.5.3-r2", "2026-11-26T00:00:00Z", self.metadata_for("1.5.3-r2"), seed
        )
        self.assertNotIn("changelog", json.loads(metadata_plain))

        metadata_notes, signature_notes = channel.signed_metadata(
            "1.5.3-r2",
            "2026-11-26T00:00:00Z",
            self.metadata_for("1.5.3-r2"),
            seed,
            changelog="  - 新增更新日志\r\n- 优化速度  ",
        )
        parsed = json.loads(metadata_notes)
        self.assertEqual(parsed["changelog"], "- 新增更新日志\n- 优化速度")
        Ed25519PublicKey.from_public_bytes(channel.public_key(seed)).verify(
            base64.b64decode(json.loads(signature_notes)["signature"]),
            channel.SIGNATURE_CONTEXT + metadata_notes,
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            artifacts = []
            for platform, arch, fmt in channel.TARGETS:
                p = root / f"{platform}.{fmt}"
                p.write_bytes(b"X" * 1_100_000)
                artifacts.append(p)
            src = root / "src.tar.gz"
            src.write_bytes(b"source-tarball")
            cfg_path = root / "build-config.json"
            cfg_path.write_text(
                json.dumps(
                    {
                        "app": "GeodomDesk",
                        "package_id": "geodomdesk",
                        "version": "1.5.3",
                        "build_number": 5,
                        "release_id": "1.5.3-r5",
                        "base_url": channel.BASE_URL,
                        "key_id": channel.KEY_ID,
                        "public_key": base64.b64encode(channel.public_key(seed)).decode(),
                        "source_commit": "a" * 40,
                    }
                ),
                encoding="utf-8",
            )
            cl = root / "CHANGELOG.md"
            cl.write_text(md, encoding="utf-8")
            out = root / "out"
            with mock.patch.dict(os.environ, {"GITHUB_SHA": "a" * 40}), contextlib.redirect_stdout(io.StringIO()):
                release_bundle.bundle(
                    "1.5.3",
                    "owner/GeodomDesk",
                    artifacts[0],
                    artifacts[1],
                    artifacts[2],
                    src,
                    out,
                    cfg_path,
                    changelog_file=cl,
                )
            built = json.loads((out / "geodomdesk-build.json").read_text(encoding="utf-8"))
            self.assertEqual(built["source_commit"], "a" * 40)
            self.assertEqual(built["upstream_commit"], built["source_commit"])
            if os.name == "posix":
                from release import publisher

                config = {"repository": built["repository"], "public_key": built["public_key"]}
                release = {"tag_name": built["version"]}
                self.assertEqual(
                    publisher.validate_build(built, release, config),
                    built["artifacts"] + [built["source"]],
                )
                with self.assertRaisesRegex(ValueError, "Source commit fields disagree"):
                    publisher.validate_build(dict(built, upstream_commit="b" * 40), release, config)
            self.assertEqual(built["changelog"], "- 新增更新日志弹窗确认\n- 优化端到端性能")

    def test_release_inputs_must_match_each_other_and_the_checked_out_channel(self):
        from release import release_bundle

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cfg = json.loads((ROOT / "config/client-channel.json").read_bytes())
            cfg.update(version="1.5.5", build_number=11, source_commit="c" * 40, release_id="1.5.5-r11")
            paths = [root / name for name in ("windows", "ubuntu", "android")]
            payload = root / "fixture"
            payload.write_bytes(b"X" * 1_100_000)
            for path in paths:
                path.write_bytes(channel.stable_json(cfg))

            def assemble():
                release_bundle.bundle("1.5.5", "owner/GeodomDesk", payload, payload, payload, payload,
                                      root / "out", paths[0], compare_configs=paths[1:])

            with mock.patch.dict(os.environ, GITHUB_SHA=cfg["source_commit"], BUILD_NUMBER="11"):
                with contextlib.redirect_stdout(io.StringIO()):
                    assemble()
                with mock.patch.dict(os.environ, BUILD_NUMBER="12"), self.assertRaisesRegex(ValueError, "plan"):
                    assemble()
                changed = channel.stable_json(dict(cfg, android_package_id="wrong"))
                paths[-1].write_bytes(changed)
                with self.assertRaisesRegex(ValueError, "configurations differ"):
                    assemble()
                for path in paths[:-1]:
                    path.write_bytes(changed)
                with self.assertRaisesRegex(ValueError, "checked-out channel"):
                    assemble()

    def metadata_for(self, release_id):
        items = []
        for platform, arch, fmt in channel.TARGETS:
            name = channel.file_name(release_id, platform, fmt)
            items.append(
                {
                    "platform": platform,
                    "arch": arch,
                    "format": fmt,
                    "file_name": name,
                    "url": channel.release_url(release_id) + name,
                    "size": 1234,
                    "sha256": "a" * 64,
                }
            )
        return items

    def test_wire_fields_and_local_listener_identity(self):
        source = ROOT.parent / "source"
        proto = (source / "libs/base/protos/message.proto").read_text(encoding="utf-8")
        for name, tag in (
            ("terminal_exec", 4),
            ("exec", 5),
            ("exec_result", 5),
        ):
            with self.subTest(name=name):
                self.assertEqual(len(re.findall(r"(?m)^[ \t]*\w+ " + name + r" = " + str(tag) + ";$", proto)), 1)
        for name, port in (("lan.rs", "21129"), ("rendezvous_mediator.rs", "21128")):
            self.assertIn(port, (source / "src" / name).read_text(encoding="utf-8"))


@unittest.skipUnless(os.name == "posix", "Linux publisher and packaging tests")
class PublisherTests(unittest.TestCase):
    def setUp(self):
        from release import publisher

        self.p = publisher
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.state = self.root / "state"
        self.state.mkdir()
        self.portal = self.root / "ROOT/index.html"
        self.portal.parent.mkdir()
        self.portal.write_text(publisher.START + "old client" + publisher.END)
        self.public = self.portal.parent / "downloads/geodomdesk"
        self.seed = self.root / "seed"
        self.seed.write_bytes(bytes(range(32)))
        self.config = {
            "state_dir": str(self.state),
            "public_dir": str(self.public),
            "portal_file": str(self.portal),
            "repository": "owner/GeodomDesk",
            "enabled": True,
            "public_key": base64.b64encode(channel.public_key(self.seed.read_bytes())).decode(),
            "signing_key": str(self.seed),
            "host": "www.qcjcpt.com",
            "relay": "",
            "api": "",
            "key": "AKJROlsG4WAI103ADqoVrBs4Nb7+6dpbHYVO+MVd81Y=",
            "websocket_port": 21114,
        }

    def tearDown(self):
        self.temp.cleanup()

    def build_fixture(self, version="1.5.2", build_number=0, extra_targets=()):
        release_id = channel.make_release_id(version, build_number) if build_number else version
        release = {"tag_name": version, "published_at": "2026-11-04T00:00:00Z", "assets": []}
        build = {
            "schema_version": 1,
            "app": "GeodomDesk",
            "native_config": True,
            **channel.NATIVE_IDENTITY,
            "package_id": "geodomdesk",
            "repository": self.config["repository"],
            "version": version,
            "base_url": channel.BASE_URL,
            "key_id": channel.KEY_ID,
            "public_key": self.config["public_key"],
            "upstream_commit": "a" * 40,
            "artifacts": [],
        }
        build.update(release_id=release_id, build_number=build_number)
        local = {}
        targets = channel.TARGETS + tuple(extra_targets)
        for platform, arch, fmt in targets:
            name = channel.file_name(release_id, platform, fmt)
            path = self.root / name
            if (platform, arch, fmt) == channel.WINDOWS_LEGACY:
                path.write_bytes(b"MZ-legacy-compatibility-pack")
            elif fmt == "exe":
                path.write_bytes(b"MZ" + bytes(58) + (64).to_bytes(4, "little")
                                 + b"PE\0\0\x64\x86" + bytes(32))
            else:
                path.write_bytes(b"deb" * 1024)
            if fmt == "apk":
                with zipfile.ZipFile(path, "w") as archive:
                    for entry in [
                        "AndroidManifest.xml",
                        "classes.dex",
                        "lib/arm64-v8a/librustdesk.so",
                        "lib/arm64-v8a/libflutter.so",
                        "lib/arm64-v8a/libapp.so",
                    ]:
                        archive.writestr(entry, b"APK fixture")
            build["artifacts"].append(
                {
                    "platform": platform,
                    "arch": arch,
                    "format": fmt,
                    "file_name": name,
                    "size": path.stat().st_size,
                    "sha256": channel.sha256(path),
                }
            )
            local[name] = path
        source = self.root / f"geodomdesk-{release_id}-source.tar.gz"
        source.write_bytes(b"source fixture")
        build["source"] = {
            "file_name": source.name,
            "size": source.stat().st_size,
            "sha256": channel.sha256(source),
        }
        descriptor = self.root / "geodomdesk-build.json"
        descriptor.write_bytes(channel.stable_json(build))
        local.update({source.name: source, descriptor.name: descriptor})
        for n, path in local.items():
            release["assets"].append(
                {
                    "name": n,
                    "size": path.stat().st_size,
                    "digest": "sha256:" + channel.sha256(path),
                    "url": f'https://api.github.com/repos/owner/GeodomDesk/releases/assets/{len(release["assets"])+1}',
                    "browser_download_url": f"https://github.com/owner/GeodomDesk/releases/download/{version}/{n}",
                }
            )
        return release, build, local

    def mocks(self, release, local):
        stack = contextlib.ExitStack()
        stack.enter_context(
            mock.patch.object(
                self.p,
                "release_info",
                return_value=(release, "https://api.github.com/repos/owner/GeodomDesk", {}),
            )
        )
        stack.enter_context(
            mock.patch.object(
                self.p, "download", side_effect=lambda asset, *args: local[asset["name"]]
            )
        )
        stack.enter_context(mock.patch.object(self.p, "check_deb"))

        return stack

    def test_publication_rejects_a_build_descriptor_with_device_password_presets(self):
        release, build, local = self.build_fixture()
        build["server"] = {"preset-password": "fixture"}
        local["geodomdesk-build.json"].write_bytes(channel.stable_json(build))
        with self.mocks(release, local), self.assertRaisesRegex(ValueError, "preset device passwords"):
            self.p.run(self.config)
        self.assertFalse((self.public / "latest.json").exists())

    def test_disabled_leaves_existing_downloads_and_portal(self):
        self.config["enabled"] = False
        self.p.run(self.config)
        self.assertFalse(self.public.exists())
        self.assertIn("old client", self.portal.read_text())

    def test_publish_signed_metadata_then_pointer(self):
        release, _, local = self.build_fixture()
        with self.mocks(release, local):
            self.p.run(self.config)
            self.p.run(self.config)
        latest = json.loads((self.public / "latest.json").read_text())
        self.assertEqual(latest["url"], channel.release_url("1.5.2"))
        self.assertNotIn("<summary>更新日志</summary>", (self.public / "index.html").read_text(encoding="utf-8"))
        self.assertTrue(latest["android_url"].endswith("geodomdesk-1.5.2-android-arm64.apk"))
        self.assertTrue(latest["windows_url"].endswith("geodomdesk-1.5.2-windows-x64.exe"))
        self.assertTrue(latest["ubuntu_url"].endswith("geodomdesk-1.5.2-ubuntu-amd64.deb"))
        self.assertFalse(
            any(
                "setup" in f.name or f.suffix == ".run"
                for f in (self.public / "releases/1.5.2").iterdir()
            )
        )
        target = self.public / "releases/1.5.2"
        metadata = (target / channel.METADATA_NAME).read_bytes()
        signature = json.loads((target / (channel.METADATA_NAME + ".sig")).read_bytes())
        Ed25519PublicKey.from_public_bytes(channel.public_key(self.seed.read_bytes())).verify(
            base64.b64decode(signature["signature"]), channel.SIGNATURE_CONTEXT + metadata
        )
        self.assertFalse((target / "install-windows.ps1").exists())
        self.assertIn("old client", self.portal.read_text())

    def test_mainline_release_excludes_legacy_windows_and_stops_legacy_updates(self):
        mainline = [{"platform": p, "arch": a, "format": f} for p, a, f in channel.TARGETS]
        self.assertEqual(channel.release_targets(mainline), channel.TARGETS)
        with self.assertRaises(ValueError):
            channel.release_targets(mainline + [{"platform": "windows-legacy", "arch": "x64", "format": "exe"}])
        with self.assertRaises(ValueError):
            channel.release_targets(
                mainline + [{"platform": "windows-server-2008-r2", "arch": "x64", "format": "exe"}]
            )
        legacy_release, _, legacy_local = self.build_fixture(
            extra_targets=(channel.WINDOWS_LEGACY,)
        )
        with self.mocks(legacy_release, legacy_local):
            with self.assertRaises(ValueError):
                self.p.run(self.config)

        release, _, local = self.build_fixture(version="1.5.3")
        with self.mocks(release, local):
            self.p.run(self.config)

        latest = json.loads((self.public / "latest.json").read_text())
        self.assertNotIn("windows_server_2008_r2_url", latest)
        self.assertNotIn("windows_legacy_url", latest)

        target = self.public / "releases/1.5.3"
        metadata = (target / channel.METADATA_NAME).read_bytes()
        signature = json.loads((target / (channel.METADATA_NAME + ".sig")).read_bytes())
        Ed25519PublicKey.from_public_bytes(channel.public_key(self.seed.read_bytes())).verify(
            base64.b64decode(signature["signature"]), channel.SIGNATURE_CONTEXT + metadata
        )
        packages = {item["platform"]: item for item in json.loads(metadata)["artifacts"]}
        self.assertEqual(set(packages), {"windows", "linux", "android"})

        release_index = (target / "index.html").read_text()
        self.assertIn("Windows 10 / 11 · Server 2016+", release_index)
        self.assertNotIn("windows-legacy", release_index)
        self.assertNotIn("已停止更新", release_index)

    def legacy_archive(self, version="1.5.3-r14101"):
        path = self.public / "releases" / version / f"geodomdesk-{version}-windows-server-2008-r2-x64.exe"
        path.parent.mkdir(parents=True)
        path.write_bytes(b"MZ frozen Windows archive")
        return {"url": channel.release_url(version) + path.name, "version": version,
                "size": path.stat().st_size, "sha256": channel.sha256(path)}

    def test_frozen_legacy_windows_link_stays_decoupled_from_update_pointer(self):
        legacy = self.legacy_archive("1.5.1-r9")
        config = dict(self.config, legacy_windows=legacy)
        release, _, local = self.build_fixture(version="1.5.3")
        with self.mocks(release, local):
            self.p.run(config)

        latest_text = (self.public / "latest.json").read_text()
        latest = json.loads(latest_text)
        self.assertNotIn("windows_server_2008_r2_url", latest)
        self.assertNotIn("windows_legacy_url", latest)
        self.assertNotIn(legacy["url"], latest_text)

        target = self.public / "releases/1.5.3"
        metadata_text = (target / channel.METADATA_NAME).read_text()
        packages = {item["platform"]: item for item in json.loads(metadata_text)["artifacts"]}
        self.assertEqual(set(packages), {"windows", "linux", "android"})
        self.assertNotIn(legacy["url"], metadata_text)

        for index_path in (target / "index.html", self.public / "index.html"):
            page_html = index_path.read_text(encoding="utf-8")
            self.assertEqual(page_html.count("<strong>Windows</strong>"), 1)
            self.assertIn(f'href="{legacy["url"]}" download', page_html)
            self.assertIn(">标准版</a>", page_html)
            self.assertIn(">兼容版</a>", page_html)
            self.assertIn("标准版适用于 Windows 10 / 11", page_html)
            self.assertIn("兼容版适用于 Windows 7 / 8 · Server 2008 R2–2012 R2 · 1.5.1-r9", page_html)
            prefix = "" if index_path.parent == target else "releases/1.5.3/"
            self.assertIn(f'href="{prefix}{channel.METADATA_NAME}" download>安装包 SHA-256 清单', page_html)
            self.assertIn(f'href="{prefix}{channel.METADATA_NAME}.sig" download>清单签名', page_html)
            self.assertNotIn("已停止更新", page_html)

        self.portal.write_bytes(self.p.portal_bytes(self.portal.read_bytes(), "1.5.3", legacy_windows=legacy))
        portal_text = self.portal.read_text()
        self.assertIn(legacy["url"], portal_text)
        self.assertIn('aria-label="下载 Windows 标准版">标准版', portal_text)
        self.assertIn('aria-label="下载 Windows 旧系统兼容版">兼容版', portal_text)
        self.assertNotIn("Server 2008 R2–2012 R2", portal_text)
        self.assertNotIn("已停止更新", portal_text)

        config_updated = dict(self.config, activate_portal=True, legacy_windows=self.legacy_archive("1.5.2-r1"))
        # Retrying an existing revision cannot repair a conflicting immutable page.
        entries = (self.portal, self.public / "index.html", self.public / "latest.json", target / "index.html")
        before = [p.read_bytes() for p in entries]
        with self.mocks(release, local), self.assertRaisesRegex(ValueError, "legacy_windows"):
            self.p.run(config_updated)
        self.assertEqual(before, [p.read_bytes() for p in entries])
        release, _, local = self.build_fixture("1.5.3", 1)
        with self.mocks(release, local), mock.patch.object(self.p, "check_former_builder"):
            self.p.run(config_updated)
        self.assertIn("1.5.2-r1", self.portal.read_text())
        self.assertIn("1.5.2-r1", (self.public / "releases/1.5.3-r1/index.html").read_text())

    def test_archived_compatibility_pack_uses_its_real_name_outside_the_update_channel(self):
        config = json.loads((self.p.ROOT / "config/publisher.example.json").read_text())
        self.assertFalse(config["enabled"] or config["activate_portal"])
        legacy = self.p.validate_legacy_windows(config)
        frozen = "1.5.3-r14101"
        name = f"geodomdesk-{frozen}-windows-server-2008-r2-x64.exe"
        self.assertEqual(legacy["url"], channel.release_url(frozen) + name)
        self.assertEqual(legacy["version"], frozen)
        self.assertEqual(legacy, config["legacy_windows"])
        page = self.p.page("1.5.5-r26901", legacy_windows=legacy, download_home=True).decode()
        self.assertIn(f' · {frozen}</span>', page)
        self.assertIn(name, page)
        self.assertIn(name, self.p.portal_fragment("1.5.5-r26901", legacy_windows=legacy))
        legacy = self.legacy_archive(frozen)
        release, _, local = self.build_fixture("1.5.5", 26901)
        with self.mocks(release, local):
            self.p.run(dict(self.config, legacy_windows=legacy))
            self.p.run(dict(self.config, legacy_windows=legacy))
            with self.assertRaisesRegex(ValueError, "legacy_windows"):
                self.p.run(self.config)
        self.assertIn(name, (self.public / "index.html").read_text())
        self.assertNotIn(name, (self.public / "latest.json").read_text())

    def test_old_page_allows_relative_archive_links_but_not_commented_ones(self):
        release_id = "1.5.5-r26901"
        legacy = self.legacy_archive()
        links = self.p._ReleaseLinks(release_id)
        links.feed(f'<!-- <a href="{legacy["url"]}">old</a> -->')
        self.assertNotIn(legacy["url"], links.urls)
        relative = "../" + legacy["url"].split("/releases/")[1]
        links.feed(f"<a class='download' href='{relative}'>Windows</a>")
        links.close()
        self.assertIn(legacy["url"], links.urls)

    def test_legacy_windows_config_must_identify_the_archived_installer(self):
        legacy = self.legacy_archive()
        url = legacy["url"]
        invalid = [
            {"url": url.replace(channel.BASE_URL, "https://evil.example")},
            {"url": url.replace("server-2008-r2", "legacy")},
            {"url": url.replace("server-2008-r2-", "")},
            {"version": "1.5.3-r14102"}, {"version": "../old"}, {"version": None},
            {"size": None}, {"size": True}, {"size": 0}, {"size": self.p.LIMIT + 1},
            {"sha256": None}, {"sha256": "a" * 63},
        ]
        for path in ("../bad.exe", "releases/%2e%2e/bad.exe", "releases/a.exe?b", "bad.zip"):
            invalid.append({"url": channel.BASE_URL + "/" + path})
        for change in invalid:
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "legacy_windows"):
                self.p.validate_legacy_windows({"legacy_windows": dict(legacy, **change)})

    def test_invalid_archive_stops_before_fetch_or_switch(self):
        legacy = self.legacy_archive()
        path = self.public / legacy["url"][len(channel.BASE_URL) + 1:]
        saved = path.read_bytes()
        index = self.public / "index.html"
        latest = self.public / "latest.json"
        index.write_bytes(self.p.page("1.5.5-r26901", legacy_windows=legacy, download_home=True))
        latest.write_bytes(channel.stable_json({"version": "1.5.5", "build_number": 26901}))
        entries = (self.portal, index, latest)
        before = [p.read_bytes() for p in entries]
        config = dict(self.config, legacy_windows=legacy, activate_portal=True)
        release, _, local = self.build_fixture("1.5.5", 27001)
        with self.mocks(release, local), mock.patch.object(self.p, "check_former_builder"):
            for payload in (None, saved[:-1], saved[:-1] + b"!"):
                if payload is None:
                    path.unlink()
                else:
                    path.write_bytes(payload)
                with self.subTest(payload=payload), self.assertRaisesRegex(ValueError, "legacy_windows"):
                    self.p.run(config)
                self.p.release_info.assert_not_called()
                self.assertFalse((self.public / "releases/1.5.5-r27001").exists())
                self.assertEqual(before, [p.read_bytes() for p in entries])
            path.write_bytes(saved)
            with mock.patch.object(self.p, "check_deb", side_effect=lambda *_: path.unlink()):
                with self.assertRaisesRegex(ValueError, "legacy_windows"):
                    self.p.run(config)
            self.assertFalse((self.public / "releases/1.5.5-r27001").exists())
            self.assertEqual(before, [p.read_bytes() for p in entries])
            path.write_bytes(saved)
            self.p.run(config)
            self.assertIn(legacy["url"], (self.public / "releases/1.5.5-r27001/index.html").read_text())
            self.assertEqual(json.loads(latest.read_bytes())["build_number"], 27001)

    def test_legacy_archive_rejects_linked_file_or_directory(self):
        legacy = self.legacy_archive()
        path = self.public / legacy["url"][len(channel.BASE_URL) + 1:]
        for entry in (path, path.parent, path.parent.parent):
            original = self.root / "original"
            entry.rename(original)
            entry.symlink_to(original)
            with self.subTest(entry=entry), self.assertRaisesRegex(ValueError, "legacy_windows"):
                self.p.verify_legacy_archive(self.public, legacy)
            entry.unlink()
            original.rename(entry)

    def test_missing_config_cannot_strip_a_portal_only_archive(self):
        legacy = self.legacy_archive()
        previous = self.p.portal_bytes(self.portal.read_bytes(), "1.5.5-r26901", legacy_windows=legacy)
        self.portal.write_bytes(previous)
        with mock.patch.object(self.p, "release_info") as fetch, self.assertRaisesRegex(ValueError, "legacy_windows"):
            self.p.run(dict(self.config, activate_portal=True))
        fetch.assert_not_called()
        self.assertEqual(previous, self.portal.read_bytes())

    def test_failed_build_does_not_switch_current(self):
        release, _, local = self.build_fixture()
        with self.mocks(release, local):
            self.p.run(self.config)
        before = (self.public / "latest.json").read_bytes()
        release, _, local = self.build_fixture("1.5.3")
        with self.mocks(release, local), mock.patch.object(
            self.p, "check_deb", side_effect=RuntimeError("invalid native package")
        ):
            with self.assertRaises(RuntimeError):
                self.p.run(self.config)
        self.assertEqual(before, (self.public / "latest.json").read_bytes())
        self.assertFalse((self.public / "releases/1.5.3").exists())
        self.assertEqual([], list(self.state.glob("build-*")))

    def test_existing_legacy_links_survive_until_native_release(self):
        release, build, local = self.build_fixture()
        build.pop("native_config")
        descriptor = local["geodomdesk-build.json"]
        descriptor.write_bytes(channel.stable_json(build))
        target = self.public / "releases/1.5.2"
        target.mkdir(parents=True)
        files = []
        for name in self.p.download_names("1.5.2", False).values():
            path = target / name
            path.write_bytes(b"previously verified legacy download")
            files.append(
                {"name": name, "size": path.stat().st_size, "sha256": channel.sha256(path)}
            )
        manifest = {"version": "1.5.2", "build_sha256": channel.sha256(descriptor), "files": files}
        (target / "publication.json").write_bytes(channel.stable_json(manifest))
        with self.mocks(release, local):
            self.p.run(self.config)
        latest = json.loads((self.public / "latest.json").read_text())
        self.assertTrue(latest["windows_url"].endswith("windows-x64-setup.exe"))
        self.assertTrue(latest["ubuntu_url"].endswith("ubuntu-amd64.run"))
        self.assertFalse(latest["native_config"])
        self.assertNotIn("metadata_url", latest)
        page = (self.public / "index.html").read_text(encoding="utf-8")
        self.assertNotIn("source.tar.gz", page)
        for name in self.p.download_names("1.5.2", False).values():
            self.assertIn(f'href="releases/1.5.2/{name}"', page)
        release, _, local = self.build_fixture("1.5.3")
        native = json.loads(local["geodomdesk-build.json"].read_text())
        native.pop("native_config")
        local["geodomdesk-build.json"].write_bytes(channel.stable_json(native))
        with self.mocks(release, local), self.assertRaises(ValueError):
            self.p.run(self.config)
        self.assertEqual(latest, json.loads((self.public / "latest.json").read_text()))

    def test_legacy_page_only_links_archives_recorded_in_the_publication(self):
        release, build, local = self.build_fixture()
        build.pop("native_config")
        descriptor = local[channel.DESCRIPTOR]
        descriptor.write_bytes(channel.stable_json(build))
        target = self.public / "releases/1.5.2"
        target.mkdir(parents=True)
        files = []

        def record(name, content):
            path = target / name
            path.write_bytes(content)
            files.append({"name": name, "size": len(content), "sha256": channel.sha256(path)})
            (target / "publication.json").write_bytes(channel.stable_json({
                "version": "1.5.2", "build_sha256": channel.sha256(descriptor), "files": files,
            }))

        source = build["source"]["file_name"]
        record(source, local[source].read_bytes())
        with self.mocks(release, local):
            with self.assertRaisesRegex(ValueError, "legacy installer"):
                self.p.run(self.config)
            self.assertFalse((self.public / "latest.json").exists())
            for name in self.p.download_names("1.5.2", False).values():
                record(name, b"previous installer")
            rows = [channel.artifact(local[i["file_name"]], "1.5.2", i["platform"], i["arch"],
                                     i["format"]) for i in build["artifacts"]]
            metadata, sidecar = channel.signed_metadata(
                "1.5.2", release["published_at"], rows, self.seed.read_bytes()
            )
            record(channel.METADATA_NAME, metadata)
            self.p.run(self.config)
            self.assertIn(f'href="releases/1.5.2/{source}"',
                          (self.public / "index.html").read_text(encoding="utf-8"))
            self.assertNotIn("metadata_url", json.loads((self.public / "latest.json").read_bytes()))
            record(channel.METADATA_NAME + ".sig", sidecar)
            self.p.run(self.config)
        latest = json.loads((self.public / "latest.json").read_bytes())
        self.assertEqual(latest["metadata_url"], channel.release_url("1.5.2") + channel.METADATA_NAME)

    def test_cross_mount_publication_and_failed_copy_preserve_atomicity(self):
        real_replace = self.p.os.replace

        def across_mounts(source, destination):
            source = Path(source)
            if source.name == "release" and source.parent.parent == self.state:
                raise OSError(errno.EXDEV, "Separate systemd bind mounts")
            return real_replace(source, destination)

        release, _, local = self.build_fixture()
        with self.mocks(release, local), mock.patch.object(
            self.p.os, "replace", side_effect=across_mounts
        ):
            self.p.run(self.config)
        before = (self.public / "latest.json").read_bytes()
        target = self.public / "releases/1.5.2"
        manifest = json.loads((target / "publication.json").read_text())
        self.assertTrue(self.p.public_complete(target, manifest))
        self.assertEqual([], list(target.parent.glob(".publish-*")))

        release, _, local = self.build_fixture("1.5.3")
        with self.mocks(release, local), mock.patch.object(
            self.p.os, "replace", side_effect=across_mounts
        ), mock.patch.object(self.p.shutil, "copytree", side_effect=OSError(errno.ENOSPC, "Full")):
            with self.assertRaises(OSError):
                self.p.run(self.config)
        self.assertEqual(before, (self.public / "latest.json").read_bytes())
        self.assertFalse((self.public / "releases/1.5.3").exists())
        self.assertEqual([], list(target.parent.glob(".publish-*")))
        self.assertEqual([], list(self.state.glob("build-*")))

    def test_same_official_version_rebuild_and_revision_rollback(self):
        for revision in [101, 102]:
            release, _, local = self.build_fixture("1.5.1", revision)
            with self.mocks(release, local):
                self.p.run(self.config)
            latest = json.loads((self.public / "latest.json").read_text())
            self.assertEqual(latest["version"], "1.5.1")
            self.assertEqual(latest["build_number"], revision)
            self.assertEqual(latest["url"], channel.release_url(f"1.5.1-r{revision}"))
            metadata = json.loads(
                (self.public / f"releases/1.5.1-r{revision}" / channel.METADATA_NAME).read_text()
            )
            self.assertEqual(metadata["version"], "1.5.1")
            self.assertEqual(metadata["release_id"], f"1.5.1-r{revision}")
        before = (self.public / "latest.json").read_bytes()
        release, _, local = self.build_fixture("1.5.1", 101)
        with self.mocks(release, local), self.assertRaises(ValueError):
            self.p.run(self.config)
        self.assertEqual(before, (self.public / "latest.json").read_bytes())

    def test_rejects_stock_build_wrong_key_and_downgrade(self):
        release, build, local = self.build_fixture()
        for field, value in [
            ("app", "RustDesk"),
            ("public_key", "wrong"),
            ("version", "1.5.3"),
            ("repository", "rustdesk/rustdesk"),
        ]:
            changed = {**build, field: value}
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.p.validate_build(changed, release, self.config)
        self.public.mkdir(parents=True)
        (self.public / "latest.json").write_text('{"version":"1.5.3"}')
        with self.mocks(release, local), self.assertRaises(ValueError):
            self.p.run(self.config)

    def test_asset_origin_digest_and_duplicate_validation(self):
        release, _, _ = self.build_fixture()
        original = copy.deepcopy(release)
        asset = release["assets"][0]
        for field, value in [
            ("digest", ""),
            ("url", "https://example.com/asset"),
            ("browser_download_url", "http://github.com/asset"),
            ("size", True),
        ]:
            release = copy.deepcopy(original)
            release["assets"][0][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.p.select_asset(
                    release, asset["name"], "https://api.github.com/repos/owner/GeodomDesk"
                )
        release = copy.deepcopy(original)
        release["assets"].append(release["assets"][0])
        with self.assertRaises(ValueError):
            self.p.select_asset(
                release, asset["name"], "https://api.github.com/repos/owner/GeodomDesk"
            )

    def test_unchanged_release_skips_pointer_rewrite_and_failure_writes_locked_status(self):
        release, _, local = self.build_fixture("1.5.2", 5)
        with self.mocks(release, local):
            self.p.run(self.config)
        latest_path = self.public / "latest.json"
        os.utime(latest_path, (1000, 1000))
        with self.mocks(release, local):
            self.p.run(self.config)
        self.assertEqual(latest_path.stat().st_mtime, 1000)
        status = json.loads((self.state / "status.json").read_text())
        self.assertEqual(status["status"], "published")

        latest_path = self.public / "latest.json"
        latest_data = json.loads(latest_path.read_text())
        latest_data["build_number"] = None
        latest_path.write_text(json.dumps(latest_data))

        bad_release, _, bad_local = self.build_fixture("1.5.3", 6)
        with self.mocks(bad_release, bad_local), mock.patch.object(
            self.p, "check_deb", side_effect=RuntimeError("boom")
        ):
            with self.assertRaises(RuntimeError):
                self.p.run(self.config)
        failed = json.loads((self.state / "status.json").read_text())
        self.assertEqual(failed["status"], "failed")

    def test_publish_changelog_in_metadata_and_collapsible_download_sections(self):
        release, build, local = self.build_fixture("1.5.3", 12)
        build["changelog"] = "- 新增更新日志弹窗确认\n- 修复问题 <script>alert(1)</script>"
        local["geodomdesk-build.json"].write_bytes(channel.stable_json(build))
        for asset in release["assets"]:
            if asset["name"] == "geodomdesk-build.json":
                asset["size"] = local["geodomdesk-build.json"].stat().st_size
                asset["digest"] = "sha256:" + channel.sha256(local["geodomdesk-build.json"])
        with self.mocks(release, local):
            self.p.run(self.config)
        latest = json.loads((self.public / "latest.json").read_text(encoding="utf-8"))
        self.assertEqual(latest["changelog"], build["changelog"])
        self.assertIn("published_at", latest)
        target = self.public / "releases/1.5.3-r12"
        metadata_bytes = (target / channel.METADATA_NAME).read_bytes()
        signature = json.loads((target / (channel.METADATA_NAME + ".sig")).read_bytes())
        Ed25519PublicKey.from_public_bytes(channel.public_key(self.seed.read_bytes())).verify(
            base64.b64decode(signature["signature"]), channel.SIGNATURE_CONTEXT + metadata_bytes
        )
        self.assertEqual(json.loads(metadata_bytes)["changelog"], build["changelog"])
        release_html = (target / "index.html").read_text(encoding="utf-8")
        self.assertIn("1.5.3-r12", release_html)
        index_path = self.public / "index.html"
        landing = index_path.read_text(encoding="utf-8")
        for page_html in (landing, release_html):
            self.assertIn('<details class="changelog" open><summary>更新日志</summary>', page_html)
            self.assertIn("新增更新日志弹窗确认", page_html)
            self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", page_html)
            self.assertNotIn("<script>", page_html)
        self.assertIn('href="releases/1.5.3-r12/geodomdesk-1.5.3-r12-windows-x64.exe"', landing)
        self.assertIn('src="geodomdesk.png"', landing)
        self.assertIn('src="../../geodomdesk.png"', release_html)
        self.assertIn('href="geodomdesk-1.5.3-r12-windows-x64.exe"', release_html)

        # Repair landing links for an already published revision without replacing its pointer or files.
        self.config["activate_portal"] = True
        latest_bytes = (self.public / "latest.json").read_bytes()
        index_path.write_text("Previous download redirect", encoding="utf-8")
        with self.mocks(release, local), mock.patch.object(
            self.p.subprocess, "run", return_value=subprocess.CompletedProcess([], 3)
        ):
            self.p.run(self.config)
        self.config["activate_portal"] = False
        portal_html = self.portal.read_text(encoding="utf-8")
        self.assertIn("GeodomDesk 1.5.3-r12", portal_html)
        self.assertNotIn("更新日志", portal_html)
        self.assertNotIn("#changelog-title", portal_html)
        self.assertEqual(index_path.read_text(encoding="utf-8"), landing)
        self.assertEqual((self.public / "latest.json").read_bytes(), latest_bytes)
        self.assertEqual((target / channel.METADATA_NAME).read_bytes(), metadata_bytes)
        self.assertEqual((target / "index.html").read_text(encoding="utf-8"), release_html)

        # Pointer changelog or published_at drift forces pointer refresh on subsequent run.
        latest_path = self.public / "latest.json"
        drifted = json.loads(latest_path.read_text(encoding="utf-8"))
        drifted.pop("changelog", None)
        drifted["published_at"] = "2020-01-01T00:00:00Z"
        latest_path.write_text(json.dumps(drifted), encoding="utf-8")
        with self.mocks(release, local):
            self.p.run(self.config)
        refreshed = json.loads(latest_path.read_text(encoding="utf-8"))
        self.assertEqual(refreshed["changelog"], build["changelog"])
        self.assertEqual(refreshed["published_at"], release["published_at"])
        self.assertEqual(
            json.loads(metadata_bytes)["published_at"],
            refreshed["published_at"],
        )

    def test_publisher_ignores_default_release_boilerplate(self):
        release, _, local = self.build_fixture("1.5.4", 1)
        release["body"] = (
            "Follows the official RustDesk version with GeodomDesk customization. "
            "Immutable custom build assets are listed in geodomdesk-build.json."
        )
        with self.mocks(release, local):
            self.p.run(self.config)
        latest = json.loads((self.public / "latest.json").read_text(encoding="utf-8"))
        self.assertNotIn("changelog", latest)
        target = self.public / "releases/1.5.4-r1"
        metadata = json.loads((target / channel.METADATA_NAME).read_text(encoding="utf-8"))
        self.assertNotIn("changelog", metadata)

    def test_standalone_latest_falls_back_to_highest_stable_desk_tag(self):
        release, _, _ = self.build_fixture("1.5.5", 9)
        release["html_url"] = "https://github.com/owner/GeodomDesk/releases/tag/1.5.5"
        for tag in ("cli-v1.5.5-r90", "link-v0.3.1", "legacy-windows-v1.5.3-r14101"):
            pages = [
                ({"tag_name": tag}, '"unrelated"'),
                ([{"tag_name": tag}] * 19 + [{"tag_name": "1.5.4"}], None),
                ([dict(release, tag_name="1.6.0", draft=True),
                  dict(release, tag_name="1.7.1", prerelease=True), release], None),
            ]
            with self.subTest(tag=tag), mock.patch.object(self.p, "request_json", side_effect=pages) as api:
                selected, _, headers = self.p.release_info(self.config, self.state)
                self.assertEqual(selected, release)
                self.assertNotIn("If-None-Match", headers)
                self.assertIn("page=2", api.call_args.args[0])
                self.assertIsNone(json.loads((self.state / "github-release.json").read_bytes())["etag"])

    def test_wrong_native_identity_numeric_types_or_package_shape_are_rejected(self):
        release, build, local = self.build_fixture("1.5.5", 11)
        for field, value in (
            ("server", {"host": "wrong.invalid"}), ("android_package_id", "invalid"),
            ("android_certificate_sha256", "0" * 64), ("build_number", 11.0),
            ("schema_version", True),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.p.validate_build(dict(build, **{field: value}), release, self.config)
        apk = next(path for path in local.values() if path.suffix == ".apk")
        with mock.patch("packaging.android_release.verify_identity", side_effect=ValueError("certificate")):
            with self.assertRaisesRegex(ValueError, "certificate"):
                self.p.check_apk(apk, build, str(self.root))
        with zipfile.ZipFile(apk, "w") as archive:
            archive.writestr("classes.dex", b"fixture")
        with self.assertRaises(ValueError):
            self.p.check_apk(apk, build)
        exe = next(path for path in local.values() if path.suffix == ".exe")
        exe.write_bytes(b"MZ")
        with self.assertRaises(ValueError):
            self.p.check_exe(exe)

    def test_pointer_repairs_drift_and_uses_the_descriptor_date(self):
        release, _, local = self.build_fixture("1.5.5", 11)
        release["body"] = "GeodomDesk build artifacts and checksums are listed in geodomdesk-build.json."
        created_at = "2026-11-11T12:00:00Z"
        next(a for a in release["assets"] if a["name"] == channel.DESCRIPTOR)["created_at"] = created_at
        pointer = self.public / "latest.json"
        with self.mocks(release, local):
            self.p.run(self.config)
            expected = json.loads(pointer.read_bytes())
            self.assertEqual(expected["published_at"], created_at)
            self.assertNotIn("changelog", expected)
            for field, value in (
                ("android_url", "missing"), ("ubuntu_url", None), ("windows_url", ""),
                ("metadata_url", "bad"), ("version", "1.5.4"), ("build_number", 11.0),
                ("native_config", 1), ("windows_legacy_url", "wrong"),
            ):
                with self.subTest(field=field):
                    pointer.write_bytes(channel.stable_json(dict(expected, **{field: value})))
                    self.p.run(self.config)
                    self.assertEqual(pointer.read_bytes(), channel.stable_json(expected))
            pointer.write_bytes(channel.stable_json(dict(expected, version="1.5.4",
                                                         url=channel.release_url("1.5.5-r12"))))
            with self.assertRaisesRegex(ValueError, "roll back"):
                self.p.run(self.config)

    def test_portal_preflight_fails_before_activation_or_pointer_switch(self):
        release, _, local = self.build_fixture("1.5.5", 10)
        with self.mocks(release, local):
            self.p.run(self.config)
        config = dict(self.config, activate_portal=True)
        activation_path = self.state / "config.json"
        activation_path.write_bytes(b"{}")
        release, _, local = self.build_fixture("1.5.5", 11)
        entries = [self.public / "latest.json", self.public / "index.html", activation_path]
        before = [entry.read_bytes() for entry in entries]
        with self.mocks(release, local), mock.patch.object(self.p.subprocess, "run") as systemctl:
            for content in ("missing", self.p.END + self.p.START,
                            self.p.START * 2 + self.p.END):
                self.portal.write_text(content)
                with self.assertRaisesRegex(ValueError, "markers"):
                    self.p.run(config, activation_path=activation_path)
                systemctl.assert_not_called()
                self.assertEqual([entry.read_bytes() for entry in entries], before)
            self.portal.write_text(self.p.START + "previous" + self.p.END)
            for status in (0, 1):
                systemctl.return_value = subprocess.CompletedProcess([], status)
                with self.assertRaisesRegex(RuntimeError, "former builder"):
                    self.p.run(config)
                self.assertEqual([entry.read_bytes() for entry in entries], before)
            systemctl.return_value = subprocess.CompletedProcess([], 3)
            self.p.run(config, activation_path=activation_path)
            self.assertEqual(json.loads(activation_path.read_bytes()), config)
            self.assertEqual(activation_path.stat().st_mode & 0o777, 0o600)
            self.assertIn("1.5.5-r11", self.portal.read_text())
            self.assertEqual(json.loads(entries[0].read_bytes())["build_number"], 11)

    def test_activation_failure_reports_the_former_builder_state_and_never_restarts_it(self):
        config = dict(self.config, activate_portal=True)
        activation = self.state / "config.json"
        disabled = channel.stable_json(dict(config, enabled=False, activate_portal=False))
        activation.write_bytes(disabled)
        release, _, local = self.build_fixture("1.5.5", 11)
        pointer = self.public / "latest.json"
        before = self.portal.read_bytes()
        replace = os.replace

        def reject_pointer(source, target):
            if target == pointer:
                raise OSError(errno.ENOSPC, "synthetic disk-full")
            return replace(source, target)

        def simulate_systemctl(cmd, *, interrupt_stop=False, **kwargs):
            if interrupt_stop and cmd[1] == "stop":
                raise subprocess.CalledProcessError(1, cmd)
            return subprocess.CompletedProcess(cmd, 3 if cmd[1] == "is-active" else 0)

        with self.mocks(release, local), mock.patch.object(self.p.os, "replace", side_effect=reject_pointer):
            for interrupt_stop, state in ((True, "unconfirmed"), (False, "inactive-or-absent")):
                with self.subTest(state=state), mock.patch.object(
                    self.p.subprocess, "run",
                    side_effect=lambda cmd, **kw: simulate_systemctl(cmd, interrupt_stop=interrupt_stop, **kw)
                ) as systemctl:
                    with self.assertRaisesRegex(RuntimeError, "activate.py") as caught:
                        self.p.run(config, activation_path=activation)
                    status = json.loads((self.state / "status.json").read_bytes())
                    self.assertEqual((status["status"], status["stage"]), ("failed", "switch"))
                    self.assertEqual(status["former_builder"], state)
                    self.assertEqual(status["recovery"], str(caught.exception))
                    self.assertEqual(activation.read_bytes(), disabled)
                    self.assertEqual(self.portal.read_bytes(), before)
                    self.assertFalse(pointer.exists())
                    operations = [call.args[0][1] for call in systemctl.call_args_list]
                    expected = ["disable", "stop"] + ([] if interrupt_stop else ["is-active"] * 2)
                    self.assertEqual(operations, expected)
        with self.mocks(release, local), mock.patch.object(self.p.subprocess, "run", side_effect=simulate_systemctl):
            self.p.run(config, activation_path=activation)
        self.assertTrue(json.loads(activation.read_bytes())["enabled"])
        self.assertEqual(json.loads(pointer.read_bytes())["build_number"], 11)

    def test_late_switch_failure_restores_all_old_pages_and_retry_commits_once(self):
        config = dict(self.config, activate_portal=True)
        release, _, local = self.build_fixture("1.5.5", 10)
        with self.mocks(release, local), mock.patch.object(self.p, "check_former_builder"):
            self.p.run(config)
        pointer = self.public / "latest.json"
        entries = [pointer, self.public / "index.html", self.portal]
        before = [entry.read_bytes() for entry in entries]
        release, _, local = self.build_fixture("1.5.5", 11)
        real_replace = os.replace

        def reject_last(source, target):
            if target == pointer:
                self.assertIn("1.5.5-r11", self.portal.read_text())
                raise OSError(errno.ENOSPC, "synthetic disk-full")
            return real_replace(source, target)

        with self.mocks(release, local), mock.patch.object(self.p, "check_former_builder"):
            with mock.patch.object(self.p.os, "replace", side_effect=reject_last), self.assertRaises(OSError):
                self.p.run(config)
            self.assertEqual([entry.read_bytes() for entry in entries], before)
            status = json.loads((self.state / "status.json").read_bytes())
            self.assertEqual((status["status"], status["stage"], status["release_id"]),
                             ("failed", "switch", "1.5.5-r11"))
            self.assertFalse(list(self.root.rglob(".switch-*")))
            self.p.run(config)
            self.assertEqual(json.loads(pointer.read_bytes())["build_number"], 11)

    def test_an_unsigned_record_cannot_be_used_to_repair_the_pointer(self):
        release, _, local = self.build_fixture("1.5.5", 11)
        with self.mocks(release, local):
            self.p.run(self.config)
            pointer = self.public / "latest.json"
            original = pointer.read_bytes()
            manifest = self.public / "releases/1.5.5-r11/publication.json"
            changed = dict(json.loads(manifest.read_bytes()), changelog="unsigned alteration")
            manifest.write_bytes(channel.stable_json(changed))
            with self.assertRaisesRegex(ValueError, "signed metadata"):
                self.p.run(self.config)
            self.assertEqual(pointer.read_bytes(), original)

    def test_concurrent_portal_edit_survives_rollback(self):
        pointer = self.state / "latest.json"
        previous = self.portal.read_bytes()
        real_replace = os.replace

        def concurrent_edit(source, target):
            if target == pointer:
                self.portal.write_bytes(b"separate operator edit")
                raise OSError(errno.ENOSPC, "disk full")
            return real_replace(source, target)

        with mock.patch.object(self.p.os, "replace", side_effect=concurrent_edit):
            with self.assertRaisesRegex(RuntimeError, "partial rollback"):
                self.p.switch_entries([(self.portal, previous, b"new page", 0o644),
                                       (pointer, None, b"new pointer", 0o644)])
        self.assertEqual(self.portal.read_bytes(), b"separate operator edit")
        self.assertFalse(pointer.exists())


if __name__ == "__main__":
    unittest.main()
