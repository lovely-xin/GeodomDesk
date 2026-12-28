#!/usr/bin/env python3
"""Verify native GitHub Releases and publish the signed GeodomDesk update channel."""
import argparse
import base64
import contextlib
import concurrent.futures
import datetime
import errno
import fcntl
import hashlib
import html
from html.parser import HTMLParser
import http.client
import json
import logging
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from release import channel
LIMIT = 512 * 1024 * 1024
START = "<!-- rustdesk-downloads:start -->"
END = "<!-- rustdesk-downloads:end -->"
USER_AGENT = "GeodomDesk-Publisher/1"
RANGE_CHUNK_BYTES = 4 * 1024 * 1024
OFFICIAL_ASSET_TIMEOUT = 25
ASSET_IDLE_TIMEOUT = 10
DEFAULT_ASSET_ACCELERATORS = ("https://gh-proxy.org/", "https://ghfast.top/")
API_RETRY_DELAYS = (0.5, 1.5)


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def atomic_bytes(path, content, mode=0o644):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, name = tempfile.mkstemp(prefix="." + path.name, dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(name, mode)
        os.replace(name, path)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(name)


def save_json(path, value, mode=0o644):
    atomic_bytes(path, channel.stable_json(value), mode)


def validate_repository(repository):
    if not isinstance(repository, str) or not re.fullmatch(
        r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository
    ):
        raise ValueError("Configure repository as owner/repository")
    if (
        any(part in (".", "..") for part in repository.split("/"))
        or repository.lower() == "rustdesk/rustdesk"
    ):
        raise ValueError("Use your own GeodomDesk build repository")
    return repository


def request_json(url, headers=None):
    req_headers = {
        "User-Agent": USER_AGENT,
        "Accept": "application/vnd.github+json",
        **(headers or {}),
    }
    for attempt in range(len(API_RETRY_DELAYS) + 1):
        request = urllib.request.Request(url)
        for name, value in req_headers.items():
            if name.lower() == "authorization":
                request.add_unredirected_header(name, value)
            else:
                request.add_header(name, value)
        try:
            with urllib.request.urlopen(request, timeout=40) as response:
                data = response.read(2 * 1024 * 1024 + 1)
                if len(data) > 2 * 1024 * 1024:
                    raise ValueError("GitHub response exceeds size limit")
                return json.loads(data), response.headers.get("ETag")
        except urllib.error.HTTPError as error:
            if attempt >= len(API_RETRY_DELAYS) or error.code not in (500, 502, 503, 504):
                raise
            error.close()
            logging.warning("GitHub API %s failed with HTTP %d; retrying", url, error.code)
        except (urllib.error.URLError, http.client.HTTPException, TimeoutError, OSError) as error:
            if attempt >= len(API_RETRY_DELAYS):
                raise
            logging.warning("GitHub API %s failed (%s); retrying", url, type(error).__name__)
        time.sleep(API_RETRY_DELAYS[attempt])


def release_info(config, state):
    repo = validate_repository(config["repository"])
    headers = {}
    token_path = config.get("github_token_file")
    if token_path:
        token = Path(token_path).read_text().strip()
        if not token or "\n" in token or "\r" in token:
            raise ValueError("Invalid GitHub token file")
        headers["Authorization"] = "Bearer " + token
    cached_path = state / "github-release.json"
    cached = None
    if cached_path.exists():
        try:
            cached = json.loads(cached_path.read_text())
            if cached.get("repository") != repo:
                cached = None
            elif cached.get("etag"):
                headers["If-None-Match"] = cached["etag"]
        except (ValueError, KeyError, TypeError):
            cached = None
    api = "https://api.github.com/repos/" + repo
    try:
        release, etag = request_json(api + "/releases/latest", headers)
    except urllib.error.HTTPError as error:
        if error.code == 304 and cached:
            release, etag = cached["release"], cached.get("etag")
        elif error.code == 404:
            release, etag = {}, None
        else:
            raise
        error.close()
    headers.pop("If-None-Match", None)
    if not channel.latest_desk_release([release]):
        # A standalone release must not stall Desk, even if it was marked Latest.
        # Its ETag says nothing about future changes to the selected Desk assets.
        etag = None
        candidates = []
        page_number = 1
        while True:
            page, _ = request_json(api + f"/releases?per_page=20&page={page_number}", headers)
            if not isinstance(page, list):
                raise ValueError("Expected a GitHub release list")
            candidate = channel.latest_desk_release(page)
            if candidate:
                candidates.append(candidate)
            if len(page) < 20:
                break
            page_number += 1
        release = channel.latest_desk_release(candidates)
        if not release:
            raise ValueError("No stable GeodomDesk release found")
    version = release.get("tag_name")
    channel.version_tuple(version)
    if (
        release.get("draft")
        or release.get("prerelease")
        or release.get("html_url") != f"https://github.com/{repo}/releases/tag/{version}"
    ):
        raise ValueError("Expected a stable release from the configured build repository")
    if not cached or cached.get("etag") != etag or cached.get("release") != release:
        save_json(cached_path, {"repository": repo, "etag": etag, "release": release}, 0o600)
    return release, api, headers


def accelerator_prefixes(config):
    if "github_asset_accelerators" not in config:
        prefixes = list(DEFAULT_ASSET_ACCELERATORS)
    else:
        prefixes = config["github_asset_accelerators"]
    if not isinstance(prefixes, list) or len(prefixes) > 5:
        raise ValueError("Configure up to five GitHub asset accelerator prefixes")
    result = []
    for prefix in prefixes:
        if not isinstance(prefix, str) or not re.fullmatch(
            r"https://[A-Za-z0-9.-]+(?::443)?(?:/[A-Za-z0-9_/-]*)?", prefix
        ):
            raise ValueError("GitHub asset accelerator requires an HTTPS prefix")
        prefix = prefix.rstrip("/") + "/"
        if prefix not in result:
            result.append(prefix)
    return tuple(result)


def prefer_accelerators(config):
    value = config.get("github_prefer_accelerators", True)
    if not isinstance(value, bool):
        raise ValueError("github_prefer_accelerators must be a boolean")
    return value


class DownloadRedirect(urllib.request.HTTPRedirectHandler):
    def __init__(self, accelerator_host=None):
        self.accelerator_host = accelerator_host

    def redirect_request(self, request, fp, code, msg, headers, newurl):
        parsed = urllib.parse.urlsplit(newurl)
        host = parsed.hostname or ""
        if (
            parsed.scheme != "https"
            or parsed.username is not None
            or parsed.port not in (None, 443)
            or not (
                host == "github.com"
                or host.endswith(".githubusercontent.com")
                or (
                    self.accelerator_host is not None
                    and (host == self.accelerator_host or host.endswith("." + self.accelerator_host))
                )
            )
        ):
            raise ValueError("Unexpected GitHub asset redirect")
        redirected = super().redirect_request(request, fp, code, msg, headers, newurl)
        if redirected:
            redirected.remove_header("Authorization")
        return redirected


def select_asset(release, name, api):
    if not re.fullmatch(r"[A-Za-z0-9._-]+", name):
        raise ValueError("Unsafe release asset name")
    found = [a for a in release.get("assets", []) if a.get("name") == name]
    if len(found) != 1:
        raise ValueError("Release is missing a unique asset: " + name)
    asset = found[0]
    repo = api.removeprefix("https://api.github.com/repos/")
    if (
        not re.fullmatch(re.escape(api) + r"/releases/assets/[0-9]+", asset.get("url", ""))
        or asset.get("browser_download_url")
        != f'https://github.com/{repo}/releases/download/{release["tag_name"]}/{name}'
        or not re.fullmatch(r"sha256:[0-9a-f]{64}", asset.get("digest", ""))
        or type(asset.get("size")) is not int
        or not 0 < asset["size"] <= LIMIT
    ):
        raise ValueError("Invalid GitHub release asset: " + name)
    return asset


class _AssetDeadline(TimeoutError):
    pass


def _asset_timeout(deadline):
    if deadline is None:
        return 60
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise _AssetDeadline("Asset download time limit exceeded")
    return min(remaining, ASSET_IDLE_TIMEOUT)


def _asset_blocks(response, limit, deadline):
    while limit:
        _asset_timeout(deadline)
        block = response.read1(min(limit, 256 * 1024))
        _asset_timeout(deadline)
        if not block:
            break
        limit -= len(block)
        yield block


def _resolve_range_url(url, expected_size, headers, opener, deadline=None):
    request = urllib.request.Request(
        url, headers={**headers, "Range": "bytes=0-0"}
    )
    with opener.open(request, timeout=_asset_timeout(deadline)) as response:
        if (
            response.status != 206
            or response.headers.get("Content-Range") != f"bytes 0-0/{expected_size}"
        ):
            raise ValueError("Unexpected GitHub range response")
        return response.geturl()


def _download_asset(asset, final, url, headers, deadline=None, accelerator_host=None):
    size = asset["size"]
    headers = {**headers, "User-Agent": USER_AGENT, "Accept": "application/octet-stream"}
    fd, temp = tempfile.mkstemp(prefix=".download-", dir=final.parent)
    try:
        request = urllib.request.Request(url, headers=headers)
        if size > RANGE_CHUNK_BYTES:
            request.add_header("Range", "bytes=0-0")
        opener = urllib.request.build_opener(DownloadRedirect(accelerator_host))
        length = 0
        with os.fdopen(fd, "wb") as stream:
            with opener.open(request, timeout=_asset_timeout(deadline)) as response:
                ranged = response.status == 206
                if ranged:
                    if response.headers.get("Content-Range") != f"bytes 0-0/{size}":
                        raise ValueError("Unexpected GitHub range response")
                    range_url = response.geturl()
                else:
                    for block in _asset_blocks(response, size + 1, deadline):
                        length += len(block)
                        if length > size:
                            raise ValueError("Download exceeds declared size")
                        stream.write(block)
            if ranged:
                stream.truncate(size)
                download_ranges(
                    range_url, size, stream.fileno(), headers, opener=opener,
                    resolve_url=lambda: _resolve_range_url(url, size, headers, opener, deadline),
                    deadline=deadline,
                )
                length = size
        _asset_timeout(deadline)
        if length != size or channel.sha256(temp) != asset["digest"][7:]:
            raise ValueError("Release asset size or SHA256 mismatch")
        os.replace(temp, final)
        return final
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temp)


