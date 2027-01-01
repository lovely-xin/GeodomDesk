"""Identify version-independent native dependencies on the hosted build runners."""

import hashlib
import json
import os
from pathlib import Path
import subprocess


def windows_toolchain():
    root = Path(os.environ["ProgramFiles(x86)"])
    vswhere = root / "Microsoft Visual Studio/Installer/vswhere.exe"
    vs, = json.loads(subprocess.check_output([
        vswhere, "-latest", "-products", "*", "-version", "[17.0,18.0)",
        "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-format", "json", "-utf8",
    ], timeout=10))
    vc = Path(vs["installationPath"]) / "VC"
    msvc = (vc / "Auxiliary/Build/Microsoft.VCToolsVersion.default.txt").read_text(
        encoding="utf-8-sig").strip()
    kits = root / "Windows Kits/10"
    sdks = sorted(p.name for p in (kits / "Include").glob("10.*")
                  if (p / "um/Windows.h").is_file()
                  and (kits / "Lib" / p.name / "um/x64/kernel32.lib").is_file())
    if not sdks or not msvc or not vs["installationVersion"]:
        raise ValueError("Incomplete Windows toolchain")
    return {"vs": vs["installationVersion"], "msvc": msvc, "sdks": sdks}


def input_hash(root, inputs, paths):
    files = {p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
             for p in sorted(paths)}
    return hashlib.sha256(json.dumps([inputs, files], sort_keys=True).encode()).hexdigest()


def native_key(source, env, tools):
    triplet = env["TARGET_TRIPLET"]
    inputs = [env["VCPKG_COMMIT"], triplet, env.get("VCPKG_DEFAULT_HOST_TRIPLET"),
              env["RUNNER_OS"], env["RUNNER_ARCH"], tools]
    paths = [source / "vcpkg.json"]
    paths.extend(p for p in (source / "res/vcpkg").rglob("*") if p.is_file())
    overlay = source / "res/vcpkg-triplets" / (triplet + ".cmake")
    if triplet == "arm64-android":
        paths.extend([overlay, source / "flutter/build_android_deps.sh"])
        ndk = (Path(env["ANDROID_NDK_HOME"]) / "source.properties").read_text().strip()
        if not ndk:
            raise ValueError("Missing Android NDK version")
        inputs.append(ndk)
    elif overlay.exists():
        paths.append(overlay)
    return f"geodomdesk-vcpkg-{triplet}-{input_hash(source, inputs, paths)}"


def version(tool):
    banner = subprocess.check_output([tool, "--version"], text=True, timeout=10).strip()
    if not banner:
        raise ValueError(f"Missing {tool} version")
    return banner.splitlines()[0]


def main():
    try:
        if os.environ["RUNNER_OS"] == "Windows":
            tools = windows_toolchain()
        else:
            tools = {name: version(name) for name in ("cc", "c++", "clang")}
        tools["cmake"] = version("cmake")
        key = native_key(Path(__file__).resolve().parents[2] / "source", os.environ, tools)
    except (KeyError, ValueError, TypeError, OSError, subprocess.SubprocessError):
        print("Native dependency inputs unavailable. Running vcpkg without a shared cache.")
        return
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
        print(f"key={key}", file=stream)


if __name__ == "__main__":
    main()
