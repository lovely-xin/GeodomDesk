"""In-memory GitHub responses. No API, credentials, or real releases."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from release import build_scope, channel, github_release as gh


class ScopeTests(unittest.TestCase):
    def test_platform_selection_never_reuses_a_partial_matrix_for_a_full_release(self):
        for product in ("desk", "link"):
            full = ["windows", "ubuntu"] + (["android"] if product == "desk" else [])
            for event in ("push", "pull_request"):
                self.assertEqual(build_scope.platforms(product, event, {}, []), full)
                shared = ["shared/windows/flutter_runner.cpp"]
                for paths in (shared, shared + ["source/AGENTS.md", "link/docs/usage.md"]):
                    self.assertEqual(build_scope.platforms(product, event, {}, paths), ["windows"])
                changed = "source/src/common.rs" if product == "desk" else "link/src/lib.rs"
                self.assertEqual(build_scope.platforms(product, event, {}, shared + [changed]), full)
            for scope in full + ["all"]:
                self.assertEqual(build_scope.platforms(product, "workflow_dispatch",
                                                       {"inputs": {"scope": scope}}, []),
                                 full if scope == "all" else [scope])
        self.assertEqual(build_scope.platforms("desk", "push",
                                               {"head_commit": {"message": "fix [cli-only]"}}, []),
                         ["windows", "ubuntu"])
        self.assertEqual(build_scope.platforms("desk", "workflow_dispatch",
                                               {"inputs": {"validate_android": "true"}}, []),
                         ["windows", "ubuntu", "android"])
        with self.assertRaises(ValueError):
            build_scope.platforms("link", "workflow_dispatch", {"inputs": {"scope": "android"}}, [])

    def test_dispatch_and_pull_request_cannot_reach_the_release_api(self):
        for event in ("workflow_dispatch", "pull_request"):
            env = {"GITHUB_REPOSITORY": "example/desk", "GITHUB_SHA": "1" * 40,
                   "GITHUB_EVENT_NAME": event, "GITHUB_REF": "refs/heads/main"}
            with patch.dict(os.environ, env), patch.object(gh, "gh") as api, patch(
                    "sys.argv", ["publish", "desk", "unused"]), self.assertRaises(ValueError):
                gh.main()
            api.assert_not_called()


class PublishingTests(unittest.TestCase):
    repo = "example/GeodomDesk"
    commit = "c" * 40

    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.uploads = []
        self.edits = []
        self.remote = None
        self.tag_commit = self.commit
        self.payloads = [self.write(f"geodomdesk-1.5.5-r11-{suffix}", b"inert")
                         for suffix in ("windows-x64.exe", "ubuntu-amd64.deb",
                                        "android-arm64.apk", "source.tar.gz")]
        self.descriptor = self.write(channel.DESCRIPTOR, self.metadata(11))
        self.bundle = gh.Bundle("1.5.5", "Desk", "notes", self.payloads, self.descriptor, 11)
        mock = patch.object(gh, "gh", side_effect=self.request)
        mock.start()
        self.addCleanup(mock.stop)

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def metadata(self, number):
        return channel.stable_json({
            "repository": self.repo, "source_commit": self.commit, "version": "1.5.5",
            "build_number": number, "release_id": f"1.5.5-r{number}",
        })

    @staticmethod
    def asset(path):
        return {"name": path.name, "size": path.stat().st_size, "digest": "sha256:" + channel.sha256(path)}

    def existing(self, assets):
        self.remote = {"id": 17, "tag_name": self.bundle.tag, "draft": False, "prerelease": False,
                       "target_commitish": self.commit, "assets": assets}

    def request(self, *args, data=None):
        if args[:2] == ("api", "--paginate"):
            others = [{"tag_name": "cli-v1.5.5-r90"}, {"tag_name": "link-v0.3.0"}]
            return channel.stable_json([others, [self.remote] if self.remote else []])
        if args[0] == "api":
            if "/git/matching-refs/tags/" in args[1]:
                return channel.stable_json([{"ref": "refs/tags/" + self.bundle.tag,
                                             "object": {"type": "commit", "sha": self.tag_commit}}])
            if "/git/ref/tags/" in args[1]:
                return channel.stable_json({"object": {"type": "commit", "sha": self.tag_commit}})
            if data:
                self.edits.append(data)
                if args[3] == "POST":
                    self.assertIsNone(self.remote)
                    self.existing([])
                self.remote.update(data)
            return channel.stable_json(self.remote)
        if args[:2] == ("release", "download"):
            self.remote["assets"][0]["download_count"] = 1
            return self.remote_descriptor
        self.assertEqual(args[:2], ("release", "upload"))
        for filename in args[3:args.index("--repo")]:
            path = Path(filename)
            self.uploads.append(path.name)
            if "--clobber" in args:
                self.assertEqual(path.name, channel.DESCRIPTOR)
                self.remote["assets"] = [a for a in self.remote["assets"] if a["name"] != path.name]
            self.assertNotIn(path.name, [a["name"] for a in self.remote["assets"]])
            self.remote["assets"].append(self.asset(path))
        return b""

    def publish(self):
        with contextlib.redirect_stdout(io.StringIO()):
            gh.publish(self.repo, self.commit, self.bundle)

    def test_partial_upload_retries_only_missing_files_then_descriptor(self):
        for uploaded in (self.payloads[:1], self.payloads[1:2], self.payloads):
            with self.subTest(count=len(uploaded)):
                self.uploads.clear()
                self.existing([self.asset(path) for path in uploaded])
                self.publish()
                self.assertEqual(self.uploads, [p.name for p in self.payloads if p not in uploaded]
                                 + [channel.DESCRIPTOR])
                self.assertEqual(self.edits[-1]["make_latest"], "true")
                self.uploads.clear()
                self.publish()
                self.assertEqual(self.uploads, [])

    def test_only_an_older_descriptor_may_be_replaced(self):
        for revision in (10, 11, 12):
            self.remote_descriptor = self.metadata(revision) + b" "
            old = self.write(f"r{revision}/" + channel.DESCRIPTOR, self.remote_descriptor)
            self.existing([self.asset(old)] + [self.asset(path) for path in self.payloads[:-1]])
            self.uploads.clear()
            if revision == 10:
                self.publish()
                self.assertEqual(self.uploads, [self.payloads[-1].name, channel.DESCRIPTOR])
            else:
                with self.assertRaises(ValueError):
                    self.publish()
                self.assertEqual(self.uploads, [])

    def test_mismatches_and_rollbacks_are_never_clobbered(self):
        for asset in (dict(self.asset(self.payloads[0]), digest="sha256:" + "0" * 64),
                      dict(self.asset(self.payloads[2]), size=12),
                      self.asset(self.write("geodomdesk-1.5.5-r12-source.tar.gz", b"future"))):
            self.existing([asset])
            with self.assertRaises(ValueError):
                self.publish()
            self.assertEqual(self.uploads, [])
            self.assertEqual(self.edits, [])

    def test_draft_resume_rechecks_the_commit_and_preserves_uploaded_bytes(self):
        self.existing([self.asset(self.payloads[0])])
        self.remote["draft"] = True
        self.remote["target_commitish"] = "a" * 40
        with self.assertRaisesRegex(ValueError, "Draft"):
            self.publish()
        self.assertEqual((self.edits, self.uploads), ([], []))
        self.remote["target_commitish"] = self.commit
        self.publish()
        self.assertFalse(self.remote["draft"])
        self.assertEqual(self.uploads, [p.name for p in self.payloads[1:]] + [channel.DESCRIPTOR])

    def test_a_stray_tag_or_changed_descriptor_is_rejected_before_any_upload(self):
        self.tag_commit = "a" * 40
        with self.assertRaisesRegex(ValueError, "existing tag"):
            self.publish()
        old = self.write("previous/" + channel.DESCRIPTOR, self.metadata(10))
        self.existing([self.asset(old)])
        self.remote_descriptor = self.metadata(11)
        with self.assertRaisesRegex(ValueError, "descriptor changed"):
            self.publish()
        self.assertEqual((self.uploads, self.edits), ([], []))

    def test_standalone_tag_is_published_without_claiming_latest_and_is_immutable(self):
        for tag in ("cli-v1.5.5-r91", "link-v0.3.1"):
            self.remote = None
            self.tag_commit = self.commit
            self.bundle = gh.Bundle(tag, tag, "notes", [self.write("fixture.zip", b"test archive")])
            self.publish()
            self.assertTrue(all(edit["make_latest"] == "false" for edit in self.edits))
            self.assertFalse(self.remote["draft"])
            self.edits.clear()
            self.uploads.clear()
            self.publish()
            self.tag_commit = "a" * 40
            if tag.startswith("link-"):
                self.publish()  # unchanged Link version only produces a candidate
            else:
                with self.assertRaises(ValueError):
                    self.publish()
            self.assertEqual((self.edits, self.uploads), ([], []))

    def test_cli_notes_only_describe_the_packaged_version(self):
        notes = self.write("docs/standalone-cli-changelog.md",
                           b"## 1.5.5\n- current\n## 1.5.5-r90\n- previous")
        for ext in ("windows-x64.zip", "ubuntu-amd64.tar.gz"):
            name = f"geodomdesk-cli-1.5.5-r91-{ext}"
            archive = self.write(name, b"fixture")
            self.write(name + ".sha256", f"{channel.sha256(archive)}  {name}\n".encode())
        previous = Path.cwd()
        try:
            os.chdir(self.root)
            self.assertEqual(gh.cli_bundle(self.root).notes, "- current")
            notes.write_text("## 1.5.5-r90\n- previous", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Missing CLI"):
                gh.cli_bundle(self.root)
        finally:
            os.chdir(previous)

    def test_invalid_or_renamed_sidecar_blocks_publication(self):
        package = self.write("link.zip", b"fixture")
        checksum = self.write("link.zip.sha256", f"{channel.sha256(package)}  link.zip\n".encode())
        self.assertEqual(gh.checked_archive(package), [package, checksum])
        for wrong in (b"", b"checksum", f"{channel.sha256(package)}  other.zip\n".encode()):
            checksum.write_bytes(wrong)
            with self.assertRaises(ValueError):
                gh.checked_archive(package)

    @unittest.skipUnless(os.name == "posix", "Git archive fixture uses the Linux release environment")
    def test_link_archive_contains_the_shared_runner_and_only_link_source(self):
        files = {
            "link/Cargo.toml": b'[package]\nversion = "0.3.1"\n',
            "link/CHANGELOG.md": b"## 0.3.1\n- latest\n## 0.3.0\n- previous",
            "link/src/lib.rs": b"// source", "shared/windows/flutter_runner.cpp": b"// shared",
            "LICENSE": b"fixture", "source/Cargo.toml": b"not Link",
        }
        for path, data in files.items():
            self.write(path, data)
        for extension in ("windows-x64.zip", "linux-x64.tar.gz"):
            name = "GeodomLink-0.3.1-" + extension
            path = self.write("dist/" + name, b"fixture")
            self.write("dist/" + name + ".sha256", f"{channel.sha256(path)}  {name}\n".encode())
        previous = Path.cwd()
        try:
            os.chdir(self.root)
            subprocess.run(["git", "init", "-q"], check=True)
            subprocess.run(["git", "add", "--", *files], check=True)
            tree = subprocess.check_output(["git", "write-tree"], text=True).strip()
            bundle = gh.link_bundle(self.root / "dist", tree)
        finally:
            os.chdir(previous)
        self.assertEqual((bundle.tag, bundle.notes, len(bundle.files)), ("link-v0.3.1", "- latest", 6))
        with tarfile.open(bundle.files[-2]) as archive:
            names = {m.name.partition("/")[2] for m in archive if m.isfile()}
            self.assertEqual(names, set(files) - {"source/Cargo.toml"})