def download(asset, cache, headers, accelerators=(), prefer_accelerators=True, route_state=None):
    digest = asset["digest"][7:]
    final = cache / (digest + "-" + asset["name"])
    if (
        final.is_file()
        and final.stat().st_size == asset["size"]
        and channel.sha256(final) == digest
    ):
        return final
    if not accelerators:
        return _download_asset(asset, final, asset["url"], headers)

    # select_asset has bound metadata to the configured GitHub repo and release.
    browser_url = asset["browser_download_url"]
    if not re.fullmatch(
        r"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/releases/download/"
        r"[0-9]+\.[0-9]+\.[0-9]+/[A-Za-z0-9._-]+", browser_url
    ):
        raise ValueError("Expected a public GitHub release asset URL")
    ordered = list(accelerators)
    if route_state is not None:
        preferred = route_state.get("preferred")
        failed = route_state.get("failed", set())
        ordered.sort(key=lambda prefix: (prefix != preferred, prefix in failed))
    accel_sources = [
        (
            prefix + browser_url,
            {},
            max(90, asset["size"] / (512 * 1024)),
            urllib.parse.urlsplit(prefix).hostname,
            prefix,
        )
        for prefix in ordered
    ]
    official_budget = max(90, asset["size"] / (256 * 1024)) if prefer_accelerators else OFFICIAL_ASSET_TIMEOUT
    official_source = (asset["url"], headers, official_budget, None, None)
    try_accelerators_first = prefer_accelerators or (
        route_state is not None and route_state.get("official_failed") and route_state.get("preferred")
    )
    sources = (
        [*accel_sources, official_source] if try_accelerators_first else [official_source, *accel_sources]
    )
    for url, source_headers, budget, accelerator_host, prefix in sources:
        host = accelerator_host or "api.github.com"
        try:
            path = _download_asset(
                asset, final, url, source_headers, time.monotonic() + budget, accelerator_host
            )
        except (OSError, http.client.HTTPException, ValueError) as error:
            if isinstance(error, urllib.error.HTTPError):
                error.close()
            if route_state is not None:
                if prefix is None:
                    route_state["official_failed"] = True
                else:
                    route_state.setdefault("failed", set()).add(prefix)
                    if route_state.get("preferred") == prefix:
                        route_state["preferred"] = None
            logging.warning("Asset %s download failed via %s (%s)", asset["name"], host, type(error).__name__)
            continue
        if accelerator_host:
            if route_state is not None and prefix is not None:
                route_state["preferred"] = prefix
                route_state.get("failed", set()).discard(prefix)
            logging.info("Verified asset %s via %s", asset["name"], host)
        return path
    raise RuntimeError(f"Could not download and verify GitHub release asset {asset['name']}")


