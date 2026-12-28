"""Assemble one standalone GeodomLink bundle without changing the build folders."""
import argparse
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def copy(src, dest):
    if not src.is_file() or not src.stat().st_size:
        raise FileNotFoundError(src)
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dest)


def check_icon(exe):
    """Fail packaging when the Windows compiler reused an old resource object."""
    icon = (ROOT / "desktop/windows/runner/resources/app_icon.ico").read_bytes()
    data = exe.read_bytes()
    count = struct.unpack_from("<H", icon, 4)[0]
    if not count:
        raise ValueError("The application icon has no images")
    for i in range(count):
        length, offset = struct.unpack_from("<II", icon, 14 + i * 16)
        if not length or offset + length > len(icon) or icon[offset:offset+length] not in data:
            raise ValueError("The Windows resources are stale. Rebuild in a clean directory.")


def notices(target, flutter, output):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
        cwd=ROOT))
    licenses = {}
    index = ["Third-party components in the Rust dependency tree (includes build and test tools)",
             "Flutter package notices are included in data/flutter_assets/NOTICES.Z.", ""]
    for p in sorted(metadata["packages"], key=lambda x: (x["name"], x["version"])):
        if not p["source"]:
            continue
        base = Path(p["manifest_path"]).parent
        files = [x for x in base.iterdir() if x.is_file() and
                 x.name.lower().startswith(("licence", "license", "copying", "notice"))]
        if p.get("license_file"):
            files.append(base / p["license_file"])
        ids = []
        for f in sorted(set(files)):
            body = f.read_text(encoding="utf-8").strip()
            if body and body not in licenses:
                licenses[body] = len(licenses) + 1
            if body:
                ids.append(str(licenses[body]))
        index.append(f"{p['name']} {p['version']} | {p['license'] or 'see notice'} | "
                     f"{p.get('repository') or 'https://crates.io/crates/'+p['name']} | "
                     f"{', '.join(ids) or 'see license above'}")
    index += ["", "Flutter", (flutter / "LICENSE").read_text(encoding="utf-8")]
    for body, num in licenses.items():
        index += ["", f"----- [{num}] -----", body]
    output.write_text("\n".join(index) + "\n", encoding="utf-8")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--target", required=True, choices=[
        "x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"])
    p.add_argument("--ui", required=True, type=Path, help="Flutter Release or bundle folder")
    p.add_argument("--rust", required=True, type=Path, help="Cargo release folder")
    p.add_argument("--flutter", required=True, type=Path, help="Flutter SDK root")
    p.add_argument("--crt", type=Path, help="Windows x64 Microsoft.VC143.CRT folder")
    p.add_argument("--output", type=Path, default=ROOT / "dist")
    args = p.parse_args()
    windows = "windows" in args.target
    if windows and not args.crt:
        p.error("Windows packages require --crt")
    manifest = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    release = re.search(r'(?m)^version = "(\d+\.\d+\.\d+)"$', manifest)
    if not release:
        p.error("Expected a release version in Cargo.toml")
    version = release[1]
    pubspec = (ROOT / "desktop/pubspec.yaml").read_text(encoding="utf-8")
    if not re.search(rf"(?m)^version: {re.escape(version)}(?:\+\d+)?$", pubspec):
        p.error("Flutter and Rust versions differ")
    name = f"GeodomLink-{version}-" + ("windows-x64" if windows else "linux-x64")
    args.output.mkdir(parents=True, exist_ok=True)
    archive = args.output / (name + (".zip" if windows else ".tar.gz"))
    with tempfile.TemporaryDirectory(prefix="gl-package-") as tmp:
        dest = Path(tmp) / name
        dest.mkdir()
        shutil.copytree(args.ui / "data", dest / "data")
        if windows:
            check_icon(args.ui / "GeodomLink.exe")
            for f in ("GeodomLink.exe", "flutter_windows.dll"):
                copy(args.ui / f, dest / f)
            for f in ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
                copy(args.crt / f, dest / f)
            for f in ("geodomlink.dll", "geodomlink-cli.exe"):
                copy(args.rust / f, dest / f)
        else:
            for f in ("geodomlink", "lib/libflutter_linux_gtk.so", "lib/libapp.so"):
                copy(args.ui / f, dest / f)
            copy(args.rust / "libgeodomlink.so", dest / "lib/libgeodomlink.so")
            copy(args.rust / "geodomlink-cli", dest / "geodomlink-cli")
            for f in ("geodomlink", "geodomlink-cli"):
                (dest / f).chmod(0o755)
        if not (dest / "data/flutter_assets/NOTICES.Z").stat().st_size:
            raise ValueError("Missing Flutter notices")
        copy(ROOT.parent / "LICENSE", dest / "LICENSE")
        for f in ("README.md", "CHANGELOG.md", "docs/usage.md", "docs/cli.md"):
            copy(ROOT / f, dest / f)
        notices(args.target, args.flutter, dest / "THIRD-PARTY-NOTICES.txt")
        if windows:
            with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as z:
                for f in sorted(dest.rglob("*")):
                    if f.is_file():
                        z.write(f, f.relative_to(dest.parent))
        else:
            with tarfile.open(archive, "w:gz", compresslevel=6) as tar:
                def clean(entry):
                    entry.uname = entry.gname = ""
                    entry.uid = entry.gid = 0
                    return entry
                tar.add(dest, arcname=name, filter=clean)
    print(f"{archive.name} {archive.stat().st_size} bytes")


if __name__ == "__main__":
    main()
