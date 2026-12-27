"""Publish only verified, revision-specific workflow outputs from a main push."""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from release import channel
from release.build_inputs import check_newer_release


@dataclass
class Bundle:
    tag: str
    title: str
    notes: str
    files: list[Path]
    descriptor: Path | None = None
    build_number: int = 0


def desk_bundle(directory, repository, commit):
    descriptor = directory / channel.DESCRIPTOR
    data = json.loads(descriptor.read_bytes())
    version, number = data["version"], data["build_number"]
    revision = channel.make_release_id(version, number)
    if (data["repository"] != repository or data["source_commit"] != commit
            or data["release_id"] != revision):
        raise ValueError("Desk release differs from the workflow inputs")
    channel.require_password_free_config(data)
    channel.release_targets(data["artifacts"])
    files = []
    for item in [*data["artifacts"], data["source"]]:
        name = (f"geodomdesk-{revision}-source.tar.gz" if item is data["source"]
                else channel.file_name(revision, item["platform"], item["format"]))
        path = directory / name
        if (item["file_name"] != name or item["size"] != path.stat().st_size
                or item["sha256"] != channel.sha256(path)):
            raise ValueError(f"Local artifact disagrees with the build descriptor: {name}")
        files.append(path)
    return Bundle(version, f"GeodomDesk {version}", data.get("changelog", ""),
                  files, descriptor, number)


def checked_archive(path):
    checksum = path.with_name(path.name + ".sha256")
    digest = channel.sha256(path)
    if (path.stat().st_size <= 0 or checksum.read_text(encoding="utf-8").strip()
            not in (f"{digest}  {path.name}", f"{digest} *{path.name}")):
        raise ValueError(f"Invalid package checksum: {path.name}")
    return [path, checksum]


def cli_bundle(directory):
    windows, = directory.glob("geodomdesk-cli-*-windows-x64.zip")
    match = re.fullmatch(r"geodomdesk-cli-(\d+\.\d+\.\d+-r\d+)-windows-x64\.zip", windows.name)
    if not match:
        raise ValueError("Unexpected CLI package name")
    version = match[1]
    base_version, _ = channel.release_parts(version)
    ubuntu = directory / f"geodomdesk-cli-{version}-ubuntu-amd64.tar.gz"
    notes = channel.extract_changelog_section(
        Path("docs/standalone-cli-changelog.md").read_text(encoding="utf-8"), base_version, version)
    if not notes:
        raise ValueError(f"Missing CLI {version} changelog")
    return Bundle(f"cli-v{version}", f"GeodomDesk CLI {version}", notes,
                  checked_archive(windows) + checked_archive(ubuntu))