def download_ranges(url, size, fd, headers, opener=None, resolve_url=None, deadline=None):
    base_headers = {**headers, "User-Agent": USER_AGENT, "Accept": "application/octet-stream"}

    def scoped_headers(target_url):
        if urllib.parse.urlsplit(target_url).hostname != "api.github.com":
            return {k: v for k, v in base_headers.items() if k.lower() != "authorization"}
        return base_headers

    opener = opener or urllib.request.build_opener(DownloadRedirect())
    url_lock = threading.Lock()
    state = {"url": url}

    class _IncompleteRangeError(ValueError):
        pass

    def part(start):
        end = min(start + RANGE_CHUNK_BYTES, size) - 1
        for attempt in range(3):
            with url_lock:
                target_url = state["url"]
            request = urllib.request.Request(
                target_url,
                headers={**scoped_headers(target_url), "Range": f"bytes={start}-{end}"},
            )
            try:
                with opener.open(request, timeout=_asset_timeout(deadline)) as response:
                    if (
                        response.status != 206
                        or response.headers.get("Content-Range")
                        != f"bytes {start}-{end}/{size}"
                    ):
                        raise ValueError("GitHub did not honor the requested download range")
                    data = b"".join(_asset_blocks(response, end - start + 2, deadline))
                if len(data) != end - start + 1 or os.pwrite(fd, data, start) != len(data):
                    raise _IncompleteRangeError("Incomplete release asset download range")
                return
            except _AssetDeadline:
                raise
            except urllib.error.HTTPError as err:
                err.close()
                if attempt >= 2 or err.code not in (401, 403, 410, 429, 500, 502, 503, 504):
                    raise
                if err.code in (401, 403, 410) and resolve_url is not None:
                    with url_lock:
                        if state["url"] == target_url:
                            state["url"] = resolve_url()
                else:
                    time.sleep(0.2 * (attempt + 1))
            except (urllib.error.URLError, http.client.HTTPException, TimeoutError, OSError, _IncompleteRangeError):
                if attempt >= 2:
                    raise
                time.sleep(0.2 * (attempt + 1))

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        for _ in pool.map(part, range(0, size, RANGE_CHUNK_BYTES)):
            pass


def prune_cache(cache, keep_paths, max_extra=4):
    keep = {Path(p).resolve() for p in keep_paths}
    extras = []
    for entry in cache.iterdir():
        if entry.is_symlink() or not entry.is_file() or entry.resolve() in keep:
            continue
        # Only the process holding the publisher lock prunes this cache.
        if re.fullmatch(r"\.(?:download|verified-cache)-[a-z0-9_]+", entry.name):
            with contextlib.suppress(OSError):
                entry.unlink()
        else:
            extras.append(entry)
    extras.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    for stale in extras[max_extra:]:
        with contextlib.suppress(OSError):
            stale.unlink()


def validate_build(build, release, config):
    channel.require_password_free_config(build)
    version = release["tag_name"]
    release_id = build.get("release_id", version)
    number = build.get("build_number", 0)
    if type(number) is not int or channel.release_parts(release_id) != (version, number):
        raise ValueError("Build revision does not match the official version")
    expected = {
        "schema_version": 1,
        "app": "GeodomDesk",
        "package_id": "geodomdesk",
        "repository": config["repository"],
        "version": version,
        "base_url": channel.BASE_URL,
        "key_id": channel.KEY_ID,
        "public_key": config["public_key"],
    }
    if build.get("native_config") is True:
        expected.update(channel.NATIVE_IDENTITY)
    if any(type(build.get(k)) is not type(v) or build[k] != v for k, v in expected.items()):
        raise ValueError("Build identity/version/update key does not match this GeodomDesk channel")
    legacy_commit = build.get("upstream_commit")
    commit = build.get("source_commit", legacy_commit)
    if not isinstance(commit, str) or not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Source commit is required")
    if legacy_commit not in (None, commit) or (
        "source_commit" in build and build.get("customization_commit", commit) != commit
    ):
        raise ValueError("Source commit fields disagree")
    items = build.get("artifacts", [])
    channel.release_targets(items)
    for item in items:
        if item.get("file_name") != channel.file_name(release_id, item["platform"], item["format"]):
            raise ValueError("Unexpected GeodomDesk payload name")
    source = build.get("source", {})
    if source.get("file_name") != f"geodomdesk-{release_id}-source.tar.gz":
        raise ValueError("Provide the corresponding GeodomDesk source archive")
    for item in items + [source]:
        if (type(item.get("size")) is not int or not 0 < item["size"] <= LIMIT
                or not re.fullmatch("[0-9a-f]{64}", item.get("sha256", ""))):
            raise ValueError("Invalid artifact size or SHA-256")
    return items + [source]


