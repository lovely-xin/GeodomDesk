import hashlib
import io
import json
import os
from pathlib import Path
import stat
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from release import windows_engine as engine


def dll():
    data = bytearray(256)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 128)
    struct.pack_into("<4sH16xH", data, 128, b"PE\0\0", 0x8664, 0x2000)
    return bytes(data)


def archive(files):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", zipfile.ZIP_DEFLATED) as package:
        for name, value in files.items():
            package.writestr(name, value)
    return stream.getvalue()


class WindowsEngineTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.bundle = self.root / "engine-bundle"
        self.revision = "a" * 40
        self.key = "b" * 64
        self.record = engine.metadata(dll(), self.revision, self.key)
        self.files = {engine.DLL: dll(), "revision": (self.revision + "\r\n").encode(),
                      "engine.json": json.dumps(self.record).encode()}
        self.artifact = {
            "id": 81, "name": "flutter-windows-engine-" + self.key, "expired": False,
            "expires_at": "2099-12-01T00:00:00Z",
            "workflow_run": {"id": 15, "repository_id": 23, "head_repository_id": 23,
                             "head_branch": "main", "head_sha": "c" * 40},
        }
        self.run = {"id": 15, "repository": {"id": 23}, "head_repository": {"id": 23},
                    "head_branch": "main", "head_sha": "c" * 40, "event": "push",
                    "path": engine.WORKFLOW, "status": "completed", "conclusion": "success"}
        self.set_archive(archive(self.files))
        self.candidates = [self.artifact]
        env = patch.dict(os.environ, GITHUB_REPOSITORY_ID="23", CACHE_HIT="false")
        env.start()
        self.addCleanup(env.stop)
        stub = patch.object(engine, "github", side_effect=self.api)
        self.requests = stub.start()
        self.addCleanup(stub.stop)

    def set_archive(self, data):
        self.data = data
        self.artifact.update(size_in_bytes=len(data), digest="sha256:" + hashlib.sha256(data).hexdigest())

    def api(self, path, timeout=10):
        if path == "artifacts?name=" + self.artifact["name"] + "&per_page=100":
            return json.dumps({"artifacts": self.candidates})
        if path.startswith("workflows/build-client.yml/runs?"):
            return json.dumps({"workflow_runs": [self.run]})
        if path == "artifacts/81/zip":
            return self.data
        self.fail(f"Unexpected request: {path}")

    def restore(self):
        return engine.restore(self.bundle, self.key, self.revision)

    def test_cache_miss_then_exact_hit_without_network(self):
        self.assertEqual(self.restore(), "artifact")
        self.assertEqual(engine.local_files(self.bundle), self.files)
        self.requests.reset_mock()
        with patch.dict(os.environ, CACHE_HIT="true"):
            self.assertEqual(self.restore(), "cache")
        self.requests.assert_not_called()

    def test_bad_cache_tries_older_successful_main_before_building(self):
        self.bundle.mkdir()
        for name, value in self.files.items():
            (self.bundle / name).write_bytes(value)
        (self.bundle / engine.DLL).write_bytes(dll() + b"truncated")
        self.candidates[:0] = [dict(self.artifact, expired=True)] * 5
        self.candidates.insert(0, dict(self.artifact, digest="sha256:" + "0" * 64))
        with patch.dict(os.environ, CACHE_HIT="true"):
            self.assertEqual(self.restore(), "artifact")
        self.assertEqual(engine.local_files(self.bundle), self.files)

    def test_artifact_provenance_must_match_before_download(self):
        for target, field, wrong in [
            (self.artifact["workflow_run"], "repository_id", 99),
            (self.artifact["workflow_run"], "head_repository_id", 99),
            (self.artifact["workflow_run"], "head_branch", "feature"),
            (self.artifact, "expired", True),
            (self.artifact, "expires_at", None),
            (self.artifact, "expires_at", "2020-03-01T00:00:00Z"),
            (self.artifact, "size_in_bytes", engine.MAX_ARCHIVE + 1),
            (self.artifact, "digest", None),
            (self.run, "id", 14),
            (self.run, "head_sha", "e" * 40),
            (self.run, "event", "pull_request"),
            (self.run, "event", "workflow_dispatch"),
            (self.run, "path", ".github/workflows/other.yml"),
            (self.run, "head_branch", "not-main"),
            (self.run, "head_repository", {"id": 99}),
            (self.run, "repository", {"id": 99}),
            (self.run, "status", "in_progress"),
            (self.run, "conclusion", "failure"),
        ]:
            with self.subTest(field=field, value=wrong), patch.dict(target, {field: wrong}):
                self.requests.reset_mock()
                self.assertEqual(self.restore(), "build")
                self.assertFalse(any("/zip" in c.args[0] for c in self.requests.call_args_list))

    def test_incomplete_cache_and_api_failures_leave_clean_build_directory(self):
        for problem in (subprocess.TimeoutExpired("gh", 10), FileNotFoundError("gh"),
                        subprocess.CalledProcessError(403, "gh"), ValueError("invalid json")):
            with self.subTest(problem=type(problem)):
                self.requests.side_effect = problem
                self.assertEqual(self.restore(), "build")
        self.bundle.mkdir()
        (self.bundle / "revision").write_bytes(b"old")
        with patch.dict(os.environ, CACHE_HIT="true"):
            self.assertEqual(self.restore(), "build")
        self.assertFalse(self.bundle.exists())

    def test_bad_index_or_missing_toolchain_cannot_skip_the_build(self):
        self.assertEqual(engine.restore(self.bundle, "", self.revision), "build")
        self.requests.assert_not_called()
        for invalid in [None, {}, [], [None], [dict(self.artifact, workflow_run=None)]]:
            with self.subTest(index=invalid):
                self.candidates = invalid
                self.assertEqual(self.restore(), "build")

    def test_rejects_bad_archives_even_if_the_service_digest_matches(self):
        symlink = zipfile.ZipInfo(engine.DLL)
        symlink.external_attr = (stat.S_IFLNK | 0o777) << 16
        other = {k: v for k, v in self.files.items() if k != engine.DLL}
        for files in [
            other, {**self.files, "../outside": b"extra"}, {**other, symlink: b"target"},
            dict(self.files, revision=b"x" * 130), dict(self.files, revision=b"wrong"),
            {**self.files, engine.DLL: dll() + b"changed"},
            {**self.files, engine.DLL: b"not a DLL"},
            {**self.files, "engine.json": json.dumps(dict(self.record, inputs="0" * 64))},
        ]:
            with self.subTest(names=list(files)):
                self.set_archive(archive(files))
                self.assertEqual(self.restore(), "build")
                self.assertFalse(self.bundle.exists())
        self.assertFalse((self.root / "outside").exists())
        self.set_archive(b"not a ZIP")
        self.assertEqual(self.restore(), "build")
        self.set_archive(archive(self.files))
        self.data = self.data[:-1] + b"X"
        self.assertEqual(self.restore(), "build")

    def test_configuration_and_recipe_changes_invalidate_the_key(self):
        paths = [".github/workflows/windows-engine.yml", "distribution/packaging/windows_flutter.ps1",
                 "distribution/windows/engine/angle-resize.patch",
                 "distribution/windows/engine/window-composition.patch"]
        env = dict(RUNNER_OS="Windows", RUNNER_ARCH="X64", FLUTTER_ENGINE_REV=self.revision,
                   CLANG_REV="clang", DEPOT_TOOLS_REV="depot")
        tools = dict(vs="17", msvc="14", sdks=["10"])
        for name in paths:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"original")
        key = engine.fingerprint(self.root, env, tools)
        env.update(GITHUB_SHA="unused", BUILD_NUMBER="unused")
        self.assertEqual(engine.fingerprint(self.root, env, tools), key)
        for data in (env, tools):
            for field in set(data) - {"RUNNER_OS", "RUNNER_ARCH", "GITHUB_SHA", "BUILD_NUMBER"}:
                with self.subTest(field=field), patch.dict(data, {field: "changed"}):
                    self.assertNotEqual(engine.fingerprint(self.root, env, tools), key)
        for name in paths:
            path = self.root / name
            path.write_bytes(b"changed")
            self.assertNotEqual(engine.fingerprint(self.root, env, tools), key)
            path.write_bytes(b"original")
        with self.assertRaises(ValueError):
            engine.fingerprint(self.root, dict(env, RUNNER_ARCH="ARM64"), tools)

    def test_fresh_build_and_cached_copy_must_have_same_recorded_digest(self):
        self.bundle.mkdir()
        for name in ("revision", engine.DLL):
            (self.bundle / name).write_bytes(self.files[name])
        output = self.root / "outputs"
        with patch.dict(os.environ, RUNNER_TEMP=str(self.root), ENGINE_SOURCE="build",
                        ENGINE_KEY=self.key, FLUTTER_ENGINE_REV=self.revision, GITHUB_OUTPUT=str(output)), \
                patch("sys.argv", ["windows_engine.py", "verify"]):
            engine.main()
            os.environ["ENGINE_SOURCE"] = "cache"
            engine.main()
            self.assertEqual(output.read_text().splitlines(), ["sha256=" + self.record["sha256"]] * 2)
            (self.bundle / engine.DLL).write_bytes(dll() + b"bad")
            with self.assertRaises(ValueError):
                engine.main()