def link_bundle(directory, commit):
    cargo = Path("link/Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version = "(\d+\.\d+\.\d+)"$', cargo)
    if not match:
        raise ValueError("Missing GeodomLink version")
    version = match[1]
    base = f"GeodomLink-{version}"
    files = checked_archive(directory / f"{base}-windows-x64.zip")
    files += checked_archive(directory / f"{base}-linux-x64.tar.gz")
    source = directory / f"{base}-source.tar.gz"
    subprocess.run(["git", "archive", "--format=tar.gz", f"--prefix={base}-source/",
                    f"--output={source}", commit, "--", "link", "shared/windows", "LICENSE"],
                   check=True)
    source.with_name(source.name + ".sha256").write_text(
        f"{channel.sha256(source)}  {source.name}\n", encoding="utf-8")
    files += checked_archive(source)
    notes = channel.extract_changelog_section(
        Path("link/CHANGELOG.md").read_text(encoding="utf-8"), version)
    if not notes:
        raise ValueError(f"Missing GeodomLink {version} changelog")
    return Bundle(f"link-v{version}", f"GeodomLink {version}", notes, files)


def gh(*args, data=None):
    return subprocess.check_output(["gh", *args], input=channel.stable_json(data) if data else None)


def api(path, method=None, data=None):
    options = ["--method", method, "--input", "-"] if method else []
    return json.loads(gh("api", path, *options, data=data))


def missing_assets(release, files):
    """Never overwrite an existing binary, including one in a draft."""
    missing = []
    for path in files:
        matches = [item for item in release["assets"] if item["name"] == path.name]
        if not matches:
            missing.append(path)
        elif (len(matches) != 1 or matches[0].get("size") != path.stat().st_size
              or matches[0].get("digest") != "sha256:" + channel.sha256(path)):
            raise ValueError(f"Conflicting uploaded asset: {path.name}")
    return missing


def descriptor_identity(release):
    # Counters such as download_count can change during verification.
    return [(a.get("id"), a["size"], a.get("digest")) for a in release["assets"]
            if a["name"] == channel.DESCRIPTOR]


def descriptor_options(repo, bundle, release):
    """The shared Desk descriptor is the commit point for same-tag revisions."""
    current = [a for a in release["assets"] if a["name"] == channel.DESCRIPTOR]
    options = []
    if current:
        if len(current) != 1 or not 0 < current[0]["size"] <= 64 * 1024:
            raise ValueError("Ambiguous Desk descriptor")
        if current[0].get("digest") == "sha256:" + channel.sha256(bundle.descriptor):
            if current[0]["size"] != bundle.descriptor.stat().st_size:
                raise ValueError("Mismatched Desk descriptor size")
            return None
        raw = gh("release", "download", bundle.tag, "--repo", repo,
                 "--pattern", channel.DESCRIPTOR, "--output", "-")
        if (len(raw) != current[0]["size"]
                or current[0].get("digest") != "sha256:" + hashlib.sha256(raw).hexdigest()):
            raise ValueError("Desk descriptor changed during verification")
        previous = json.loads(raw)
        number = previous.get("build_number", 0)
        if (previous.get("repository") != repo or previous.get("version") != bundle.tag
                or type(number) is not int or number >= bundle.build_number
                or channel.release_parts(previous.get("release_id", bundle.tag))
                != (bundle.tag, number)):
            raise ValueError("Refusing a changed revision or descriptor rollback")
        options = ["--clobber"]
    return options


def check_unpublished_tag(repo, tag, commit):
    # A release can be deleted while the tag remains. Creating a new release
    # would silently reuse that tag, even with target_commitish specified.
    refs = api(f"repos/{repo}/git/matching-refs/tags/{tag}")
    for ref in refs:
        if ref["ref"] == "refs/tags/" + tag and (
                ref["object"]["type"] != "commit" or ref["object"]["sha"] != commit):
            raise ValueError("An existing tag belongs to a different source commit")


def publish(repo, commit, bundle):
    path = f"repos/{repo}/releases"
    pages = json.loads(gh("api", "--paginate", "--slurp", path + "?per_page=100"))
    releases = [r for page in pages for r in page]
    if bundle.descriptor:
        latest = channel.latest_desk_release(releases)
        if latest:
            check_newer_release(latest, bundle.tag, bundle.build_number)
    matching = [r for r in releases if r["tag_name"] == bundle.tag]
    if len(matching) > 1:
        raise ValueError("Ambiguous release tag")
    if not matching or matching[0]["draft"]:
        check_unpublished_tag(repo, bundle.tag, commit)
    if matching:
        release = matching[0]
    else:
        release = api(path, "POST", {
            "tag_name": bundle.tag, "target_commitish": commit, "name": bundle.title,
            "body": bundle.notes, "draft": True, "make_latest": "false",
        })
    if release["prerelease"] or release["tag_name"] != bundle.tag:
        raise ValueError("Unexpected release identity")
    if release["draft"]:
        if release["target_commitish"] != commit:
            raise ValueError("Draft belongs to a different source commit")
    elif not bundle.descriptor:
        tag = api(f"repos/{repo}/git/ref/tags/{bundle.tag}")["object"]
        if bundle.tag.startswith("link-v") and tag["type"] == "commit" and tag["sha"] != commit:
            print(f"::notice::{bundle.tag} is already published. Keeping the existing tag "
                  "and retaining this build as a candidate only.")
            return
        if tag["type"] != "commit" or tag["sha"] != commit:
            raise ValueError("Bump the product version before publishing another commit")

    endpoint = f'{path}/{release["id"]}'
    if bundle.descriptor:
        check_newer_release(release, bundle.tag, bundle.build_number)
        previous = descriptor_identity(release)
        options = descriptor_options(repo, bundle, release)
    missing = missing_assets(release, bundle.files)
    if missing:
        if not release["draft"] and not bundle.descriptor:
            raise ValueError("Published standalone release is incomplete")
        gh("release", "upload", bundle.tag, *map(str, missing), "--repo", repo)
        release = api(endpoint)
    if missing_assets(release, bundle.files):
        raise ValueError("Upload verification failed")
    expected = list(bundle.files)
    if bundle.descriptor:
        check_newer_release(release, bundle.tag, bundle.build_number)
        if previous != descriptor_identity(release):
            raise ValueError("Desk descriptor changed during upload")
        if options is not None:
            gh("release", "upload", bundle.tag, str(bundle.descriptor), "--repo", repo, *options)
        expected.append(bundle.descriptor)
        release = api(endpoint)
    elif len(release["assets"]) != len(expected):
        raise ValueError("Unexpected standalone release assets")
    if missing_assets(release, expected):
        raise ValueError("Release verification failed")
    if release["draft"] or bundle.descriptor:
        api(endpoint, "PATCH", {
            "body": bundle.notes, "draft": False,
            "make_latest": "true" if bundle.descriptor else "false",
        })
    final = api(endpoint)
    if (final["draft"] or final["prerelease"] or final["tag_name"] != bundle.tag
            or missing_assets(final, expected)):
        raise ValueError("Published release differs from the verified packages")
    if release["draft"] and not bundle.descriptor:
        tag = api(f"repos/{repo}/git/ref/tags/{bundle.tag}")["object"]
        if tag["type"] != "commit" or tag["sha"] != commit:
            raise ValueError("Published standalone tag does not match the build commit")
    print(f"Verified {bundle.tag} ({commit}): {len(expected)} checked assets")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("product", choices=["desk", "cli", "link"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    commit = os.environ["GITHUB_SHA"]
    if (os.environ.get("GITHUB_EVENT_NAME") != "push"
            or os.environ.get("GITHUB_REF") != "refs/heads/main"
            or not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo)
            or not re.fullmatch("[a-f0-9]{40}", commit)
            or subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() != commit):
        raise ValueError("Only a verified main push can publish")
    if args.product == "desk":
        bundle = desk_bundle(args.directory, repo, commit)
    elif args.product == "cli":
        bundle = cli_bundle(args.directory)
    else:
        bundle = link_bundle(args.directory, commit)
    publish(repo, commit, bundle)


if __name__ == "__main__":
    main()