def check_deb(payload, version, build_number=0):
    result = subprocess.run(
        ["dpkg-deb", "-f", str(payload), "Package", "Version", "Architecture"],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    ).stdout
    expected = {
        "Package: geodomdesk",
        "Version: " + version + (f"+geodom.{build_number}" if build_number else ""),
        "Architecture: amd64",
    }
    if set(result.splitlines()) != expected:
        raise ValueError("Expected an isolated geodomdesk package/version/architecture")
    listing = subprocess.run(
        ["dpkg-deb", "-c", str(payload)], capture_output=True, text=True, check=True, timeout=30
    ).stdout
    for name in [
        "/usr/bin/rustdesk",
        "/usr/share/rustdesk/",
        "/rustdesk.service",
        "/rustdesk.desktop",
    ]:
        if name in listing:
            raise ValueError("DEB would overwrite stock RustDesk: " + name)
    with tempfile.TemporaryDirectory(prefix="geodomdesk-control-") as tmp:
        subprocess.run(["dpkg-deb", "-e", str(payload), tmp], check=True, timeout=30)
        for path in Path(tmp).iterdir():
            if path.name != "control" and "rustdesk" in path.read_text(errors="replace").lower():
                raise ValueError("DEB maintainer script references stock RustDesk")


def check_exe(payload):
    with payload.open("rb") as stream:
        header = stream.read(64)
        offset = int.from_bytes(header[60:64], "little")
        if header[:2] != b"MZ" or offset < 64 or offset > payload.stat().st_size - 24:
            raise ValueError("Invalid native Windows executable")
        stream.seek(offset)
        if stream.read(6) != b"PE\0\0\x64\x86":
            raise ValueError("Expected a Windows x64 executable")


def check_apk(payload, build, tools=None):
    with zipfile.ZipFile(payload) as archive:
        names = archive.namelist()
        for name in ["AndroidManifest.xml", "classes.dex", "lib/arm64-v8a/librustdesk.so",
                     "lib/arm64-v8a/libflutter.so", "lib/arm64-v8a/libapp.so"]:
            if names.count(name) != 1 or not archive.getinfo(name).file_size:
                raise ValueError("Android release is missing its native application payload")
    if tools:
        from packaging.android_release import verify_identity

        verify_identity(build, payload, Path(tools))


def validate_legacy_windows(config):
    raw = config.get("legacy_windows")
    if raw is None:
        return None
    if not isinstance(raw, dict):
        raise ValueError("legacy_windows configuration must be an object")
    version = raw.get("version")
    if not isinstance(version, str):
        raise ValueError("legacy_windows.version must be a string")
    try:
        base = channel.release_url(version)
    except ValueError as exc:
        raise ValueError("Invalid legacy_windows.version") from exc
    # The frozen installer predates the windows-legacy update target.
    url = base + f"geodomdesk-{version}-windows-server-2008-r2-x64.exe"
    if raw.get("url") != url:
        raise ValueError("legacy_windows.url does not match the archived release path")
    size, digest = raw.get("size"), raw.get("sha256")
    if type(size) is not int or not 0 < size <= LIMIT:
        raise ValueError("Invalid legacy_windows.size")
    if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("Invalid legacy_windows.sha256")
    return {"url": url, "version": version, "size": size, "sha256": digest}


def verify_legacy_archive(public, legacy):
    path = public / legacy["url"][len(channel.BASE_URL) + 1:]
    if (path.parent.parent.is_symlink() or path.parent.is_symlink() or path.is_symlink()
            or not path.is_file() or path.stat().st_size != legacy["size"]
            or channel.sha256(path) != legacy["sha256"]):
        raise ValueError("Missing, linked or damaged legacy_windows archive")


class _ReleaseLinks(HTMLParser):
    """Resolve links in existing pages without depending on a particular template."""

    def __init__(self, release_id):
        super().__init__()
        self.base = channel.release_url(release_id)
        self.urls = set()

    def handle_starttag(self, tag, attrs):
        if tag == "a" and (href := dict(attrs).get("href")):
            self.urls.add(urllib.parse.urljoin(self.base, href))


def download_names(version, native_config):
    return {
        "windows": (
            channel.file_name(version, "windows", "exe")
            if native_config
            else f"geodomdesk-{version}-windows-x64-setup.exe"
        ),
        "ubuntu": (
            channel.file_name(version, "linux", "deb")
            if native_config
            else f"geodomdesk-{version}-ubuntu-amd64.run"
        ),
        "android": channel.file_name(version, "android", "apk"),
    }


def page(version, native_config=True, legacy_windows=None, changelog="", *, download_home=False,
         source_available=False):
    channel.release_parts(version)
    asset_prefix = f"releases/{version}/" if download_home else ""
    logo_path = "geodomdesk.png" if download_home else "../../geodomdesk.png"
    names = download_names(version, native_config)
    compatibility_link = ""
    compatibility_info = ""
    if legacy_windows is not None:
        legacy_url = html.escape(legacy_windows["url"], quote=True)
        archived = html.escape(legacy_windows.get("version", ""))
        archive_note = f" · {archived}" if archived else ""
        compatibility_info = f"<span>兼容版适用于 Windows 7 / 8 · Server 2008 R2–2012 R2{archive_note}</span>"
        compatibility_link = (
            f'<a href="{legacy_url}" download aria-label="下载 Windows 旧系统兼容版" '
            'title="Windows 7 / 8 · Server 2008 R2–2012 R2">兼容版</a>'
        )
    verification = ""
    if native_config:
        metadata = asset_prefix + channel.METADATA_NAME
        verification = (
            f'<a href="{metadata}" download>安装包 SHA-256 清单</a>'
            f'<a href="{metadata}.sig" download>清单签名</a>'
        )
    source_link = ""
    if native_config or source_available:
        source_link = f'<a href="{asset_prefix}geodomdesk-{version}-source.tar.gz">源代码</a>'
    changelog_section = ""
    if normalized_changelog := channel.normalize_changelog(changelog):
        changelog_section = (
            '<details class="changelog" open><summary>更新日志</summary>'
            f'<div class="changelog-body">{html.escape(normalized_changelog)}</div></details>'
        )
    return f"""<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="robots" content="noindex,nofollow">
<title>GeodomDesk · 下载</title>
<style>
* {{ box-sizing: border-box; }}
body {{ margin: 0; background: #f4f5f4; color: #192a32; font: 16px/1.45 system-ui, "Microsoft YaHei", sans-serif; }}
main {{ max-width: 720px; margin: 0 auto; padding: clamp(28px, 7vw, 84px) clamp(16px, 4vw, 32px) 24px; }}
header {{ display: flex; align-items: center; gap: 14px; }}
header img {{ width: 52px; height: 52px; }}
h1 {{ margin: 0; font-size: clamp(24px, 4vw, 32px); line-height: 1.2; }}
header p {{ margin: 4px 0 0; color: #536770; font-size: 14px; }}
.downloads {{ margin: 24px 0 12px; border: 1px solid #d8dfdd; border-radius: 14px; background: #fff; }}
.download-row {{ display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 4px 12px; padding: 10px clamp(12px, 3vw, 20px); }}
.download-row + .download-row {{ border-top: 1px solid #e5eae8; }}
.platform {{ display: flex; flex-direction: column; }}
.platform span {{ color: #536770; font-size: 13px; }}
.actions, footer {{ display: flex; flex-wrap: wrap; gap: 4px 8px; }}
.actions a, footer a {{ display: inline-flex; align-items: center; min-height: 44px; }}
.actions a {{ padding: 0 10px; border-radius: 8px; color: #146469; font-size: 14px; font-weight: 600; text-decoration: none; white-space: nowrap; }}
.actions a:hover {{ background: #edf5f4; text-decoration: underline; }}
footer {{ column-gap: 16px; color: #536770; font-size: 13px; }}
footer a {{ color: inherit; }}
.changelog {{ margin: 0 0 12px; border: 1px solid #d8dfdd; border-radius: 14px; background: #fff; }}
.changelog summary {{ min-height: 44px; padding: 12px clamp(12px, 3vw, 20px); border-radius: 13px; cursor: pointer; color: #146469; font-size: 14px; font-weight: 600; }}
.changelog summary:hover {{ background: #edf5f4; }}
.changelog-body {{ padding: 0 clamp(12px, 3vw, 20px) 16px; color: #354750; font-size: 14px; line-height: 1.65; white-space: pre-wrap; overflow-wrap: anywhere; }}
a:focus-visible, summary:focus-visible {{ outline: 2px solid #146469; outline-offset: 2px; }}
</style>
</head>
<body>
<main>
  <header>
    <img src="{logo_path}" alt="" width="52" height="52">
    <div><h1>GeodomDesk</h1><p>{html.escape(version)}</p></div>
  </header>
  <section class="downloads" aria-label="安装包下载">
    <div class="download-row">
      <div class="platform"><strong>Windows</strong>
        <span>标准版适用于 Windows 10 / 11 · Server 2016+ · x64</span>
        {compatibility_info}
      </div>
      <div class="actions">
        <a href="{asset_prefix}{names["windows"]}" download aria-label="下载 Windows 标准版"
           title="Windows 10 / 11 · Server 2016+">标准版</a>
        {compatibility_link}
      </div>
    </div>
    <div class="download-row">
      <div class="platform"><strong>Ubuntu</strong><span>amd64</span></div>
      <div class="actions"><a href="{asset_prefix}{names["ubuntu"]}" download aria-label="下载 Ubuntu 版">下载</a></div>
    </div>
    <div class="download-row">
      <div class="platform"><strong>Android</strong><span>ARM64</span></div>
      <div class="actions"><a href="{asset_prefix}{names["android"]}" download aria-label="下载 Android 版">下载</a></div>
    </div>
  </section>
  {changelog_section}
  <footer>
    {verification}
    {source_link}
    <a href="https://geodom.cn">geodom.cn</a>
  </footer>
</main>
</body>
</html>
""".encode()


def public_complete(directory, manifest):
    seen = set()
    for item in manifest["files"]:
        name = item["name"]
        if not re.fullmatch("[A-Za-z0-9._-]+", name) or name in seen:
            return False
        seen.add(name)
        path = directory / item["name"]
        if (
            path.is_symlink() or not path.is_file()
            or type(item["size"]) is not int
            or path.stat().st_size != item["size"]
            or channel.sha256(path) != item["sha256"]
        ):
            return False
    return bool(seen)


def verify_public_files(directory, manifest, items, public_key):
    files = {row["name"]: row for row in manifest["files"]}
    required = {channel.METADATA_NAME, channel.METADATA_NAME + ".sig", "index.html"}
    if manifest.get("native_config") is not True or not required.issubset(files):
        raise ValueError("Incomplete native publication")
    for item in items:
        actual = files.get(item["file_name"])
        if not actual or any(actual[k] != item[k] for k in ("size", "sha256")):
            raise ValueError("Published file differs from the upstream descriptor")
    # publication.json itself is not signed. Recheck the signed values before
    # rebuilding a damaged pointer or switching any existing public entry.
    payload = (directory / channel.METADATA_NAME).read_bytes()
    signature = json.loads((directory / (channel.METADATA_NAME + ".sig")).read_bytes())
    channel.verify_signature(payload, signature, public_key)
    metadata = json.loads(payload)
    revision = manifest.get("release_id", manifest["version"])
    if (metadata.get("release_id") != revision or metadata.get("version") != manifest["version"]
            or metadata.get("published_at") != manifest.get("published_at")
            or metadata.get("changelog", "") != manifest.get("changelog", "")):
        raise ValueError("Publication record differs from the signed metadata")
    channel.release_targets(metadata["artifacts"])
    for row in metadata["artifacts"]:
        name = channel.file_name(revision, row["platform"], row["format"])
        if (row["file_name"] != name or row["url"] != channel.release_url(revision) + name
                or any(row[k] != files[name][k] for k in ("sha256", "size"))):
            raise ValueError("Published file differs from the signed metadata")


def reject_rollback(current, version, build_number):
    if not current:
        return
    # Either the explicit revision or a valid canonical URL can prevent a rollback
    # while repairing a partially damaged pointer.
    previous = []
    number = current.get("build_number", 0)
    with contextlib.suppress(ValueError):
        previous.append((channel.version_tuple(current.get("version")),
                         number if type(number) is int else 0))
    url = current.get("url")
    prefix = channel.BASE_URL + "/releases/"
    if isinstance(url, str) and url.startswith(prefix):
        with contextlib.suppress(ValueError):
            old_version, old_number = channel.release_parts(url[len(prefix):].rstrip("/"))
            previous.append((channel.version_tuple(old_version), old_number))
    if not previous or (channel.version_tuple(version), build_number) < max(previous):
        raise ValueError("Refusing to roll back an existing GeodomDesk revision")


def publish_directory(stage, destination, manifest):
    try:
        os.replace(stage, destination)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        # systemd can bind-mount two paths separately even on the same device.
        # The complete release has already been verified before it reaches this path.
        with tempfile.TemporaryDirectory(prefix=".publish-", dir=destination.parent) as temporary:
            copied = Path(temporary) / "release"
            shutil.copytree(stage, copied)
            if not public_complete(copied, manifest):
                raise ValueError("Copied publication verification failed")
            os.replace(copied, destination)


def pointer_data(manifest):
    version = manifest["version"]
    release_id = manifest.get("release_id", version)
    native = manifest.get("native_config", False)
    names = download_names(release_id, native)
    files = {row["name"] for row in manifest["files"]}
    if not native and not files.issuperset(names.values()):
        raise ValueError("Missing legacy installer in the publication record")
    latest = {
        "url": channel.release_url(release_id),
        "version": version,
        "build_number": manifest.get("build_number", 0),
        "windows_url": channel.release_url(release_id) + names["windows"],
        "ubuntu_url": channel.release_url(release_id) + names["ubuntu"],
        "android_url": channel.release_url(release_id) + names["android"],
        "native_config": native,
    }
    # Some early publications only carried the three downloads.
    if native or files.issuperset((channel.METADATA_NAME, channel.METADATA_NAME + ".sig")):
        latest["metadata_url"] = channel.release_url(release_id) + channel.METADATA_NAME
    published_at = manifest.get("published_at")
    if isinstance(published_at, str) and published_at.strip():
        latest["published_at"] = published_at.strip()
    changelog = channel.normalize_changelog(manifest.get("changelog", ""))
    if changelog:
        latest["changelog"] = changelog
    return latest


def portal_fragment(version, native_config=True, legacy_windows=None):
    release_url = channel.release_url(version)
    names = download_names(version, native_config)
    compatibility_link = ""
    if legacy_windows is not None:
        compatibility_link = (
            f'<a href="{html.escape(legacy_windows["url"], quote=True)}" download '
            'aria-label="下载 Windows 旧系统兼容版">兼容版'
            '<svg aria-hidden="true"><use href="#download"/></svg></a>'
        )
    return (
        f'<section class="client-downloads" aria-labelledby="clients-title">'
        f'<div class="section-heading"><h2 id="clients-title">远程工具</h2><p>GeodomDesk {html.escape(version)}</p></div>'
        f'<div class="client-list">'
        f'<div class="client-row"><div class="client-name"><h3>网页版</h3></div><div class="client-links"><a href="/geodomdesk/">打开网页版<svg aria-hidden="true"><use href="#arrow"/></svg></a></div></div>'
        f'<div class="client-row"><div class="client-name"><h3>Windows</h3><p>x64</p></div><div class="client-links"><a href="{release_url}{names["windows"]}" download aria-label="下载 Windows 标准版">标准版<svg aria-hidden="true"><use href="#download"/></svg></a>{compatibility_link}</div></div>'
        f'<div class="client-row"><div class="client-name"><h3>Ubuntu</h3><p>amd64</p></div><div class="client-links"><a href="{release_url}{names["ubuntu"]}" download aria-label="下载 Ubuntu 版">下载<svg aria-hidden="true"><use href="#download"/></svg></a></div></div>'
        f'<div class="client-row"><div class="client-name"><h3>Android</h3><p>ARM64</p></div><div class="client-links"><a href="{release_url}{names["android"]}" download aria-label="下载 Android 版">下载<svg aria-hidden="true"><use href="#download"/></svg></a></div></div>'
        f'</div></section>'
    )


def _read_entry(path):
    if path.is_symlink():
        raise ValueError(f"Publication entry must be a regular file: {path.name}")
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def portal_bytes(before, version, native_config=True, legacy_windows=None):
    fragment = portal_fragment(version, native_config, legacy_windows)
    text = before.decode("utf-8")
    if text.count(START) != 1 or text.count(END) != 1 or text.index(START) >= text.index(END):
        raise ValueError("Download section markers are missing, out of order or ambiguous")
    return (text.split(START)[0] + START + "\n" + fragment + "\n" + END + text.split(END)[1]).encode()


def check_former_builder(activate=False):
    if activate:
        subprocess.run(["systemctl", "disable", "--now", "geodom-rustdesk-builder.timer"],
                       check=True, timeout=60)
        subprocess.run(["systemctl", "stop", "geodom-rustdesk-builder.service"],
                       check=True, timeout=60)
    for unit in ["geodom-rustdesk-builder.timer", "geodom-rustdesk-builder.service"]:
        result = subprocess.run(["systemctl", "is-active", "--quiet", unit], timeout=30)
        if result.returncode not in (3, 4):  # inactive or not found, never a D-Bus failure
            raise RuntimeError(f"Cannot confirm the former builder is stopped: {unit}")


class ActivationError(RuntimeError):
    def __init__(self, stopped, failed):
        self.former_builder = "inactive-or-absent" if stopped else "unconfirmed"
        state = ("The former builder timer and service were inactive or absent before switching."
                 if stopped else "Could not confirm that the former builder timer and service stopped.")
        rollback = (" Check " + ", ".join(failed) + " after partial rollback." if failed else "")
        super().__init__(
            f"Activation failed. {state}{rollback} The new publisher may still be disabled. "
            "Keep the former builder disabled. Check the publisher configuration and download pages, "
            "fix the reported error, then retry activate.py --repository <owner/repository>."
        )


def switch_entries(entries, *, check_builder=False, activate=False):
    """Stage same-mount replacements and rollback copies before the first public write."""
    with contextlib.ExitStack() as stack:
        staged = []
        for path, before, after, mode in entries:
            if before == after:
                continue
            folder = Path(stack.enter_context(tempfile.TemporaryDirectory(
                prefix=".switch-", dir=path.parent)))
            atomic_bytes(folder / "next", after, mode)
            if before is not None:
                atomic_bytes(folder / "previous", before, mode)
            staged.append((path, before, after, folder))
        applied = []
        stopped = False
        try:
            if activate or (check_builder and staged):
                check_former_builder(activate)
                stopped = True
            for path, before, after, folder in staged:
                if _read_entry(path) != before:
                    raise RuntimeError(f"Publication entry changed concurrently: {path.name}")
                os.replace(folder / "next", path)
                applied.append((path, before, after, folder))
        except Exception as error:
            failed = []
            for path, before, after, folder in reversed(applied):
                try:
                    if _read_entry(path) != after:
                        failed.append(path.name)
                    elif before is None:
                        path.unlink()
                    else:
                        os.replace(folder / "previous", path)
                except (OSError, ValueError):
                    failed.append(path.name)
            if activate:
                # Roll back files only. Never restart a retired producer.
                raise ActivationError(stopped, failed) from error
            if failed:
                raise RuntimeError("Check publication entries after partial rollback: "
                                   + ", ".join(failed)) from error
            raise


def update_entries(config, public, manifest, current_bytes, before_index, legacy_windows, activation_path):
    revision = manifest.get("release_id", manifest["version"])
    native = manifest.get("native_config", False)
    latest = pointer_data(manifest)
    source_available = any(row["name"] == f"geodomdesk-{revision}-source.tar.gz" for row in manifest["files"])
    logo = public / "geodomdesk.png"
    index = public / "index.html"
    entries = [
        (logo, _read_entry(logo), (ROOT / "assets/geodomdesk.png").read_bytes(), 0o644),
        (index, before_index, page(revision, native, legacy_windows, changelog=manifest.get("changelog", ""),
                                   download_home=True, source_available=source_available), 0o644),
    ]
    if config.get("activate_portal"):
        portal = Path(config["portal_file"])
        before = _read_entry(portal)
        if before is None:
            raise ValueError("Portal is missing")
        entries.append((portal, before, portal_bytes(before, revision, native, legacy_windows), 0o644))
    if activation_path:
        entries.append((activation_path, activation_path.read_bytes(), channel.stable_json(config), 0o600))
    # Stage the status write with the pages so a full state volume cannot
    # leave a failed run pointing users at a different revision.
    status = Path(config["state_dir"]) / "status.json"
    published = {"status": "published", "version": manifest["version"],
                 "release_id": revision, "checked_at": now()}
    entries.append((status, _read_entry(status), channel.stable_json(published), 0o600))
    # Clients see the new revision only after both download pages are ready.
    entries.append((public / "latest.json", current_bytes, channel.stable_json(latest), 0o644))
    switch_entries(entries, check_builder=config.get("activate_portal"), activate=bool(activation_path))


@contextlib.contextmanager
def _failed_status_on_error(state):
    progress = {"stage": "preflight"}
    try:
        yield progress
    except Exception as error:
        if isinstance(error, ActivationError):
            progress.update(former_builder=error.former_builder, recovery=str(error))
        try:
            save_json(state / "status.json", dict(progress, status="failed", checked_at=now()))
        except OSError:
            logging.exception("Could not record publisher failure at %s", progress["stage"])
        raise


def run(config, *, activation_path=None):
    state = Path(config["state_dir"])
    state.mkdir(parents=True, exist_ok=True, mode=0o700)
    with (state / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        _run_locked(config, state, activation_path)


def _run_locked(config, state, activation_path):
    with _failed_status_on_error(state) as progress:
        if not config.get("enabled") or not config.get("repository"):
            status = "staged" if config.get("repository") else "waiting-for-build-repository"
            save_json(
                state / "status.json",
                {"status": status, "checked_at": now()},
            )
            logging.info("GeodomDesk publisher %s; current downloads unchanged", status)
            return
        seed = Path(config["signing_key"]).read_bytes()
        if base64.b64encode(channel.public_key(seed)).decode() != config["public_key"]:
            raise ValueError("Signing key does not match the compiled client trust key")
        legacy_windows = validate_legacy_windows(config)
        public = Path(config["public_dir"])
        portal = Path(config["portal_file"])
        if (
            public.is_symlink()
            or public.resolve() != portal.parent.resolve() / "downloads/geodomdesk"
        ):
            raise ValueError("Unexpected GeodomDesk publication path")
        public.mkdir(parents=True, exist_ok=True)
        # Reject accidental configuration loss before creating immutable pages.
        before_index = _read_entry(public / "index.html")
        legacy_label = 'aria-label="下载 Windows 旧系统兼容版"'.encode()
        if legacy_windows is not None:
            verify_legacy_archive(public, legacy_windows)
        elif legacy_label in (before_index or b"") or (
            config.get("activate_portal") and legacy_label in (_read_entry(portal) or b"")
        ):
            raise ValueError("Refusing to remove the existing legacy_windows download")
        release, api, headers = release_info(config, state)
        version = release["tag_name"]
        current_bytes = _read_entry(public / "latest.json")
        current = json.loads(current_bytes) if current_bytes else {}
        progress["stage"] = "descriptor"
        cache = state / "cache"
        cache.mkdir(exist_ok=True)
        accelerators = accelerator_prefixes(config)
        prefer_accel = prefer_accelerators(config)
        route_state = {}
        descriptor_asset = select_asset(release, channel.DESCRIPTOR, api)
        if descriptor_asset["size"] > 64 * 1024:
            raise ValueError("Build descriptor exceeds size limit")
        descriptor = download(descriptor_asset, cache, headers, accelerators, prefer_accel, route_state)
        keep_cache = [descriptor]
        build = json.loads(descriptor.read_text())
        items = validate_build(build, release, config)
        release_id = build.get("release_id", version)
        build_number = build.get("build_number") or 0
        progress.update(stage="artifacts", release_id=release_id)
        reject_rollback(current, version, build_number)
        changelog_body = channel.normalize_changelog(release.get("body") or "")
        if changelog_body in (
            "Follows the official RustDesk version with GeodomDesk customization. "
            "Immutable custom build assets are listed in geodomdesk-build.json.",
            "GeodomDesk build artifacts and checksums are listed in geodomdesk-build.json.",
        ):
            changelog_body = ""
        changelog = channel.normalize_changelog(build.get("changelog") or "") or changelog_body
        destination = public / "releases" / release_id
        if destination.is_symlink() or destination.parent.is_symlink():
            raise ValueError("Unexpected publication directory link")
        if destination.exists():
            record = _read_entry(destination / "publication.json")
            if not record:
                raise ValueError("Missing immutable publication record")
            manifest = json.loads(record)
            if manifest["build_sha256"] != channel.sha256(descriptor) or not public_complete(
                destination, manifest
            ):
                raise ValueError("Immutable release changed or damaged; publish a new version")
            if (manifest.get("release_id", manifest["version"]) != release_id
                    or manifest["version"] != version
                    or type(manifest.get("build_number", 0)) is not int
                    or manifest.get("build_number", 0) != build_number):
                raise ValueError("Published manifest has a different revision")
            if build.get("native_config") is True:
                verify_public_files(destination, manifest, items, config["public_key"])
                if legacy_windows is not None:
                    links = _ReleaseLinks(release_id)
                    links.feed((destination / "index.html").read_text(encoding="utf-8"))
                    links.close()
                    if legacy_windows["url"] not in links.urls:
                        raise ValueError("Immutable page lacks the legacy_windows link, publish a new revision")
        else:
            if build.get("native_config") is not True:
                raise ValueError("New releases must contain compiled fixed connection settings")
            destination.parent.mkdir(parents=True, exist_ok=True)
            if (
                shutil.disk_usage(state).free < 1024 * 1024 * 1024
                or shutil.disk_usage(destination.parent).free < 1024 * 1024 * 1024
            ):
                raise ValueError("At least 1 GiB free disk is required")
            # Build privately, then publish atomically on the destination mount.
            with tempfile.TemporaryDirectory(prefix="build-", dir=state) as temporary:
                stage = Path(temporary) / "release"
                stage.mkdir()
                payloads = {}
                stage_digests = {}
                for item in items:
                    asset = select_asset(release, item["file_name"], api)
                    if (
                        item.get("size") != asset["size"]
                        or item.get("sha256") != asset["digest"][7:]
                    ):
                        raise ValueError("Build descriptor and GitHub asset digest disagree")
                    payload = download(asset, cache, headers, accelerators, prefer_accel, route_state)
                    keep_cache.append(payload)
                    staged = stage / item["file_name"]
                    shutil.copyfile(payload, staged)
                    stage_digest = channel.sha256(staged)
                    if stage_digest != asset["digest"][7:]:
                        raise ValueError("Copied release artifact SHA256 mismatch")
                    stage_digests[item["file_name"]] = stage_digest
                    payloads[item["file_name"]] = (payload, asset)
                updates = []
                targets = channel.release_targets(build["artifacts"])
                for platform, arch, fmt in targets:
                    name = channel.file_name(release_id, platform, fmt)
                    payload, asset = payloads[name]
                    updates.append(
                        channel.artifact(
                            stage / name,
                            release_id,
                            platform,
                            arch,
                            fmt,
                            digest=stage_digests[name],
                        )
                    )
                    if fmt == "exe":
                        check_exe(payload)
                    elif platform == "linux":
                        check_deb(payload, version, build_number)
                    else:
                        check_apk(payload, build, config.get("android_build_tools"))
                # A single GitHub tag may contain many different Desk revisions.
                published_at = (descriptor_asset.get("created_at")
                                or release.get("published_at") or "").strip() or now()
                progress["stage"] = "signing"
                metadata, signature = channel.signed_metadata(
                    release_id, published_at, updates, seed, changelog=changelog
                )
                (stage / channel.METADATA_NAME).write_bytes(metadata)
                (stage / (channel.METADATA_NAME + ".sig")).write_bytes(signature)
                (stage / "index.html").write_bytes(
                    page(release_id, True, legacy_windows, changelog=changelog)
                )
                files = [
                    {
                        "name": p.name,
                        "size": p.stat().st_size,
                        "sha256": stage_digests.get(p.name) or channel.sha256(p),
                    }
                    for p in stage.iterdir()
                    if p.is_file()
                ]
                manifest = {
                    "version": version,
                    "release_id": release_id,
                    "build_number": build_number,
                    "native_config": True,
                    "published_at": published_at,
                    "build_sha256": channel.sha256(descriptor),
                    "files": files,
                }
                if changelog:
                    manifest["changelog"] = changelog
                (stage / "publication.json").write_bytes(channel.stable_json(manifest))
                if not public_complete(stage, manifest):
                    raise ValueError("Final publication verification failed")
                # Downloads may take long enough for the archive to have changed.
                if legacy_windows is not None:
                    verify_legacy_archive(public, legacy_windows)
                publish_directory(stage, destination, manifest)
        progress["stage"] = "switch"
        update_entries(config, public, manifest, current_bytes, before_index, legacy_windows, activation_path)
        with contextlib.suppress(OSError):
            prune_cache(cache, keep_cache)
        logging.info("GeodomDesk %s published with signed update metadata", release_id)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default="/etc/geodomdesk-publisher/config.json")
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    config = json.loads(Path(args.config).read_text())
    try:
        run(config)
    except BlockingIOError:
        logging.info("Another publisher run holds the lock")
    except Exception:
        logging.exception("Publication failed; check status.json and the public entry points")
        raise


if __name__ == "__main__":
    main()
